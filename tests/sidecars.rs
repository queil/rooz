mod harness;

use harness::{TestEnv, cleanup, pinned_consent, unique_key, write_cfg};
use std::{fs, io::Write};

fn sidecar_cfg(key: &str) -> (String, String) {
    let path = format!("/tmp/rooz-test-sidecar-{}.yaml", key);
    let yaml = "\
image: alpine:latest
sidecars:
  svc:
    image: alpine:latest
    command:
      - sleep
    args:
      - infinity
";
    let mut f = fs::File::create(&path).expect("write sidecar config");
    f.write_all(yaml.as_bytes()).unwrap();
    (path, "svc".to_string())
}

fn install_sidecar_cfg(key: &str) -> (String, String) {
    let path = format!("/tmp/rooz-test-sidecar-install-{}.yaml", key);
    let yaml = "\
image: alpine:latest
sidecars:
  svc:
    image: alpine:latest
    install:
      01-mark: echo built-by-rooz > /rooz-install-marker
    command:
      - sleep
    args:
      - infinity
";
    let mut f = fs::File::create(&path).expect("write sidecar config");
    f.write_all(yaml.as_bytes()).unwrap();
    (path, "svc".to_string())
}

fn uid_sidecar_cfg(path: &str, uid: Option<u32>) {
    let uid = uid.map(|u| format!("    uid: {}\n", u)).unwrap_or_default();
    let yaml = format!(
        "\
image: alpine:latest
sidecars:
  svc:
    image: alpine:latest
{}    mounts:
      /home/u/.dotnet: {{}}
      /home/u/.local: {{}}
      /home/u/.local/share/NuGet: {{}}
    command:
      - sleep
    args:
      - infinity
",
        uid
    );
    fs::write(path, yaml).expect("write sidecar config");
}

// ── creation and labelling ────────────────────────────────────────────────────

#[tokio::test]
async fn sidecar_created_alongside_work_container() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-create");
    let (cfg_path, sidecar_name) = sidecar_cfg(&key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let containers = env.containers_by_workspace(&key).await;
    assert_eq!(
        containers.len(),
        2,
        "expected work container + 1 sidecar, got {} containers",
        containers.len()
    );

    let sidecar: Vec<_> = containers
        .iter()
        .filter(|c| {
            c.labels
                .as_ref()
                .and_then(|l| l.get("dev.rooz.role"))
                .map(String::as_str)
                == Some("sidecar")
        })
        .collect();

    assert_eq!(sidecar.len(), 1, "expected exactly one sidecar container");

    let sc_labels = sidecar[0].labels.as_ref().expect("sidecar has no labels");
    assert_eq!(
        sc_labels.get("dev.rooz.workspace").map(String::as_str),
        Some(key.as_str()),
        "sidecar missing workspace label"
    );
    assert_eq!(
        sc_labels
            .get("dev.rooz.workspace.container")
            .map(String::as_str),
        Some(sidecar_name.as_str()),
        "sidecar missing container-name label"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// ── removal ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn sidecar_removed_with_workspace() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-rm");
    let (cfg_path, _) = sidecar_cfg(&key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    assert_eq!(
        env.containers_by_workspace(&key).await.len(),
        2,
        "setup: expected 2 containers"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();

    let remaining = env.containers_by_workspace(&key).await;
    assert!(
        remaining.is_empty(),
        "rooz rm left {} containers behind (including sidecar)",
        remaining.len()
    );

    let _ = fs::remove_file(&cfg_path);
}

// ── stop / start ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn sidecar_stops_and_starts_with_workspace() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-stop");
    let (cfg_path, _) = sidecar_cfg(&key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let states = env.workspace_container_states(&key).await;
    assert_eq!(states.len(), 2, "expected 2 containers after new");

    env.rooz().args(["stop", &key]).assert().success();

    let stopped = env.workspace_container_states(&key).await;
    assert!(
        stopped
            .iter()
            .all(|s| *s == bollard_stubs::models::ContainerSummaryStateEnum::EXITED),
        "expected all containers exited after stop, got {:?}",
        stopped
    );

    env.rooz().args(["start", &key]).assert().success();

    let started = env.workspace_container_states(&key).await;
    assert!(
        started
            .iter()
            .all(|s| *s == bollard_stubs::models::ContainerSummaryStateEnum::RUNNING),
        "expected all containers running after start, got {:?}",
        started
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// ── runtime image provenance ──────────────────────────────────────────────────

// A sidecar with install steps is committed to localhost/rooz/<workspace>/<sidecar>:latest -
// a name anyone with engine access can take, with any labels they like on the image behind
// it. Rooz must run the sidecar from the image id it recorded itself, never from the name.
#[tokio::test]
async fn a_squatted_runtime_image_is_never_run() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-squat");
    let (cfg_path, sidecar_name) = install_sidecar_cfg(&key);
    let runtime_image = format!("localhost/rooz/{}/{}", key, sidecar_name);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();

    // the co-tenant gets there first, with rooz's own labels forged onto the image
    let squatted = env
        .squat_image(
            &runtime_image,
            &[
                ("dev.rooz", "true"),
                ("dev.rooz.workspace", &key),
                ("dev.rooz.role", "sidecar-runtime"),
                ("dev.rooz.workspace.container", &sidecar_name),
            ],
            "/squat-marker",
        )
        .await;

    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let containers = env.containers_by_workspace(&key).await;
    let sidecar = containers
        .iter()
        .find(|c| {
            c.labels
                .as_ref()
                .and_then(|l| l.get("dev.rooz.role"))
                .map(String::as_str)
                == Some("sidecar")
        })
        .expect("sidecar container not found");
    let id = sidecar.id.as_deref().expect("sidecar has no id");
    let image_id = sidecar.image_id.as_deref().unwrap_or_default();
    let bare = |v: &str| v.trim_start_matches("sha256:").to_string();

    assert_ne!(
        bare(image_id),
        bare(&squatted),
        "the sidecar was created from the squatted image"
    );
    assert_eq!(
        env.exec_code(id, vec!["test", "-f", "/rooz-install-marker"])
            .await,
        0,
        "the configured install step did not run"
    );
    assert_eq!(
        env.exec_code(id, vec!["test", "-f", "/squat-marker"]).await,
        1,
        "the squatted image's content is inside the sidecar"
    );

    // what rooz built is recorded on the container, by id - that is what the next run reuses
    let pinned = sidecar
        .labels
        .as_ref()
        .and_then(|l| l.get("dev.rooz.runtime-image"))
        .cloned()
        .expect("no runtime image recorded on the sidecar");
    assert_eq!(
        bare(&pinned),
        bare(image_id),
        "the recorded image id is not the image the sidecar runs"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    env.remove_image(&squatted).await;
    let _ = fs::remove_file(&cfg_path);
}

// 'update' removes the sidecar container, the only record of the image rooz built for it. It must
// carry that record over and reuse the image while the install steps are unchanged; a changed
// step builds it again. The install container mounts the sidecar's volumes, so the step counts
// its own runs there.
#[tokio::test]
async fn update_reuses_the_sidecar_image_until_the_install_steps_change() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-reuse");
    let cfg_path = format!("/tmp/rooz-test-sidecar-reuse-{}.yaml", key);
    let cfg = |step: &str| {
        format!(
            "image: alpine:latest\ndata:\n  runs: {{}}\nsidecars:\n  svc:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n    mounts:\n      /runs: runs\n    install:\n      01-count: {}\n",
            step
        )
    };
    let write = |yaml: String| fs::write(&cfg_path, yaml).expect("write sidecar config");
    let runs_vol = format!("rooz_{}_runs", key);
    let runs = || async { env.volume_file(&runs_vol, "runs").await.lines().count() };

    write(cfg("echo run >> /runs/runs"));
    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    assert_eq!(runs().await, 1);

    env.rooz()
        .args(["update", &key, "--no-pull"])
        .assert()
        .success();
    assert_eq!(
        runs().await,
        1,
        "an update with unchanged steps ran them again"
    );

    write(cfg("echo run >> /runs/runs && true"));
    env.rooz()
        .args(["update", &key, "--no-pull"])
        .assert()
        .success();
    assert_eq!(
        runs().await,
        2,
        "a changed step did not build the image again"
    );

    env.rooz()
        .args(["update", &key, "--no-pull", "--rebuild"])
        .assert()
        .success();
    assert_eq!(runs().await, 3, "--rebuild did not build the image again");

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// 'update' pulls the work image up front; the sidecar's base image must be pulled too, or a
// floating tag never moves. Here the tag is moved locally: the pull puts it back, so the base id
// and with it the build key are unchanged and the built image is reused, not rebuilt.
#[tokio::test]
async fn update_pulls_the_sidecar_base_image() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-pull");
    let cfg_path = format!("/tmp/rooz-test-sidecar-pull-{}.yaml", key);
    fs::write(
        &cfg_path,
        "image: alpine:latest\ndata:\n  runs: {}\nsidecars:\n  svc:\n    image: alpine:3\n    command:\n      - sleep\n    args:\n      - infinity\n    mounts:\n      /runs: runs\n    install:\n      01-count: echo run >> /runs/runs\n",
    )
    .expect("write sidecar config");
    let runs_vol = format!("rooz_{}_runs", key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path, "--pull-image"])
        .assert()
        .success();
    assert_eq!(env.volume_file(&runs_vol, "runs").await.lines().count(), 1);

    // any image other than alpine's stands in for the tag moving
    env.ensure_image("docker.io/chainguard/git:latest-dev")
        .await;
    env.tag_image("docker.io/chainguard/git:latest-dev", "alpine", "3")
        .await;
    env.rooz().args(["update", &key]).assert().success();
    assert_eq!(
        env.volume_file(&runs_vol, "runs").await.lines().count(),
        1,
        "update did not pull the sidecar's base image back"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// Sidecar images build alongside the work container's install, so their output interleaves: every
// line carries the tag of the container and step it came from.
#[tokio::test]
async fn install_output_is_tagged_per_container_and_step() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-tags");
    let cfg_path = format!("/tmp/rooz-test-sidecar-tags-{}.yaml", key);
    fs::write(
        &cfg_path,
        "image: alpine:latest\ninstall:\n  10-work: echo from-work\nsidecars:\n  svc:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n    install:\n      10-svc: printf 'one\\ntwo'\n",
    )
    .expect("write sidecar config");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let out = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    for line in [
        format!("[install:{}:10-work] from-work", key),
        "[install:svc:10-svc] one".to_string(),
        // a last line without a newline still comes out whole and tagged
        "[install:svc:10-svc] two".to_string(),
    ] {
        assert!(
            stdout.lines().any(|l| l == line),
            "missing '{}' in:\n{}",
            line,
            stdout
        );
    }

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// Workspace 'a' with sidecar 'x' and workspace 'a-x' used to share the container name 'a-x', and
// the second workspace silently adopted the first one's container.
#[tokio::test]
async fn workspaces_whose_names_overlap_keep_their_own_containers() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let a = unique_key("sc-ovl");
    let a_x = format!("{}-x", a);
    let cfg_path = format!("/tmp/rooz-test-sidecar-ovl-{}.yaml", a);
    fs::write(
        &cfg_path,
        "image: alpine:latest\nsidecars:\n  x:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n",
    )
    .expect("write sidecar config");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &a_x, "--image", "alpine:latest"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &a, "--config", &cfg_path])
        .assert()
        .success();

    let role = |c: &bollard_stubs::models::ContainerSummary| {
        c.labels
            .as_ref()
            .and_then(|l| l.get("dev.rooz.role"))
            .cloned()
            .unwrap_or_default()
    };
    let roles = |cs: Vec<bollard_stubs::models::ContainerSummary>| {
        let mut r = cs.iter().map(role).collect::<Vec<_>>();
        r.sort();
        r
    };
    assert_eq!(
        roles(env.containers_by_workspace(&a).await),
        vec!["sidecar", "work"]
    );
    assert_eq!(roles(env.containers_by_workspace(&a_x).await), vec!["work"]);

    // removing one leaves the other whole
    env.rooz().args(["rm", &a, "--force"]).assert().success();
    assert_eq!(roles(env.containers_by_workspace(&a_x).await), vec!["work"]);

    env.rooz().args(["rm", &a_x, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// A container rooz did not create for this workspace is never adopted under its name.
#[tokio::test]
async fn a_foreign_container_under_a_sidecar_name_is_refused() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-foreign");
    let cfg_path = format!("/tmp/rooz-test-sidecar-foreign-{}.yaml", key);
    fs::write(
        &cfg_path,
        "image: alpine:latest\nsidecars:\n  svc:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n",
    )
    .expect("write sidecar config");
    let decoy = format!("{}_svc", key);
    env.create_decoy_container(&decoy).await;

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let out = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("is not this workspace's"), "{}", stderr);
    assert!(
        env.container_exists(&decoy).await,
        "the foreign container was removed"
    );

    env.remove_decoy_container(&decoy).await;
    let _ = env.rooz().args(["rm", &key, "--force"]).output();
    let _ = fs::remove_file(&cfg_path);
}

// One container's failure must not cut the others short: a sidecar build stopped midway left its
// install container behind - base image, no env, none of the steps' work - posing as the sidecar.
#[tokio::test]
async fn a_failed_install_cuts_no_other_container_short() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-nocut");
    let cfg_path = format!("/tmp/rooz-test-sidecar-nocut-{}.yaml", key);
    fs::write(
        &cfg_path,
        "image: alpine:latest\ninstall:\n  10-fail: exit 3\nsidecars:\n  ok:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n    install:\n      10-slow: sleep 3; touch /built\n  bad:\n    image: alpine:latest\n    command:\n      - sleep\n    args:\n      - infinity\n    install:\n      10-slow-fail: sleep 1; exit 4\n",
    )
    .expect("write sidecar config");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let out = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("sidecar 'bad'"), "{}", stderr);
    assert!(stderr.contains("'10-fail'"), "{}", stderr);

    let containers = env.containers_by_workspace(&key).await;
    let named = |n: &str| {
        containers.iter().find(|c| {
            c.names
                .as_ref()
                .is_some_and(|ns| ns.iter().any(|x| x == &format!("/{}_{}", key, n)))
        })
    };
    assert!(
        named("bad").is_none(),
        "the failed sidecar's install container was left behind"
    );
    let ok = named("ok").expect("the sidecar that built fine was not created");
    // the image it runs, by id: the listed image name is the engine's to choose (docker shows the
    // reference rooz created it from, podman the image's name)
    let recorded = ok
        .labels
        .as_ref()
        .and_then(|l| l.get("dev.rooz.runtime-image"))
        .cloned();
    assert!(
        ok.image_id
            .as_deref()
            .zip(recorded.as_deref())
            .is_some_and(
                |(id, rec)| id.trim_start_matches("sha256:") == rec.trim_start_matches("sha256:")
            ),
        "the sidecar does not run its built image: {:?} vs {:?}",
        ok.image_id,
        recorded
    );

    let _ = env.rooz().args(["rm", &key, "--force"]).output();
    let _ = fs::remove_file(&cfg_path);
}

// ── vpn ───────────────────────────────────────────────────────────────────────

fn vpn_sidecar_cfg(key: &str) -> String {
    let path = format!("/tmp/rooz-test-sidecar-vpn-{}.yaml", key);
    let yaml = "\
image: alpine:latest
sidecars:
  wg:
    image: alpine:latest
    vpn: true
    command:
      - sleep
    args:
      - infinity
  plain:
    image: alpine:latest
    command:
      - sleep
    args:
      - infinity
";
    let mut f = fs::File::create(&path).expect("write sidecar config");
    f.write_all(yaml.as_bytes()).unwrap();
    path
}

#[tokio::test]
async fn vpn_sidecar_is_refused_without_consent() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-vpn-refused");
    let cfg_path = vpn_sidecar_cfg(&key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let out = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .env_remove("ROOZ_ALLOW_VPN")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "vpn sidecar created without consent");
    assert!(
        stderr.contains("ROOZ_ALLOW_VPN=wg@"),
        "refusal does not name the remedy: {}",
        stderr
    );
    assert!(
        env.containers_by_workspace(&key).await.is_empty(),
        "refused workspace left containers behind"
    );
    assert!(
        env.volumes_by_workspace(&key).await.is_empty(),
        "refused workspace left volumes behind"
    );

    // a bare name is not enough: consent is pinned to the sidecar's definition
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .env("ROOZ_ALLOW_VPN", "wg")
        .assert()
        .failure();

    // the same command goes through with the pinned consent the refusal names
    let allow = pinned_consent(&env, &key, &cfg_path, "ROOZ_ALLOW_VPN");
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .env("ROOZ_ALLOW_VPN", &allow)
        .assert()
        .success();

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

#[tokio::test]
async fn vpn_sidecar_gets_net_admin_and_tun() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-vpn");
    let cfg_path = vpn_sidecar_cfg(&key);

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let allow = pinned_consent(&env, &key, &cfg_path, "ROOZ_ALLOW_VPN");
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .env("ROOZ_ALLOW_VPN", &allow)
        .assert()
        .success();

    let wg = format!("{}_wg", key);
    let plain = format!("{}_plain", key);
    let net_admin = vec!["ip", "link", "add", "t0", "type", "dummy"];
    let tun = vec!["test", "-c", "/dev/net/tun"];
    let src_valid_mark = vec![
        "grep",
        "-qx",
        "1",
        "/proc/sys/net/ipv4/conf/all/src_valid_mark",
    ];

    assert_eq!(
        env.exec_code(&wg, net_admin.clone()).await,
        0,
        "no NET_ADMIN"
    );
    assert_eq!(env.exec_code(&wg, tun.clone()).await, 0, "no /dev/net/tun");
    assert_eq!(
        env.exec_code(&wg, src_valid_mark.clone()).await,
        0,
        "src_valid_mark not set"
    );

    assert_ne!(
        env.exec_code(&plain, net_admin).await,
        0,
        "plain sidecar has NET_ADMIN"
    );
    assert_ne!(
        env.exec_code(&plain, tun).await,
        0,
        "plain sidecar has /dev/net/tun"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// joey says it listens once it has read its config and CA
async fn proxy_started(env: &TestEnv, key: &str) {
    let mut logs = String::new();
    for _ in 0..50 {
        let out = env
            .rooz()
            .args(["logs", key, "-c", "a-egress"])
            .output()
            .unwrap();
        logs = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if logs.contains("listening") {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the proxy did not start: {}", logs);
}

// The inline files of every container share one volume, and each file belongs to its own
// container: the proxy reads its 600 config and CA key whoever else has files there. A kept file
// an older rooz handed to another container goes back to its own on update.
#[tokio::test]
async fn each_inline_file_belongs_to_its_own_container() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-owners");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\nmounts:\n  ~/.w: {content: w}\nsidecars:\n  a:\n    image: alpine:latest\n    uid: 1001\n    command: [sleep]\n    args: [infinity]\n    mounts:\n      /etc/a.conf: {content: a}\n    egress:\n      allow: [allowed.test]\n      inject:\n        - host: api.example.test\n          rules:\n            - set: {authorization: Bearer t0ken}\n  b:\n    image: alpine:latest\n    uid: 1002\n    command: [sleep]\n    args: [infinity]\n    mounts:\n      /etc/b.conf: {content: b}\n",
    );
    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let inline = format!("rooz_{}_inline", key);
    let owners = || async {
        let mut got = vec![];
        for file in [
            "---w",
            "_a_-etc-a-conf",
            "_b_-etc-b-conf",
            "_a-egress_-etc-joey-egress-json",
            "_a-egress_-etc-joey-ca-key",
        ] {
            got.push(format!("{} {}", file, env.volume_stat(&inline, file).await));
        }
        got
    };
    let expected = vec![
        "---w 644 1000",
        "_a_-etc-a-conf 644 1001",
        "_b_-etc-b-conf 644 1002",
        "_a-egress_-etc-joey-egress-json 600 65532",
        "_a-egress_-etc-joey-ca-key 600 65532",
    ];
    assert_eq!(owners().await, expected);
    proxy_started(&env, &key).await;

    // the CA key is kept across updates: one left to another container is handed back
    env.run_in_volume(
        "alpine:latest",
        &inline,
        "chown 1001:1001 /mnt/_a-egress_-etc-joey-ca-key",
    )
    .await;
    env.rooz().args(["update", &key]).assert().success();
    assert_eq!(owners().await, expected);
    env.rooz().args(["start", &key]).assert().success();
    proxy_started(&env, &key).await;

    cleanup(&env, &key, &cfg_path);
}

// 'forward:' puts a sidecar's ports on the 127.0.0.1 of the work container, or of a sidecar that
// peers with it, and they stay there when that container stops and starts again, or restarts alone:
// its forwarder lives in its network namespace. The forwarder is joey: ROOZ_EGRESS_IMAGE names a
// build of it that is not released yet.
#[tokio::test]
async fn forwarded_ports_are_on_the_consumers_loopback() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-fwd");
    let agent = format!("{}_agent", key);
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\nforward:\n  svc: [5000]\nsidecars:\n  svc:\n    image: alpine:latest\n    command: [sh, -c]\n    args: [\"while true; do echo hi | nc -l -p 5000; done\"]\n  agent:\n    image: alpine:latest\n    command: [sleep]\n    args: [infinity]\n    peers: [svc]\n    forward:\n      svc: [5000]\n",
    );
    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();

    let out = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path, "--dry-run"])
        .assert()
        .success();
    let plan = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    for line in [
        "create   forward   work-forward  127.0.0.1:5000 -> svc:5000",
        "create   forward   agent-forward  127.0.0.1:5000 -> svc:5000",
    ] {
        assert!(plan.contains(line), "{}", plan);
    }

    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    // the service may still be starting: a few tries
    let dial = |container: String| {
        let env = &env;
        async move {
            for _ in 0..20 {
                if env
                    .exec_code_as(
                        &container,
                        None,
                        vec![
                            "sh",
                            "-c",
                            "nc -w 3 127.0.0.1 5000 </dev/null | grep -qx hi",
                        ],
                    )
                    .await
                    == 0
                {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            false
        }
    };
    assert!(dial(key.clone()).await, "work: not forwarded after new");
    assert!(dial(agent.clone()).await, "agent: not forwarded after new");

    env.rooz().args(["stop", &key]).assert().success();
    env.rooz().args(["start", &key]).assert().success();
    assert!(
        dial(key.clone()).await,
        "work: not forwarded after stop and start"
    );
    assert!(
        dial(agent.clone()).await,
        "agent: not forwarded after stop and start"
    );

    // the work container alone: its forwarder must follow it into its new network namespace
    env.rooz().args(["restart", &key]).assert().success();
    assert!(
        dial(key.clone()).await,
        "work: not forwarded after the work container restarted"
    );
    assert!(
        dial(agent.clone()).await,
        "agent: not forwarded after the work container restarted"
    );

    // stopped behind rooz's back and started by 'rooz exec': the forwarder follows each
    for (container, label) in [(key.clone(), "work"), (agent.clone(), "agent")] {
        env.docker
            .stop_container(
                &container,
                None::<bollard::query_parameters::StopContainerOptions>,
            )
            .await
            .unwrap();
        env.rooz()
            .args(["exec", &key, "--container", label, "--", "true"])
            .assert()
            .success();
        assert!(
            dial(container).await,
            "{}: not forwarded after 'rooz exec' started it",
            label
        );
    }

    for forwarder in ["work-forward", "agent-forward"] {
        let logs = env
            .rooz()
            .args(["logs", &key, "-c", forwarder])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&logs.stdout).contains("127.0.0.1:5000 -> svc:5000"),
            "{}: {}",
            forwarder,
            String::from_utf8_lossy(&logs.stdout)
        );
    }

    cleanup(&env, &key, &cfg_path);
}

// The proxy image: the released one rooz pins, or ROOZ_EGRESS_IMAGE for a joey build not released
// yet - the variable reaches rooz from the test's own environment.
#[tokio::test]
async fn an_egress_policy_puts_the_sidecar_behind_its_own_proxy() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-egress");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\nsidecars:\n  agent:\n    image: alpine:latest\n    command: [sleep]\n    args: [infinity]\n    egress:\n      allow: [allowed.test]\n      inject:\n        - host: api.example.test\n          rules:\n            - set: {authorization: Bearer t0ken}\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let agent = format!("{}_agent", key);
    let sh = |script: &str| vec!["sh".to_string(), "-c".to_string(), script.to_string()];
    let run = |script: &'static str| {
        let agent = agent.clone();
        let env = &env;
        async move {
            let cmd = sh(script);
            env.exec_code(&agent, cmd.iter().map(String::as_str).collect())
                .await
        }
    };

    // pointed at its proxy, which is up: a CA that failed to load would have stopped it
    assert_eq!(
        run("case \"$HTTPS_PROXY\" in http://rooz:*@agent-egress:9124) nc -z -w 5 agent-egress 9124 ;; *) exit 1 ;; esac")
            .await,
        0,
        "no proxy to reach"
    );
    // the proxy refuses a host outside the policy
    assert_eq!(
        run("t=${HTTPS_PROXY#http://rooz:}; t=${t%@*}; a=$(printf 'rooz:%s' \"$t\" | base64); printf 'CONNECT example.com:443 HTTP/1.1\\r\\nProxy-Authorization: Basic %s\\r\\n\\r\\n' \"$a\" | nc -w 5 agent-egress 9124 | head -1 | grep -q ' 403 '").await,
        0,
        "the proxy let an unlisted host through"
    );
    // the proxy acts only for the client given its credential: not the work container, which
    // reaches it too, nor the sidecar without the credential
    let unauthenticated = "printf 'CONNECT allowed.test:443 HTTP/1.1\\r\\n\\r\\n' | nc -w 5 agent-egress 9124 | head -1 | grep -q ' 407 '";
    assert_eq!(
        run(unauthenticated).await,
        0,
        "the proxy served a client without its credential"
    );
    let work = key.clone();
    let cmd = sh(unauthenticated);
    assert_eq!(
        env.exec_code(&work, cmd.iter().map(String::as_str).collect())
            .await,
        0,
        "the work container used the proxy"
    );
    // a wrong credential is refused as such, never as a challenge to answer
    assert_eq!(
        run("printf 'CONNECT allowed.test:443 HTTP/1.1\\r\\nProxy-Authorization: Basic d3Jvbmc=\\r\\n\\r\\n' | nc -w 5 agent-egress 9124 | head -1 | grep -q ' 407 '").await,
        0,
        "the proxy served a wrong credential"
    );

    // the decisions read back: the refusals, and the policy that would allow the refused host
    let out = env
        .rooz()
        .args(["egress", "log", &key, "--denied"])
        .assert()
        .success();
    let log = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    assert!(
        log.contains("agent-egress")
            && log.contains("example.com:443")
            && log.contains("not allowed")
            && log.contains("allowed.test:443")
            && log.contains("no proxy credentials")
            && log.contains("wrong proxy credentials"),
        "{}",
        log
    );
    let out = env
        .rooz()
        .args(["egress", "log", &key, "-c", "agent", "--suggest"])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&out.get_output().stdout),
        "sidecars:\n  agent:\n    egress:\n      allow:\n      - example.com\n"
    );

    // the sidecar trusts the proxy's CA and never sees its key
    assert_eq!(
        run("grep -q 'BEGIN CERTIFICATE' \"$NODE_EXTRA_CA_CERTS\" && ! grep -rqs 'PRIVATE KEY' /usr/local/share/ca-certificates /etc/joey").await,
        0,
        "CA certificate missing, or the key visible"
    );
    // and has no way out but the proxy
    assert_ne!(
        run("nc -z -w 3 1.1.1.1 443").await,
        0,
        "the sidecar reached the internet directly"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

// .NET in a sidecar running as its own user: each empty volume, nested ones too, at paths the
// image lacks, is the sidecar user's to write to - on podman's read-only rootfs as well
#[tokio::test]
async fn a_sidecars_empty_volumes_belong_to_its_user() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("sc-own");
    let cfg_path = format!("/tmp/rooz-test-sidecar-own-{}.yaml", key);
    let svc = format!("{}_svc", key);
    let writes = |dir: &'static str| vec!["sh", "-c", dir];
    // ~/.local/share is no volume: the engine makes it in ~/.local for the NuGet mount point
    let write_all = "touch /home/u/.dotnet/a /home/u/.local/a /home/u/.local/share/NuGet/a \
        /home/u/.local/share/a && mkdir -p /home/u/.local/state/x && [ \"$(id -u)\" = 1000 ]";

    uid_sidecar_cfg(&cfg_path, Some(1000));
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    assert_eq!(
        env.exec_code_as(&svc, None, writes(write_all)).await,
        0,
        "a fresh volume is not the sidecar user's"
    );
    env.rooz().args(["rm", &key, "--force"]).assert().success();

    // volumes made while the sidecar ran as root are handed over once it has a uid
    uid_sidecar_cfg(&cfg_path, None);
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    assert_eq!(
        env.exec_code_as(&svc, None, writes("touch /home/u/.dotnet/root"))
            .await,
        0
    );
    uid_sidecar_cfg(&cfg_path, Some(1000));
    env.rooz()
        .args(["update", &key, "--no-pull"])
        .assert()
        .success();
    // an update leaves the containers to the next start
    env.rooz().args(["start", &key]).assert().success();
    assert_eq!(
        env.exec_code_as(&svc, None, writes(write_all)).await,
        0,
        "a volume made before the sidecar had a uid is not the sidecar user's"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    let _ = fs::remove_file(&cfg_path);
}

#[tokio::test]
async fn tags_reach_every_container_as_files_and_new_sessions_as_env() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("tags");
    let (cfg_path, sidecar_name) = sidecar_cfg(&key);
    let run = |env: &TestEnv, container: Option<&str>, script: &str| {
        let mut args = vec!["exec", key.as_str()];
        if let Some(c) = container {
            args.extend(["--container", c]);
        }
        args.extend(["--", "sh", "-c", script]);
        let out = env.rooz().args(args).assert().success();
        String::from_utf8_lossy(&out.get_output().stdout).to_string()
    };
    let status = |env: &TestEnv| -> serde_json::Value {
        let out = env
            .rooz()
            .args(["status", &key, "--json"])
            .assert()
            .success();
        serde_json::from_slice(&out.get_output().stdout).expect("status --json is JSON")
    };

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    assert_eq!(run(&env, None, "ls /run/rooz/tags | wc -l").trim(), "0");

    let hostile = "$(touch /tmp/pwned) `id` 'q' \"d\" ; x";
    env.rooz()
        .args([
            "set",
            &key,
            "--tag",
            "issue=PROJ-123",
            "--tag",
            &format!("note={}", hostile),
        ])
        .assert()
        .success();

    for container in [None, Some(sidecar_name.as_str())] {
        assert_eq!(run(&env, container, "cat /run/rooz/tags/issue"), "PROJ-123");
        assert_eq!(run(&env, container, "cat /run/rooz/tags/note"), hostile);
        assert_eq!(
            run(
                &env,
                container,
                "printf %s \"$ROOZ_TAG_ISSUE|$ROOZ_TAG_NOTE\""
            ),
            format!("PROJ-123|{}", hostile)
        );
        assert_eq!(
            run(
                &env,
                container,
                "touch /run/rooz/tags/x 2>/dev/null && echo writable || echo read-only"
            )
            .trim(),
            "read-only"
        );
        assert_eq!(
            run(
                &env,
                container,
                "[ -e /tmp/pwned ] && echo ran || echo inert"
            )
            .trim(),
            "inert"
        );
    }
    assert_eq!(status(&env)["tags"]["issue"], "PROJ-123");
    assert_eq!(status(&env)["tags"]["note"], hostile);

    env.rooz()
        .args(["set", &key, "--tag", "issue=PROJ-456", "--tag", "note="])
        .assert()
        .success();
    assert_eq!(run(&env, None, "cat /run/rooz/tags/issue"), "PROJ-456");
    assert_eq!(run(&env, None, "ls /run/rooz/tags").trim(), "issue");
    assert_eq!(
        run(&env, None, "printf %s \"${ROOZ_TAG_NOTE-unset}\""),
        "unset"
    );

    env.rooz()
        .args(["set", &key, "--tag", "description=with tags"])
        .assert()
        .success();
    assert_eq!(status(&env)["tags"]["issue"], "PROJ-456");
    assert_eq!(status(&env)["description"], "with tags");

    for refused in ["../x=v", "Issue=v", "a/b=v", "issue", "k=a\nb", "k=\x1b[2J"] {
        env.rooz()
            .args(["set", &key, "--tag", refused])
            .assert()
            .failure();
    }
    env.rooz().args(["set", &key]).assert().failure();

    env.rooz()
        .args(["update", &key, "--purge", "--no-pull"])
        .assert()
        .success();
    assert_eq!(
        run(&env, Some(&sidecar_name), "cat /run/rooz/tags/issue"),
        "PROJ-456"
    );
    assert_eq!(run(&env, None, "printf %s \"$ROOZ_TAG_ISSUE\""), "PROJ-456");

    env.rooz().args(["rm", &key, "--force"]).assert().success();
    assert!(env.volumes_by_workspace(&key).await.is_empty());
}
