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
        let labels = Labels::from(&[Labels::workspace(workspace_key)]);

        let (forwarders, containers): (Vec<_>, Vec<_>) = self
            .api
            .container
            .get_all(&labels)
            .await?
            .into_iter()
            .partition(is_forwarder);
        // the containers this start brings up: their forwarders follow them into new namespaces
        let started = containers
            .iter()
            .filter(|c| !is_running(c))
            .filter_map(|c| container_label(c).map(String::from))
            .collect::<Vec<_>>();
        for c in containers {
            let container_name = c.names.clone().unwrap_or_default().join(", ");

            print!("Starting container: {} ... ", container_name);
            let container_id = c.id.unwrap();
            self.api.container.start(&container_id).await?;
            println!("{}", "OK".green())
        }
        // each joins its container's network: that one has to be up first
        for f in &forwarders {
            let consumer_started = forwarded_for(f).is_none_or(|c| started.iter().any(|s| s == c));
            self.start_forwarder(f, consumer_started).await?;
        }
        Ok(())
    }
}
