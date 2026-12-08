use crate::{
    api::{WorkspaceApi, workspace::forward::is_forwarder},
    model::types::AnyError,
    util::labels::{self, Labels},
};
use bollard_stubs::models::ContainerSummaryStateEnum;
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
        let work_started = containers.iter().any(|c| {
            c.labels
                .as_ref()
                .and_then(|l| l.get(labels::ROLE))
                .is_some_and(|r| r == labels::WORK_ROLE)
                && c.state != Some(ContainerSummaryStateEnum::RUNNING)
        });
        for c in containers {
            let container_name = c.names.clone().unwrap_or_default().join(", ");

            print!("Starting container: {} ... ", container_name);
            let container_id = c.id.unwrap();
            self.api.container.start(&container_id).await?;
            println!("{}", "OK".green())
        }
        // it joins the work container's network: that one has to be up first
        for f in &forwarders {
            self.start_forwarder(f, work_started).await?;
        }
        Ok(())
    }
}
