use crate::{
    api::WorkspaceApi,
    constants,
    model::types::AnyError,
    util::labels::{Labels, WORK_ROLE},
};
use colored::Colorize;

impl<'a> WorkspaceApi<'a> {
    pub async fn restart(
        &self,
        workspace_key: &str,
        all_containers: Option<bool>,
    ) -> Result<(), AnyError> {
        if let Some(true) = all_containers {
            self.stop_matching(&Labels::from(&[Labels::workspace(workspace_key)]), false)
                .await?;
            self.start(workspace_key).await?;
        } else {
            let labels = Labels::from(&[Labels::workspace(workspace_key), Labels::role(WORK_ROLE)]);
            if let Some(c) = self.api.container.get_single(&labels).await? {
                let cid = &c.id.unwrap();
                let cname = &c.names.unwrap_or_default().join(", ");
                print!("Stopping container: {} ... ", cname);
                self.api.container.stop(cid).await?;
                println!("{}", "OK".green());
                print!("Starting container: {} ... ", cname);
                self.api.container.start(cid).await?;
                println!("{}", "OK".green());
                self.restart_forwarder(workspace_key, constants::DEFAULT_CONTAINER_NAME)
                    .await?;
            } else {
                eprintln!("Workspace not found {}", workspace_key);
            }
        };

        Ok(())
    }
}
