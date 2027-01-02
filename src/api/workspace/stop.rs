use colored::Colorize;

use crate::{api::WorkspaceApi, model::types::AnyError, util::labels::Labels};

impl<'a> WorkspaceApi<'a> {
    pub async fn stop(&self, workspace_key: &str) -> Result<(), AnyError> {
        self.stop_matching(&Labels::from(&[Labels::workspace(workspace_key)]), true)
            .await
    }

    pub async fn stop_all(&self) -> Result<(), AnyError> {
        self.stop_matching(&Labels::default(), true).await
    }

    pub(crate) async fn stop_matching(
        &self,
        labels: &Labels,
        end_sessions: bool,
    ) -> Result<(), AnyError> {
        for c in self.api.container.get_running(labels).await? {
            if end_sessions
                && let Some(id) = c.id.as_deref()
                && let Err(e) = self.api.exec.hang_up_all(id).await
            {
                log::debug!("Could not hang up sessions: {}", e);
            }
            print!(
                "Stopping container: {} ... ",
                c.names.unwrap_or_default().join(", ")
            );
            self.api.container.stop(&c.id.unwrap()).await?;
            println!("{}", "OK".to_string().green())
        }
        Ok(())
    }
}
