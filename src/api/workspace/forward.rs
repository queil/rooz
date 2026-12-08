use std::collections::HashMap;

use bollard_stubs::models::{ContainerSummary, ContainerSummaryStateEnum};
use colored::Colorize;

use crate::{
    api::WorkspaceApi,
    config::runtime::RoozSidecarRuntime,
    constants,
    model::types::{AnyError, RunMode, RunSpec},
    util::labels::{self, Labels},
};

// joey's arguments for the sidecars' 'forward:' ports: 127.0.0.1:<port> to <sidecar>:<port>
pub fn forward_args(sidecars: &HashMap<String, RoozSidecarRuntime>) -> Vec<String> {
    let mut names = sidecars.keys().collect::<Vec<_>>();
    names.sort();
    names
        .into_iter()
        .flat_map(|name| {
            sidecars[name]
                .forward
                .iter()
                .map(move |p| format!("{}:{}:{}", p, name, p))
        })
        .collect()
}

pub fn is_forwarder(c: &ContainerSummary) -> bool {
    c.labels
        .as_ref()
        .and_then(|l| l.get(labels::ROLE))
        .is_some_and(|r| r == labels::FORWARDER_ROLE)
}

fn is_running(c: &ContainerSummary) -> bool {
    c.state == Some(ContainerSummaryStateEnum::RUNNING)
}

impl<'a> WorkspaceApi<'a> {
    // The forwarder joins the work container's network namespace, so it is made once that
    // container exists. It holds nothing of its own: it is made afresh every time.
    pub async fn ensure_forwarder(
        &self,
        workspace_key: &str,
        sidecars: &HashMap<String, RoozSidecarRuntime>,
    ) -> Result<(), AnyError> {
        let forwards = forward_args(sidecars);
        if forwards.is_empty() {
            return Ok(());
        }
        let name = constants::sidecar_container(workspace_key, constants::FORWARDER);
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
                    Labels::container(constants::FORWARDER),
                    Labels::role(labels::FORWARDER_ROLE),
                ]),
                command: Some(vec!["/joey"]),
                args: Some(args),
                network_of: Some(workspace_key),
                force_recreate: true,
                run_mode: RunMode::Forwarder,
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    // After the work container: a forwarder still running from before the work container
    // (re)started holds on to a network namespace that is gone, so it starts again with it
    pub async fn start_forwarder(
        &self,
        forwarder: &ContainerSummary,
        work_started: bool,
    ) -> Result<(), AnyError> {
        if is_running(forwarder) && !work_started {
            return Ok(());
        }
        let id = forwarder.id.as_deref().unwrap_or_default();
        print!(
            "Starting container: {} ... ",
            forwarder.names.clone().unwrap_or_default().join(", ")
        );
        if is_running(forwarder) {
            self.api.container.stop(id).await?;
        }
        self.api.container.start(id).await?;
        println!("{}", "OK".green());
        Ok(())
    }

    // before the work container is made again: podman keeps a container from going while another
    // is in its network namespace
    pub async fn remove_forwarder(&self, workspace_key: &str) -> Result<(), AnyError> {
        if let Some(id) = self.forwarder(workspace_key).await?.and_then(|f| f.id) {
            self.api.container.remove(&id, true).await?;
        }
        Ok(())
    }

    // The work container started on its own: a forwarder still running is in the namespace it had
    pub async fn refresh_forwarder(&self, workspace_key: &str) -> Result<(), AnyError> {
        match self.forwarder(workspace_key).await? {
            Some(f) if is_running(&f) => self.start_forwarder(&f, true).await,
            _ => Ok(()),
        }
    }

    async fn forwarder(&self, workspace_key: &str) -> Result<Option<ContainerSummary>, AnyError> {
        self.api
            .container
            .get_single(&Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(labels::FORWARDER_ROLE),
            ]))
            .await
    }

    pub async fn restart_forwarder(&self, workspace_key: &str) -> Result<(), AnyError> {
        match self.forwarder(workspace_key).await? {
            Some(f) => self.start_forwarder(&f, true).await,
            None => Ok(()),
        }
    }
}
