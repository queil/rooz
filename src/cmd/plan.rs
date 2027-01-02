use std::fmt;

use bollard::errors::Error::DockerResponseServerError;
use bollard_stubs::query_parameters::InspectNetworkOptions;

use crate::{
    api::{
        VolumeApi, WorkspaceApi, image,
        sidecar::{build_key, run_all, runtime_image},
    },
    config::{
        config::ResolvedStep,
        runtime::{RoozSidecarRuntime, RuntimeConfig},
    },
    constants,
    model::{types::AnyError, volume::RoozVolume},
    util::labels::Labels,
};

#[derive(Debug, Clone)]
pub enum PlanMode {
    New,
    Update { purge: bool, rebuild: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanEntry {
    pub action: &'static str,
    pub kind: &'static str,
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub workspace: String,
    pub entries: Vec<PlanEntry>,
}

impl Plan {
    fn push(&mut self, action: &'static str, kind: &'static str, name: &str, detail: String) {
        self.entries.push(PlanEntry {
            action,
            kind,
            name: name.to_string(),
            detail,
        });
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for e in &self.entries {
            write!(f, "{:<8} {:<9} {}", e.action, e.kind, e.name)?;
            if !e.detail.is_empty() {
                write!(f, "  {}", e.detail)?;
            }
            writeln!(f)?;
        }
        write!(f, "\nDry run: nothing was changed.")
    }
}

fn steps_summary(steps: &[ResolvedStep]) -> String {
    steps
        .iter()
        .map(|s| {
            let mut flags = Vec::new();
            if s.root {
                flags.push("root");
            }
            if s.skip_if.is_some() {
                flags.push("skip_if");
            }
            if flags.is_empty() {
                s.name.clone()
            } else {
                format!("{}[{}]", s.name, flags.join(","))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl<'a> WorkspaceApi<'a> {
    // Whether the sidecar's install steps run again, building its image, or the image built
    // before is reused - decided as 'ensure_sidecars' decides it, from the base image as it is now
    async fn plan_runtime_image(
        &self,
        workspace_key: &str,
        name: &str,
        sidecar: &RoozSidecarRuntime,
        mode: &PlanMode,
        pull_image: bool,
    ) -> Result<(&'static str, String), AnyError> {
        let rebuild = match mode {
            PlanMode::Update { purge: true, .. } => return Ok(("build", "purge".into())),
            PlanMode::Update { rebuild, .. } => *rebuild,
            PlanMode::New => false,
        };
        if rebuild {
            return Ok(("build", "rebuild, every step runs".into()));
        }
        let Ok(base) = self
            .api
            .client
            .inspect_image(
                &sidecar.image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        else {
            return Ok(("build", "base image not present".into()));
        };
        let steps = run_all(
            sidecar
                .install
                .as_ref()
                .map(|i| i.resolved())
                .unwrap_or_default(),
            false,
        );
        let uid = sidecar
            .uid
            .map(|x| x.to_string())
            .unwrap_or(constants::ROOT_UID.to_string());
        let key = build_key(
            &base.id.unwrap_or_default(),
            &uid,
            &steps,
            &sidecar.command,
            &sidecar.args,
        );
        Ok(
            match self
                .reusable_runtime_image(workspace_key, name, &key, None)
                .await?
            {
                Some(_) if pull_image && image::refreshable(&sidecar.image) => {
                    ("reuse", "unless the pull brings a new base image".into())
                }
                Some(_) => ("reuse", "".into()),
                None => ("build", "none built from this base image and config".into()),
            },
        )
    }

    async fn network_exists(&self, name: &str) -> Result<bool, AnyError> {
        match self
            .api
            .client
            .inspect_network(name, None::<InspectNetworkOptions>)
            .await
        {
            Ok(_) => Ok(true),
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    // What a run of 'new' (or 'update') would do, from the engine's current state. Nothing is
    // created or removed; the engine is only asked. Values that may carry secrets (env, install
    // scripts, the repository URL) are reported by name or masked.
    pub async fn plan(
        &self,
        workspace_key: &str,
        cfg: &RuntimeConfig,
        secrets: &[String],
        mode: &PlanMode,
        pull_image: bool,
    ) -> Result<Plan, AnyError> {
        let cfg_masked = cfg.mask_secrets(secrets);
        let mut plan = Plan {
            workspace: workspace_key.to_string(),
            entries: Vec::new(),
        };

        let mut purged = Vec::<String>::new();
        if let PlanMode::Update { purge, .. } = mode {
            let ws_labels = Labels::from(&[Labels::workspace(workspace_key)]);
            for c in self.api.container.get_all(&ws_labels).await? {
                let name = c
                    .names
                    .and_then(|n| n.into_iter().next())
                    .unwrap_or_default();
                plan.push(
                    "remove",
                    "container",
                    name.trim_start_matches('/'),
                    "".into(),
                );
            }
            if *purge {
                for v in self.api.volume.get_all(&ws_labels).await? {
                    // the stored config is kept: the rebuild reads it
                    let role = v.labels.get(crate::util::labels::ROLE).map(String::as_str);
                    if role == Some(crate::util::labels::WORKSPACE_CONFIG_ROLE)
                        || role == Some(crate::util::labels::TAG_LABELS_ROLE)
                        || role == Some(crate::util::labels::TAGS_ROLE)
                    {
                        continue;
                    }
                    plan.push("remove", "volume", &v.name, "purge".into());
                    purged.push(v.name);
                }
            }
        }

        // the work image, then the sidecars' each once: what the run would pull
        let mut images = vec![(&cfg.image, &cfg_masked.image)];
        let mut sidecar_names = cfg.sidecars.keys().collect::<Vec<_>>();
        sidecar_names.sort();
        for name in &sidecar_names {
            let image = (
                &cfg.sidecars[*name].image,
                &cfg_masked.sidecars[*name].image,
            );
            if !images.iter().any(|(i, _)| *i == image.0) {
                images.push(image);
            }
        }
        for (image, shown) in images {
            let pulled = pull_image && image::refreshable(image);
            plan.push(
                if pulled || !self.api.image.exists(image).await? {
                    "pull"
                } else {
                    "present"
                },
                "image",
                shown,
                "".into(),
            );
        }

        let mut volumes =
            VolumeApi::create_volume_specs(workspace_key, &cfg.data, &cfg.all_mounts(), true)?
                .into_values()
                .map(|v| v.volume)
                .collect::<Vec<_>>();
        volumes.sort_by(|a, b| a.name.cmp(&b.name));
        volumes.dedup_by(|a, b| a.name == b.name);
        for spec in &volumes {
            let exists = !purged.contains(&spec.name) && self.api.volume.exists_for(spec).await?;
            plan.push(
                if exists { "reuse" } else { "create" },
                "volume",
                &spec.name,
                "".into(),
            );
        }

        for (path, shown) in cfg.caches.iter().zip(&cfg_masked.caches) {
            let exists = self
                .api
                .volume
                .exists_for(&RoozVolume::cache(path).to_spec())
                .await?;
            // the volume name is derived from the path, so it is derived from the masked one
            plan.push(
                if exists { "reuse" } else { "create" },
                "cache",
                &RoozVolume::cache(shown).safe_volume_name(),
                shown.clone(),
            );
        }

        let (pair_keys, peer_keys) = RuntimeConfig::workspace_networks(&cfg.sidecars);
        let mut networks = vec![constants::egress_network(workspace_key)];
        networks.extend(
            pair_keys
                .iter()
                .map(|s| constants::pair_network(workspace_key, s)),
        );
        networks.extend(
            peer_keys
                .iter()
                .map(|(a, b)| constants::peer_network(workspace_key, a, b)),
        );
        for n in &networks {
            let exists = self.network_exists(n).await?;
            plan.push(
                if exists { "reuse" } else { "create" },
                "network",
                n,
                "".into(),
            );
        }

        let mut sidecars = cfg_masked.sidecars.iter().collect::<Vec<_>>();
        sidecars.sort_by(|a, b| a.0.cmp(b.0));
        for (name, s) in sidecars {
            let steps = s.install.as_ref().map(|i| i.resolved()).unwrap_or_default();
            let mut detail = vec![format!("image={}", s.image)];
            if let Some(uid) = s.uid {
                detail.push(format!("uid={}", uid));
            }
            if s.privileged {
                detail.push("privileged".into());
            }
            if s.vpn {
                detail.push("vpn".into());
            }
            if s.egress {
                detail.push("egress".into());
            }
            if !steps.is_empty() {
                detail.push(format!("install: {}", steps_summary(&steps)));
            }
            plan.push("create", "sidecar", name, detail.join(" "));
            if !steps.is_empty() {
                let (action, why) = self
                    .plan_runtime_image(workspace_key, name, &cfg.sidecars[name], mode, pull_image)
                    .await?;
                plan.push(action, "image", &runtime_image(workspace_key, name), why);
            }
        }

        // one line per port: '<port>:<sidecar>:<port>' is what joey takes
        for (consumer, forwards) in crate::config::runtime::forwards(cfg) {
            for f in forwards {
                if let Some((port, to)) = f.split_once(':') {
                    plan.push(
                        "create",
                        "forward",
                        &constants::forwarder(&consumer),
                        format!("127.0.0.1:{} -> {}", port, to),
                    );
                }
            }
        }

        let mut detail = vec![
            format!("image={}", cfg_masked.image),
            format!("user={} uid={}", cfg_masked.user, cfg.uid),
        ];
        if cfg.privileged {
            detail.push("privileged".into());
        }
        let mut ports = cfg
            .ports
            .iter()
            .map(|(container, host)| match host {
                Some(host) => format!("{}:{}", host, container),
                None => container.clone(),
            })
            .collect::<Vec<_>>();
        ports.sort();
        if !ports.is_empty() {
            detail.push(format!("ports={}", ports.join(",")));
        }
        let mut env = cfg.env.keys().cloned().collect::<Vec<_>>();
        env.sort();
        if !env.is_empty() {
            detail.push(format!("env={}", env.join(",")));
        }
        plan.push("create", "work", workspace_key, detail.join(" "));

        let steps = cfg
            .install
            .as_ref()
            .map(|i| i.resolved())
            .unwrap_or_default();
        for step in &steps {
            let mut flags = Vec::new();
            if step.root {
                flags.push("root");
            }
            if step.skip_if.is_some() {
                flags.push("skip_if");
            }
            plan.push("run", "install", &step.name, flags.join(","));
        }

        if let Some(url) = &cfg_masked.git_ssh_url {
            plan.push("clone", "repo", url, "".into());
        }
        for url in &cfg_masked.extra_repos {
            plan.push("clone", "repo", url, "extra".into());
        }

        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_renders_aligned_lines_and_a_footer() {
        let mut plan = Plan {
            workspace: "ws".into(),
            entries: Vec::new(),
        };
        plan.push("create", "volume", "rooz_ws_work", "".into());
        plan.push("run", "install", "00-a", "root,skip_if".into());
        assert_eq!(
            plan.to_string(),
            "create   volume    rooz_ws_work\nrun      install   00-a  root,skip_if\n\nDry run: nothing was changed."
        );
    }

    #[test]
    fn steps_summary_flags_root_and_skip_if() {
        let step = |name: &str, skip_if: Option<&str>, root: bool| ResolvedStep {
            name: name.into(),
            run: "x".into(),
            skip_if: skip_if.map(String::from),
            root,
        };
        assert_eq!(
            steps_summary(&[step("00-a", None, false), step("10-b", Some("c"), true)]),
            "00-a 10-b[root,skip_if]"
        );
    }
}
