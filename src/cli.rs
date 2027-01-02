use clap::{Parser, Subcommand};
use clap_complete::Shell;

#[derive(Parser, Debug)]
#[command(about = "Prunes all rooz resources")]
pub struct PruneParams {}

#[derive(Parser, Debug)]
#[command(about = "Initializes rooz system")]
pub struct InitParams {
    #[arg(short, long)]
    pub force: bool,
    #[arg(
        long,
        help = "Initializes rooz with the provided age identity rather than generating a new one"
    )]
    pub age_identity: Option<String>,
    #[arg(
        long,
        help = "Generates a new ssh key pair, replacing the current one. Every workspace on this engine gets the new key, and the old one must be de-registered wherever you added it"
    )]
    pub rotate_ssh_key: bool,
}

#[derive(Parser, Debug)]
#[command(about = "Outputs shell completion scripts")]
pub struct CompletionParams {
    pub shell: Shell,
}

#[derive(Parser, Debug)]
#[command(about = "Opens the system config in EDITOR")]
pub struct ConfigureParams {}

#[derive(Subcommand, Debug)]
pub enum SystemCommands {
    Prune(PruneParams),
    Init(InitParams),
    Completion(CompletionParams),
    Configure(ConfigureParams),
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommands {
    Template(TemplateConfigParams),
    Edit(EditConfigParams),
    Rekey(RekeyConfigParams),
    Show(ShowConfigParams),
    Schema(SchemaConfigParams),
}

#[derive(Parser, Debug)]
#[command(about = "System subcommands")]
pub struct System {
    #[command(subcommand)]
    pub command: SystemCommands,
}

#[derive(Parser, Debug)]
#[command(about = "Config subcommands")]
pub struct Config {
    #[command(subcommand)]
    pub command: ConfigCommands,
}

#[derive(Parser, Debug)]
#[command(about = "Adds or updates a remote host")]
pub struct RemoteAddParams {
    #[arg(help = "Host name, used with -H/--host")]
    pub name: String,
    #[arg(help = "Host's SSH url, e.g. ssh://user@host")]
    pub ssh_url: String,
    #[arg(
        long,
        help = "Path to the container engine socket on the host. Default: $DOCKER_HOST as seen by a non-interactive ssh command"
    )]
    pub socket: Option<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Removes a remote host")]
pub struct RemoteRmParams {
    pub name: String,
}

#[derive(Subcommand, Debug)]
pub enum RemoteCommands {
    Add(RemoteAddParams),
    Rm(RemoteRmParams),
    #[command(about = "Lists configured remote hosts")]
    Ls,
}

#[derive(Parser, Debug)]
#[command(
    about = "Connects to remote hosts: forwards their engine sockets and published ports. Stays in the foreground",
    args_conflicts_with_subcommands = true
)]
pub struct RemoteParams {
    #[command(subcommand)]
    pub command: Option<RemoteCommands>,
    #[arg(help = "Hosts to connect to. Default: all configured")]
    pub names: Vec<String>,
}

#[derive(Clone, Parser, Debug, Default)]
pub struct WorkEnvParams {
    #[arg(
        long = "env_image",
        name = "env_image",
        hide = true,
        env = "ROOZ_IMAGE"
    )]
    pub image: Option<String>,
    #[arg(long = "env_user", name = "env_user", hide = true, env = "ROOZ_USER")]
    pub user: Option<String>,
    #[arg(
        long = "env_shell",
        name = "env_shell",
        hide = true,
        env = "ROOZ_SHELL"
    )]
    pub shell: Option<String>,
    #[arg(
        long = "env_caches",
        name = "env_caches",
        hide = true,
        env = "ROOZ_CACHES",
        use_value_delimiter = true
    )]
    pub caches: Option<Vec<String>>,
}

#[derive(Clone, Parser, Debug, Default)]
pub struct WorkParams {
    #[arg(
        long,
        help = "A free-text description of the workspace, shown by 'rooz list'"
    )]
    pub description: Option<String>,
    #[arg(short, long, alias = "git")]
    pub git_ssh_url: Option<String>,
    #[arg(short, long)]
    pub image: Option<String>,
    #[arg(long)]
    pub home_from_image: Option<String>,
    #[arg(long)]
    pub pull_image: bool,
    #[arg(short, long)]
    pub user: Option<String>,
    #[arg(long)]
    pub uid: Option<u32>,
    #[arg(
        long,
        use_value_delimiter = true,
        help = "Enables defining global shared caches"
    )]
    pub caches: Option<Vec<String>>,
    #[arg(short, long)]
    pub privileged: Option<bool>,
    #[arg(
        long,
        help = "Consents to expanding the 'secrets' of the --config file into this workspace"
    )]
    pub allow_secrets: Option<bool>,
    #[arg(
        long,
        default_value = "true",
        help = "Starts the workspace immediately"
    )]
    pub start: Option<bool>,
    #[command(flatten)]
    pub env: WorkEnvParams,
}

#[derive(Parser, Debug)]
#[command(about = "Creates a new workspace (container + volumes)")]
pub struct NewParams {
    pub name: String,
    #[command(flatten)]
    pub work: WorkParams,
    #[arg(
        long,
        help = "Configures the new workspace from a config file given by the path.",
        alias = "config"
    )]
    pub config_path: Option<String>,
    #[arg(long, help = "Prints what would be created, without creating anything")]
    pub dry_run: bool,
}

#[derive(Parser, Debug)]
#[command(about = "Enters an ephemeral workspace")]
pub struct TmpParams {
    #[command(flatten)]
    pub work: WorkParams,
    #[arg(short, long)]
    pub root: bool,
    #[arg(short, long, default_value = "bash", env = "ROOZ_SHELL")]
    pub shell: String,
}

#[derive(Parser, Debug)]
#[command(
    about = "Opens an interactive shell to a workspace's container",
    alias = "jump"
)]
pub struct EnterParams {
    pub name: String,
    #[arg(short, long)]
    pub shell: Option<String>,
    #[arg(short, long)]
    pub root: bool,
    #[arg(short, long)]
    pub work_dir: Option<String>,
    #[arg(short, long)]
    pub container: Option<String>,
    #[arg(
        long,
        help = "Chowns the container's volume mounts to the user the container runs as"
    )]
    pub chown: bool,
}

#[derive(Parser, Debug)]
#[command(
    about = "Runs one command in a workspace container and exits with its exit code",
    override_usage = "rooz exec [OPTIONS] <NAME> -- <CMD>..."
)]
pub struct ExecParams {
    pub name: String,
    #[arg(short, long)]
    pub root: bool,
    #[arg(short, long)]
    pub work_dir: Option<String>,
    #[arg(short, long)]
    pub container: Option<String>,
    #[arg(last = true, required = true, num_args = 1..)]
    pub cmd: Vec<String>,
}

#[derive(Parser, Debug)]
#[command(
    about = "Renames a workspace, or with --to moves it to another host: copies its volumes, rebuilds it there and removes the old one (the source is kept with --to)"
)]
pub struct MoveParams {
    pub name: String,
    #[arg(
        required_unless_present = "to",
        help = "The new name; with --to it defaults to the current one"
    )]
    pub new_name: Option<String>,
    #[arg(
        long,
        help = "Moves the workspace to this host (see 'rooz remote'; both hosts must be connected). The workspace is left stopped on the source"
    )]
    pub to: Option<String>,
    #[arg(
        long,
        requires = "to",
        help = "Removes the source workspace after a successful move"
    )]
    pub remove_source: bool,
    #[arg(
        long,
        help = "Prints what would be copied and rebuilt, without changing anything"
    )]
    pub dry_run: bool,
    #[arg(
        long,
        help = "Consents to expanding the 'secrets' of the workspace config into the moved workspace"
    )]
    pub allow_secrets: Option<bool>,
}

#[derive(Parser, Debug)]
#[command(hide = true, about = "Plumbing used by 'rooz move --to'")]
pub struct InternalParams {
    #[command(subcommand)]
    pub command: InternalCommands,
}

#[derive(Subcommand, Debug)]
pub enum InternalCommands {
    #[command(about = "Checks this engine can receive a workspace; prints its platform")]
    Preflight { name: String },
    #[command(about = "Creates a volume and fills it from a tar stream on stdin")]
    ReceiveVolume {
        name: String,
        #[arg(long = "label")]
        labels: Vec<String>,
    },
}

#[derive(Parser, Debug)]
#[command(about = "Starts a workspace")]
pub struct StartParams {
    pub name: String,
}

#[derive(Parser, Debug)]
#[command(about = "Restarts a workspace's work container")]
pub struct RestartParams {
    pub name: String,
    #[arg(long, default_value = "false", help = "")]
    pub all_containers: Option<bool>,
}

#[derive(Parser, Debug)]
#[command(about = "Lists workspaces", alias = "ls")]
pub struct ListParams {
    #[arg(
        long,
        help = "Lists workspaces on all configured hosts that 'rooz remote' is connected to"
    )]
    pub all_hosts: bool,
    #[arg(long, help = "Prints JSON instead of a table")]
    pub json: bool,
}

#[derive(Parser, Debug)]
#[command(about = "Checks the engine connection, rooz's setup and the engine's headroom")]
pub struct DoctorParams {}

#[derive(Parser, Debug)]
#[command(about = "Manages the shared cache volumes")]
pub struct CacheParams {
    #[command(subcommand)]
    pub command: CacheCommands,
}

#[derive(Subcommand, Debug)]
pub enum CacheCommands {
    #[command(
        about = "Lists caches with size and the workspaces mounting them",
        alias = "list"
    )]
    Ls(CacheLsParams),
    #[command(about = "Removes caches by name or path (e.g. '~/.cargo'); refuses mounted ones")]
    Rm(CacheRmParams),
    #[command(about = "Removes all caches that no workspace mounts")]
    Prune(CachePruneParams),
}

#[derive(Parser, Debug)]
pub struct CacheLsParams {
    #[arg(long, help = "Includes other operators' caches (see ROOZ_CACHE_SCOPE)")]
    pub all_scopes: bool,
    #[arg(long, help = "Prints JSON instead of a table")]
    pub json: bool,
}

#[derive(Parser, Debug)]
pub struct CacheRmParams {
    #[arg(required = true)]
    pub names: Vec<String>,
}

#[derive(Parser, Debug)]
pub struct CachePruneParams {
    #[arg(long, help = "Prints what would be removed, without removing")]
    pub dry_run: bool,
}

#[derive(Parser, Debug)]
#[command(
    about = "Changes a setting of an existing workspace without rebuilding it",
    group(clap::ArgGroup::new("setting").required(true).multiple(true).args(["description", "tag"]))
)]
pub struct SetParams {
    pub name: String,
    #[arg(
        long,
        help = "The new description, shown by 'rooz list'; an empty one brings back the description the workspace was created with"
    )]
    pub description: Option<String>,
    #[arg(
        long,
        value_name = "KEY=VALUE",
        help = "A tag of the workspace, repeatable: its containers read it from /run/rooz/tags/<key> and new sessions get it as ROOZ_TAG_<KEY>; an empty value removes it. Not for secrets"
    )]
    pub tag: Vec<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Shows a workspace's containers, volumes, config origin, description and tags")]
pub struct StatusParams {
    pub name: String,
    #[arg(long, help = "Prints JSON instead of text")]
    pub json: bool,
}

#[derive(Parser, Debug)]
#[command(about = "Shows what sidecars' egress proxies let through and refused")]
pub struct EgressParams {
    #[command(subcommand)]
    pub command: EgressCommands,
}

#[derive(Subcommand, Debug)]
pub enum EgressCommands {
    #[command(about = "Summarises a workspace's egress proxy decisions by host")]
    Log(EgressLogParams),
}

#[derive(Parser, Debug)]
pub struct EgressLogParams {
    pub name: String,
    #[arg(
        short,
        long,
        help = "A sidecar with an egress policy, or its proxy; all of them by default"
    )]
    pub container: Option<String>,
    #[arg(long, help = "Only what was refused or let through only by learning")]
    pub denied: bool,
    #[arg(
        long,
        conflicts_with = "follow",
        help = "Prints the refused hosts as a policy to paste into the config"
    )]
    pub suggest: bool,
    #[arg(short, long, help = "Prints each decision as it happens")]
    pub follow: bool,
    #[arg(long, help = "Number of log lines from the end to read, e.g. 1000")]
    pub tail: Option<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Shows the logs of a workspace container")]
pub struct LogsParams {
    pub name: String,
    #[arg(short, long, help = "A sidecar name; the work container by default")]
    pub container: Option<String>,
    #[arg(short, long, help = "Keeps streaming new output")]
    pub follow: bool,
    #[arg(long, help = "Number of lines from the end, e.g. 100")]
    pub tail: Option<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Removes a workspace", alias = "rm")]
pub struct RemoveParams {
    #[arg(required_unless_present = "all")]
    pub name: Option<String>,
    #[arg(short, long, help = "Kill running containers")]
    pub force: bool,
    #[arg(short, long, conflicts_with = "name", help = "Remove all workspaces")]
    pub all: bool,
}

#[derive(Parser, Debug)]
#[command(about = "Stops a workspace")]
pub struct StopParams {
    #[arg(required_unless_present = "all")]
    pub name: Option<String>,
    #[arg(short, long, conflicts_with = "name")]
    pub all: bool,
}

#[derive(Parser, Debug, Clone, clap::ValueEnum)]
pub enum ConfigPart {
    Origin,
    Body,
    Runtime,
}

#[derive(Parser, Debug, Clone, clap::ValueEnum)]
pub enum ConfigFormat {
    Yaml,
}

#[derive(Parser, Debug)]
#[command(about = "Shows a workspace's configuration")]
pub struct ShowConfigParams {
    #[arg()]
    pub name: String,
    #[arg(long, short, value_enum, default_value = "body")]
    pub part: ConfigPart,
    #[arg(
        long,
        conflicts_with = "part",
        help = "Shows the merged settings (defaults, bases, config) and the layer each came from"
    )]
    pub resolved: bool,
}

#[derive(Parser, Debug)]
#[command(
    about = "Outputs the JSON Schema of the config file format, for editor completion and validation"
)]
pub struct SchemaConfigParams {}

#[derive(Parser, Debug)]
#[command(about = "Outputs a workspace configuration template")]
pub struct TemplateConfigParams {
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = ".",
        value_name = "DIR",
        help = "Looks for Cargo.toml, *.csproj/*.sln, package.json, go.mod and pyproject.toml/requirements.txt in DIR (default: the current directory) and fills in the image and caches"
    )]
    pub detect: Option<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Edits a local configuration file")]
pub struct EditConfigParams {
    pub config_path: String,
}

#[derive(Parser, Debug)]
#[command(
    about = "Encrypts the secrets of config files again for the current age identity",
    long_about = "Encrypts the secrets of config files again for the current age identity, after \
                  'rooz system init --force' replaced it. Only the secrets change; comments and \
                  layout stay. Secrets already on the current identity are left as they are, and \
                  no file is written unless all of them rekey."
)]
pub struct RekeyConfigParams {
    #[arg(
        long,
        value_name = "KEY_FILE",
        help = "The age identity the secrets are encrypted with now"
    )]
    pub from: String,
    #[arg(required = true, value_name = "CONFIG")]
    pub config_paths: Vec<String>,
}

#[derive(Parser, Debug)]
#[command(about = "Updates a workspace created from a config file")]
pub struct UpdateParams {
    #[arg()]
    pub name: String,
    #[command(flatten)]
    pub env: WorkEnvParams,
    #[arg(
        long,
        short,
        help = "If set allows to tweak the existing config and apply the edited version."
    )]
    pub tweak: bool,
    #[arg(
        long,
        conflicts_with = "tweak",
        help = "If set it removes the workspace volumes. WARNING: potential data loss ahead"
    )]
    pub purge: bool,
    #[arg(long, help = "If set it skips pulling new images")]
    pub no_pull: bool,
    #[arg(
        long,
        help = "Builds sidecar images again even when their install steps are unchanged; volumes are kept"
    )]
    pub rebuild: bool,
    #[arg(
        long,
        conflicts_with = "tweak",
        help = "Prints what the update would remove and create, without changing anything"
    )]
    pub dry_run: bool,
    #[arg(
        long,
        help = "Consents to expanding the 'secrets' of the workspace config into the updated workspace"
    )]
    pub allow_secrets: Option<bool>,
}

#[derive(Parser, Debug)]
#[command(about = "Attaches VS Code to a workspace (requires 'code' in $PATH)")]
pub struct CodeParams {
    #[arg()]
    pub name: String,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    New(NewParams),
    Enter(EnterParams),
    Exec(ExecParams),
    Code(CodeParams),
    Start(StartParams),
    Stop(StopParams),
    Restart(RestartParams),
    Remove(RemoveParams),
    Update(UpdateParams),
    Move(MoveParams),
    Internal(InternalParams),
    List(ListParams),
    Set(SetParams),
    Cache(CacheParams),
    Doctor(DoctorParams),
    Status(StatusParams),
    Logs(LogsParams),
    Egress(EgressParams),
    Config(Config),
    Tmp(TmpParams),
    Remote(RemoteParams),
    System(System),
}

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Cli {
    #[arg(
        short = 'H',
        long,
        global = true,
        env = "ROOZ_HOST",
        help = "Runs against a host from 'rooz remote ls' instead of DOCKER_HOST"
    )]
    pub host: Option<String>,
    #[arg(
        short,
        long,
        global = true,
        help = "Prints debug logging (RUST_LOG still applies when this is not set)"
    )]
    pub verbose: bool,
    #[command(subcommand)]
    pub command: Commands,
}
