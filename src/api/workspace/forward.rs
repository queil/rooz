use bollard_stubs::models::{ContainerSummary, ContainerSummaryStateEnum};
use colored::Colorize;

use crate::{
    api::WorkspaceApi,
    config::runtime::{RuntimeConfig, forwards},
    constants,
    model::types::{AnyError, RunMode, RunSpec},
    util::labels::{self, Labels},
};

pub fn is_forwarder(c: &ContainerSummary) -> bool {
    c.labels
        .as_ref()
        .and_then(|l| l.get(labels::ROLE))
        .is_some_and(|r| r == labels::FORWARDER_ROLE)
}

// the container whose 127.0.0.1 the forwarder serves: 'work' or a sidecar's name
pub fn forwarded_for(c: &ContainerSummary) -> Option<&str> {
    c.labels
        .as_ref()
        .and_then(|l| l.get(labels::FORWARD_FOR))
        .map(String::as_str)
}

// the name a workspace container goes by in rooz: 'work' or a sidecar's name
pub fn container_label(c: &ContainerSummary) -> Option<&str> {
    c.labels
        .as_ref()
        .and_then(|l| l.get(labels::CONTAINER))
        .map(String::as_str)
}

pub fn is_running(c: &ContainerSummary) -> bool {
    c.state == Some(ContainerSummaryStateEnum::RUNNING)
}

impl<'a> WorkspaceApi<'a> {
    // A forwarder joins its container's network namespace, so it is made once that container
    // exists. It holds nothing of its own: it is made afresh every time.
    pub async fn ensure_forwarders(
        &self,
        workspace_key: &str,
        cfg: &RuntimeConfig,
    ) -> Result<(), AnyError> {
        for (consumer, forwards) in forwards(cfg) {
            let label = constants::forwarder(&consumer);
            let name = constants::sidecar_container(workspace_key, &label);
            let network_of = if consumer == constants::DEFAULT_CONTAINER_NAME {
                workspace_key.to_string()
            } else {
                constants::sidecar_container(workspace_key, &consumer)
            };
            let image = constants::joey_image();
            let mut args = vec!["forward"];
            args.extend(forwards.iter().map(String::as_str));
            self.api
                .container
                .create(RunSpec {
                    reason: &name,
                    image: &image,
                    uid: constants::JOEY_UID,
                    container_name: &name,
                    workspace_key,
                    labels: Labels::from(&[
                        Labels::workspace(workspace_key),
                        Labels::container(&label),
                        Labels::role(labels::FORWARDER_ROLE),
                        Labels::forward_for(&consumer),
                    ]),
                    command: Some(vec!["/joey"]),
                    args: Some(args),
                    network_of: Some(&network_of),
                    force_recreate: true,
                    run_mode: RunMode::Forwarder,
                    ..Default::default()
                })
                .await?;
        }
        Ok(())
    }

    // After its container: a forwarder still running from before that container (re)started holds
    // on to a network namespace that is gone, so it starts again with it
    pub async fn start_forwarder(
        &self,
        forwarder: &ContainerSummary,
        consumer_started: bool,
        report: bool,
    ) -> Result<(), AnyError> {
        if is_running(forwarder) && !consumer_started {
            return Ok(());
        }
        let id = forwarder.id.as_deref().unwrap_or_default();
        if report {
            print!(
                "Starting container: {} ... ",
                forwarder.names.clone().unwrap_or_default().join(", ")
            );
        }
        if is_running(forwarder) {
            self.api.container.stop(id).await?;
        }
        self.api.container.start(id).await?;
        if report {
            println!("{}", "OK".green());
        }
        Ok(())
    }

    // before the containers are made again: podman keeps a container from going while another is
    // in its network namespace
    pub async fn remove_forwarders(&self, workspace_key: &str) -> Result<(), AnyError> {
        for f in self
            .api
            .container
            .get_all(&Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(labels::FORWARDER_ROLE),
            ]))
            .await?
        {
            if let Some(id) = f.id {
                self.api.container.remove(&id, true).await?;
            }
        }
        Ok(())
    }

    // The container started on its own: its forwarder, if running, is in the namespace it had
    pub async fn refresh_forwarder(
        &self,
        workspace_key: &str,
        consumer: &str,
    ) -> Result<(), AnyError> {
        match self.forwarder(workspace_key, consumer).await? {
            Some(f) if is_running(&f) => self.start_forwarder(&f, true, true).await,
            _ => Ok(()),
        }
    }

    pub async fn restart_forwarder(
        &self,
        workspace_key: &str,
        consumer: &str,
    ) -> Result<(), AnyError> {
        match self.forwarder(workspace_key, consumer).await? {
            Some(f) => self.start_forwarder(&f, true, true).await,
            None => Ok(()),
        }
    }

    async fn forwarder(
        &self,
        workspace_key: &str,
        consumer: &str,
    ) -> Result<Option<ContainerSummary>, AnyError> {
        self.api
            .container
            .get_single(&Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(labels::FORWARDER_ROLE),
                Labels::forward_for(consumer),
            ]))
            .await
    }
}
