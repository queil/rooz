use crate::config::config::DataEntry;
use crate::{
    config::config::{InstallSpec, RoozCfg},
    util::{git::RootRepoCloneResult, labels::Labels},
};
use bollard::service::Mount;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub type AnyError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone)]
pub enum ContainerResult {
    Created { id: String },
    AlreadyExists { id: String },
}

impl ContainerResult {
    pub fn id(&self) -> &str {
        match self {
            ContainerResult::Created { id } => id,
            ContainerResult::AlreadyExists { id } => id,
        }
    }
}

pub enum VolumeResult {
    Created,
    AlreadyExists,
}

#[derive(Clone, Debug)]
pub struct WorkSpec<'a> {
    pub image: &'a str,
    pub uid: &'a str,
    pub user: &'a str,
    pub container_working_dir: &'a str,
    pub container_name: &'a str,
    pub workspace_key: &'a str,
    pub labels: Labels,
    pub ephemeral: bool,
    pub caches: Option<Vec<String>>,
    pub privileged: bool,
    pub init: bool,
    pub force_recreate: bool,
    pub default_network: Option<&'a str>,
    pub additional_networks: Option<Vec<&'a str>>,
    pub env_vars: Option<HashMap<String, String>>,
    pub ports: Option<HashMap<String, Option<String>>>,
    pub command: Option<Vec<&'a str>>,
    pub args: Option<Vec<&'a str>>,
    pub mounts: Vec<Mount>,
    pub install: Option<InstallSpec>,
    pub run_all_steps: bool,
}

impl Default for WorkSpec<'_> {
    fn default() -> Self {
        Self {
            image: Default::default(),
            uid: Default::default(),
            user: Default::default(),
            container_working_dir: Default::default(),
            container_name: Default::default(),
            workspace_key: Default::default(),
            labels: Labels::default(),
            ephemeral: false,
            caches: None,
            privileged: false,
            init: true,
            force_recreate: false,
            default_network: None,
            additional_networks: None,
            env_vars: None,
            ports: None,
            command: None,
            args: None,
            mounts: Vec::new(),
            install: None,
            run_all_steps: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RunMode {
    Workspace,
    Tmp,
    Git,
    OneShot,
    Sidecar,
    SidecarInstall,
    Forwarder,
}

#[derive(Clone)]
pub struct RunSpec<'a> {
    pub reason: &'a str,
    pub image: &'a str,
    pub uid: &'a str,
    pub user: &'a str,
    pub work_dir: Option<&'a str>,
    pub home_dir: &'a str,
    pub container_name: &'a str,
    pub workspace_key: &'a str,
    pub mounts: Option<Vec<Mount>>,
    pub command: Option<Vec<&'a str>>,
    pub args: Option<Vec<&'a str>>,
    pub privileged: bool,
    pub vpn: bool,
    pub init: bool,
    pub force_recreate: bool,
    pub force_pull: bool,
    pub labels: Labels,
    pub env: Option<HashMap<String, String>>,
    pub ports: Option<HashMap<String, Option<String>>>,
    pub default_network: Option<&'a str>,
    pub additional_networks: Option<Vec<&'a str>>,
    pub network_aliases: Option<Vec<String>>,
    // the container whose network namespace this one joins, instead of networks of its own
    pub network_of: Option<&'a str>,
    pub run_mode: RunMode,
}

impl Default for RunSpec<'_> {
    fn default() -> Self {
        Self {
            reason: Default::default(),
            image: Default::default(),
            uid: Default::default(),
            user: Default::default(),
            work_dir: None,
            home_dir: Default::default(),
            container_name: Default::default(),
            workspace_key: Default::default(),
            mounts: None,
            command: None,
            args: None,
            privileged: false,
            vpn: false,
            init: true,
            force_recreate: false,
            force_pull: false,
            labels: Default::default(),
            env: Default::default(),
            default_network: None,
            additional_networks: None,
            network_aliases: None,
            network_of: None,
            ports: None,
            run_mode: RunMode::OneShot,
        }
    }
}

pub struct OneShotResult {
    pub data: String,
}

pub struct WorkspaceResult {
    pub workspace_key: String,
    pub working_dir: String,
}

pub struct EnterSpec {
    pub workspace: WorkspaceResult,
    pub git_spec: Option<RootRepoCloneResult>,
    pub config: RoozCfg,
}

#[derive(Clone, Debug)]
pub struct VolumeSpec {
    pub name: String,
    pub labels: Option<Labels>,
}

#[derive(Clone)]
pub struct DataEntryVolumeSpec {
    pub data: DataEntry,
    pub volume: VolumeSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetPath(pub String);

impl TargetPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for TargetPath {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetDir(pub String);

impl TargetDir {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for TargetDir {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileName(pub String);

impl FileName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for FileName {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UserFile(pub String);

impl UserFile {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for UserFile {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DataEntryKey(pub String);

impl DataEntryKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for DataEntryKey {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VolumeName(pub String);

impl VolumeName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for VolumeName {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ContentGenerator {
    Inline(String),
    Script {
        script: String,
        image: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSpec {
    pub file_name: FileName,
    pub user_file: UserFile,
    pub generator: ContentGenerator,
    pub executable: bool,
    pub once: bool,
    // absent in what an older rooz stored
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeFilesSpec {
    pub volume_name: VolumeName,
    pub files: Vec<FileSpec>,
}
