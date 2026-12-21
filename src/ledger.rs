use std::{
    collections::BTreeMap,
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::config::{
    GitHubRepository, MAX_REPOSITORY_SETTINGS_BYTES, RepositoryRoutes, validate_repository_routes,
};
use crate::settings::{MAX_RUN_SETTINGS_BYTES, RunOverrides};

const MAX_ISSUE_RUNS_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct UsageTotals {
    pub budget_day: NaiveDate,
    pub daily_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub seconds_running: f64,
}

impl Default for UsageTotals {
    fn default() -> Self {
        Self {
            budget_day: Utc::now().date_naive(),
            daily_tokens: 0,
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            seconds_running: 0.0,
        }
    }
}

pub struct Ledger {
    root: PathBuf,
    _lock: File,
}

impl Ledger {
    pub fn open(workspace_root: &Path) -> Result<(Self, UsageTotals)> {
        let root = env::var_os("SYMPHONY_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join(".symphony-state"));
        ensure!(root.is_absolute(), "SYMPHONY_STATE_DIR must be absolute");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .context("could not create the Symphony state directory")?;
        let metadata = fs::symlink_metadata(&root)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o022 == 0,
            "state directory must be owned by the service user and protected from other writers"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("daemon.lock"))?;
        lock.try_lock()
            .context("the Symphony state directory is locked by another process")?;
        let ledger = Self { root, _lock: lock };
        let totals = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(ledger.root.join("usage.json"))
        {
            Ok(file) => {
                ensure!(
                    file.metadata()?.is_file(),
                    "usage ledger must be a regular file"
                );
                let totals: UsageTotals = serde_json::from_reader(file.take(16 * 1024))
                    .context("could not read the persisted usage ledger")?;
                ensure!(
                    totals.seconds_running.is_finite() && totals.seconds_running >= 0.0,
                    "persisted runtime is invalid"
                );
                totals
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => UsageTotals::default(),
            Err(error) => return Err(error).context("could not open the usage ledger"),
        };
        ledger.save(totals)?;
        Ok((ledger, totals))
    }

    pub fn save(&self, totals: UsageTotals) -> Result<()> {
        self.write_json("usage", &totals)
    }

    pub fn load_repository_routes(&self) -> Result<Option<RepositoryRoutes>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join("repositories.json"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("could not open saved repository routes"),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_REPOSITORY_SETTINGS_BYTES as u64,
            "invalid repository settings file"
        );
        let routes: std::collections::BTreeMap<String, String> =
            serde_json::from_reader(file.take(MAX_REPOSITORY_SETTINGS_BYTES as u64))
                .context("could not read saved repository routes")?;
        validate_repository_routes(routes).map(Some)
    }

    pub fn save_repository_routes(&self, routes: &RepositoryRoutes) -> Result<()> {
        self.write_json("repositories", routes)
    }

    pub fn load_deliveries(&self) -> Result<BTreeMap<String, GitHubRepository>> {
        self.read_bounded_json("deliveries", MAX_REPOSITORY_SETTINGS_BYTES)
            .map(Option::unwrap_or_default)
    }

    pub fn save_deliveries(&self, pending: &BTreeMap<String, GitHubRepository>) -> Result<()> {
        let bytes = serde_json::to_vec(pending)?;
        ensure!(
            bytes.len() < MAX_REPOSITORY_SETTINGS_BYTES,
            "Delivery queue is too large"
        );
        self.write_atomic("deliveries", |file| {
            file.write_all(&bytes).map_err(Into::into)
        })
    }

    pub fn load_issue_runs(&self) -> Result<BTreeMap<String, u32>> {
        self.read_bounded_json("issue-runs", MAX_ISSUE_RUNS_BYTES)
            .map(Option::unwrap_or_default)
    }

    pub fn save_issue_runs(&self, counts: &BTreeMap<String, u32>) -> Result<()> {
        let bytes = serde_json::to_vec(counts)?;
        ensure!(
            bytes.len() < MAX_ISSUE_RUNS_BYTES,
            "Issue run ledger is too large"
        );
        self.write_atomic("issue-runs", |file| {
            file.write_all(&bytes).map_err(Into::into)
        })
    }

    pub fn load_run_settings(&self) -> Result<RunOverrides> {
        self.read_bounded_json("run-settings", MAX_RUN_SETTINGS_BYTES)
            .map(Option::unwrap_or_default)
            .context("Could not read saved run settings")
    }

    pub fn save_run_settings(&self, settings: &RunOverrides) -> Result<()> {
        let serialized = serde_json::to_vec(settings)?;
        ensure!(
            serialized.len() < MAX_RUN_SETTINGS_BYTES,
            "Run settings are too large"
        );
        self.write_atomic("run-settings", |file| {
            file.write_all(&serialized).map_err(Into::into)
        })
    }

    pub(crate) fn load_thread_history<T: DeserializeOwned>(
        &self,
        limit: usize,
    ) -> Result<Option<T>> {
        self.read_bounded_json("chat-threads", limit)
            .context("Could not read chat history")
    }

    pub(crate) fn load_session_failures<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.read_bounded_json("session-failures", 2 * 1024 * 1024)
    }

    pub(crate) fn save_session_failures(&self, logs: &impl Serialize) -> Result<()> {
        self.write_json("session-failures", logs)
    }

    fn read_bounded_json<T: DeserializeOwned>(
        &self,
        name: &str,
        limit: usize,
    ) -> Result<Option<T>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(format!("{name}.json")))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= limit as u64,
            "Invalid state file"
        );
        serde_json::from_reader(file.take(limit as u64))
            .map(Some)
            .context("Could not read state file")
    }

    pub(crate) fn save_thread_history(&self, data: &[u8]) -> Result<()> {
        self.write_atomic("chat-threads", |file| {
            file.write_all(data).map_err(Into::into)
        })
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<()> {
        self.write_atomic(name, |file| {
            serde_json::to_writer(file, value).map_err(Into::into)
        })
    }

    fn write_atomic(&self, name: &str, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
        let pending = self.root.join(format!("{name}.pending"));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&pending)?;
        write(&mut file)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(pending, self.root.join(format!("{name}.json")))?;
        crate::process::sync_directory(&self.root)?;
        Ok(())
    }
}
