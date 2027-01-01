use crate::{
    api::{
        WorkspaceApi,
        workspace::forward::{container_label, forwarded_for, is_forwarder, is_running},
    },
    model::types::AnyError,
    util::labels::Labels,
};
use colored::Colorize;

impl<'a> WorkspaceApi<'a> {
    pub async fn start(&self, workspace_key: &str) -> Result<(), AnyError> {
        self.start_containers(workspace_key, |_| true, true).await
    }

    pub async fn start_containers(
        &self,
        workspace_key: &str,
        include: impl Fn(Option<&str>) -> bool,
        report: bool,
    ) -> Result<(), AnyError> {
        let labels = Labels::from(&[Labels::workspace(workspace_key)]);

        let (forwarders, containers): (Vec<_>, Vec<_>) = self
            .api
            .container
            .get_all(&labels)
            .await?
            .into_iter()
            .partition(is_forwarder);
        let containers = containers
            .into_iter()
            .filter(|c| include(container_label(c)))
            .filter(|c| !is_running(c))
            .collect::<Vec<_>>();
        // the containers this start brings up: their forwarders follow them into new namespaces
        let started = containers
            .iter()
            .filter_map(|c| container_label(c).map(String::from))
            .collect::<Vec<_>>();
        for c in containers {
            let container_name = c.names.clone().unwrap_or_default().join(", ");

            if report {
                print!("Starting container: {} ... ", container_name);
            }
            let container_id = c.id.unwrap();
            self.api.container.start(&container_id).await?;
            if report {
                println!("{}", "OK".green())
            }
        }
        // each joins its container's network: that one has to be up first
        for f in forwarders.iter().filter(|f| include(forwarded_for(f))) {
            let consumer_started = forwarded_for(f).is_none_or(|c| started.iter().any(|s| s == c));
            self.start_forwarder(f, consumer_started, report).await?;
        }
        Ok(())
    }
}
