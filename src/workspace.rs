use crate::{
    config::{Config, GitHubRepository},
    process::{ProcessGroup, shell, sync_directory},
    tracker::Issue,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const LOCK_DIRECTORY: &str = "+symphony-locks";
const REPOSITORY_DIRECTORY: &str = "+symphony-repositories";
const CLONE_REPOSITORY: &str = r#"
set -eu
GIT_TERMINAL_PROMPT=0 git -c protocol.allow=never -c protocol.https.allow=always \
  -c http.followRedirects=false clone -- "$SYMPHONY_REPOSITORY" .
printf '%s\n' '/.symphony-tmp/' >> .git/info/exclude
"#;

pub struct Workspace {
    pub path: PathBuf,
    root: PathBuf,
    issue_id: String,
    identifier: String,
    repository: Option<GitHubRepository>,
    _lease: Arc<File>,
}

impl Workspace {
    pub async fn prepare(
        config: &Config,
        issue: &Issue,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        ensure!(!cancel.is_cancelled(), "workspace_cancelled");
        let base =
            open_root(&config.workspace.root, true)?.context("workspace root was not created")?;
        let issue_key = workspace_key(&issue.identifier);
        let lease_key = if issue.repository.is_some() {
            repository_lease_key(&issue.id)
        } else {
            issue_key.clone()
        };
        let lease = Arc::new(workspace_lease(&base, &lease_key)?);
        let (root, key) = match &issue.repository {
            Some(repository) => (
                routed_root(&base, &issue.id, true)?.context("repository area was not created")?,
                repository.directory(),
            ),
            None => (base, issue_key),
        };
        let path = root.join(&key);
        let marker = pending_marker(&root, &key)?;
        let incomplete = match fs::symlink_metadata(&marker) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_file() && metadata.uid() == effective_user(),
                    "unsafe workspace initialization marker"
                );
                if path.exists() {
                    safe_directory(&path).context("cannot recover unsafe workspace directory")?;
                    fs::remove_dir_all(&path).context("cannot reset incomplete workspace")?;
                }
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(error).context("cannot inspect workspace initialization marker");
            }
        };
        let created = incomplete
            || match fs::symlink_metadata(&path) {
                Ok(_) => false,
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => return Err(error).context("cannot inspect issue workspace"),
            };
        if created {
            if !incomplete {
                File::options()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&marker)?
                    .sync_all()?;
                sync_parent(&marker)?;
            }
            DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .context("cannot create issue workspace")?;
            sync_parent(&path)?;
        }
        let workspace = Self {
            path,
            root,
            issue_id: issue.id.clone(),
            identifier: issue.identifier.clone(),
            repository: issue.repository.clone(),
            _lease: lease,
        };
        workspace.validated_path()?;
        if created {
            let result = async {
                if workspace.repository.is_some() {
                    workspace
                        .hook(config, "repository_clone", Some(CLONE_REPOSITORY), cancel)
                        .await?;
                }
                workspace
                    .hook(
                        config,
                        "after_create",
                        config.hooks.after_create.as_deref(),
                        cancel,
                    )
                    .await?;
                workspace.validated_path()?;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                if let Err(cleanup) = workspace.delete_directory() {
                    tracing::warn!(
                        issue_id = %issue.id,
                        issue_identifier = %issue.identifier,
                        error = %cleanup,
                        "Failed to clean up partially prepared workspace"
                    );
                }
                return Err(error);
            }
            fs::remove_file(&marker).context("cannot finalize workspace initialization")?;
            sync_parent(&marker)?;
        }
        Ok(workspace)
    }

    pub fn validated_path(&self) -> Result<PathBuf> {
        safe_directory(&self.root).context("invalid workspace root")?;
        ensure!(
            self.path.parent() == Some(self.root.as_path()),
            "invalid issue workspace path"
        );
        safe_directory(&self.path).context("invalid issue workspace")?;
        let canonical = fs::canonicalize(&self.path).context("cannot resolve issue workspace")?;
        ensure!(
            canonical == self.path && canonical.starts_with(&self.root),
            "issue workspace resolves outside its expected directory"
        );
        Ok(canonical)
    }

    pub fn temp_directory(&self) -> Result<PathBuf> {
        let path = self.validated_path()?.join(".symphony-tmp");
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("cannot create workspace temporary directory"),
        }
        safe_directory(&path).context("unsafe workspace temporary directory")?;
        Ok(path)
    }

    pub async fn before_run(&self, config: &Config, cancel: &CancellationToken) -> Result<()> {
        self.hook(
            config,
            "before_run",
            config.hooks.before_run.as_deref(),
            cancel,
        )
        .await?;
        self.validated_path()?;
        Ok(())
    }

    pub async fn after_run(&self, config: &Config) {
        let _ = self
            .hook(
                config,
                "after_run",
                config.hooks.after_run.as_deref(),
                &CancellationToken::new(),
            )
            .await;
    }

    pub fn routed_issue_ids(config: &Config) -> Result<Vec<String>> {
        let Some(base) = open_root(&config.workspace.root, false)? else {
            return Ok(Vec::new());
        };
        let directory = base.join(REPOSITORY_DIRECTORY);
        if !ensure_directory(&directory, false)? {
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
        for entry in directory.read_dir()? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Ok(id) = entry.file_name().into_string()
                && workspace_key(&id) == id
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub async fn remove(config: &Config, issue: &Issue) -> Result<()> {
        let Some(base) = open_root(&config.workspace.root, false)? else {
            return Ok(());
        };
        let key = workspace_key(&issue.identifier);
        if routed_root(&base, &issue.id, false)?.is_some() {
            let lease = Arc::new(workspace_lease(&base, &repository_lease_key(&issue.id))?);
            if let Some(root) = routed_root(&base, &issue.id, false)? {
                for entry in root.read_dir()? {
                    let entry = entry?;
                    let key = entry
                        .file_name()
                        .into_string()
                        .ok()
                        .context("invalid repository workspace directory")?;
                    if key == LOCK_DIRECTORY {
                        continue;
                    }
                    let repository = GitHubRepository::parse(&key.replace('+', "/"))
                        .filter(|repository| repository.directory() == key)
                        .context("invalid repository workspace directory")?;
                    Self::remove_at(config, issue, &root, &key, Some(repository), lease.clone())
                        .await?;
                }
                let markers = root.join(LOCK_DIRECTORY);
                if ensure_directory(&markers, false)? {
                    fs::remove_dir_all(&markers)?;
                }
                fs::remove_dir(&root)?;
                sync_parent(&root)?;
            }
        }
        match fs::symlink_metadata(base.join(&key)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("cannot inspect issue workspace"),
            Ok(_) => {
                let lease = Arc::new(workspace_lease(&base, &key)?);
                Self::remove_at(config, issue, &base, &key, None, lease).await
            }
        }
    }

    async fn remove_at(
        config: &Config,
        issue: &Issue,
        root: &Path,
        key: &str,
        repository: Option<GitHubRepository>,
        lease: Arc<File>,
    ) -> Result<()> {
        let path = root.join(key);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("cannot inspect issue workspace"),
            Ok(_) => {}
        }
        let workspace = Self {
            path,
            _lease: lease,
            root: root.to_owned(),
            issue_id: issue.id.clone(),
            identifier: issue.identifier.clone(),
            repository,
        };
        let _ = workspace
            .hook(
                config,
                "before_remove",
                config.hooks.before_remove.as_deref(),
                &CancellationToken::new(),
            )
            .await;
        workspace.delete_directory()?;
        let marker = pending_marker(&workspace.root, key)?;
        if marker.is_file() {
            fs::remove_file(&marker)?;
            sync_parent(&marker)?;
        }
        Ok(())
    }

    fn delete_directory(&self) -> Result<()> {
        match self.validated_path() {
            Ok(path) => fs::remove_dir_all(path).context("cannot delete issue workspace"),
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn hook(
        &self,
        config: &Config,
        name: &'static str,
        script: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Some(script) = script.filter(|script| !script.trim().is_empty()) else {
            return Ok(());
        };
        tracing::info!(
            issue_id = self.issue_id,
            issue_identifier = self.identifier,
            hook = name,
            "Running workspace hook"
        );
        let result = self.run_hook(config, script, cancel).await;
        if let Err(error) = &result {
            tracing::warn!(
                issue_id = self.issue_id,
                issue_identifier = self.identifier,
                hook = name,
                error = %error,
                "Workspace hook failed"
            );
        }
        result.with_context(|| format!("{name} hook failed"))
    }

    async fn run_hook(
        &self,
        config: &Config,
        script: &str,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!cancel.is_cancelled(), "workspace hook cancelled");
        let path = self.validated_path()?;
        let mut command = shell(&path, script, &config.tracker.secret_env);
        command
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY");
        if !config
            .tracker
            .secret_env
            .iter()
            .any(|name| name == "SYMPHONY_REPOSITORY")
        {
            if let Some(repository) = &self.repository {
                command
                    .env("SYMPHONY_REPOSITORY", repository.url())
                    .env("SYMPHONY_MANAGED_REPOSITORY", "1");
            } else if let Some(repository) = std::env::var_os("SYMPHONY_REPOSITORY") {
                command.env("SYMPHONY_REPOSITORY", repository);
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut process = ProcessGroup::spawn(&mut command).context("cannot start hook shell")?;
        let deadline = Duration::from_millis(config.hooks.timeout_ms);
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("workspace hook cancelled")),
            result = tokio::time::timeout(deadline, process.wait()) => {
                result.context("workspace hook timed out")
                    .and_then(|status| status.context("cannot wait for hook shell"))
            }
        };
        process.terminate();
        if result.is_err() {
            let _ = tokio::time::timeout(Duration::from_secs(2), process.wait()).await;
        }
        let status = result?;
        ensure!(status.success(), "workspace hook exited with {status}");
        Ok(())
    }
}

fn routed_root(base: &Path, issue_id: &str, create: bool) -> Result<Option<PathBuf>> {
    let directory = base.join(REPOSITORY_DIRECTORY);
    if !ensure_directory(&directory, create)? {
        return Ok(None);
    }
    let root = directory.join(workspace_key(issue_id));
    Ok(ensure_directory(&root, create)?.then_some(root))
}

fn repository_lease_key(issue_id: &str) -> String {
    format!("+{}", workspace_key(issue_id))
}

fn ensure_directory(path: &Path, create: bool) -> Result<bool> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => sync_parent(path)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).context("cannot create repository workspace directory");
            }
        }
    }
    match safe_directory(path) {
        Ok(()) => Ok(true),
        Err(error)
            if !create
                && error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(false)
        }
        Err(error) => Err(error).context("unsafe repository workspace directory"),
    }
}

pub fn workspace_key(identifier: &str) -> String {
    let mut key: String = identifier
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let reserved = matches!(key.as_str(), "" | "." | "..");
    if key.len() > 200 {
        key.truncate(200);
    }
    if key != identifier || reserved {
        if reserved {
            key = "_".into();
        }
        let hash = format!("{:x}", Sha256::digest(identifier.as_bytes()));
        key.push('-');
        key.push_str(&hash[..32]);
    }
    key
}

fn open_root(path: &Path, create: bool) -> Result<Option<PathBuf>> {
    ensure!(
        path.is_absolute() && path.parent().is_some(),
        "invalid workspace root"
    );
    if create {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .context("cannot create workspace root")?;
    }
    match safe_directory(path) {
        Ok(()) => {}
        Err(error)
            if !create
                && error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("unsafe workspace root"),
    }
    let root = fs::canonicalize(path).context("cannot resolve workspace root")?;
    ensure!(
        root.parent().is_some(),
        "workspace root cannot be the filesystem root"
    );
    Ok(Some(root))
}

fn safe_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_dir(), "expected a directory without symlinks");
    ensure!(
        metadata.uid() == effective_user() && metadata.mode() & 0o022 == 0,
        "directory must be owned by the service user and protected from other writers"
    );
    Ok(())
}

fn workspace_lease(root: &Path, key: &str) -> Result<File> {
    let lock_directory = root.join(LOCK_DIRECTORY);
    match DirBuilder::new().mode(0o700).create(&lock_directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("cannot create workspace lock directory"),
    }
    safe_directory(&lock_directory).context("unsafe workspace lock directory")?;
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(lock_directory.join(key))
        .context("cannot open workspace lock")?;
    let metadata = lease.metadata().context("cannot inspect workspace lock")?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == effective_user()
            && metadata.mode() & 0o077 == 0
            && metadata.nlink() == 1,
        "unsafe workspace lock file"
    );
    // Keep the open file description alive for as long as the workspace is being used.
    let status = unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if status != 0 {
        return Err(io::Error::last_os_error())
            .context("workspace is already in use or cannot be locked");
    }
    Ok(lease)
}

fn pending_marker(root: &Path, key: &str) -> Result<PathBuf> {
    let locks = root.join(LOCK_DIRECTORY);
    ensure_directory(&locks, true)?;
    let directory = locks.join("+pending");
    ensure_directory(&directory, true)?;
    Ok(directory.join(key))
}

fn sync_parent(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .context("workspace path has no parent directory")?;
    sync_directory(parent)?;
    Ok(())
}

fn effective_user() -> u32 {
    // geteuid has no safety preconditions.
    unsafe { libc::geteuid() }
}
