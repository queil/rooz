use bollard::{errors::Error::DockerResponseServerError, models::VolumeCreateRequest};

use crate::{
    api::WorkspaceApi,
    model::types::AnyError,
    util::{
        id::sanitize,
        labels::{DESCRIPTION, DESCRIPTION_ROLE, Labels, ROLE, WORK_ROLE, WORKSPACE_KEY},
    },
};

pub fn description_volume(workspace_key: &str) -> String {
    format!("rooz_{}_{}", sanitize(workspace_key), DESCRIPTION_ROLE)
}

impl<'a> WorkspaceApi<'a> {
    pub async fn describe(
        &self,
        workspace_key: &str,
        description: Option<&str>,
    ) -> Result<(), AnyError> {
        if self
            .api
            .volume
            .get_single(&Labels::workspace_config(workspace_key))
            .await?
            .is_none()
        {
            return Err(
                format!("Workspace not found: {}. Check 'rooz list'.", workspace_key).into(),
            );
        }

        let name = description_volume(workspace_key);
        let existing = match self.api.client.inspect_volume(&name).await {
            Ok(v) => Some(v),
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(v) = &existing
            && (v.labels.get(ROLE).map(String::as_str) != Some(DESCRIPTION_ROLE)
                || v.labels.get(WORKSPACE_KEY).map(String::as_str) != Some(workspace_key))
        {
            return Err(format!(
                "Volume '{}' exists and is not this workspace's description. Remove it first.",
                name
            )
            .into());
        }

        let Some(description) = description else {
            let current = match existing.and_then(|v| v.labels.get(DESCRIPTION).cloned()) {
                Some(d) => Some(d),
                None => self
                    .api
                    .container
                    .get_single(&Labels::from(&[
                        Labels::workspace(workspace_key),
                        Labels::role(WORK_ROLE),
                    ]))
                    .await?
                    .and_then(|c| c.labels)
                    .and_then(|l| l.get(DESCRIPTION).cloned()),
            };
            println!("{}", current.unwrap_or_default());
            return Ok(());
        };

        if existing.is_some() {
            self.api.volume.remove_volume(&name, true).await?;
        }
        if !description.is_empty() {
            let labels = Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(DESCRIPTION_ROLE),
                Labels::description(description),
            ]);
            self.api
                .client
                .create_volume(VolumeCreateRequest {
                    name: Some(name),
                    labels: Some(labels.into()),
                    ..Default::default()
                })
                .await?;
        }
        Ok(())
    }
}
