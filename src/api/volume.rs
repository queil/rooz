use std::collections::{HashMap, HashSet};

use crate::config::config::{DataEntry, DataExt, DataValue, MountSource};
use crate::model::types::{
    ContentGenerator, DataEntryKey, DataEntryVolumeSpec, FileName, FileSpec, OneShotResult,
    TargetDir, TargetPath, UserFile, VolumeFilesSpec, VolumeName, VolumeSpec,
};
use crate::util::labels::{self, DATA_ROLE, SSH_KEY_ROLE, WORK_ROLE};
use crate::util::{id, sh, ssh};
use crate::{
    api::VolumeApi,
    constants,
    model::{
        types::{AnyError, VolumeResult},
        volume::{RoozVolume, VolumeFile},
    },
    util::labels::Labels,
};
use bollard::{
    errors::Error::DockerResponseServerError,
    models::{MountVolumeOptions, Volume},
    query_parameters::{ListVolumesOptions, RemoveVolumeOptions},
    service::Mount,
};
use bollard_stubs::models::MountType::VOLUME;
use bollard_stubs::models::VolumeCreateRequest;

// where the volume gets mounted inside the populate one-shot container
const POPULATE_DIR: &str = "/var/lib/rooz";
// outside the volume, so a file lands in it only through copy_files_script
const STAGE_DIR: &str = "rooz-stage";
const STAGE_SCRIPT: &str = "rooz-stage.sh";

// Where a file waits in the populate container. The tar is unpacked at '/' as root, and the
// copy script uses the same name below the volume: a name that is not a plain relative path
// would land outside both.
fn stage_path(file_name: &str) -> Result<String, AnyError> {
    crate::config::config::validate_data_key(file_name)?;
    Ok(format!("{}/{}", STAGE_DIR, file_name))
}

// A path a container left behind - a file, a symlink or a directory - is replaced, never written
// through, unless the file is to be kept and something is already there. `dirs`, below the root
// and parents first, are made when nothing is at their path, before the root is handed over: what
// the engine would make there for a nested mount point is then the owner's. A file kept as it was
// goes back to `owner` all the same, and a private one is closed to all but its owner.
fn copy_files_script(
    root_dir: &str,
    stage_dir: &str,
    files: &[(&str, bool, bool)],
    chown_uid: Option<i32>,
    owner: i32,
    dirs: &[String],
) -> String {
    let mut lines = vec!["set -e".to_string()];
    for dir in dirs {
        let d = sh::quote(&format!("{}/{}", root_dir, dir));
        // the engine makes it anyway: one that cannot be made here is no failure
        lines.push(format!(
            "[ -e {d} ] || [ -L {d} ] || mkdir {d} || true",
            d = d
        ));
    }
    if let Some(uid) = chown_uid {
        // a volume of files holds the files of containers of different owners, each its own
        // container's: only its root is handed over
        let recursive = if files.is_empty() { "-R " } else { "" };
        lines.push(format!(
            "chown {}{}:{} {}",
            recursive,
            uid,
            uid,
            sh::quote(root_dir)
        ));
    }
    for (name, keep_existing, private) in files {
        let src = sh::quote(&format!("{}/{}", stage_dir, name));
        let dest = sh::quote(&format!("{}/{}", root_dir, name));
        lines.push(if *keep_existing {
            format!(
                "[ -e {d} ] || [ -L {d} ] || cp -p {s} {d}",
                d = dest,
                s = src
            )
        } else {
            format!("rm -rf {d}\ncp -p {s} {d}", d = dest, s = src)
        });
        if *keep_existing {
            // a file store is shared by containers of different owners, and an older rooz handed
            // all of it to whichever was populated last
            lines.push(format!(
                "[ -L {d} ] || [ ! -f {d} ] || chown {o}:{o} {d}",
                d = dest,
                o = owner
            ));
        }
        if *private && *keep_existing {
            lines.push(format!(
                "[ -L {d} ] || [ ! -f {d} ] || chmod go-rwx {d}",
                d = dest
            ));
        }
    }
    lines.join("\n")
}

// A mount naming a 'data:' entry that does not exist is a configuration mistake - and the
// configuration can come from a remote source, so it must read as a refusal, not
// abort the process half way through creating the workspace.
fn unknown_data_key<'a>(
    key: &str,
    target: Option<&str>,
    defined: impl Iterator<Item = &'a str>,
) -> AnyError {
    let mut keys = defined.collect::<Vec<_>>();
    keys.sort();
    format!(
        "Mount{} refers to '{}', which is not defined under 'data:' in the workspace config. \
         Defined keys: {}",
        target.map(|t| format!(" '{}'", t)).unwrap_or_default(),
        key,
        if keys.is_empty() {
            "none".to_string()
        } else {
            keys.join(", ")
        }
    )
    .into()
}

// Volume names are derived from operator- and config-supplied strings, so different
// name grammars can collide (e.g. a data entry can spell out the global ssh-key
// volume's name). Reusing an existing volume is only safe when it is the same kind of
// volume, belonging to the same workspace, as the one we are about to create.
fn validate_reuse(spec: &VolumeSpec, existing: &HashMap<String, String>) -> Result<(), AnyError> {
    let expected: HashMap<String, String> = match spec.labels.clone() {
        Some(labels) => labels.into(),
        // no expectation recorded - nothing to check against
        None => return Ok(()),
    };

    let refuse = |reason: String| -> Result<(), AnyError> {
        Err(format!("Refusing to reuse volume '{}': {}", spec.name, reason).into())
    };

    if !existing.contains_key(labels::ROOZ) {
        return refuse("it was not created by rooz".to_string());
    }

    let (expected_ws, existing_ws) = (
        expected.get(labels::WORKSPACE_KEY),
        existing.get(labels::WORKSPACE_KEY),
    );
    if expected_ws != existing_ws {
        return refuse(format!(
            "workspace mismatch (existing: {}, expected: {})",
            describe(existing_ws),
            describe(expected_ws)
        ));
    }

    let (expected_role, existing_role) = (expected.get(labels::ROLE), existing.get(labels::ROLE));
    if expected_role != existing_role && !work_data_interchange(expected_role, existing_role) {
        return refuse(format!(
            "role mismatch (existing: {}, expected: {})",
            describe(existing_role),
            describe(expected_role)
        ));
    }

    Ok(())
}

// The implicit `work` data entry and the work volume are deliberately the same
// volume; which of the two roles it ends up labelled with depends on whether the
// workspace was created from a git repo. This is the only permitted role swap.
fn work_data_interchange(a: Option<&String>, b: Option<&String>) -> bool {
    let is_work_or_data =
        |r: Option<&String>| matches!(r.map(String::as_str), Some(WORK_ROLE) | Some(DATA_ROLE));
    is_work_or_data(a) && is_work_or_data(b)
}

fn describe(value: Option<&String>) -> String {
    value.map(|v| format!("'{}'", v)).unwrap_or("none".into())
}

impl<'a> VolumeApi<'a> {
    pub async fn get_all(&self, labels: &Labels) -> Result<Vec<Volume>, AnyError> {
        let list_options = ListVolumesOptions {
            filters: Some(labels.clone().into()),
        };

        Ok(self
            .client
            .list_volumes(Some(list_options))
            .await?
            .volumes
            .unwrap_or_default())
    }

    pub async fn get_single(&self, labels: &Labels) -> Result<Option<Volume>, AnyError> {
        match self.get_all(labels).await?.as_slice() {
            [] => Ok(None),
            [volume] => Ok(Some(volume.clone())),
            // labels are engine metadata anyone with engine access can write, so more than
            // one match is somebody else's doing - not a reason to abort with a panic
            volumes => Err(format!(
                "Expected one volume matching {:?}, found {}: {}. Remove the ones that are not \
                 rooz's and try again.",
                HashMap::<String, String>::from(labels.clone()),
                volumes.len(),
                volumes
                    .iter()
                    .map(|v| v.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into()),
        }
    }

    async fn create_volume(&self, options: VolumeCreateRequest) -> Result<VolumeResult, AnyError> {
        let name = options.name.clone().unwrap_or_default();
        match self.client.create_volume(options).await {
            Ok(v) => {
                log::debug!("Volume created: {:?}", v.name);
                Ok(VolumeResult::Created)
            }
            Err(e) => Err(format!(
                "Could not create volume '{}': {}. Check that the engine is running and has disk space.",
                name,
                engine_msg(&e)
            )
            .into()),
        }
    }

    // Copies the whole content of one volume into another that already exists, preserving owners,
    // modes and symlinks. Both are mounted in a short-lived root container on the same engine.
    pub async fn copy_volume(&self, from: &str, to: &str) -> Result<(), AnyError> {
        let mount = |name: &str, target: &str, read_only: bool| Mount {
            typ: Some(VOLUME),
            source: Some(name.to_string()),
            target: Some(target.to_string()),
            read_only: Some(read_only),
            ..Default::default()
        };
        self.container
            .one_shot(
                "move-copy",
                "cp -a /from/. /to/".to_string(),
                Some(vec![mount(from, "/from", true), mount(to, "/to", false)]),
                None,
                None,
            )
            .await
            .map_err(|e| format!("Copying volume '{}' to '{}' failed: {}", from, to, e).into())
    }

    pub async fn remove_volume(&self, name: &str, force: bool) -> Result<(), AnyError> {
        let options = RemoveVolumeOptions { force };
        // a one-shot container that has just exited is auto-removed asynchronously and still
        // holds its volumes for a moment; a 409 in that window passes on its own
        let mut attempt = 0;
        loop {
            match self.client.remove_volume(name, Some(options.clone())).await {
                Ok(_) => {
                    let force_display = if force { " (force)" } else { "" };
                    log::debug!("Volume removed: {} {}", name, force_display);
                    return Ok(());
                }
                Err(DockerResponseServerError {
                    status_code: 409, ..
                }) if attempt < 10 => {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                }
                Err(e) => {
                    return Err(format!(
                        "Could not remove volume '{}': {}. If a container still uses it, remove that first.",
                        name,
                        engine_msg(&e)
                    )
                    .into());
                }
            }
        }
    }

    // Whether the volume exists, refusing the same foreign volumes ensure_volume would - without
    // creating anything.
    pub async fn exists_for(&self, spec: &VolumeSpec) -> Result<bool, AnyError> {
        match self.client.inspect_volume(&spec.name).await {
            Ok(volume) => {
                validate_reuse(spec, &volume.labels)?;
                Ok(true)
            }
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    // Every container mounting the key needs 'rooz system init' to have run first: a mount
    // naming a missing volume makes the engine create it empty and unlabelled, and init then
    // refuses to reuse it.
    pub async fn require_ssh_key(&self) -> Result<(), AnyError> {
        let spec = VolumeSpec {
            name: ssh::VOLUME_NAME.to_string(),
            labels: Some(Labels::from(&[Labels::role(SSH_KEY_ROLE)])),
        };
        match self.client.inspect_volume(&spec.name).await {
            Ok(volume) => validate_reuse(&spec, &volume.labels).map_err(|e| {
                format!(
                    "{}. If a rooz run before 'rooz system init' left it behind, it is empty: \
                     remove it with 'docker volume rm {}' and run 'rooz system init'.",
                    e, spec.name
                )
                .into()
            }),
            Err(DockerResponseServerError {
                status_code: 404, ..
            }) => Err(
                "This engine has no rooz ssh key. Run 'rooz system init' against it first \
                       and register the printed public key with your git hosts."
                    .into(),
            ),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn ensure_volume(&self, spec: &VolumeSpec) -> Result<VolumeResult, AnyError> {
        match self.client.inspect_volume(&spec.name).await {
            Ok(volume) => {
                validate_reuse(spec, &volume.labels)?;
                log::debug!("Reusing an existing {} volume", spec.name);
                Ok(VolumeResult::AlreadyExists)
            }
            Err(DockerResponseServerError {
                status_code: 404,
                message: _,
            }) => {
                self.create_volume(VolumeCreateRequest {
                    name: Some(spec.name.to_string()),
                    labels: spec.labels.clone().map(|x| x.into()),
                    ..Default::default()
                })
                .await
            }
            Err(e) => Err(format!(
                "Could not inspect volume '{}': {}. Check that the engine is running.",
                spec.name,
                engine_msg(&e)
            )
            .into()),
        }
    }

    fn expand_home(path: String, home: Option<&str>) -> String {
        match (home, path.strip_prefix("~/")) {
            (Some(h), Some(rest)) => format!("{}/{}", h, rest),
            (Some(h), None) if path == "~" => h.to_string(),
            _ => path.clone(),
        }
    }

    pub fn mounts_with_sources(
        &self,
        volumes: &HashMap<DataEntryKey, DataEntryVolumeSpec>,
        mounts: &HashMap<String, String>,
        implicit_work: bool,
    ) -> Result<HashMap<TargetPath, DataEntryVolumeSpec>, AnyError> {
        let mut result = HashMap::new();

        let mut mount_entries: HashMap<String, String> = HashMap::new();
        mount_entries.extend(mounts.clone());

        if !mounts.values().any(|key| key == "work") && implicit_work {
            mount_entries.insert("/work".to_string(), "work".to_string());
        }

        for (target, source_key) in mount_entries {
            if !volumes.contains_key(&DataEntryKey(source_key.to_string())) {
                return Err(unknown_data_key(
                    &source_key,
                    Some(&target),
                    volumes.keys().map(|k| k.as_str()),
                ));
            }

            result.insert(
                TargetPath(target.clone()),
                volumes[&DataEntryKey(source_key)].clone(),
            );
        }
        Ok(result)
    }
    fn data_volume_spec(workspace_key: &str, data_entry_name: &str) -> VolumeSpec {
        VolumeSpec {
            name: Self::volume_name(workspace_key, data_entry_name),
            labels: Some(Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::role(DATA_ROLE),
            ])),
        }
    }

    fn volume_name(workspace_key: &str, data_entry_name: &str) -> String {
        format!(
            "rooz_{}_{}",
            id::sanitize(workspace_key),
            id::sanitize(data_entry_name)
        )
    }

    pub fn create_volume_specs(
        workspace_key: &str,
        data: &HashMap<String, DataValue>,
        mounts: &HashMap<(String, String), MountSource>,
        implicit_work: bool,
    ) -> Result<HashMap<DataEntryKey, DataEntryVolumeSpec>, AnyError> {
        let data = &mounts
            .iter()
            .map(|((container, target_path), v)| match v {
                MountSource::DataEntryReference(data_key) => match data.get(data_key.as_str()) {
                    Some(value) => Ok((data_key.as_str().to_string(), value.clone())),
                    None => Err(unknown_data_key(
                        data_key.as_str(),
                        Some(target_path),
                        data.keys().map(|k| k.as_str()),
                    )),
                },
                MountSource::InlineDataValue(data_value) => {
                    Ok((v.resolve_key(container, target_path), data_value.to_owned()))
                }
                // expanded into its files when the config was loaded
                MountSource::InlineDir(d) => Err(format!(
                    "mount '{}': dir '{}' was not expanded into its files",
                    target_path, d.dir
                )
                .into()),
            })
            .collect::<Result<HashMap<String, DataValue>, AnyError>>()?;

        let mut data_entries = vec![];
        data_entries.extend_from_slice(data.clone().into_entries().as_slice());

        if !data.contains_key("work") && implicit_work {
            data_entries.push(DataEntry::Dir {
                name: "work".to_string(),
            });
        }

        let ref_mounts = mounts
            .iter()
            .filter_map(|((container_name, _), v)| match v {
                MountSource::DataEntryReference(data_key) => Some((data_key, container_name)),
                MountSource::InlineDataValue(_) | MountSource::InlineDir(_) => None,
            })
            .fold(
                HashMap::<&DataEntryKey, HashSet<&String>>::new(),
                |mut acc, (data_key, container_name)| {
                    acc.entry(data_key).or_default().insert(container_name);
                    acc
                },
            )
            .keys()
            .map(|data_key| {
                (
                    *data_key,
                    Self::data_volume_spec(workspace_key, data_key.as_str()),
                )
            })
            .collect::<HashMap<_, _>>();

        Ok(data_entries
            .iter()
            .map(|d| match d {
                DataEntry::Dir { name } => (
                    DataEntryKey(name.to_string()),
                    DataEntryVolumeSpec {
                        data: d.clone(),
                        volume: Self::data_volume_spec(workspace_key, name),
                    },
                ),
                DataEntry::File { name, .. } => {
                    let volume_spec = ref_mounts
                        .get(&DataEntryKey(name.to_string()))
                        .cloned()
                        .unwrap_or(Self::data_volume_spec(workspace_key, "inline"));

                    (
                        DataEntryKey(name.to_string()),
                        DataEntryVolumeSpec {
                            data: d.clone(),
                            volume: volume_spec,
                        },
                    )
                }
            })
            .collect::<HashMap<_, _>>())
    }

    pub fn real_mounts(
        mounts: HashMap<TargetPath, DataEntryVolumeSpec>,
        home_dir: Option<&str>,
    ) -> HashMap<TargetDir, VolumeFilesSpec> {
        mounts
            .iter()
            .map(|(target, source_entry)| {
                let expanded_target = Self::expand_home(target.as_str().to_string(), home_dir);
                let (real_target, maybe_file) = match source_entry.data.clone() {
                    DataEntry::File {
                        generator,
                        executable,
                        once,
                        private,
                        ..
                    } => (
                        expanded_target.clone(),
                        Some(FileSpec {
                            file_name: FileName(source_entry.data.clone().name()),
                            user_file: UserFile(expanded_target),
                            generator,
                            executable,
                            once,
                            private,
                        }),
                    ),
                    _ => (expanded_target, None),
                };
                (
                    TargetDir(real_target),
                    VolumeName(source_entry.volume.name.to_string()),
                    maybe_file,
                )
            })
            .fold(
                HashMap::new(),
                |mut acc, (target_dir, volume_name, maybe_file)| {
                    acc.entry(target_dir)
                        .or_insert_with(|| VolumeFilesSpec {
                            volume_name,
                            files: Vec::new(),
                        })
                        .files
                        .extend(maybe_file);
                    acc
                },
            )
    }
    // The files of `more` added to those of `spec`, both bound for the same volume. A file name
    // both have is the same data entry, so it is written once.
    pub fn merge_files(mut spec: VolumeFilesSpec, more: VolumeFilesSpec) -> VolumeFilesSpec {
        debug_assert_eq!(spec.volume_name.as_str(), more.volume_name.as_str());
        for f in more.files {
            if !spec
                .files
                .iter()
                .any(|g| g.file_name.as_str() == f.file_name.as_str())
            {
                spec.files.push(f);
            }
        }
        spec
    }

    // One spec per volume, so each volume is populated by one container rather than one per file
    pub fn by_volume(specs: impl IntoIterator<Item = VolumeFilesSpec>) -> Vec<VolumeFilesSpec> {
        let mut merged = std::collections::BTreeMap::<String, VolumeFilesSpec>::new();
        for spec in specs {
            let name = spec.volume_name.as_str().to_string();
            let spec = match merged.remove(&name) {
                Some(have) => Self::merge_files(have, spec),
                None => spec,
            };
            merged.insert(name, spec);
        }
        merged.into_values().collect()
    }

    pub async fn ensure_volumes(
        &self,
        data_entries: &HashMap<DataEntryKey, DataEntryVolumeSpec>,
    ) -> Result<HashMap<VolumeName, VolumeResult>, AnyError> {
        let mut result = HashMap::new();
        for (k, v) in data_entries
            .values()
            .map(|v| (v.volume.name.clone(), v.volume.clone()))
            .collect::<HashMap<_, _>>()
        {
            let volume_result = self.ensure_volume(&v).await?;
            result.insert(VolumeName(k), volume_result);
        }
        Ok(result)
    }

    // Writes the volume's files from the config. A missing file is always written; with `rewrite`
    // (an update) every file but a `once` one replaces what is there. `chown_root` hands the whole
    // volume to `uid`, for a volume that was just created. `dirs` are the directories below the
    // volume's root that hold the mount points of other mounts nested in it.
    pub async fn populate_volume(
        &self,
        volume_file: VolumeFilesSpec,
        uid: Option<i32>,
        chown_root: bool,
        rewrite: bool,
        dirs: &[String],
    ) -> Result<(), AnyError> {
        let populate_target = TargetDir(POPULATE_DIR.to_string());
        self.ensure_files(
            POPULATE_DIR,
            &volume_file.clone(),
            Self::populate_mount(&populate_target, &volume_file),
            uid,
            chown_root,
            rewrite,
            dirs,
        )
        .await
    }

    pub fn mount(target: &TargetDir, source: &VolumeFilesSpec) -> Mount {
        debug_assert!(
            source.files.len() <= 1,
            "user-container mount expects 0 or 1 file per target; got {} for {}",
            source.files.len(),
            target.as_str()
        );

        let subpath = source
            .files
            .first()
            .map(|f| f.file_name.as_str().to_string());

        Mount {
            target: Some(target.as_str().to_string()),
            source: Some(source.volume_name.as_str().to_string()),
            typ: Some(VOLUME),
            read_only: Some(false),
            volume_options: subpath.map(|sp| MountVolumeOptions {
                subpath: Some(sp),
                ..Default::default()
            }),
            ..Mount::default()
        }
    }

    pub fn populate_mount(target: &TargetDir, source: &VolumeFilesSpec) -> Mount {
        Mount {
            target: Some(target.as_str().to_string()),
            source: Some(source.volume_name.as_str().to_string()),
            typ: Some(VOLUME),
            read_only: Some(false),
            ..Mount::default()
        }
    }

    pub async fn mounts(
        &self,
        real_mounts: &HashMap<TargetDir, VolumeFilesSpec>,
    ) -> Result<Vec<Mount>, AnyError> {
        let mut mount_entries = HashMap::new();
        mount_entries.extend(real_mounts.clone());

        let mounts = mount_entries
            .into_iter()
            .map(|(target, source)| Self::mount(&target, &source))
            .map(|v| (v.target.clone().unwrap().to_string(), v.clone()))
            .collect::<HashMap<_, _>>() //dedupe entries to avoid duplicate mounts
            .into_values()
            .collect::<Vec<_>>();

        Ok(mounts)
    }

    pub async fn ensure_mounts(
        &self,
        volumes: &Vec<RoozVolume>,
        tilde_replacement: Option<&str>,
    ) -> Result<Vec<Mount>, AnyError> {
        let mut mounts = vec![];
        for v in volumes {
            log::debug!("Process volume: {:?}", v);
            self.ensure_volume(&v.to_spec()).await?;
            mounts.push(v.to_mount(tilde_replacement));
        }
        Ok(mounts)
    }

    pub async fn write_files(
        &self,
        volume: &RoozVolume,
        files: &[VolumeFile],
        uid: Option<i32>,
    ) -> Result<(), AnyError> {
        let spec = volume.to_spec();
        self.ensure_volume(&spec).await?;
        self.populate(&spec.name, &volume.path, files, volume.to_mount(None), uid)
            .await
    }

    // Makes `files` the whole content of a volume no container writes to: the names are plain
    // file names, and nothing of a file reaches a command line.
    pub async fn replace_files(
        &self,
        volume_name: &str,
        files: &[VolumeFile],
    ) -> Result<(), AnyError> {
        let staged = files
            .iter()
            .map(|f| {
                Ok(VolumeFile {
                    path: stage_path(&f.path)?,
                    ..f.clone()
                })
            })
            .collect::<Result<Vec<_>, AnyError>>()?;
        let mut script = format!("set -e\nrm -rf {}/*", POPULATE_DIR);
        if !staged.is_empty() {
            script.push_str(&format!("\ncp -p /{}/* {}/", STAGE_DIR, POPULATE_DIR));
        }
        self.container
            .one_shot_upload(
                &format!("populate volume: {}", volume_name),
                vec![Mount {
                    typ: Some(VOLUME),
                    source: Some(volume_name.to_string()),
                    target: Some(POPULATE_DIR.to_string()),
                    read_only: Some(false),
                    ..Default::default()
                }],
                "/",
                if staged.is_empty() {
                    None
                } else {
                    Some(Self::files_tar(&staged, None)?)
                },
                Some(script),
            )
            .await
    }

    fn files_tar(files: &[VolumeFile], uid: Option<i32>) -> Result<Vec<u8>, AnyError> {
        let mut builder = tar::Builder::new(Vec::new());
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())?;
        for f in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(f.content.len() as u64);
            header.set_mode(match (f.executable, f.private) {
                (true, true) => 0o700,
                (true, false) => 0o755,
                (false, true) => 0o600,
                (false, false) => 0o644,
            });
            header.set_mtime(mtime);
            let uid = uid.unwrap_or(constants::ROOT_UID_INT) as u64;
            header.set_uid(uid);
            header.set_gid(uid);
            builder.append_data(&mut header, &f.path, f.content.as_bytes())?;
        }
        Ok(builder.into_inner()?)
    }

    async fn populate(
        &self,
        volume_name: &str,
        root_dir: &str,
        files: &[VolumeFile],
        mount: Mount,
        uid: Option<i32>,
    ) -> Result<(), AnyError> {
        let tar = if files.is_empty() {
            None
        } else {
            Some(Self::files_tar(files, uid)?)
        };

        // the tar carries file ownership already but the volume root dir
        // still needs chowning so the workspace user can write to it
        let chown = match uid {
            Some(uid) if uid != constants::ROOT_UID_INT => {
                Some(format!("chown -R {}:{} {}", uid, uid, sh::quote(root_dir)))
            }
            _ => None,
        };

        if tar.is_none() && chown.is_none() {
            return Ok(());
        }

        self.container
            .one_shot_upload(
                &format!("populate volume: {}", volume_name),
                vec![mount],
                root_dir,
                tar,
                chown,
            )
            .await
    }

    async fn ensure_files(
        &self,
        root_dir: &str,
        spec: &VolumeFilesSpec,
        mount: Mount,
        uid: Option<i32>,
        chown_root: bool,
        rewrite: bool,
        dirs: &[String],
    ) -> Result<(), AnyError> {
        let mut tar_files = Vec::new();
        for f in &spec.files {
            let content = match &f.generator {
                ContentGenerator::Inline(content) => content.to_string(),
                ContentGenerator::Script { script, image } => {
                    match self
                        .container
                        .one_shot_output(
                            &format!("generate file: {}", f.user_file.as_str()),
                            script.to_string(),
                            None,
                            None,
                            image.as_deref(),
                        )
                        .await
                    {
                        Ok(OneShotResult { data }) => data,
                        Err(e) => {
                            return Err(format!(
                                "Failed generating file: {}\n{}",
                                f.user_file.as_str(),
                                e
                            )
                            .into());
                        }
                    }
                }
            };

            tar_files.push(VolumeFile {
                private: f.private,
                path: stage_path(f.file_name.as_str())?,
                // IMPORTANT: never trim content so YAML multi-line strings are respected and can
                // control whitespace and most importantly EOLs
                content,
                executable: f.executable,
            });
        }

        let chown_uid = match uid {
            Some(uid) if chown_root && uid != constants::ROOT_UID_INT => Some(uid),
            _ => None,
        };
        if tar_files.is_empty() && chown_uid.is_none() && dirs.is_empty() {
            return Ok(());
        }
        let files = spec
            .files
            .iter()
            .map(|f| (f.file_name.as_str(), f.once || !rewrite, f.private))
            .collect::<Vec<_>>();
        // the script goes with the files: with a line per file it can outgrow a command argument
        tar_files.push(VolumeFile::new(
            STAGE_SCRIPT,
            &copy_files_script(
                root_dir,
                &format!("/{}", STAGE_DIR),
                &files,
                chown_uid,
                uid.unwrap_or(constants::ROOT_UID_INT),
                dirs,
            ),
        ));

        self.container
            .one_shot_upload(
                &format!("populate volume: {}", spec.volume_name.as_str()),
                vec![mount],
                "/",
                Some(Self::files_tar(&tar_files, uid)?),
                Some(format!("sh /{}", STAGE_SCRIPT)),
            )
            .await
    }
}

fn engine_msg(e: &bollard::errors::Error) -> String {
    match e {
        DockerResponseServerError {
            status_code,
            message,
        } => format!("{} (engine code {})", message.replace('"', ""), status_code),
        e => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use crate::api::VolumeApi;
    use crate::config::config::{DataEntry, DataValue, MountSource};
    use crate::model::types::{
        ContentGenerator, DataEntryKey, DataEntryVolumeSpec, FileName, FileSpec, TargetDir,
        TargetPath, UserFile, VolumeFilesSpec, VolumeName, VolumeSpec,
    };
    use crate::model::volume::VolumeFile;
    use std::collections::HashMap;

    use crate::api::volume::validate_reuse;
    use crate::util::labels::{
        CACHE_ROLE, DATA_ROLE, Labels, SSH_KEY_ROLE, WORK_ROLE, WORKSPACE_CONFIG_ROLE,
    };

    fn spec(name: &str, labels: &[(&str, &str)]) -> VolumeSpec {
        VolumeSpec {
            name: name.to_string(),
            labels: Some(Labels::from(labels)),
        }
    }

    fn existing(labels: &[(&str, &str)]) -> HashMap<String, String> {
        Labels::from(labels).into()
    }

    #[test]
    fn reuse_allowed_for_matching_workspace_and_role() {
        let s = spec(
            "rooz_ws_mydir",
            &[Labels::workspace("ws"), Labels::role(DATA_ROLE)],
        );
        let v = existing(&[Labels::workspace("ws"), Labels::role(DATA_ROLE)]);
        assert!(validate_reuse(&s, &v).is_ok());
    }

    #[test]
    fn reuse_allowed_for_shared_cache() {
        let s = spec("rooz_cache_---cargo", &[Labels::role(CACHE_ROLE)]);
        let v = existing(&[Labels::role(CACHE_ROLE)]);
        assert!(validate_reuse(&s, &v).is_ok());
    }

    #[test]
    fn data_entry_cannot_alias_the_global_ssh_key_volume() {
        // workspace `ssh` + data key `key-vol` spells out `rooz_ssh-key`
        let s = spec(
            "rooz_ssh-key",
            &[Labels::workspace("ssh"), Labels::role(DATA_ROLE)],
        );
        let v = existing(&[Labels::role(SSH_KEY_ROLE)]);
        let err = validate_reuse(&s, &v).unwrap_err().to_string();
        assert!(err.contains("rooz_ssh-key"), "{}", err);
        assert!(err.contains("mismatch"), "{}", err);
    }

    #[test]
    fn data_entry_cannot_alias_a_workspace_config_volume() {
        let s = spec(
            "rooz_victim_workspace-config",
            &[Labels::workspace("victim"), Labels::role(DATA_ROLE)],
        );
        let v = existing(&[
            Labels::workspace("victim"),
            Labels::role(WORKSPACE_CONFIG_ROLE),
        ]);
        let err = validate_reuse(&s, &v).unwrap_err().to_string();
        assert!(err.contains("role mismatch"), "{}", err);
    }

    #[test]
    fn another_workspaces_volume_is_refused() {
        let s = spec(
            "rooz_victim_work",
            &[Labels::workspace("attacker"), Labels::role(DATA_ROLE)],
        );
        let v = existing(&[Labels::workspace("victim"), Labels::role(WORK_ROLE)]);
        let err = validate_reuse(&s, &v).unwrap_err().to_string();
        assert!(err.contains("workspace mismatch"), "{}", err);
    }

    #[test]
    fn implicit_work_entry_may_reuse_the_work_role_volume() {
        // the git-clone path creates it as `work`, create_volume_specs expects `data`
        let s = spec(
            "rooz_ws_work",
            &[Labels::workspace("ws"), Labels::role(DATA_ROLE)],
        );
        let v = existing(&[Labels::workspace("ws"), Labels::role(WORK_ROLE)]);
        assert!(validate_reuse(&s, &v).is_ok());
        let s = spec(
            "rooz_ws_work",
            &[Labels::workspace("ws"), Labels::role(WORK_ROLE)],
        );
        let v = existing(&[Labels::workspace("ws"), Labels::role(DATA_ROLE)]);
        assert!(validate_reuse(&s, &v).is_ok());
    }

    #[test]
    fn foreign_volume_is_refused() {
        let s = spec(
            "rooz_ws_mydir",
            &[Labels::workspace("ws"), Labels::role(DATA_ROLE)],
        );
        let err = validate_reuse(&s, &HashMap::new()).unwrap_err().to_string();
        assert!(err.contains("not created by rooz"), "{}", err);
    }

    #[test]
    fn unlabelled_spec_skips_validation() {
        let s = VolumeSpec {
            name: "rooz_ws_work".to_string(),
            labels: None,
        };
        assert!(validate_reuse(&s, &HashMap::new()).is_ok());
    }

    fn dir() -> DataValue {
        DataValue::Dir {}
    }

    fn inline(content: &str) -> DataValue {
        DataValue::InlineContent {
            content: content.to_string(),
            executable: None,
            once: None,
            private: None,
        }
    }

    #[test]
    fn a_mount_naming_an_undefined_data_key_is_refused() {
        let mut mounts = HashMap::new();
        mounts.insert(
            ("work".to_string(), "/work".to_string()),
            MountSource::DataEntryReference(DataEntryKey("does-not-exist".to_string())),
        );

        let err = match VolumeApi::create_volume_specs("ws", &HashMap::new(), &mounts, false) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("an undefined data key must not create volume specs"),
        };
        assert!(err.contains("does-not-exist"), "key not named: {}", err);
        assert!(err.contains("/work"), "mount not named: {}", err);
    }

    #[test]
    fn implicit_work_added_when_no_mounts() {
        let specs =
            VolumeApi::create_volume_specs("ws", &HashMap::new(), &HashMap::new(), true).unwrap();
        assert_eq!(specs.len(), 1);
        let work = specs.get(&DataEntryKey("work".to_string())).unwrap();
        assert_eq!(work.volume.name, "rooz_ws_work");
    }

    #[test]
    fn no_implicit_work_empty_result() {
        let specs =
            VolumeApi::create_volume_specs("ws", &HashMap::new(), &HashMap::new(), false).unwrap();
        assert!(specs.is_empty());
    }

    #[test]
    fn dir_entry_via_reference_mount() {
        let mut data = HashMap::new();
        data.insert("mydir".to_string(), dir());

        let mut mounts = HashMap::new();
        mounts.insert(
            ("work".to_string(), "/mydir".to_string()),
            MountSource::DataEntryReference(DataEntryKey("mydir".to_string())),
        );

        let specs = VolumeApi::create_volume_specs("ws", &data, &mounts, false).unwrap();
        let entry = specs.get(&DataEntryKey("mydir".to_string())).unwrap();
        assert_eq!(entry.volume.name, "rooz_ws_mydir");
    }

    #[test]
    fn inline_file_mount_gets_inline_fallback_volume() {
        let mut mounts = HashMap::new();
        mounts.insert(
            ("work".to_string(), "/config".to_string()),
            MountSource::InlineDataValue(inline("hello")),
        );

        let specs = VolumeApi::create_volume_specs("ws", &HashMap::new(), &mounts, false).unwrap();
        // key = sanitize("/config") = "-config"
        let entry = specs.get(&DataEntryKey("-config".to_string())).unwrap();
        assert_eq!(entry.volume.name, "rooz_ws_inline");
    }

    #[test]
    fn multiple_inline_files_share_inline_volume() {
        let mut mounts = HashMap::new();
        mounts.insert(
            ("work".to_string(), "/file-a".to_string()),
            MountSource::InlineDataValue(inline("aaa")),
        );
        mounts.insert(
            ("work".to_string(), "/file-b".to_string()),
            MountSource::InlineDataValue(inline("bbb")),
        );

        let specs = VolumeApi::create_volume_specs("ws", &HashMap::new(), &mounts, false).unwrap();
        assert_eq!(specs.len(), 2);
        let a = specs.get(&DataEntryKey("-file-a".to_string())).unwrap();
        let b = specs.get(&DataEntryKey("-file-b".to_string())).unwrap();
        assert_eq!(a.volume.name, "rooz_ws_inline");
        assert_eq!(b.volume.name, "rooz_ws_inline");
    }

    #[test]
    fn real_mounts_dir_has_no_files() {
        let mut mounts = HashMap::new();
        mounts.insert(
            TargetPath("/work".to_string()),
            DataEntryVolumeSpec {
                data: DataEntry::Dir {
                    name: "work".to_string(),
                },
                volume: VolumeSpec {
                    name: "rooz_ws_work".to_string(),
                    labels: None,
                },
            },
        );

        let real = VolumeApi::real_mounts(mounts, None);
        let entry = real.get(&TargetDir("/work".to_string())).unwrap();
        assert_eq!(entry.volume_name.as_str(), "rooz_ws_work");
        assert!(entry.files.is_empty());
    }

    #[test]
    fn real_mounts_file_has_file_name_and_user_path() {
        let mut mounts = HashMap::new();
        mounts.insert(
            TargetPath("~/.myconfig".to_string()),
            DataEntryVolumeSpec {
                data: DataEntry::File {
                    name: "myconfig".to_string(),
                    generator: ContentGenerator::Inline("content".to_string()),
                    executable: false,
                    once: false,
                    private: false,
                },
                volume: VolumeSpec {
                    name: "rooz_ws_inline".to_string(),
                    labels: None,
                },
            },
        );

        let real = VolumeApi::real_mounts(mounts, Some("/home/user"));
        let entry = real
            .get(&TargetDir("/home/user/.myconfig".to_string()))
            .unwrap();
        assert_eq!(entry.volume_name.as_str(), "rooz_ws_inline");
        assert_eq!(entry.files.len(), 1);
        let f = &entry.files[0];
        assert_eq!(f.user_file.as_str(), "/home/user/.myconfig");
        assert_eq!(f.file_name.as_str(), "myconfig");
    }

    #[test]
    fn real_mounts_no_home_keeps_tilde() {
        let mut mounts = HashMap::new();
        mounts.insert(
            TargetPath("~/.myconfig".to_string()),
            DataEntryVolumeSpec {
                data: DataEntry::File {
                    name: "myconfig".to_string(),
                    generator: ContentGenerator::Inline("content".to_string()),
                    executable: false,
                    once: false,
                    private: false,
                },
                volume: VolumeSpec {
                    name: "rooz_ws_inline".to_string(),
                    labels: None,
                },
            },
        );

        let real = VolumeApi::real_mounts(mounts, None);
        assert!(
            real.contains_key(&TargetDir("~/.myconfig".to_string())),
            "without a home dir the tilde must be left as-is"
        );
    }

    #[test]
    fn real_mounts_same_volume_distinct_targets() {
        let spec = |name: &str| DataEntryVolumeSpec {
            data: DataEntry::File {
                name: name.to_string(),
                generator: ContentGenerator::Inline("content".to_string()),
                executable: false,
                once: false,
                private: false,
            },
            volume: VolumeSpec {
                name: "rooz_ws_inline".to_string(),
                labels: None,
            },
        };
        let mut mounts = HashMap::new();
        mounts.insert(TargetPath("/etc/file-a".to_string()), spec("file-a"));
        mounts.insert(TargetPath("/etc/file-b".to_string()), spec("file-b"));

        let real = VolumeApi::real_mounts(mounts, None);
        assert_eq!(real.len(), 2);
        for entry in real.values() {
            assert_eq!(entry.volume_name.as_str(), "rooz_ws_inline");
            assert_eq!(entry.files.len(), 1);
        }
    }

    #[test]
    fn spec_carries_generator_and_executable() {
        let mut data = HashMap::new();
        data.insert(
            "gen".to_string(),
            DataValue::GeneratedContent {
                generate: "echo hi".to_string(),
                image: Some("alpine:latest".to_string()),
                executable: Some(true),
                once: None,
                private: None,
            },
        );

        let mut mounts = HashMap::new();
        mounts.insert(
            ("work".to_string(), "/gen".to_string()),
            MountSource::DataEntryReference(DataEntryKey("gen".to_string())),
        );

        let specs = VolumeApi::create_volume_specs("ws", &data, &mounts, false).unwrap();
        let entry = specs.get(&DataEntryKey("gen".to_string())).unwrap();
        match &entry.data {
            DataEntry::File {
                generator: ContentGenerator::Script { script, image },
                executable,
                ..
            } => {
                assert_eq!(script, "echo hi");
                assert_eq!(image.as_deref(), Some("alpine:latest"));
                assert!(executable);
            }
            other => panic!("expected a script-generated file entry, got {:?}", other),
        }
    }

    #[test]
    fn once_is_parsed_and_defaults_to_false() {
        for (yaml, once) in [
            ("content: ''\nonce: true", true),
            ("generate: echo hi\nonce: true", true),
            ("content: x", false),
        ] {
            let value: DataValue = serde_yaml::from_str(yaml).unwrap();
            match value.into_entry("f".to_string()) {
                DataEntry::File { once: parsed, .. } => assert_eq!(parsed, once, "{}", yaml),
                other => panic!("expected a file entry, got {:?}", other),
            }
        }
    }

    #[test]
    fn copy_script_replaces_files_but_keeps_once_files() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("rooz-copy-{}", std::process::id()));
        let (stage, root) = (base.join("stage"), base.join("root"));
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        for name in ["cfg", "link", "kept", "fresh", "key"] {
            std::fs::write(stage.join(name), "from-config").unwrap();
        }
        std::fs::write(root.join("cfg"), "old").unwrap();
        std::fs::write(base.join("outside"), "untouched").unwrap();
        std::os::unix::fs::symlink(base.join("outside"), root.join("link")).unwrap();
        std::fs::write(root.join("kept"), "written-by-container").unwrap();
        // a private file an older rooz wrote open to all
        std::fs::write(root.join("key"), "old-key").unwrap();
        std::fs::set_permissions(root.join("key"), PermissionsExt::from_mode(0o644)).unwrap();
        // handing a file to another owner takes root: the calls are recorded instead
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("chown"),
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\n",
                base.join("chowns").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(bin.join("chown"), PermissionsExt::from_mode(0o755)).unwrap();

        let script = super::copy_files_script(
            root.to_str().unwrap(),
            stage.to_str().unwrap(),
            &[
                ("cfg", false, false),
                ("link", false, false),
                ("kept", true, false),
                ("fresh", true, false),
                ("key", true, true),
            ],
            None,
            4242,
            &[],
        );
        let status = std::process::Command::new("sh")
            .args(["-c", &script])
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .status()
            .unwrap();
        let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();
        let results = (
            read(&root.join("cfg")),
            read(&root.join("link")),
            root.join("link").is_symlink(),
            read(&base.join("outside")),
            read(&root.join("kept")),
            read(&root.join("fresh")),
            read(&root.join("key")),
            std::fs::metadata(root.join("key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
        );
        let chowns = read(&base.join("chowns"));
        std::fs::remove_dir_all(&base).unwrap();

        assert!(status.success());
        // a file kept as it was goes back to its owner; a replaced one comes with its owner
        let r = root.display();
        assert_eq!(
            chowns,
            format!(
                "4242:4242 {r}/kept\n4242:4242 {r}/fresh\n4242:4242 {r}/key\n",
                r = r
            )
        );
        assert_eq!(
            results,
            (
                "from-config".to_string(),
                "from-config".to_string(),
                false,
                "untouched".to_string(),
                "written-by-container".to_string(),
                "from-config".to_string(),
                "old-key".to_string(),
                0o600,
            )
        );
    }

    #[test]
    fn mount_with_file_sets_subpath() {
        let spec = VolumeFilesSpec {
            volume_name: VolumeName("rooz_ws_inline".to_string()),
            files: vec![FileSpec {
                file_name: FileName("myconfig".to_string()),
                user_file: UserFile("/home/user/.myconfig".to_string()),
                generator: ContentGenerator::Inline("x".to_string()),
                executable: false,
                once: false,
                private: false,
            }],
        };
        let target = TargetDir("/home/user/.myconfig".to_string());

        let m = VolumeApi::mount(&target, &spec);
        assert_eq!(m.target.as_deref(), Some("/home/user/.myconfig"));
        assert_eq!(m.source.as_deref(), Some("rooz_ws_inline"));
        let subpath = m.volume_options.expect("volume options expected").subpath;
        assert_eq!(subpath.as_deref(), Some("myconfig"));
    }

    #[test]
    fn a_file_is_staged_only_below_the_stage_dir() {
        assert_eq!(super::stage_path("notes").unwrap(), "rooz-stage/notes");
        assert_eq!(super::stage_path("_svc_-x").unwrap(), "rooz-stage/_svc_-x");
        for bad in ["", "/etc/x", "..", "a/../../etc/x", "a//b", "./a", "a\\b"] {
            assert!(super::stage_path(bad).is_err(), "{}", bad);
        }
    }

    #[test]
    fn files_for_one_volume_are_populated_together() {
        let spec = |volume: &str, files: &[&str]| VolumeFilesSpec {
            volume_name: VolumeName(volume.to_string()),
            files: files
                .iter()
                .map(|f| FileSpec {
                    file_name: FileName(f.to_string()),
                    user_file: UserFile(format!("/home/user/{}", f)),
                    generator: ContentGenerator::Inline(f.to_string()),
                    executable: false,
                    once: false,
                    private: false,
                })
                .collect(),
        };
        let merged = VolumeApi::by_volume([
            spec("inline", &["a"]),
            spec("data", &[]),
            spec("inline", &["b"]),
            spec("inline", &["a"]),
        ]);
        let got = merged
            .iter()
            .map(|s| {
                (
                    s.volume_name.as_str(),
                    s.files
                        .iter()
                        .map(|f| f.file_name.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(got, vec![("data", vec![]), ("inline", vec!["a", "b"])]);
    }

    #[test]
    fn mount_without_files_has_no_subpath() {
        let spec = VolumeFilesSpec {
            volume_name: VolumeName("rooz_ws_work".to_string()),
            files: vec![],
        };
        let target = TargetDir("/work".to_string());

        let m = VolumeApi::mount(&target, &spec);
        assert!(m.volume_options.is_none());
    }

    fn untar(bytes: &[u8]) -> Vec<(String, u32, u64, u64, String)> {
        use std::io::Read;
        let mut archive = tar::Archive::new(bytes);
        archive
            .entries()
            .unwrap()
            .map(|e| {
                let mut e = e.unwrap();
                let path = e.path().unwrap().to_string_lossy().into_owned();
                let header = e.header();
                let (mode, uid, gid) = (
                    header.mode().unwrap(),
                    header.uid().unwrap(),
                    header.gid().unwrap(),
                );
                let mut content = String::new();
                e.read_to_string(&mut content).unwrap();
                (path, mode, uid, gid, content)
            })
            .collect()
    }

    #[test]
    fn files_tar_roundtrip() {
        let files = vec![
            VolumeFile {
                path: "plain.data".to_string(),
                content: "line1\n\nline3\n".to_string(),
                executable: false,
                private: false,
            },
            VolumeFile {
                path: "script.data".to_string(),
                content: "#!/bin/sh\necho hi\n".to_string(),
                executable: true,
                private: false,
            },
        ];

        let bytes = VolumeApi::files_tar(&files, Some(1000)).unwrap();
        let entries = untar(&bytes);

        assert_eq!(entries.len(), 2);
        let (path, mode, uid, gid, content) = &entries[0];
        assert_eq!(path, "plain.data");
        assert_eq!(*mode, 0o644);
        assert_eq!((*uid, *gid), (1000, 1000));
        assert_eq!(content, "line1\n\nline3\n");

        let (path, mode, _, _, content) = &entries[1];
        assert_eq!(path, "script.data");
        assert_eq!(*mode, 0o755);
        assert_eq!(content, "#!/bin/sh\necho hi\n");
    }

    #[test]
    fn private_files_are_owner_only() {
        let files = vec![VolumeFile::new_private("runtime.config", "env: {}")];
        let bytes = VolumeApi::files_tar(&files, None).unwrap();
        let (path, mode, _, _, _) = &untar(&bytes)[0];
        assert_eq!(path, "runtime.config");
        assert_eq!(*mode, 0o600);
        let script = VolumeFile {
            executable: true,
            ..VolumeFile::new_private("run.sh", "")
        };
        let bytes = VolumeApi::files_tar(&[script], None).unwrap();
        assert_eq!(untar(&bytes)[0].1, 0o700);
    }

    #[test]
    fn files_tar_defaults_to_root_ownership() {
        let files = vec![VolumeFile {
            path: "cfg".to_string(),
            content: "x".to_string(),
            executable: false,
            private: false,
        }];

        let bytes = VolumeApi::files_tar(&files, None).unwrap();
        let (_, _, uid, gid, _) = &untar(&bytes)[0];
        assert_eq!((*uid, *gid), (0, 0));
    }

    #[test]
    fn populate_mount_mounts_volume_root() {
        let spec = VolumeFilesSpec {
            volume_name: VolumeName("rooz_ws_inline".to_string()),
            files: vec![FileSpec {
                file_name: FileName("myconfig".to_string()),
                user_file: UserFile("/home/user/.myconfig".to_string()),
                generator: ContentGenerator::Inline("x".to_string()),
                executable: false,
                once: false,
                private: false,
            }],
        };
        let target = TargetDir("/var/lib/rooz".to_string());

        let m = VolumeApi::populate_mount(&target, &spec);
        assert_eq!(m.target.as_deref(), Some("/var/lib/rooz"));
        assert!(m.volume_options.is_none());
    }
}
