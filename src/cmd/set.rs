use std::collections::{BTreeMap, HashMap};

use bollard::{
    errors::Error::DockerResponseServerError,
    models::{Mount, MountType, VolumeCreateRequest},
};

use crate::{
    api::WorkspaceApi,
    constants,
    model::{types::AnyError, volume::VolumeFile},
    util::{
        id::sanitize,
        labels::{DESCRIPTION, Labels, ROLE, SETTINGS_ROLE, TAG_PREFIX, TAGS_ROLE, WORKSPACE_KEY},
    },
};

pub const TAGS_DIR: &str = "/run/rooz/tags";
pub const TAG_ENV_PREFIX: &str = "ROOZ_TAG_";
const MAX_TAGS: usize = 32;
const MAX_TAG_KEY: usize = 32;
const MAX_TAG_VALUE: usize = 256;

pub fn settings_volume(workspace_key: &str) -> String {
    format!("rooz_{}_{}", sanitize(workspace_key), SETTINGS_ROLE)
}

pub fn tags_volume(workspace_key: &str) -> String {
    format!("rooz_{}_{}", sanitize(workspace_key), TAGS_ROLE)
}

// Every container of a workspace gets its tags read-only: only rooz's own one-shot container
// writes them.
pub fn tags_mount(workspace_key: &str) -> Mount {
    Mount {
        typ: Some(MountType::VOLUME),
        source: Some(tags_volume(workspace_key)),
        target: Some(TAGS_DIR.into()),
        read_only: Some(true),
        ..Default::default()
    }
}

// A key names a file below TAGS_DIR and the tail of an environment variable: nothing in it may
// be a path or need quoting.
fn valid_tag_key(key: &str) -> bool {
    key.len() <= MAX_TAG_KEY
        && key.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

// A value is printed to terminals and handed to processes as it is.
fn valid_tag_value(value: &str) -> bool {
    value.chars().count() <= MAX_TAG_VALUE && !value.chars().any(char::is_control)
}

pub fn parse_tag(arg: &str) -> Result<(String, String), AnyError> {
    let (key, value) = arg
        .split_once('=')
        .ok_or(format!("Tag '{}' is not <key>=<value>.", arg))?;
    if !valid_tag_key(key) {
        return Err(format!(
            "Tag key '{}' is refused: lowercase letters, digits and underscores only, starting \
             with a letter, at most {} characters.",
            key, MAX_TAG_KEY
        )
        .into());
    }
    if !valid_tag_value(value) {
        return Err(format!(
            "The value of tag '{}' is refused: at most {} characters, none of them control \
             characters.",
            key, MAX_TAG_VALUE
        )
        .into());
    }
    Ok((key.to_string(), value.to_string()))
}

// Labels are engine metadata anyone with engine access can write: a tag that 'rooz set' would
// have refused is not one.
pub fn tags_of(labels: &HashMap<String, String>) -> BTreeMap<String, String> {
    labels
        .iter()
        .filter_map(|(k, v)| Some((k.strip_prefix(TAG_PREFIX)?, v)))
        .filter(|(k, v)| valid_tag_key(k) && !v.is_empty() && valid_tag_value(v))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// What a label or a tag reads as on a terminal: one line, nothing that drives the terminal.
pub fn printable(text: &str) -> String {
    text.replace(char::is_control, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl<'a> WorkspaceApi<'a> {
    async fn settings(&self, workspace_key: &str) -> Result<HashMap<String, String>, AnyError> {
        let name = settings_volume(workspace_key);
        let existing = match self.api.client.inspect_volume(&name).await {
            Ok(v) => v,
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => return Ok(HashMap::new()),
            Err(e) => return Err(e.into()),
        };
        if existing.labels.get(ROLE).map(String::as_str) != Some(SETTINGS_ROLE)
            || existing.labels.get(WORKSPACE_KEY).map(String::as_str) != Some(workspace_key)
        {
            return Err(format!(
                "Volume '{}' exists and is not this workspace's settings. Remove it first.",
                name
            )
            .into());
        }
        Ok(existing.labels)
    }

    // The tags of a workspace as the environment of a process started in it
    pub async fn tag_env(&self, workspace_key: &str) -> Result<Vec<String>, AnyError> {
        Ok(tags_of(&self.settings(workspace_key).await?)
            .iter()
            .map(|(k, v)| format!("{}{}={}", TAG_ENV_PREFIX, k.to_ascii_uppercase(), v))
            .collect())
    }

    pub async fn ensure_tags_volume(&self, workspace_key: &str) -> Result<(), AnyError> {
        let name = tags_volume(workspace_key);
        match self.api.client.inspect_volume(&name).await {
            Ok(v)
                if v.labels.get(ROLE).map(String::as_str) == Some(TAGS_ROLE)
                    && v.labels.get(WORKSPACE_KEY).map(String::as_str) == Some(workspace_key) =>
            {
                return Ok(());
            }
            Ok(_) => {
                return Err(format!(
                    "Volume '{}' exists and is not this workspace's tags. Remove it first.",
                    name
                )
                .into());
            }
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => {}
            Err(e) => return Err(e.into()),
        };
        let labels = Labels::from(&[Labels::workspace(workspace_key), Labels::role(TAGS_ROLE)]);
        self.api
            .client
            .create_volume(VolumeCreateRequest {
                name: Some(name),
                labels: Some(labels.into()),
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    // An empty description brings back the one the workspace was created with, and a tag with an
    // empty value is removed.
    pub async fn set(
        &self,
        workspace_key: &str,
        description: Option<&str>,
        tags: &[(String, String)],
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

        let current = self.settings(workspace_key).await?;
        let description = match description {
            Some(d) => Some(d.to_string()),
            None => current.get(DESCRIPTION).cloned(),
        }
        .filter(|d| !d.is_empty());
        let mut all_tags = tags_of(&current);
        for (key, value) in tags {
            if value.is_empty() {
                all_tags.remove(key);
            } else {
                all_tags.insert(key.clone(), value.clone());
            }
        }
        if all_tags.len() > MAX_TAGS {
            return Err(format!("A workspace takes at most {} tags.", MAX_TAGS).into());
        }

        let name = settings_volume(workspace_key);
        if !current.is_empty() {
            self.api.volume.remove_volume(&name, true).await?;
        }
        if description.is_some() || !all_tags.is_empty() {
            let tag_labels = all_tags
                .iter()
                .map(|(k, v)| (format!("{}{}", TAG_PREFIX, k), v.as_str()))
                .collect::<Vec<_>>();
            let mut labels = Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(SETTINGS_ROLE),
            ]);
            if let Some(d) = &description {
                labels.append(Labels::description(d));
            }
            for (k, v) in &tag_labels {
                labels.append((k.as_str(), v));
            }
            self.api
                .client
                .create_volume(VolumeCreateRequest {
                    name: Some(name),
                    labels: Some(labels.into()),
                    ..Default::default()
                })
                .await?;
        }

        if tags.is_empty() {
            return Ok(());
        }
        self.ensure_tags_volume(workspace_key).await?;
        let files = all_tags
            .iter()
            .map(|(k, v)| VolumeFile::new(k, v))
            .collect::<Vec<_>>();
        self.api
            .volume
            .replace_files(&tags_volume(workspace_key), &files)
            .await?;

        let work = self
            .api
            .container
            .get_single(&Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::container(constants::DEFAULT_CONTAINER_NAME),
            ]))
            .await?;
        let mounted = work.as_ref().is_none_or(|c| {
            c.mounts
                .iter()
                .flatten()
                .any(|m| m.name.as_deref() == Some(tags_volume(workspace_key).as_str()))
        });
        if !mounted {
            eprintln!(
                "The tags are recorded, but this workspace was created before rooz had them: its \
                 containers see them after 'rooz update {}'.",
                workspace_key
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_tag, printable, tags_of};
    use std::collections::HashMap;

    #[test]
    fn a_tag_key_is_a_plain_lowercase_name() {
        assert_eq!(
            parse_tag("issue=PROJ-123").unwrap(),
            ("issue".to_string(), "PROJ-123".to_string())
        );
        assert_eq!(parse_tag("a_1=").unwrap().1, "");
        assert_eq!(parse_tag("k=a=b").unwrap().1, "a=b");
        for refused in [
            "issue",
            "=v",
            "../x=v",
            "a/b=v",
            ".x=v",
            "Issue=v",
            "1a=v",
            "a-b=v",
            "a b=v",
            &format!("{}=v", "a".repeat(33)),
        ] {
            assert!(parse_tag(refused).is_err(), "{}", refused);
        }
    }

    #[test]
    fn a_tag_value_is_kept_verbatim_unless_it_drives_a_terminal() {
        assert_eq!(parse_tag("k=$(touch /x) 'q'").unwrap().1, "$(touch /x) 'q'");
        assert!(parse_tag("k=a\nb=c").is_err());
        assert!(parse_tag("k=\x1b[2J").is_err());
        assert!(parse_tag(&format!("k={}", "v".repeat(257))).is_err());
    }

    #[test]
    fn tags_read_from_labels_are_held_to_the_same_rules() {
        let labels = HashMap::from([
            ("dev.rooz.tag.issue".to_string(), "PROJ-1".to_string()),
            ("dev.rooz.tag.../etc".to_string(), "x".to_string()),
            ("dev.rooz.tag.esc".to_string(), "\x1b]0;x\x07".to_string()),
            ("dev.rooz.tag.empty".to_string(), "".to_string()),
            ("dev.rooz.description".to_string(), "d".to_string()),
        ]);
        let tags = tags_of(&labels);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags["issue"], "PROJ-1");
    }

    #[test]
    fn printable_text_is_one_line_without_control_characters() {
        assert_eq!(printable("a\n b\x1b[2J\tc"), "a b [2J c");
    }
}
