use std::{
    io::stdout,
    process::{Command, Stdio},
    time::Duration,
};

use bollard_stubs::models::ContainerSummaryStateEnum;
use tokio::time::sleep;

use crossterm::{
    execute,
    terminal::{Clear, ClearType},
};

use crate::{
    api::{
        WorkspaceApi,
        exec::{ExecExit, HUNG_UP},
    },
    config::{config::ConfigType, runtime::RuntimeConfig},
    constants::{self},
    model::types::AnyError,
    util::{id::random_suffix, labels::Labels},
};

fn is_gone(e: &AnyError) -> bool {
    matches!(
        e.downcast_ref::<bollard::errors::Error>(),
        Some(bollard::errors::Error::DockerResponseServerError {
            status_code: 404,
            ..
        })
    )
}

fn gone(workspace_key: &str, container_name: &str) -> AnyError {
    format!(
        "Container '{}' of workspace '{}' no longer exists: it was removed or recreated. Enter the workspace again.",
        container_name, workspace_key
    )
    .into()
}

impl<'a> WorkspaceApi<'a> {
    pub async fn attach_vscode(
        &self,
        workspace_key: &str,
        docker_host: Option<&str>,
    ) -> Result<(), AnyError> {
        self.start(workspace_key).await?;
        let hex = format!(r#"{{"containerName":"{}"}}"#, workspace_key)
            .as_bytes()
            .iter()
            .map(|&b| format!("{:02x}", b))
            .collect::<Vec<String>>()
            .join("");
        let mut command = Command::new("code");
        if let Some(docker_host) = docker_host {
            command.env("DOCKER_HOST", docker_host);
        }
        command.arg("--folder-uri");
        command.arg(format!("vscode-remote://attached-container+{}/work", hex));
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());
        match command.spawn() {
            Ok(_) => Ok(()),
            Err(e) => Err(Box::new(e)),
        }
    }

    // Runs one command in a workspace container and returns its exit code.
    pub async fn exec(
        &self,
        workspace_key: &str,
        working_dir: Option<&str>,
        container_name: Option<&str>,
        root: bool,
        cmd: Vec<&str>,
    ) -> Result<i64, AnyError> {
        let container_name = container_name.unwrap_or(constants::DEFAULT_CONTAINER_NAME);
        let container = self
            .api
            .container
            .get_single(&Labels::from(&[
                Labels::workspace(workspace_key),
                Labels::container(container_name),
            ]))
            .await?
            .ok_or(format!(
                "Container '{}' of workspace '{}' not found. Check 'rooz list'.",
                container_name, workspace_key
            ))?;
        let container_id = container.id.as_deref().unwrap();

        let was_running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
        self.api.container.start(container_id).await?;
        if !was_running {
            self.refresh_forwarder(workspace_key, container_name)
                .await?;
        }
        if !root && container_name == constants::DEFAULT_CONTAINER_NAME {
            self.api.exec.ensure_user(container_id).await?;
        }

        let tags = self.tag_env(workspace_key).await.unwrap_or_else(|e| {
            log::debug!("{}", e);
            vec![]
        });
        self.api
            .exec
            .passthrough(
                container_id,
                working_dir,
                root.then_some(constants::ROOT_USER),
                cmd,
                &tags,
            )
            .await
    }

    pub async fn enter(
        &self,
        workspace_key: &str,
        working_dir: Option<&str>,
        shell: Option<Vec<&str>>,
        container_name: Option<&str>,
        root: bool,
        chown: bool,
    ) -> Result<String, AnyError> {
        let container_name = container_name.unwrap_or(constants::DEFAULT_CONTAINER_NAME);
        let enter_labels = Labels::from(&[
            Labels::workspace(workspace_key),
            Labels::container(container_name),
        ]);

        let container = self
            .api
            .container
            .get_single(&enter_labels)
            .await?
            .ok_or(format!("Workspace not found: {}", workspace_key))?;

        let config = RuntimeConfig::from_string(
            self.config
                .read(workspace_key, &ConfigType::Runtime)
                .await?,
        )?;

        let is_work_container = container_name == constants::DEFAULT_CONTAINER_NAME;

        let mut shell_value = if is_work_container {
            config.shell.clone()
        } else {
            config
                .sidecars
                .get(container_name)
                .and_then(|s| s.shell.clone())
                .unwrap_or(vec!["sh".to_string()])
        };

        if let Some(shell) = shell {
            shell_value = shell.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        }

        let container_id = container.id.as_deref().unwrap();

        let user = if root {
            Some(constants::ROOT_USER)
        } else {
            None
        };
        let others = self.start_containers(workspace_key, |c| c != Some(container_name), false);
        let session = async {
            let mut dropped: Vec<String> = Vec::new();
            let mut reconnecting = false;
            // the loop here is needed for auto-reconnecting the session
            loop {
                execute!(stdout(), Clear(ClearType::All))?;
                let started = async {
                    self.start_containers(workspace_key, |c| c == Some(container_name), true)
                        .await?;
                    match self
                        .api
                        .container
                        .running_since(container_id)
                        .await
                        .map_err(AnyError::from)
                    {
                        Ok(since) => Ok(Ok(since)),
                        Err(e) if is_gone(&e) => Ok(Err(gone(workspace_key, container_name))),
                        Err(e) => Err(e),
                    }
                };
                let since = match started.await {
                    Ok(Ok(since)) => since,
                    Ok(Err(gone)) => return Err(gone),
                    Err(e) => {
                        log::debug!("{}", e);
                        eprintln!("Rooz is reconnecting to {}", workspace_key);
                        sleep(Duration::from_millis(2_000)).await;
                        continue;
                    }
                };

                if !dropped.is_empty() {
                    match self.api.exec.hang_up(container_id, user, &dropped).await {
                        Ok(_) => dropped.clear(),
                        Err(e) => log::debug!("Could not hang up dropped sessions: {}", e),
                    }
                }

                let prepared = async {
                    if !root {
                        if is_work_container {
                            // only for work containers: sidecars have a readonly rootfs so it would fail
                            self.api.exec.ensure_user(container_id).await?;
                            let targets = config
                                .real_mounts
                                .keys()
                                .map(|t| t.as_str().to_string())
                                .collect::<Vec<_>>();
                            self.api
                                .exec
                                .own_mount_parents(
                                    container_id,
                                    &config.uid,
                                    &format!("/home/{}", config.user),
                                    &targets,
                                )
                                .await?;
                        }

                        if chown {
                            let real_mounts = if is_work_container {
                                &config.real_mounts
                            } else {
                                &config
                                    .sidecars
                                    .get(container_name)
                                    .ok_or(format!(
                                        "Container '{}' is not configured",
                                        container_name
                                    ))?
                                    .real_mounts
                            };

                            let chown_uid = if is_work_container {
                                config.uid
                            } else {
                                match config.sidecars.get(container_name).and_then(|s| s.uid) {
                                    Some(uid) => uid,
                                    None => self.api.exec.default_uid(container_id).await?,
                                }
                            };

                            for target in real_mounts.keys() {
                                self.api
                                    .exec
                                    .chown(container_id, &chown_uid, target.as_str())
                                    .await?;
                            }
                        }
                    }
                    Ok::<(), AnyError>(())
                };
                if let Err(e) = prepared.await {
                    if !reconnecting {
                        return Err(e);
                    }
                    log::debug!("{}", e);
                    eprintln!("Rooz is reconnecting to {}", workspace_key);
                    sleep(Duration::from_millis(2_000)).await;
                    continue;
                }

                let session = random_suffix("session");
                let tags = self.tag_env(workspace_key).await.unwrap_or_else(|e| {
                    log::debug!("{}", e);
                    vec![]
                });
                let ended = self
                    .api
                    .exec
                    .tty(
                        "work",
                        container_id,
                        working_dir,
                        user,
                        Some(shell_value.iter().map(|v| v.as_str()).collect::<Vec<_>>()),
                        Some(&session),
                        &tags,
                    )
                    .await;
                let code = match &ended {
                    Ok(code) => Some(*code),
                    Err(e) => e.downcast_ref::<ExecExit>().map(|e| e.0),
                };
                let exited = code.is_some();
                let signalled = code.is_some_and(|c| c >= 128);
                let mut stopped = false;
                if exited && code != Some(HUNG_UP) {
                    for _ in 0..10 {
                        stopped = match self
                            .api
                            .container
                            .running_since(container_id)
                            .await
                            .map_err(AnyError::from)
                        {
                            Ok(None) => true,
                            Ok(now) => since.is_some() && now != since,
                            Err(e) if is_gone(&e) => {
                                return Err(gone(workspace_key, container_name));
                            }
                            Err(_) => false,
                        };
                        if stopped || !signalled {
                            break;
                        }
                        sleep(Duration::from_millis(100)).await;
                    }
                }
                log::debug!(
                    "Session {} ended: exit code {:?}, container stopped: {}, error: {:?}",
                    session,
                    code,
                    stopped,
                    ended.as_ref().err().map(|e| e.to_string())
                );
                match ended {
                    Ok(_) if !stopped => break,
                    Err(e) if exited && !(stopped && reconnecting) => return Err(e),
                    Ok(_) => {
                        eprintln!("Rooz is reconnecting to {}", workspace_key);
                        sleep(Duration::from_millis(2_000)).await;
                    }
                    Err(e) => {
                        log::debug!("{}", e);
                        if !exited {
                            dropped.push(session);
                        }
                        sleep(Duration::from_millis(2_000)).await;
                    }
                };
                reconnecting = true;
            }
            Ok::<(), AnyError>(())
        };
        let (others, session) = futures::join!(others, session);
        if let Err(e) = others {
            eprintln!(
                "WARN: could not start the workspace's other containers: {}",
                e
            );
        }
        session?;
        Ok(container_id.to_string())
    }
}
