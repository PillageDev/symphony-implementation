use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    agent::AppServer,
    config::{Config, GitHubRepository, Hooks},
    delivery::{self, Delivery},
    process::{ProcessGroup, random_id},
    session_log::{Diagnostics, Phase, Source, StderrCapture, WorkspaceFailure, WorkspaceStep},
    workspace::{Workspace, WorkspaceIssue, WorkspaceSettings},
};

const VERSION: u8 = 1;
const MAX_FRAME: usize = 1024 * 1024;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(12);

pub struct RemoteWorker {
    destination: String,
    port: u16,
    executable: String,
    root: PathBuf,
    ssh_files: SshFiles,
}

struct SshFiles {
    directory: PathBuf,
}

impl Drop for SshFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    version: u8,
    root: PathBuf,
    hooks: Hooks,
    secret_env: Vec<String>,
    operation: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Operation {
    Open {
        issue: WorkspaceIssue,
        app_server: AppServer,
    },
    Remove {
        issue: WorkspaceIssue,
    },
    Deliver {
        issue: WorkspaceIssue,
        repository: GitHubRepository,
        title: String,
    },
    List,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Reply {
    Ready {
        cwd: String,
        git_dir: PathBuf,
    },
    Removed,
    Delivery {
        outcome: Delivery,
    },
    Workspaces {
        issue_ids: Vec<String>,
    },
    Failed {
        stage: Stage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<WorkspaceFailure>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Protocol,
    Workspace,
    Launch,
    Cleanup,
    List,
}

impl Reply {
    fn failed(stage: Stage) -> Self {
        Self::Failed {
            stage,
            workspace: None,
        }
    }

    fn workspace_failed(settings: &WorkspaceSettings, error: &anyhow::Error) -> Self {
        Self::Failed {
            stage: Stage::Workspace,
            workspace: settings
                .diagnostics
                .as_ref()
                .map(|log| log.workspace_failure(error)),
        }
    }
}

impl Stage {
    fn message(&self) -> &'static str {
        match self {
            Self::Protocol => {
                "remote worker rejected the protocol or workspace settings; check the installed version"
            }
            Self::Workspace => "remote worker could not prepare the worktree or run its setup hook",
            Self::Launch => "remote worker could not start Codex; check its installation and PATH",
            Self::Cleanup => "remote worker could not remove the workspace",
            Self::List => "remote worker could not list workspaces",
        }
    }
}

struct Channel {
    child: ProcessGroup,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Option<StderrCapture>,
}

pub struct WorkerStream {
    pub child: ProcessGroup,
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
    pub cwd: String,
    pub git_dir: PathBuf,
    pub stderr: Option<StderrCapture>,
}

impl RemoteWorker {
    pub fn from_env() -> Result<Option<Self>> {
        let Some(destination) = setting("SYMPHONY_REMOTE_SSH")? else {
            return Ok(None);
        };
        ensure!(
            valid_destination(&destination),
            "SYMPHONY_REMOTE_SSH must be user@host"
        );
        let port = setting("SYMPHONY_REMOTE_SSH_PORT")?.map_or(Ok(22), |value| {
            value
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .context("SYMPHONY_REMOTE_SSH_PORT must be between 1 and 65535")
        })?;
        let root = PathBuf::from(required("SYMPHONY_REMOTE_WORKSPACE_ROOT")?);
        ensure!(
            valid_root(&root),
            "SYMPHONY_REMOTE_WORKSPACE_ROOT must be an absolute directory"
        );
        let executable = setting("SYMPHONY_REMOTE_EXECUTABLE")?
            .unwrap_or_else(|| "/usr/local/bin/symphony".to_string());
        ensure!(
            valid_root(Path::new(&executable))
                && executable
                    .bytes()
                    .all(|byte| { byte.is_ascii_alphanumeric() || b"/._-".contains(&byte) }),
            "SYMPHONY_REMOTE_EXECUTABLE must be an absolute, shell-safe path"
        );
        let key = required("SYMPHONY_REMOTE_SSH_KEY")?;
        let hosts = required("SYMPHONY_REMOTE_SSH_KNOWN_HOSTS")?;
        let ssh_files = SshFiles::new(&key, &hosts)?;
        Ok(Some(Self {
            destination,
            port,
            executable,
            root,
            ssh_files,
        }))
    }

    pub async fn open(
        &self,
        config: &Config,
        mut issue: WorkspaceIssue,
        app_server: AppServer,
        cancel: &CancellationToken,
        diagnostics: &Diagnostics,
    ) -> Result<WorkerStream> {
        if issue.repository.is_none()
            && !config
                .tracker
                .secret_env
                .iter()
                .any(|name| name == "SYMPHONY_REPOSITORY")
        {
            issue.repository = setting("SYMPHONY_REPOSITORY")?
                .as_deref()
                .and_then(github_repository);
        }
        ensure!(
            issue.repository.is_some(),
            "remote worktrees need a GitHub repository route or SYMPHONY_REPOSITORY"
        );
        let deadline = self.deadline(config, 3);
        let operation = Operation::Open { issue, app_server };
        let (mut channel, ready) = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("remote session cancelled while connecting"),
            result = timeout(deadline, self.request(config, operation, true, Some(diagnostics))) => {
                result.context("remote worker timed out preparing a worktree")??
            }
        };
        let Reply::Ready { cwd, git_dir } = ready else {
            bail!("unexpected remote session reply")
        };
        ensure!(
            valid_root(Path::new(&cwd))
                && valid_root(&git_dir)
                && !cwd.chars().any(char::is_control),
            "remote worker returned invalid workspace paths"
        );
        Ok(WorkerStream {
            child: channel.child,
            stdin: channel
                .stdin
                .take()
                .context("remote worker stdin is unavailable")?,
            stdout: channel.stdout,
            cwd,
            git_dir,
            stderr: channel.stderr,
        })
    }

    pub async fn list(&self, config: &Config) -> Result<Vec<String>> {
        match self
            .oneshot(config, Operation::List, CONNECTION_TIMEOUT)
            .await?
        {
            Reply::Workspaces { issue_ids } => Ok(issue_ids),
            _ => bail!("unexpected remote workspace list reply"),
        }
    }

    pub async fn remove(&self, config: &Config, issue: WorkspaceIssue) -> Result<()> {
        match self
            .oneshot(
                config,
                Operation::Remove { issue },
                self.deadline(config, 1),
            )
            .await?
        {
            Reply::Removed => Ok(()),
            _ => bail!("unexpected remote cleanup reply"),
        }
    }

    pub async fn deliver(
        &self,
        config: &Config,
        mut issue: WorkspaceIssue,
        repository: GitHubRepository,
        title: String,
    ) -> Result<Delivery> {
        issue.repository = Some(repository.clone());
        match self
            .oneshot(
                config,
                Operation::Deliver {
                    issue,
                    repository,
                    title,
                },
                Duration::from_secs(150),
            )
            .await?
        {
            Reply::Delivery { outcome } => Ok(outcome),
            _ => bail!("unexpected worker delivery reply"),
        }
    }

    fn deadline(&self, config: &Config, hooks: u32) -> Duration {
        CONNECTION_TIMEOUT
            .saturating_add(Duration::from_millis(config.hooks.timeout_ms).saturating_mul(hooks))
    }

    async fn oneshot(
        &self,
        config: &Config,
        operation: Operation,
        deadline: Duration,
    ) -> Result<Reply> {
        timeout(deadline, async {
            let (mut channel, reply) = self.request(config, operation, false, None).await?;
            ensure!(
                channel.child.wait().await?.success(),
                "remote worker did not exit cleanly"
            );
            Ok(reply)
        })
        .await
        .context("remote workspace operation timed out")?
    }

    async fn request(
        &self,
        config: &Config,
        operation: Operation,
        keep_open: bool,
        diagnostics: Option<&Diagnostics>,
    ) -> Result<(Channel, Reply)> {
        let mut channel = self.connect(diagnostics)?;
        let request = Request {
            version: VERSION,
            root: self.root.clone(),
            hooks: config.hooks.clone(),
            secret_env: config.tracker.secret_env.clone(),
            operation,
        };
        let exchange = async {
            let stdin = channel.stdin.as_mut().context("remote worker stdin is unavailable")?;
            write_frame(stdin, &request).await.context("could not send remote workspace request")?;
            if !keep_open {
                drop(channel.stdin.take());
            }
            let reply = read_frame(&mut channel.stdout).await
                .context("no valid SSH worker response; check connectivity, SSH key, pinned host key, and worker installation")?;
            if let Reply::Failed { stage, workspace } = reply {
                if let Some(log) = diagnostics {
                    match stage {
                        Stage::Workspace => {
                            log.remote_phase_hint(Phase::Workspace);
                            if let Some(failure) = workspace {
                                log.record_workspace_failure(failure);
                            } else {
                                log.legacy_workspace_failure();
                            }
                        }
                        Stage::Launch => log.remote_phase_hint(Phase::Startup),
                        _ => {}
                    }
                }
                bail!(stage.message());
            }
            Ok(reply)
        }.await;
        if exchange.is_err()
            && let Some(diagnostics) = diagnostics
        {
            if let Ok(Ok(status)) = timeout(Duration::from_millis(200), channel.child.wait()).await
                && !status.success()
            {
                diagnostics.exit(Source::Ssh, status);
            }
            if let Some(stderr) = channel.stderr.take() {
                stderr.finish().await;
            }
        }
        Ok((channel, exchange?))
    }

    fn connect(&self, diagnostics: Option<&Diagnostics>) -> Result<Channel> {
        let mut command = Command::new("ssh");
        command.env_clear();
        if let Some(path) = env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
            .args([
                "-F",
                "/dev/null",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "IdentityAgent=none",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=2",
                "-o",
            ])
            .arg(format!(
                "UserKnownHostsFile={:?}",
                self.ssh_files.directory.join("known_hosts")
            ))
            .arg("-i")
            .arg(self.ssh_files.directory.join("identity"))
            .args([
                "-p",
                &self.port.to_string(),
                "--",
                &self.destination,
                &self.executable,
                "worker-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if diagnostics.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = ProcessGroup::spawn(&mut command).context("could not start SSH client")?;
        let stderr = diagnostics.and_then(|log| log.capture(child.stderr.take(), Source::Ssh));
        let stdin = child.stdin.take();
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .context("remote worker stdout is unavailable")?,
        );
        Ok(Channel {
            child,
            stdin,
            stdout,
            stderr,
        })
    }
}

impl SshFiles {
    fn new(key: &str, hosts: &str) -> Result<Self> {
        let directory = env::temp_dir().join(format!("symphony-ssh-{}", random_id()?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .context("could not create SSH credential directory")?;
        let files = Self { directory };
        for (name, content) in [("identity", key), ("known_hosts", hosts)] {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(files.directory.join(name))
                .context("could not create SSH credential file")?;
            writeln!(file, "{content}").context("could not write SSH credential file")?;
        }
        Ok(files)
    }
}

pub async fn serve() -> Result<()> {
    let mut stdin = BufReader::new(io::stdin());
    let mut stdout = io::stdout();
    let request: Request = match timeout(CONNECTION_TIMEOUT, read_frame(&mut stdin)).await {
        Ok(Ok(request)) => request,
        _ => {
            return write_frame(&mut stdout, &Reply::failed(Stage::Protocol)).await;
        }
    };
    if request.version != VERSION || !valid_root(&request.root) || request.hooks.timeout_ms == 0 {
        return write_frame(&mut stdout, &Reply::failed(Stage::Protocol)).await;
    }
    let mut secret_env = request.secret_env;
    secret_env.extend(["LINEAR_API_KEY".into(), "LINEAR_API_KEY_FILE".into()]);
    let mut settings = WorkspaceSettings {
        root: request.root,
        hooks: request.hooks,
        secret_env,
        worktrees: true,
        diagnostics: None,
    };
    match request.operation {
        Operation::List => {
            let reply = match Workspace::routed_issue_ids(&settings) {
                Ok(issue_ids) => Reply::Workspaces { issue_ids },
                Err(_) => Reply::failed(Stage::List),
            };
            write_frame(&mut stdout, &reply).await
        }
        Operation::Remove { issue } => {
            let reply = if Workspace::remove(&settings, &issue).await.is_ok() {
                Reply::Removed
            } else {
                Reply::failed(Stage::Cleanup)
            };
            write_frame(&mut stdout, &reply).await
        }
        Operation::Deliver {
            issue,
            repository,
            title,
        } => {
            let outcome = delivery::deliver(&settings, &issue, &repository, &title).await;
            write_frame(&mut stdout, &Reply::Delivery { outcome }).await
        }
        Operation::Open { issue, app_server } => {
            settings.diagnostics = Some(Diagnostics::remote());
            serve_session(stdin, stdout, &settings, &issue, &app_server).await
        }
    }
}

async fn serve_session(
    mut stdin: BufReader<io::Stdin>,
    mut stdout: io::Stdout,
    settings: &WorkspaceSettings,
    issue: &WorkspaceIssue,
    app_server: &AppServer,
) -> Result<()> {
    if issue.repository.is_none() || issue.id.is_empty() || issue.identifier.is_empty() {
        return write_frame(&mut stdout, &Reply::failed(Stage::Protocol)).await;
    }
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let signals = tokio::spawn(async move {
        tokio::select! { _ = term.recv() => {}, _ = hangup.recv() => {} }
        signal.cancel();
    });
    let result = async {
        // The controller sends no app-server data until it receives Ready. An early
        // EOF therefore cancels any checkout or setup still in progress.
        if let Some(log) = &settings.diagnostics {
            log.phase(Phase::Workspace);
        }
        let prepared = tokio::select! {
            biased;
            _ = stdin.fill_buf() => { cancel.cancel(); return Ok(()) }
            result = Workspace::prepare(settings, issue, &cancel) => result,
        };
        let workspace = match prepared {
            Ok(workspace) => workspace,
            Err(error) => {
                return write_frame(&mut stdout, &Reply::workspace_failed(settings, &error)).await;
            }
        };
        let result = run_app_server(
            &mut stdin,
            &mut stdout,
            settings,
            &workspace,
            app_server,
            &cancel,
        )
        .await;
        workspace.after_run(settings).await;
        result
    }
    .await;
    signals.abort();
    result
}

async fn run_app_server(
    stdin: &mut BufReader<io::Stdin>,
    stdout: &mut io::Stdout,
    settings: &WorkspaceSettings,
    workspace: &Workspace,
    app_server: &AppServer,
    cancel: &CancellationToken,
) -> Result<()> {
    let diagnostics = settings.diagnostics.as_ref();
    if let Some(log) = diagnostics {
        log.phase(Phase::BeforeRun);
    }
    let setup = tokio::select! {
        biased;
        _ = stdin.fill_buf() => { cancel.cancel(); return Ok(()) }
        result = workspace.before_run(settings, cancel) => result,
    };
    let paths = setup.and_then(|()| {
        if let Some(log) = diagnostics {
            log.workspace_step(WorkspaceStep::AppServerPaths);
        }
        let path = workspace.validated_path()?;
        let cwd = path
            .to_str()
            .context("remote worktree path must be UTF-8")?
            .to_owned();
        let git_dir = workspace
            .worktree_git_dir()?
            .context("missing worktree Git directory")?
            .to_path_buf();
        Ok((cwd, path, git_dir, workspace.temp_directory()?))
    });
    let (cwd, path, git_dir, temp) = match paths {
        Ok(paths) => paths,
        Err(error) => return write_frame(stdout, &Reply::workspace_failed(settings, &error)).await,
    };
    if cancel.is_cancelled() {
        return Ok(());
    }
    if let Some(log) = diagnostics {
        log.phase(Phase::Startup);
    }
    let Ok(mut child) = app_server.spawn(&path, &temp, &settings.secret_env) else {
        return write_frame(stdout, &Reply::failed(Stage::Launch)).await;
    };
    let stderr = diagnostics.and_then(|log| log.capture(child.stderr.take(), Source::Codex));
    let mut child_in = child.stdin.take().context("Codex stdin is unavailable")?;
    let mut child_out = child.stdout.take().context("Codex stdout is unavailable")?;
    write_frame(stdout, &Reply::Ready { cwd, git_dir }).await?;
    let output_closed = tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        _ = io::copy(stdin, &mut child_in) => false,
        result = io::copy(&mut child_out, stdout) => result.is_ok(),
    };
    drop(child_in);
    if output_closed
        && let Ok(Ok(status)) = timeout(Duration::from_millis(150), child.wait()).await
        && !status.success()
        && let Some(log) = diagnostics
    {
        log.exit(Source::Codex, status);
    }
    child.terminate();
    let _ = timeout(Duration::from_secs(3), child.wait()).await;
    if let Some(stderr) = stderr {
        stderr.finish().await;
    }
    Ok(())
}

fn github_repository(value: &str) -> Option<GitHubRepository> {
    GitHubRepository::from_reference(value)
}

fn setting(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(value.trim().to_owned())),
        Ok(_) | Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("{name} must be valid UTF-8"),
    }
}

fn required(name: &str) -> Result<String> {
    setting(name)?.with_context(|| format!("{name} is required for remote workers"))
}

fn valid_destination(value: &str) -> bool {
    let Some((user, host)) = value.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !host.is_empty()
        && !host.starts_with('-')
        && (host.parse::<std::net::IpAddr>().is_ok()
            || host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte)))
}

fn valid_root(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

async fn read_frame<T: DeserializeOwned>(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<T> {
    let mut line = Vec::new();
    reader
        .take(MAX_FRAME as u64 + 1)
        .read_until(b'\n', &mut line)
        .await?;
    ensure!(
        line.len() <= MAX_FRAME && line.ends_with(b"\n"),
        "invalid SSH worker control frame"
    );
    serde_json::from_slice(&line).map_err(|_| anyhow::anyhow!("invalid SSH worker control JSON"))
}

async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), data: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(data).context("could not encode SSH worker control frame")?;
    ensure!(
        line.len() < MAX_FRAME,
        "SSH worker control frame is too large"
    );
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn ssh_target_and_repository_settings_reject_unsafe_values() {
        assert!(valid_destination("symphony@dev.example.test"));
        assert!(valid_destination("symphony@2001:db8::1"));
        for target in ["-o@host", "symphony@-host", "symphony@host command", "host"] {
            assert!(!valid_destination(target));
        }
        assert!(!valid_root(Path::new("/")));
        assert!(!valid_root(Path::new("/home/workspaces/../outside")));
        assert!(github_repository("https://github.com/owner/repo.git").is_some());
        assert!(github_repository("https://secret@github.com/owner/repo.git").is_none());
    }

    #[test]
    fn ssh_credentials_are_private_and_removed_on_drop() {
        let files = SshFiles::new("test fixture identity", "test fixture host key").unwrap();
        let directory = files.directory.clone();
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o077,
            0
        );
        for name in ["identity", "known_hosts"] {
            assert_eq!(
                fs::metadata(directory.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }
        drop(files);
        assert!(!directory.exists());
    }

    #[tokio::test]
    async fn control_frame_keeps_following_codex_bytes_buffered() {
        let mut bytes = br#"{"type":"ready","cwd":"/worker/issue","git_dir":"/worker/+git"}
{"id":1,"result":{}}
"#
        .as_slice();
        let reply: Reply = read_frame(&mut bytes).await.unwrap();
        assert!(matches!(reply, Reply::Ready { .. }));
        assert_eq!(bytes, b"{\"id\":1,\"result\":{}}\n");
    }
}
