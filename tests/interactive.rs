mod harness;

use assert_cmd::cargo::cargo_bin;
use base64::{Engine, engine::general_purpose::STANDARD};
use harness::{TestEnv, cleanup, unique_key, write_cfg};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn has_script() -> bool {
    Command::new("script")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Runs rooz under a real PTY (via util-linux `script`), feeding `input` to the
/// terminal. Returns (combined pty output, success).
fn pty_rooz(env: &TestEnv, args: &[&str], input: &str) -> (String, bool) {
    let cmd_line = format!(
        "env DOCKER_HOST={} HTTP_PROXY= http_proxy= {} {}",
        env.docker_host,
        cargo_bin("rooz").display(),
        args.join(" ")
    );
    let mut child = Command::new("timeout")
        .args(["120", "script", "-qec", &cmd_line, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait for script");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.success(),
    )
}

// ── install steps (non-interactive exec during rooz new) ────────────────────

#[tokio::test]
async fn install_steps_run_in_order() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-inst");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\ninstall:\n  01-first: echo first > /work/install-marker\n  02-second: echo second >> /work/install-marker\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    // headless on purpose: install must not require a controlling terminal
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let work_vol = format!("rooz_{}_work", key);
    assert_eq!(
        env.volume_file(&work_vol, "install-marker").await,
        "first\nsecond\n",
        "install steps did not run in order"
    );

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn install_steps_run_as_user_unless_root_is_requested() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-inst-user");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\ninstall:\n  01-user: id -u > /work/uid-user\n  02-root:\n    run: id -u > /work/uid-root\n    root: true\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let work_vol = format!("rooz_{}_work", key);
    let user = env.volume_file(&work_vol, "uid-user").await;
    assert_ne!(user.trim(), "0", "default install step ran as root");
    assert_eq!(env.volume_file(&work_vol, "uid-root").await.trim(), "0");

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn install_skip_if_skips_on_zero_exit_only() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-inst-skip");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\ninstall:\n  01-skipped:\n    skip_if: 'true'\n    run: echo skipped >> /work/marker\n  02-runs:\n    skip_if: 'false'\n    run: echo ran >> /work/marker\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();

    let work_vol = format!("rooz_{}_work", key);
    assert_eq!(env.volume_file(&work_vol, "marker").await, "ran\n");

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn update_rebuild_runs_steps_whose_skip_if_succeeds() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-rebuild-skip");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\ninstall:\n  01-guarded:\n    skip_if: 'true'\n    run: echo ran >> /work/marker\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    let work_vol = format!("rooz_{}_work", key);
    assert_eq!(env.volume_file(&work_vol, "marker").await, "");

    env.rooz()
        .args(["update", &key, "--no-pull"])
        .assert()
        .success();
    assert_eq!(
        env.volume_file(&work_vol, "marker").await,
        "",
        "a plain update honours skip_if"
    );

    env.rooz()
        .args(["update", &key, "--no-pull", "--rebuild"])
        .assert()
        .success();
    assert_eq!(env.volume_file(&work_vol, "marker").await, "ran\n");

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn failing_install_step_fails_new() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-fail");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\ninstall:\n  01-boom: \"exit 7\"\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();

    let output = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .output()
        .expect("run rooz new");

    assert!(
        !output.status.success(),
        "rooz new must fail when an install step fails"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("install step '01-boom' failed"),
        "unexpected error output: {}",
        stderr
    );
    assert!(
        stderr.contains(&format!("rooz update {}", key)),
        "no resume hint in: {}",
        stderr
    );

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn update_resumes_a_failed_install_from_its_checkpoint() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-ckpt");
    let steps = |second: &str| {
        format!(
            "image: alpine:latest\ninstall:\n  01-first:\n    run: echo ran >> /first-runs\n    root: true\n  02-second:\n    run: {}\n    root: true\n",
            second
        )
    };
    let cfg_path = write_cfg(&key, &steps("exit 7"));

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();

    let failed = env
        .rooz()
        .args(["new", &key, "--config", &cfg_path])
        .output()
        .expect("run rooz new");
    assert!(!failed.status.success(), "the failing step must fail new");

    let mut filters = std::collections::HashMap::new();
    filters.insert(
        "label".to_string(),
        vec![
            format!("dev.rooz.workspace={}", key),
            "dev.rooz.role=install-checkpoint".to_string(),
        ],
    );
    let checkpoints = env
        .docker
        .list_images(Some(bollard_stubs::query_parameters::ListImagesOptions {
            filters: Some(filters.clone()),
            all: true,
            ..Default::default()
        }))
        .await
        .unwrap();
    assert_eq!(
        checkpoints.len(),
        1,
        "the step that ran leaves one checkpoint"
    );

    write_cfg(&key, &steps("echo fixed > /second-ran"));
    env.rooz().args(["update", &key]).assert().success();

    assert_eq!(
        env.exec_code(
            &key,
            vec!["sh", "-c", "test \"$(wc -l < /first-runs)\" = 1"]
        )
        .await,
        0,
        "the first step ran again instead of being resumed"
    );
    assert_eq!(
        env.exec_code(&key, vec!["test", "-f", "/second-ran"]).await,
        0,
        "the second step did not run"
    );

    cleanup(&env, &key, &cfg_path);
}

// A remote --config must be ssh. This serves a repository over HTTP from the engine and routes
// `ssh://git@rooz-test.invalid/` to it through the system gitconfig; `teardown` undoes both.
struct ServedRepo {
    name: String,
    original_sys_config: String,
}

fn sys_config_write(body: &str) -> String {
    format!(
        "printf '%s' '{}' | base64 -d > /mnt/rooz.config",
        STANDARD.encode(body)
    )
}

// The server speaks dumb HTTP, which has no shallow clones, and the config clone is shallow: only
// an empty repository clones. That is enough for a clone that succeeds and a config read after it
// that fails.
async fn serve_config_repo(env: &TestEnv, key: &str) -> ServedRepo {
    let name = format!("rooz-test-repo-{}", key);
    env.run_in_volume(
        "docker.io/chainguard/git:latest-dev",
        &name,
        "set -e; git init -q --bare /mnt/www/r.git; git -C /mnt/www/r.git update-server-info",
    )
    .await;
    let ip = env.serve_dir(&name, &name, "/srv/www").await;

    let original_sys_config = env.volume_file("rooz_sys-config", "rooz.config").await;
    let route = format!(
        "  [url \"http://{}/\"]\n    insteadOf = ssh://git@rooz-test.invalid/\n",
        ip
    );
    let routed = if original_sys_config.contains("gitconfig:") {
        format!("{}\n{}", original_sys_config.trim_end(), route)
    } else {
        format!("{}gitconfig: |-\n{}", original_sys_config, route)
    };
    env.run_in_volume(
        "alpine:latest",
        "rooz_sys-config",
        &sys_config_write(&routed),
    )
    .await;
    ServedRepo {
        name,
        original_sys_config,
    }
}

async fn teardown(env: &TestEnv, repo: ServedRepo) {
    env.run_in_volume(
        "alpine:latest",
        "rooz_sys-config",
        &sys_config_write(&repo.original_sys_config),
    )
    .await;
    env.remove_decoy_container(&repo.name).await;
    env.remove_decoy_volume(&repo.name).await;
}

const SERVED_CONFIG: &str = "ssh://git@rooz-test.invalid/r.git//rooz.yaml";

#[tokio::test]
async fn a_failed_config_read_leaves_no_clone_container_behind() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    if !has_script() {
        return;
    }
    let key = unique_key("int-cfg-read");
    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let repo = serve_config_repo(&env, &key).await;

    let before = env.git_containers().await;
    let (out, ok) = pty_rooz(&env, &["new", &key, "--config", SERVED_CONFIG], "");
    let after = env.git_containers().await;

    teardown(&env, repo).await;
    env.rooz().args(["rm", &key, "--force"]).output().ok();

    // the clone worked and the read inside its container failed
    assert!(
        !ok,
        "a config that is not in the repository was found: {}",
        out
    );
    assert!(out.contains("not found or empty"), "{}", out);
    // and that container, which mounts the ssh key, is gone
    assert_eq!(
        after, before,
        "the clone container outlived the failed read"
    );
}

#[tokio::test]
async fn a_clone_that_fails_is_reported_as_one() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    if !has_script() {
        return;
    }
    let key = unique_key("int-clone-fail");
    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    let repo = serve_config_repo(&env, &key).await;

    let before = env.git_containers().await;
    // the server has no such repository
    let (out, ok) = pty_rooz(
        &env,
        &[
            "new",
            &key,
            "--config",
            "ssh://git@rooz-test.invalid/missing.git//rooz.yaml",
        ],
        "",
    );
    let after = env.git_containers().await;

    teardown(&env, repo).await;
    env.rooz().args(["rm", &key, "--force"]).output().ok();

    assert!(!ok, "a clone of a missing repository succeeded: {}", out);
    // not a config that is "not found": the clone is what failed
    assert!(out.contains("git clone failed"), "{}", out);
    assert_eq!(after, before, "the failed clone left its container");
}

// ── enter (interactive tty exec) ─────────────────────────────────────────────

#[tokio::test]
async fn enter_runs_interactive_shell() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    if !has_script() {
        eprintln!("skipping: util-linux 'script' not available for pty allocation");
        return;
    }
    let key = unique_key("int-enter");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--image", "alpine:latest"])
        .assert()
        .success();

    // the marker is computed in the shell so a match proves the command ran
    // (the typed command line echoes back on the pty as well)
    let (output, success) = pty_rooz(
        &env,
        &["enter", &key, "--shell", "sh"],
        "echo pty-marker-$((6*7))\nexit\n",
    );

    assert!(success, "rooz enter failed, pty output:\n{}", output);
    assert!(
        output.contains("pty-marker-42"),
        "shell did not evaluate the marker command, pty output:\n{}",
        output
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
}

/// Reads the pty master until `needle` appears or `secs` pass.
fn read_pty_until(master: i32, needle: &str, secs: u64) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut out = Vec::new();
    while std::time::Instant::now() < deadline {
        let mut pfd = libc::pollfd {
            fd: master,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut pfd, 1, 200) } <= 0 {
            continue;
        }
        let mut buf = [0u8; 4096];
        let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if String::from_utf8_lossy(&out).contains(needle) {
            break;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn wait_exit(child: &mut std::process::Child, master: i32) {
    for _ in 0..300 {
        if child.try_wait().unwrap().is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!(
        "rooz enter did not end after the shell exited, pty output:\n{}",
        read_pty_until(master, "\0", 1)
    );
}

fn set_pty_size(fd: i32, rows: u16, cols: u16) {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) }, 0);
}

fn enter_in_pty(docker_host: &str, key: &str, rows: u16, cols: u16) -> (std::process::Child, i32) {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let (mut master, mut slave) = (0, 0);
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed");
    set_pty_size(master, rows, cols);

    let slave_fd = unsafe { OwnedFd::from_raw_fd(slave) };
    // same environment as TestEnv::rooz, on a plain Command so the pty can be wired in
    let mut cmd = Command::new(cargo_bin("rooz"));
    cmd.args(["enter", key, "--shell", "sh"])
        .env("DOCKER_HOST", docker_host)
        .env("http_proxy", "")
        .env("HTTP_PROXY", "")
        .env(
            "ROOZ_AGE_KEY_FILE",
            std::env::temp_dir()
                .join("rooz-test-identity")
                .join("age.key"),
        )
        .stdin(slave_fd.try_clone().unwrap())
        .stdout(slave_fd.try_clone().unwrap())
        .stderr(slave_fd.try_clone().unwrap());
    // rooz reads the size from /dev/tty, so the pty must be its controlling terminal
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = cmd.spawn().expect("spawn rooz enter");
    drop(slave_fd);
    (child, master)
}

#[tokio::test]
async fn enter_follows_terminal_resize() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-resize");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--image", "alpine:latest"])
        .assert()
        .success();

    let (mut child, master) = enter_in_pty(&env.docker_host, &key, 33, 101);

    let write = |s: &str| unsafe {
        libc::write(master, s.as_ptr().cast(), s.len());
    };
    // the marker is computed in the shell so the echoed command line does not match it.
    // Input typed before the session attaches is lost, and one typed while the shell is still
    // setting its terminal up can run before the size is known, so retry until the shell has
    // answered with the size
    let mut before = String::new();
    for _ in 0..30 {
        write("stty size; echo winsz-$((40+2))\n");
        before.push_str(&read_pty_until(master, "winsz-42", 2));
        if before.contains("winsz-42") {
            break;
        }
    }
    assert!(
        before.contains("33 101") && !before.contains("24 80"),
        "initial size, pty output:\n{}",
        before
    );

    // the kernel sends SIGWINCH to the session's foreground process group
    set_pty_size(master, 40, 120);
    std::thread::sleep(std::time::Duration::from_secs(1));
    write("stty size; echo winsz-$((40+3))\n");
    let after = read_pty_until(master, "winsz-43", 30);
    assert!(
        after.contains("40 120"),
        "size after resize, pty output:\n{}",
        after
    );

    write("exit\n");
    wait_exit(&mut child, master);
    unsafe { libc::close(master) };

    env.rooz().args(["rm", &key, "--force"]).assert().success();
}

struct CuttableProxy {
    url: String,
    conns: std::sync::Arc<std::sync::Mutex<Vec<std::net::TcpStream>>>,
}

impl CuttableProxy {
    fn start(docker_host: &str) -> Self {
        use std::net::{TcpListener, TcpStream};
        let upstream = docker_host
            .strip_prefix("tcp://")
            .expect("a tcp:// engine")
            .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("tcp://{}", listener.local_addr().unwrap());
        let conns = std::sync::Arc::new(std::sync::Mutex::new(Vec::<TcpStream>::new()));
        let accepted = conns.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { continue };
                let Ok(server) = TcpStream::connect(&upstream) else {
                    continue;
                };
                accepted
                    .lock()
                    .unwrap()
                    .extend([client.try_clone().unwrap(), server.try_clone().unwrap()]);
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    });
                }
            }
        });
        Self { url, conns }
    }

    fn cut(&self) {
        for c in self.conns.lock().unwrap().drain(..) {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn enter_sessions(env: &TestEnv, key: &str) -> Vec<String> {
    let out = env
        .rooz()
        .args(["exec", key, "--", "ps", "-o", "pid,ppid,args"])
        .assert()
        .success();
    String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .filter(|l| {
            let f = l.split_whitespace().collect::<Vec<_>>();
            f.len() == 3 && f[1] == "0" && f[2] == "sh"
        })
        .map(String::from)
        .collect()
}

#[tokio::test]
async fn a_dropped_session_is_hung_up_on_reconnect() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-drop");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--image", "alpine:latest"])
        .assert()
        .success();

    let proxy = CuttableProxy::start(&env.docker_host);
    let (mut child, master) = enter_in_pty(&proxy.url, &key, 24, 80);
    let write = |s: &str| unsafe {
        libc::write(master, s.as_ptr().cast(), s.len());
    };
    let answered = |marker: &str| {
        let mut out = String::new();
        for _ in 0..30 {
            write(&format!("echo {}-$((40+2))\n", marker));
            out.push_str(&read_pty_until(master, &format!("{}-42", marker), 2));
            if out.contains(&format!("{}-42", marker)) {
                return true;
            }
        }
        false
    };

    assert!(answered("first"), "the first session never answered");
    assert_eq!(enter_sessions(&env, &key).len(), 1);

    proxy.cut();

    assert!(answered("second"), "rooz did not reconnect");
    let sessions = enter_sessions(&env, &key);
    assert_eq!(
        sessions.len(),
        1,
        "the dropped session was left running: {:?}",
        sessions
    );

    write("exit\n");
    wait_exit(&mut child, master);
    unsafe { libc::close(master) };

    env.rooz().args(["rm", &key, "--force"]).assert().success();
}

#[tokio::test]
async fn enter_starts_its_container_first_and_the_rest_in_the_background() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-lazy");
    let cfg_path = write_cfg(
        &key,
        "image: alpine:latest\nsidecars:\n  svc:\n    image: alpine:latest\n    command: [sleep]\n    args: [infinity]\n",
    );

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--config", &cfg_path])
        .assert()
        .success();
    env.rooz().args(["stop", &key]).assert().success();

    let enter_and_exit = |marker: &str| {
        let (mut child, master) = enter_in_pty(&env.docker_host, &key, 24, 80);
        let write = |s: &str| unsafe {
            libc::write(master, s.as_ptr().cast(), s.len());
        };
        let mut out = String::new();
        for _ in 0..30 {
            write(&format!("echo {}-$((40+2))\n", marker));
            out.push_str(&read_pty_until(master, &format!("{}-42", marker), 2));
            if out.contains(&format!("{}-42", marker)) {
                break;
            }
        }
        write("exit\n");
        wait_exit(&mut child, master);
        unsafe { libc::close(master) };
        out
    };

    let first = enter_and_exit("first");
    assert!(
        first.contains("first-42"),
        "no shell, pty output:\n{}",
        first
    );
    assert_eq!(
        first.matches("Starting container").count(),
        1,
        "only the entered container is started in the foreground, pty output:\n{}",
        first
    );
    let mut states = Vec::new();
    for _ in 0..20 {
        states = env.workspace_container_states(&key).await;
        if states
            .iter()
            .all(|s| *s == bollard_stubs::models::ContainerSummaryStateEnum::RUNNING)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(
        states
            .iter()
            .all(|s| *s == bollard_stubs::models::ContainerSummaryStateEnum::RUNNING),
        "the sidecar was not started, states: {:?}",
        states
    );

    let second = enter_and_exit("second");
    assert!(
        second.contains("second-42"),
        "no shell, pty output:\n{}",
        second
    );
    assert!(
        !second.contains("Starting container"),
        "running containers are not started again, pty output:\n{}",
        second
    );

    cleanup(&env, &key, &cfg_path);
}

#[tokio::test]
async fn a_session_outlives_its_container_stopping() {
    let Some(env) = TestEnv::from_env() else {
        return;
    };
    let key = unique_key("int-stop");

    env.rooz()
        .args(["system", "init", "--force"])
        .assert()
        .success();
    env.rooz()
        .args(["new", &key, "--image", "alpine:latest"])
        .assert()
        .success();

    let (mut child, master) = enter_in_pty(&env.docker_host, &key, 24, 80);
    let write = |s: &str| unsafe {
        libc::write(master, s.as_ptr().cast(), s.len());
    };
    let answered = |marker: &str| {
        let mut out = String::new();
        for _ in 0..30 {
            write(&format!("echo {}-$((40+2))\n", marker));
            out.push_str(&read_pty_until(master, &format!("{}-42", marker), 2));
            if out.contains(&format!("{}-42", marker)) {
                return true;
            }
        }
        false
    };

    assert!(answered("first"), "the first session never answered");

    env.docker
        .kill_container(
            &key,
            None::<bollard::query_parameters::KillContainerOptions>,
        )
        .await
        .unwrap();
    assert!(
        answered("killed"),
        "rooz did not reconnect after its container was killed"
    );

    env.rooz().args(["restart", &key]).assert().success();
    assert!(
        answered("restarted"),
        "rooz did not reconnect after its container restarted"
    );
    assert_eq!(enter_sessions(&env, &key).len(), 1);

    env.rooz().args(["stop", &key]).assert().success();
    let mut status = None;
    for _ in 0..100 {
        status = child.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if status.is_none() {
        let _ = child.kill();
    }
    unsafe { libc::close(master) };
    assert!(status.is_some(), "rooz stop did not end the session");
    assert!(
        env.workspace_container_states(&key)
            .await
            .iter()
            .all(|s| *s != bollard_stubs::models::ContainerSummaryStateEnum::RUNNING),
        "the ended session started its container again"
    );

    env.rooz().args(["rm", &key, "--force"]).assert().success();
}
