use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, mpsc, oneshot, watch},
    task::{Id, JoinSet},
};
use tokio_util::sync::CancellationToken;

use crate::{
    agent::TokenUsage,
    config::{Config, GitHubRepository, RepositoryRoutes},
    delivery::{self, Delivery},
    ledger::{Ledger, UsageTotals},
    output::Transcript,
    remote::RemoteWorker,
    session_log::{FailureLog, FailureSummary, MAX_FAILURES},
    settings::{RunOverrides, RunSettings},
    tracker::{Issue, Tracker, TrackerError, contains_state, normalize_name},
    worker::{Monitor, RunOutcome, Worker},
    workspace::{Workspace, WorkspaceIssue, WorkspaceSettings},
};

const CONTINUE_DELAY: Duration = Duration::from_secs(1);
const RUN_LIMIT_REACHED: &str = "Issue run limit reached";
const MAX_HISTORY: usize = 128;
const MAX_EVENTS: usize = 80;
const MAX_ARCHIVED_OUTPUTS: usize = 24;
const QUEUE_DISPLAY_LIMIT: usize = 40;
const USAGE_BUCKET_SECONDS: i64 = 300;
const USAGE_BUCKETS: i64 = 288;
const IDLE_QUEUE_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Snapshot {
    pub state: Value,
    pub issues: HashMap<String, Value>,
    pub tracker: Option<Tracker>,
    pub failure_logs: Arc<VecDeque<FailureLog>>,
    pub outputs: HashMap<String, Arc<Transcript>>,
}

pub struct RepositoryUpdate {
    pub version: String,
    pub routes: RepositoryRoutes,
    pub reply: oneshot::Sender<Result<Value, RepositoryUpdateError>>,
}

pub struct RunSettingsUpdate {
    pub version: String,
    pub changes: Option<RunOverrides>,
    pub reply: oneshot::Sender<Result<Value, RunSettingsError>>,
}

pub enum DashboardCommand {
    Repositories(RepositoryUpdate),
    RunSettings(RunSettingsUpdate),
    Pause {
        paused: bool,
        reply: oneshot::Sender<()>,
    },
    Dispatch {
        identifier: String,
        reply: DispatchReply,
    },
    RetryNow {
        reply: oneshot::Sender<usize>,
    },
    RunOnce {
        identifier: String,
        reply: DispatchReply,
    },
    CleanWorkspaces {
        reply: oneshot::Sender<()>,
    },
}

type DispatchReply = oneshot::Sender<Result<(), DispatchError>>;

pub enum DispatchError {
    Conflict(&'static str),
    TrackerUnavailable,
    RunLedgerUnavailable,
}

pub enum RepositoryUpdateError {
    Conflict,
    Storage,
}

pub enum RunSettingsError {
    Conflict,
    Invalid(String),
    Storage,
}

#[derive(Default)]
pub struct Refresh {
    pending: AtomicBool,
    changed: Notify,
}

impl Refresh {
    pub fn queue(&self) -> bool {
        let coalesced = self.pending.swap(true, AtomicOrdering::AcqRel);
        self.changed.notify_one();
        coalesced
    }
}

#[derive(Clone, Serialize)]
struct Activity {
    at: DateTime<Utc>,
    event: String,
    message: String,
    issue_identifier: Option<String>,
}

struct Running {
    issue: Issue,
    original_config: Arc<Config>,
    attempt: Option<u32>,
    cancel: CancellationToken,
    monitor: Monitor,
    started_at: DateTime<Utc>,
    started: Instant,
    last_activity: Option<Instant>,
    last_event: Option<Activity>,
    session_id: Option<String>,
    pid: Option<u32>,
    workspace: Option<PathBuf>,
    usage: TokenUsage,
    turn_count: u32,
    stop: Option<Stop>,
}

enum Stop {
    Terminal,
    Released,
    Stalled,
    Budget,
    Shutdown,
}

struct Retry {
    issue: Issue,
    workspace_config: Arc<Config>,
    attempt: u32,
    due: Instant,
    due_at: DateTime<Utc>,
    error: Option<String>,
    expedited: bool,
    kind: RetryKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RetryKind {
    Run,
    Delivery,
}

struct KnownIssue {
    issue: Issue,
    workspace: Option<PathBuf>,
    attempts: u32,
    retry_attempt: Option<u32>,
    status: &'static str,
    last_error: Option<String>,
    events: VecDeque<Activity>,
}

#[derive(Clone, Serialize)]
struct QueueIssue {
    issue_id: String,
    issue_identifier: String,
    issue_title: String,
    issue_url: Option<String>,
    repository: Option<GitHubRepository>,
    state: String,
    priority: Option<i64>,
}

impl From<&Issue> for QueueIssue {
    fn from(issue: &Issue) -> Self {
        Self {
            issue_id: issue.id.clone(),
            issue_identifier: issue.identifier.clone(),
            issue_title: issue.title.clone(),
            issue_url: issue.url.clone(),
            repository: issue.repository.clone(),
            state: issue.state.clone(),
            priority: issue.priority,
        }
    }
}

struct CandidateSnapshot {
    captured_at: DateTime<Utc>,
    captured: Instant,
    issues: Vec<QueueIssue>,
    repository_blocked: usize,
}

#[derive(Serialize)]
struct QueueView<'a> {
    captured_at: DateTime<Utc>,
    stale: bool,
    count: usize,
    urgent_count: usize,
    repository_blocked: usize,
    issues: Vec<&'a QueueIssue>,
}

struct RunMinute {
    index: u64,
    started: u64,
    ended: u64,
}

struct RunFlow {
    since: Instant,
    minutes: VecDeque<RunMinute>,
}

impl RunFlow {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            minutes: VecDeque::new(),
        }
    }

    fn record(&mut self, started: bool) {
        let index = self.since.elapsed().as_secs() / 60;
        if self
            .minutes
            .back()
            .is_none_or(|minute| minute.index != index)
        {
            self.minutes.retain(|minute| index - minute.index < 60);
            self.minutes.push_back(RunMinute {
                index,
                started: 0,
                ended: 0,
            });
        }
        if let Some(minute) = self.minutes.back_mut() {
            if started {
                minute.started += 1;
            } else {
                minute.ended += 1;
            }
        }
    }

    fn view(&self) -> Value {
        let age = self.since.elapsed().as_secs();
        let index = age / 60;
        let (started, ended) = self
            .minutes
            .iter()
            .filter(|minute| index - minute.index < 60)
            .fold((0u64, 0u64), |(started, ended), minute| {
                (started + minute.started, ended + minute.ended)
            });
        json!({ "started": started, "ended": ended, "window_seconds": age.min(3600) })
    }
}

#[derive(Serialize)]
struct FinishedSession {
    #[serde(flatten)]
    issue: QueueIssue,
    session_id: String,
    output_id: String,
    model: Option<String>,
    ended_at: DateTime<Utc>,
    seconds_running: u64,
    outcome: &'static str,
    tokens: TokenUsage,
}

struct DashboardHistory {
    started_at: DateTime<Utc>,
    usage: BTreeMap<i64, TokenUsage>,
    sessions: VecDeque<FinishedSession>,
}

impl DashboardHistory {
    fn new() -> Self {
        Self {
            started_at: Utc::now(),
            usage: BTreeMap::new(),
            sessions: VecDeque::new(),
        }
    }

    fn record_tokens(&mut self, at: DateTime<Utc>, input: u64, output: u64, total: u64) {
        if input == 0 && output == 0 && total == 0 {
            return;
        }
        let index = at.timestamp().div_euclid(USAGE_BUCKET_SECONDS);
        let bucket = self.usage.entry(index).or_default();
        bucket.input_tokens = bucket.input_tokens.saturating_add(input);
        bucket.output_tokens = bucket.output_tokens.saturating_add(output);
        bucket.total_tokens = bucket.total_tokens.saturating_add(total);
        while self.usage.len() > USAGE_BUCKETS as usize {
            self.usage.pop_first();
        }
    }

    fn usage_view(&self, now: DateTime<Utc>) -> Value {
        let latest = now.timestamp().div_euclid(USAGE_BUCKET_SECONDS);
        let points = self.usage.range(latest - USAGE_BUCKETS + 1..=latest).map(|(index, tokens)| {
            json!({ "start": index * USAGE_BUCKET_SECONDS, "tokens": tokens })
        }).collect::<Vec<_>>();
        json!({ "started_at": self.started_at, "bucket_seconds": USAGE_BUCKET_SECONDS, "points": points })
    }

    fn finish(&mut self, entry: &Running, outcome: &'static str) {
        let Some(session_id) = entry.session_id.clone() else {
            return;
        };
        self.sessions.push_front(FinishedSession {
            issue: QueueIssue::from(&entry.issue),
            session_id,
            output_id: entry.monitor.output.id.clone(),
            model: entry.original_config.codex.model.clone(),
            ended_at: Utc::now(),
            seconds_running: entry.started.elapsed().as_secs(),
            outcome,
            tokens: entry.usage,
        });
        self.sessions.truncate(MAX_EVENTS);
    }
}

enum TrackerJob {
    Startup(u64, Result<()>),
    Reconcile(u64, bool, Vec<String>, Result<Vec<Issue>, TrackerError>),
    Candidates(u64, Result<Vec<Issue>, TrackerError>),
    DispatchRefresh(u64, Vec<String>, Result<Vec<Issue>, TrackerError>),
    Retries(u64, Vec<String>, Result<Vec<Issue>, TrackerError>),
    RestoreDeliveries(u64, Vec<String>, Result<Vec<Issue>, TrackerError>),
    Delivery(u64, String, Result<Box<DeliveryCompletion>>),
    ManualDispatch(
        u64,
        QueueIssue,
        DispatchReply,
        Result<Vec<Issue>, TrackerError>,
    ),
}

struct DeliveryCompletion {
    issue: Option<Issue>,
    number: u64,
    marked_done: bool,
}

#[derive(Default, Serialize)]
struct CleanupReport {
    cleaned: usize,
    skipped: usize,
    failed: usize,
}

pub struct Orchestrator {
    config: Arc<Config>,
    run_defaults: RunSettings,
    run_overrides: RunOverrides,
    remote: Option<Arc<RemoteWorker>>,
    tracker: Tracker,
    workflow: PathBuf,
    source: Option<String>,
    revision: u64,
    running: HashMap<String, Running>,
    retries: HashMap<String, Retry>,
    deliveries: BTreeMap<String, GitHubRepository>,
    issue_runs: BTreeMap<String, u32>,
    delivery_dirty: bool,
    next_delivery_restore: Instant,
    cleaning: HashSet<String>,
    candidates: Option<CandidateSnapshot>,
    flow: RunFlow,
    dashboard_history: DashboardHistory,
    archived_outputs: VecDeque<Arc<Transcript>>,
    output_sequence: u64,
    failure_logs: Arc<VecDeque<FailureLog>>,
    failure_sequence: u64,
    failure_dirty: bool,
    failure_read_only: bool,
    failure_storage_error: Option<&'static str>,
    history: HashMap<String, KnownIssue>,
    history_order: VecDeque<String>,
    events: VecDeque<Activity>,
    workers: JoinSet<(String, Result<RunOutcome>)>,
    worker_ids: HashMap<Id, String>,
    tracker_jobs: JoinSet<TrackerJob>,
    cleanup_jobs: JoinSet<String>,
    cleanup_sweep: JoinSet<Result<CleanupReport>>,
    cleanup_report: Option<Value>,
    cleanup_ids: HashMap<Id, String>,
    monitor_signal: Arc<Notify>,
    snapshots: watch::Sender<Arc<Snapshot>>,
    refresh: Arc<Refresh>,
    dashboard_commands: mpsc::Receiver<DashboardCommand>,
    next_poll: Instant,
    last_poll_at: Option<DateTime<Utc>>,
    poll_error: Option<String>,
    reload_error: Option<String>,
    ledger_error: Option<String>,
    ledger: Arc<Ledger>,
    totals: UsageTotals,
    ledger_dirty: bool,
    rate_limits: Option<(DateTime<Utc>, Value)>,
    dispatch_paused: bool,
    shutting_down: bool,
}

impl Orchestrator {
    pub fn new(
        mut config: Arc<Config>,
        workflow: PathBuf,
        source: String,
        snapshots: watch::Sender<Arc<Snapshot>>,
        refresh: Arc<Refresh>,
        dashboard_commands: mpsc::Receiver<DashboardCommand>,
        remote: Option<Arc<RemoteWorker>>,
    ) -> Result<Self> {
        let (ledger, totals) = Ledger::open(&config.workspace.root)?;
        let deliveries = ledger
            .load_deliveries()
            .context("Could not read pending deliveries")?;
        let issue_runs = ledger
            .load_issue_runs()
            .context("Could not read issue run counts")?;
        if let Some(routes) = ledger.load_repository_routes()? {
            let workspace = &mut Arc::make_mut(&mut config).workspace;
            workspace.repositories = routes;
            workspace.dashboard_routes = true;
        }
        let run_defaults = RunSettings::from_config(&config);
        let run_overrides = ledger.load_run_settings()?;
        if !run_overrides.is_empty() {
            run_defaults
                .resolve(&run_overrides)?
                .apply(Arc::make_mut(&mut config))?;
        }
        let (mut failure_logs, failure_read_only) =
            match ledger.load_session_failures::<VecDeque<FailureLog>>() {
                Ok(logs) => (logs.unwrap_or_default(), false),
                Err(_) => {
                    tracing::warn!("Could not read saved session failures");
                    (VecDeque::new(), true)
                }
            };
        failure_logs.truncate(MAX_FAILURES);
        let tracker = Tracker::new(Tracker::client()?, config.clone());
        Ok(Self {
            config,
            run_defaults,
            run_overrides,
            remote,
            tracker,
            workflow,
            source: Some(source),
            revision: 0,
            running: HashMap::new(),
            retries: HashMap::new(),
            deliveries,
            issue_runs,
            delivery_dirty: false,
            next_delivery_restore: Instant::now(),
            cleaning: HashSet::new(),
            candidates: None,
            flow: RunFlow::new(),
            dashboard_history: DashboardHistory::new(),
            archived_outputs: VecDeque::new(),
            output_sequence: 0,
            failure_logs: Arc::new(failure_logs),
            failure_sequence: 0,
            failure_dirty: false,
            failure_read_only,
            failure_storage_error: failure_read_only.then_some("Saved failure logs could not be loaded. New logs are available for this service run."),
            history: HashMap::new(),
            history_order: VecDeque::new(),
            events: VecDeque::new(),
            workers: JoinSet::new(),
            worker_ids: HashMap::new(),
            tracker_jobs: JoinSet::new(),
            cleanup_jobs: JoinSet::new(),
            cleanup_sweep: JoinSet::new(),
            cleanup_report: None,
            cleanup_ids: HashMap::new(),
            monitor_signal: Arc::default(),
            snapshots,
            refresh,
            dashboard_commands,
            next_poll: Instant::now(),
            last_poll_at: None,
            poll_error: None,
            reload_error: None,
            ledger_error: None,
            ledger: Arc::new(ledger),
            totals,
            ledger_dirty: false,
            rate_limits: None,
            dispatch_paused: false,
            shutting_down: false,
        })
    }

    pub fn ledger(&self) -> Arc<Ledger> {
        self.ledger.clone()
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<()> {
        self.sweep_on_startup();
        self.publish();
        let mut maintenance = tokio::time::interval(Duration::from_millis(200));
        maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reload = tokio::time::interval(Duration::from_secs(1));
        reload.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut checkpoint = tokio::time::interval(Duration::from_secs(2));
        checkpoint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_snapshot = Instant::now();
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                Some(done) = self.workers.join_next_with_id() => self.worker_done(done),
                Some(result) = self.tracker_jobs.join_next() => self.tracker_done(result),
                Some(result) = self.cleanup_jobs.join_next_with_id() => self.cleanup_done(result),
                Some(result) = self.cleanup_sweep.join_next() => self.cleanup_sweep_done(result),
                Some(command) = self.dashboard_commands.recv() => self.handle_dashboard_command(command),
                _ = reload.tick() => self.reload(),
                _ = checkpoint.tick() => self.checkpoint(),
                _ = self.refresh.changed.notified() => {},
                _ = self.monitor_signal.notified() => {},
                _ = maintenance.tick() => {},
            }
            self.collect_telemetry();
            self.enforce_budgets_and_stalls();
            self.schedule();
            if Instant::now() >= next_snapshot {
                self.publish();
                next_snapshot = Instant::now() + Duration::from_millis(500);
            }
        }
        self.shutting_down = true;
        self.tracker_jobs.shutdown().await;
        self.cleanup_jobs.shutdown().await;
        self.cleanup_sweep.shutdown().await;
        for entry in self.running.values_mut() {
            stop(entry, Stop::Shutdown);
        }
        let drain = async {
            while let Some(done) = self.workers.join_next_with_id().await {
                self.worker_done(done);
            }
        };
        if tokio::time::timeout(Duration::from_secs(20), drain)
            .await
            .is_err()
        {
            self.collect_telemetry();
            for entry in self.running.values() {
                self.flow.record(false);
                self.totals.seconds_running += entry.started.elapsed().as_secs_f64();
            }
            self.ledger_dirty = true;
            self.workers.shutdown().await;
        }
        self.ledger
            .save(self.totals)
            .context("could not write final usage totals")?;
        self.checkpoint_deliveries();
        Ok(())
    }

    fn schedule(&mut self) {
        if !self.tracker_jobs.is_empty() {
            return;
        }
        let now = Instant::now();
        if now >= self.next_delivery_restore {
            let ids = self
                .deliveries
                .keys()
                .filter(|id| !self.retries.contains_key(*id))
                .cloned()
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                let tracker = self.tracker.clone();
                let revision = self.revision;
                self.tracker_jobs.spawn(async move {
                    let result = tracker.fetch_issues_by_ids(&ids).await;
                    TrackerJob::RestoreDeliveries(revision, ids, result)
                });
                return;
            }
        }
        if !self.dispatch_paused {
            let capacity = self.has_global_capacity();
            let expedited = self
                .retries
                .iter()
                .filter(|(id, retry)| {
                    retry.expedited
                        && !self.retry_held(retry)
                        && !self.cleaning.contains(*id)
                        && (retry.kind == RetryKind::Delivery
                            || (capacity
                                && (retry.due <= now
                                    || self.has_state_capacity(&retry.issue.state))))
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            if !expedited.is_empty() {
                self.refresh_retries(expedited);
                return;
            }
        }
        let refresh_requested = self.refresh.pending.swap(false, AtomicOrdering::AcqRel);
        if refresh_requested {
            self.next_poll = now;
        }
        let tracker = self.tracker.clone();
        let revision = self.revision;
        if now >= self.next_poll {
            let ids: Vec<_> = self
                .running
                .iter()
                .filter(|(_, entry)| !matches!(entry.stop, Some(Stop::Terminal | Stop::Released)))
                .map(|(id, _)| id.clone())
                .chain(
                    self.retries
                        .iter()
                        .filter(|(_, retry)| self.retry_held(retry))
                        .map(|(id, _)| id.clone()),
                )
                .collect();
            self.tracker_jobs.spawn(async move {
                let result = tracker.fetch_issues_by_ids(&ids).await;
                TrackerJob::Reconcile(revision, refresh_requested, ids, result)
            });
            return;
        }
        if self.dispatch_paused {
            return;
        }
        let ids: Vec<_> = self
            .retries
            .iter()
            .filter(|(id, entry)| {
                !entry.expedited
                    && !self.retry_held(entry)
                    && entry.due <= now
                    && !self.cleaning.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if !ids.is_empty() {
            self.refresh_retries(ids);
        }
    }

    fn refresh_retries(&mut self, ids: Vec<String>) {
        let tracker = self.tracker.clone();
        let revision = self.revision;
        self.tracker_jobs.spawn(async move {
            let result = tracker.fetch_issues_by_ids(&ids).await;
            TrackerJob::Retries(revision, ids, result)
        });
    }

    fn sweep_on_startup(&mut self) {
        let config = self.config.clone();
        let remote = self.remote.clone();
        let tracker = self.tracker.clone();
        let revision = self.revision;
        self.tracker_jobs.spawn(async move {
            let result = async {
                let issues = if let Some(remote) = &remote {
                    let ids = remote.list(&config).await?;
                    tracker.fetch_issues_by_ids(&ids).await?
                } else if config.tracker.project_slug.is_some() {
                    tracker
                        .fetch_issues_by_states(&config.tracker.terminal_states)
                        .await?
                } else {
                    let ids = Workspace::routed_issue_ids(&WorkspaceSettings::local(&config))?;
                    tracker.fetch_issues_by_ids(&ids).await?
                };
                for issue in issues {
                    if contains_state(&config.tracker.terminal_states, &issue.state)
                        && let Err(error) =
                            remove_workspace(&config, remote.as_deref(), &issue).await
                    {
                        tracing::warn!(issue_id = %issue.id, issue_identifier = %issue.identifier,
                            %error, "Startup workspace cleanup failed");
                    }
                }
                Ok(())
            }
            .await;
            TrackerJob::Startup(revision, result)
        });
    }

    fn tracker_done(&mut self, result: Result<TrackerJob, tokio::task::JoinError>) {
        let job = match result {
            Ok(job) => job,
            Err(error) if error.is_cancelled() => return,
            Err(_) => {
                self.poll_error = Some("Tracker job stopped unexpectedly".into());
                self.schedule_poll();
                return;
            }
        };
        self.collect_telemetry();
        self.enforce_budgets_and_stalls();
        match job {
            TrackerJob::Startup(revision, result) if revision == self.revision => {
                if let Err(error) = result {
                    tracing::warn!(%error, "Could not sweep terminal workspaces at startup");
                }
                self.next_poll = Instant::now();
            }
            TrackerJob::Reconcile(revision, refresh_requested, ids, result)
                if revision == self.revision =>
            {
                self.poll_error = None;
                match result {
                    Ok(issues) => self.reconcile(ids, issues),
                    Err(error) => self.poll_failed("Reconciliation", error),
                }
                self.reload();
                if revision != self.revision {
                    return;
                }
                if let Err(error) = self.config.validate_dispatch() {
                    self.poll_failed("Dispatch preflight", error);
                    self.schedule_poll();
                    return;
                }
                if self.config.awaiting_repository_routes() {
                    self.schedule_poll();
                    return;
                }
                if self.reload_error.is_some()
                    || (!refresh_requested && !self.has_global_capacity() && self.queue_recent())
                {
                    self.finish_poll();
                    return;
                }
                let tracker = self.tracker.clone();
                let config = self.config.clone();
                self.tracker_jobs.spawn(async move {
                    TrackerJob::Candidates(
                        revision,
                        tracker
                            .fetch_issues_by_states(&config.tracker.active_states)
                            .await,
                    )
                });
            }
            TrackerJob::Candidates(revision, result) if revision == self.revision => match result {
                Ok(issues) => self.refresh_candidates(revision, issues),
                Err(error) => {
                    self.poll_failed("Candidate poll", error);
                    self.finish_poll();
                }
            },
            TrackerJob::DispatchRefresh(revision, ids, result) if revision == self.revision => {
                self.reload();
                if revision != self.revision {
                    return;
                }
                match result {
                    Ok(mut issues) => {
                        if let Some(queue) = self.candidates.as_mut() {
                            queue.issues.retain_mut(|row| {
                                if !ids.contains(&row.issue_id) {
                                    return true;
                                }
                                if let Some(issue) =
                                    issues.iter().find(|issue| issue.id == row.issue_id)
                                    && tracker_eligible(&self.config, issue)
                                {
                                    if issue.repository_blocked {
                                        queue.repository_blocked += 1;
                                    } else {
                                        *row = QueueIssue::from(issue);
                                        return true;
                                    }
                                }
                                false
                            });
                        }
                        issues.sort_by(dispatch_order);
                        for issue in issues {
                            if !self.has_global_capacity() {
                                break;
                            }
                            if is_runnable(&self.config, &issue)
                                && !self.is_claimed(&issue)
                                && self.has_state_capacity(&issue.state)
                            {
                                let _ = self.dispatch(issue, None);
                            }
                        }
                    }
                    Err(error) => self.poll_failed("Candidate ID refresh", error),
                }
                self.finish_poll();
            }
            TrackerJob::Retries(revision, ids, result) if revision == self.revision => {
                if !self.dispatch_paused {
                    self.process_retries(ids, result);
                }
            }
            TrackerJob::RestoreDeliveries(revision, ids, result) if revision == self.revision => {
                self.restore_deliveries(ids, result);
            }
            TrackerJob::Delivery(revision, id, result) if revision == self.revision => {
                self.delivery_done(&id, result);
            }
            TrackerJob::ManualDispatch(revision, candidate, reply, result) => {
                if !reply.is_closed() {
                    let _ = reply.send(self.finish_manual_dispatch(revision, candidate, result));
                }
            }
            _ => {}
        }
    }

    fn handle_dashboard_command(&mut self, command: DashboardCommand) {
        match command {
            DashboardCommand::Repositories(update) if !update.reply.is_closed() => {
                let result = self.save_repository_routes(&update.version, update.routes);
                let _ = update.reply.send(result);
            }
            DashboardCommand::RunSettings(update) if !update.reply.is_closed() => {
                let result = self.save_run_settings(&update.version, update.changes);
                let _ = update.reply.send(result);
            }
            DashboardCommand::Pause { paused, reply } if !reply.is_closed() => {
                if self.dispatch_paused != paused {
                    self.dispatch_paused = paused;
                    if !paused {
                        self.refresh.queue();
                    }
                    self.publish();
                }
                let _ = reply.send(());
            }
            DashboardCommand::Dispatch { identifier, reply } if !reply.is_closed() => {
                match self.manual_candidate(&identifier) {
                    Ok(candidate) => {
                        let tracker = self.tracker.clone();
                        let revision = self.revision;
                        self.tracker_jobs.spawn(async move {
                            let result = tracker
                                .fetch_issues_by_ids(std::slice::from_ref(&candidate.issue_id))
                                .await;
                            TrackerJob::ManualDispatch(revision, candidate, reply, result)
                        });
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            DashboardCommand::RetryNow { reply } if !reply.is_closed() => {
                let count = self.expedite_failed_retries();
                let _ = reply.send(count);
            }
            DashboardCommand::RunOnce { identifier, reply } if !reply.is_closed() => {
                let _ = reply.send(self.grant_run(&identifier));
            }
            DashboardCommand::CleanWorkspaces { reply } if !reply.is_closed() => {
                self.clean_finished_workspaces();
                let _ = reply.send(());
            }
            _ => {}
        }
    }

    fn expedite_failed_retries(&mut self) -> usize {
        let now = Instant::now();
        let utc_now = Utc::now();
        let mut count = 0;
        let limit = self.config.agent.max_runs_per_issue;
        for (id, retry) in &mut self.retries {
            let held = retry.kind == RetryKind::Run
                && self.issue_runs.get(id).copied().unwrap_or(0) >= limit;
            if retry.error.is_some() && !retry.expedited && !held {
                retry.expedited = true;
                retry.due = now;
                retry.due_at = utc_now;
                count += 1;
            }
        }
        if count > 0 {
            self.publish();
        }
        count
    }

    fn run_limit_reached(&self, id: &str) -> bool {
        self.issue_runs.get(id).copied().unwrap_or(0) >= self.config.agent.max_runs_per_issue
    }

    fn retry_held(&self, retry: &Retry) -> bool {
        retry.kind == RetryKind::Run && self.run_limit_reached(&retry.issue.id)
    }

    fn set_issue_runs(&mut self, id: &str, count: u32) -> Result<(), DispatchError> {
        let mut next = self.issue_runs.clone();
        if count == 0 {
            next.remove(id);
        } else {
            next.insert(id.to_owned(), count);
        }
        if next == self.issue_runs {
            return Ok(());
        }
        let saved = self.ledger.save_issue_runs(&next);
        if saved.is_ok()
            || self
                .ledger
                .load_issue_runs()
                .is_ok_and(|saved| saved == next)
        {
            self.issue_runs = next;
        }
        saved.map_err(|error| {
            tracing::warn!(%error, "Could not save issue run count");
            DispatchError::RunLedgerUnavailable
        })
    }

    fn grant_run(&mut self, identifier: &str) -> Result<(), DispatchError> {
        let id = self
            .retries
            .values()
            .find(|retry| {
                retry.issue.identifier.eq_ignore_ascii_case(identifier) && self.retry_held(retry)
            })
            .map(|retry| retry.issue.id.clone())
            .ok_or(DispatchError::Conflict("This issue is not on hold."))?;
        self.set_issue_runs(&id, self.config.agent.max_runs_per_issue.saturating_sub(1))?;
        let retry = self.retries.get_mut(&id).expect("held retry still exists");
        retry.due = Instant::now();
        retry.due_at = Utc::now();
        retry.expedited = true;
        let issue = retry.issue.clone();
        self.record(&issue, "run_granted", "Operator granted one more run");
        self.publish();
        Ok(())
    }

    fn manual_candidate(&self, identifier: &str) -> Result<QueueIssue, DispatchError> {
        if self.dispatch_paused {
            return Err(DispatchError::Conflict(
                "Dispatch is paused. Resume it first.",
            ));
        }
        if !self.has_global_capacity() {
            return Err(DispatchError::Conflict(
                "No agent slots are available. Check capacity and token limits.",
            ));
        }
        if self.tracker_jobs.len() >= 2 {
            return Err(DispatchError::TrackerUnavailable);
        }
        let issue = self
            .queue_view()
            .filter(|queue| !queue.stale)
            .and_then(|queue| {
                queue
                    .issues
                    .into_iter()
                    .find(|issue| issue.issue_identifier == identifier)
            })
            .ok_or(DispatchError::Conflict(
                "This issue is no longer in the current dispatch queue. Refresh and try again.",
            ))?;
        if !self.has_state_capacity(&issue.state) {
            return Err(DispatchError::Conflict(
                "No agent slots are available for this issue’s Linear state.",
            ));
        }
        Ok(issue.clone())
    }

    fn finish_manual_dispatch(
        &mut self,
        revision: u64,
        candidate: QueueIssue,
        result: Result<Vec<Issue>, TrackerError>,
    ) -> Result<(), DispatchError> {
        self.reload();
        if revision != self.revision {
            return Err(DispatchError::Conflict(
                "Dispatch settings changed. Refresh and try again.",
            ));
        }
        if self.running.contains_key(&candidate.issue_id) {
            return Ok(());
        }
        let issue = result
            .map_err(|_| DispatchError::TrackerUnavailable)?
            .into_iter()
            .find(|issue| issue.id == candidate.issue_id)
            .filter(|issue| {
                is_runnable(&self.config, issue) && issue.repository == candidate.repository
            })
            .ok_or(DispatchError::Conflict(
                "This issue’s eligibility or repository changed. Refresh and try again.",
            ))?;
        if self.is_claimed(&issue) {
            return Err(DispatchError::Conflict(
                "This issue is already scheduled or being cleaned up.",
            ));
        }
        if !self.has_global_capacity() || !self.has_state_capacity(&issue.state) {
            return Err(DispatchError::Conflict(
                "Dispatch is paused or no agent slots are available for this issue.",
            ));
        }
        self.dispatch(issue, None)?;
        self.publish();
        Ok(())
    }

    fn queue_recent(&self) -> bool {
        self.candidates
            .as_ref()
            .is_some_and(|queue| queue.captured.elapsed() < IDLE_QUEUE_INTERVAL)
    }

    fn refresh_candidates(&mut self, revision: u64, mut issues: Vec<Issue>) {
        issues.retain(|issue| tracker_eligible(&self.config, issue) && !self.is_claimed(issue));
        let eligible = issues.len();
        issues.retain(|issue| !issue.repository_blocked);
        let repository_blocked = eligible - issues.len();
        issues.retain(|issue| {
            if self.run_limit_reached(&issue.id) {
                self.retry(issue.clone(), self.config.clone(), 1, None, RetryKind::Run);
                false
            } else {
                true
            }
        });
        issues.sort_by(dispatch_order);
        self.candidates = Some(CandidateSnapshot {
            captured_at: Utc::now(),
            captured: Instant::now(),
            repository_blocked,
            issues: issues.iter().map(QueueIssue::from).collect(),
        });
        if !self.has_global_capacity() {
            self.finish_poll();
            return;
        }
        let global_slots = self
            .config
            .agent
            .max_concurrent_agents
            .saturating_sub(self.running.len());
        let mut states = HashMap::new();
        let mut ids = Vec::new();
        for issue in issues {
            let slots = states
                .entry(normalize_name(&issue.state))
                .or_insert_with(|| self.state_slots(&issue.state));
            if *slots == 0 {
                continue;
            }
            *slots -= 1;
            ids.push(issue.id);
            if ids.len() == global_slots {
                break;
            }
        }
        if ids.is_empty() {
            self.finish_poll();
        } else {
            let tracker = self.tracker.clone();
            self.tracker_jobs.spawn(async move {
                let result = tracker.fetch_issues_by_ids(&ids).await;
                TrackerJob::DispatchRefresh(revision, ids, result)
            });
        }
    }

    fn reconcile(&mut self, ids: Vec<String>, issues: Vec<Issue>) {
        let mut found: HashMap<_, _> = issues
            .into_iter()
            .map(|issue| (issue.id.clone(), issue))
            .collect();
        for id in ids {
            if let Some(entry) = self.running.get_mut(&id) {
                if let Some(issue) = found.remove(&id) {
                    entry.refresh_issue(&self.config, issue);
                } else {
                    stop(entry, Stop::Released);
                }
            } else if let Some(mut retry) = self.retries.remove(&id) {
                if !self.retry_held(&retry) {
                    self.retries.insert(id, retry);
                    continue;
                }
                let Some(issue) = found.remove(&id) else {
                    self.release(&retry.issue, "Issue is no longer visible");
                    continue;
                };
                if contains_state(&self.config.tracker.terminal_states, &issue.state) {
                    self.cleanup(issue.clone(), retry.workspace_config);
                    self.release(&issue, "Issue reached a terminal state");
                } else if !is_runnable(&self.config, &issue)
                    || issue.repository != retry.issue.repository
                {
                    self.release(&issue, "Issue is no longer eligible");
                } else {
                    retry.issue = issue;
                    self.retries.insert(id, retry);
                }
            }
        }
    }

    fn process_retries(&mut self, ids: Vec<String>, result: Result<Vec<Issue>, TrackerError>) {
        let mut found: HashMap<_, _> = match result {
            Ok(issues) => issues
                .into_iter()
                .map(|issue| (issue.id.clone(), issue))
                .collect(),
            Err(error) => {
                self.poll_failed("Retry refresh", error);
                for id in ids {
                    if let Some(retry) = self.retries.remove(&id) {
                        self.retry(
                            retry.issue,
                            retry.workspace_config,
                            retry.attempt.saturating_add(1),
                            Some("Retry refresh failed".into()),
                            retry.kind,
                        );
                    }
                }
                return;
            }
        };
        let mut due: Vec<_> = ids
            .into_iter()
            .filter_map(|id| self.retries.remove(&id))
            .collect();
        due.sort_by(|left, right| {
            right.expedited.cmp(&left.expedited).then_with(|| {
                dispatch_order(
                    found.get(&left.issue.id).unwrap_or(&left.issue),
                    found.get(&right.issue.id).unwrap_or(&right.issue),
                )
            })
        });
        for mut retry in due {
            let Some(issue) = found.remove(&retry.issue.id) else {
                self.release(&retry.issue, "Issue is no longer visible");
                continue;
            };
            if contains_state(&self.config.tracker.terminal_states, &issue.state) {
                self.cleanup(issue.clone(), retry.workspace_config);
                self.release(&issue, "Issue reached a terminal state");
            } else if match retry.kind {
                RetryKind::Run => !is_runnable(&self.config, &issue),
                RetryKind::Delivery => !is_deliverable(&self.config, &issue),
            } {
                self.release(&issue, "Issue is no longer eligible");
            } else if issue.repository != retry.issue.repository {
                self.release(&issue, "Repository routing changed");
            } else if retry.kind == RetryKind::Delivery {
                retry.issue = issue;
                self.start_delivery(retry);
            } else if self.has_global_capacity()
                && self.has_state_capacity(&issue.state)
                && !self.is_claimed(&issue)
            {
                if self.dispatch(issue.clone(), Some(retry.attempt)).is_err() {
                    self.retry(
                        issue,
                        retry.workspace_config,
                        retry.attempt,
                        Some("Could not reserve the next run".into()),
                        RetryKind::Run,
                    );
                }
            } else if retry.expedited && !self.is_claimed(&issue) {
                // A free slot can wake this retry immediately. Recheck its tracker
                // state periodically if its current state stays at capacity.
                retry.due = Instant::now() + Duration::from_millis(self.config.polling.interval_ms);
                retry.issue = issue;
                self.retries.insert(retry.issue.id.clone(), retry);
            } else {
                self.retry(
                    issue,
                    retry.workspace_config,
                    retry.attempt.saturating_add(1),
                    Some(
                        self.budget_error()
                            .unwrap_or(if self.reload_error.is_some() {
                                "Waiting for a valid workflow"
                            } else {
                                "No available orchestrator slots"
                            })
                            .into(),
                    ),
                    RetryKind::Run,
                );
            }
        }
    }

    fn start_delivery(&mut self, retry: Retry) {
        let id = retry.issue.id.clone();
        let issue = retry.issue.clone();
        let config = self.config.clone();
        let workspace_config = retry.workspace_config.clone();
        let tracker = self.tracker.clone();
        let remote = self.remote.clone();
        let revision = self.revision;
        self.retries.insert(id.clone(), retry);
        self.tracker_jobs.spawn(async move {
            let result = async {
                let done = config
                    .tracker
                    .completion_state()
                    .context("No completed Linear state is configured for delivery.")?;
                let repository = delivery::repository(&config, &issue)
                    .context("No GitHub repository is configured for delivery.")?;
                let target = WorkspaceIssue::from(&issue);
                let outcome = if let Some(remote) = remote {
                    remote
                        .deliver(&workspace_config, target, repository, issue.title.clone())
                        .await?
                } else {
                    delivery::deliver(
                        &WorkspaceSettings::local(&workspace_config),
                        &target,
                        &repository,
                        &issue.title,
                    )
                    .await
                };
                let Delivery::Merged { number } = outcome else {
                    anyhow::bail!(outcome.description());
                };
                let (issue, marked_done) = tracker
                    .complete_delivery(&issue, done)
                    .await
                    .with_context(|| {
                        format!(
                            "Pull request #{number} is merged. Linear still needs the Done update"
                        )
                    })?;
                Ok(Box::new(DeliveryCompletion {
                    issue,
                    number,
                    marked_done,
                }))
            }
            .await;
            TrackerJob::Delivery(revision, id, result)
        });
    }

    fn restore_deliveries(&mut self, ids: Vec<String>, result: Result<Vec<Issue>, TrackerError>) {
        let mut found: HashMap<_, _> = match result {
            Ok(issues) => issues
                .into_iter()
                .map(|issue| (issue.id.clone(), issue))
                .collect(),
            Err(error) => {
                self.poll_failed("Pending deliveries", error);
                self.next_delivery_restore = Instant::now() + Duration::from_secs(15);
                return;
            }
        };
        for id in ids {
            let Some(issue) = found.remove(&id) else {
                self.delivery_dirty |= self.deliveries.remove(&id).is_some();
                continue;
            };
            if contains_state(&self.config.tracker.terminal_states, &issue.state) {
                self.cleanup(issue.clone(), self.config.clone());
                self.release(&issue, "Issue reached a terminal state");
            } else if !is_deliverable(&self.config, &issue)
                || self.deliveries.get(&id) != delivery::repository(&self.config, &issue).as_ref()
            {
                self.release(
                    &issue,
                    "Pending delivery no longer matches the eligible issue",
                );
            } else {
                self.retry(issue, self.config.clone(), 1, None, RetryKind::Delivery);
            }
        }
        self.checkpoint_deliveries();
    }

    fn delivery_done(&mut self, id: &str, result: Result<Box<DeliveryCompletion>>) {
        let Some(retry) = self.retries.remove(id) else {
            return;
        };
        match result {
            Ok(result) => {
                let message = if result.marked_done {
                    format!(
                        "Merged pull request #{} and moved the issue to Done",
                        result.number
                    )
                } else {
                    format!(
                        "Merged pull request #{}; Linear state was changed separately",
                        result.number
                    )
                };
                let issue = result.issue.unwrap_or(retry.issue);
                self.known(&issue).last_error = None;
                if let Some(session) = self.dashboard_history.sessions.iter_mut().find(|session| {
                    session.issue.issue_id == issue.id && session.outcome == "Ready to ship"
                }) {
                    session.outcome = if result.marked_done {
                        "Merged and done"
                    } else {
                        "Merged"
                    };
                }
                if contains_state(&self.config.tracker.terminal_states, &issue.state) {
                    self.cleanup(issue.clone(), retry.workspace_config);
                }
                self.release(&issue, &message);
            }
            Err(error) => self.retry(
                retry.issue,
                retry.workspace_config,
                retry.attempt.saturating_add(1),
                Some(format!("{error:#}")),
                RetryKind::Delivery,
            ),
        }
        self.publish();
    }

    fn dispatch(&mut self, issue: Issue, attempt: Option<u32>) -> Result<(), DispatchError> {
        let id = issue.id.clone();
        if self.run_limit_reached(&id) {
            return Err(DispatchError::Conflict(RUN_LIMIT_REACHED));
        }
        self.set_issue_runs(
            &id,
            self.issue_runs
                .get(&id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1),
        )?;
        self.output_sequence += 1;
        let output = Arc::new(Transcript::new(
            format!(
                "{:x}-{:x}",
                self.dashboard_history.started_at.timestamp_micros(),
                self.output_sequence
            ),
            &self.config,
        ));
        let monitor = Monitor::new(self.monitor_signal.clone(), output);
        let cancel = CancellationToken::new();
        let worker = Worker {
            issue: issue.clone(),
            attempt,
            config: self.config.clone(),
            tracker: self.tracker.clone(),
            cancel: cancel.clone(),
            monitor: monitor.clone(),
            remote: self.remote.clone(),
        };
        let work_id = id.clone();
        let task = self
            .workers
            .spawn(async move { (work_id, worker.run().await) });
        self.worker_ids.insert(task.id(), id.clone());
        self.flow.record(true);
        if let Some(queue) = self.candidates.as_mut() {
            queue.issues.retain(|candidate| candidate.issue_id != id);
        }
        self.running.insert(
            id.clone(),
            Running {
                issue: issue.clone(),
                attempt,
                monitor,
                cancel,
                original_config: self.config.clone(),
                started: Instant::now(),
                started_at: Utc::now(),
                last_activity: None,
                last_event: None,
                session_id: None,
                pid: None,
                workspace: None,
                usage: TokenUsage::default(),
                turn_count: 0,
                stop: None,
            },
        );
        let known = self.known(&issue);
        known.status = "running";
        known.attempts = known.attempts.saturating_add(1);
        known.retry_attempt = attempt;
        known.last_error = None;
        self.record(&issue, "attempt_started", "Preparing workspace");
        Ok(())
    }

    fn worker_done(
        &mut self,
        result: Result<(Id, (String, Result<RunOutcome>)), tokio::task::JoinError>,
    ) {
        let (id, result) = match result {
            Ok((task, (issue, result))) => {
                self.worker_ids.remove(&task);
                (issue, result)
            }
            Err(error) => {
                let Some(issue) = self.worker_ids.remove(&error.id()) else {
                    return;
                };
                (
                    issue,
                    Err(anyhow::anyhow!("Worker task stopped unexpectedly")),
                )
            }
        };
        self.collect_telemetry();
        let Some(entry) = self.running.remove(&id) else {
            return;
        };
        self.archived_outputs
            .push_front(entry.monitor.output.clone());
        self.archived_outputs.truncate(MAX_ARCHIVED_OUTPUTS);
        self.totals.seconds_running += entry.started.elapsed().as_secs_f64();
        self.ledger_dirty = true;
        if self.shutting_down {
            return;
        }
        if matches!(entry.stop, Some(Stop::Terminal))
            || (!matches!(entry.stop, Some(Stop::Released))
                && contains_state(&self.config.tracker.terminal_states, &entry.issue.state))
        {
            self.dashboard_history.finish(&entry, "Terminal issue");
            self.cleanup(entry.issue.clone(), entry.original_config);
            self.release(&entry.issue, "Issue reached a terminal state");
            return;
        }
        if matches!(entry.stop, Some(Stop::Released)) {
            self.dashboard_history.finish(&entry, "Released");
            self.release(&entry.issue, "Issue is no longer eligible");
            return;
        }
        let forced = match entry.stop {
            Some(Stop::Stalled) => Some("Agent inactivity timeout"),
            Some(Stop::Budget) => Some("Token budget reached"),
            Some(Stop::Shutdown | Stop::Terminal | Stop::Released) => return,
            None => entry
                .original_config
                .agent
                .max_tokens_per_run
                .filter(|limit| entry.usage.total_tokens >= *limit)
                .map(|_| "Per-run token budget reached"),
        };
        if forced.is_none()
            && matches!(result, Ok(RunOutcome::Deliver))
            && let Some(repository) = delivery::repository(&self.config, &entry.issue)
        {
            self.deliveries.insert(entry.issue.id.clone(), repository);
            self.delivery_dirty = true;
            self.checkpoint_deliveries();
            self.dashboard_history.finish(&entry, "Ready to ship");
            self.retry(
                entry.issue,
                entry.original_config,
                1,
                None,
                RetryKind::Delivery,
            );
            return;
        }
        let error = result.err();
        let failure = if forced.is_some() || error.is_some() {
            let forced = forced.or_else(|| {
                error
                    .as_ref()
                    .filter(|error| error.to_string() == "Worker task stopped unexpectedly")
                    .map(|_| "Worker task stopped unexpectedly")
            });
            Some(self.record_failure(&entry, error.as_ref(), forced))
        } else {
            None
        };
        let attempt = if failure.is_some() {
            entry.attempt.unwrap_or(0).saturating_add(1)
        } else {
            1
        };
        self.dashboard_history.finish(
            &entry,
            if self.run_limit_reached(&entry.issue.id) {
                "On hold"
            } else if failure.is_some() {
                "Retry scheduled"
            } else {
                "Continued"
            },
        );
        self.retry(
            entry.issue,
            entry.original_config,
            attempt,
            failure,
            RetryKind::Run,
        );
    }

    fn record_failure(
        &mut self,
        entry: &Running,
        error: Option<&anyhow::Error>,
        forced: Option<&str>,
    ) -> String {
        let (stage, reason, entries) = entry.monitor.diagnostics.report(error, forced);
        self.failure_sequence = self.failure_sequence.wrapping_add(1);
        let ended_at = Utc::now();
        let id = crate::process::random_id().unwrap_or_else(|_| {
            format!(
                "{}-{}",
                self.dashboard_history.started_at.timestamp_micros(),
                self.failure_sequence
            )
        });
        let summary = FailureSummary {
            id,
            output_id: Some(entry.monitor.output.id.clone()),
            issue_identifier: entry.issue.identifier.clone(),
            session_id: entry.session_id.clone(),
            attempt: self
                .history
                .get(&entry.issue.id)
                .map_or(1, |known| known.attempts),
            started_at: entry.started_at,
            ended_at,
            stage,
            reason: reason.clone(),
        };
        tracing::warn!(
            issue_identifier = %summary.issue_identifier, failure_id = %summary.id,
            attempt = summary.attempt, stage = %summary.stage, reason = %summary.reason,
            "Worker attempt failed"
        );
        let logs = Arc::make_mut(&mut self.failure_logs);
        logs.push_front(FailureLog { summary, entries });
        logs.truncate(MAX_FAILURES);
        self.failure_dirty = true;
        self.checkpoint_failures();
        reason
    }

    fn checkpoint_failures(&mut self) {
        if !self.failure_dirty || self.failure_read_only {
            return;
        }
        if self
            .ledger
            .save_session_failures(self.failure_logs.as_ref())
            .is_ok()
        {
            self.failure_dirty = false;
            self.failure_storage_error = None;
        } else {
            if self.failure_storage_error.is_none() {
                tracing::warn!(
                    "Could not save session failure logs; retrying at the next checkpoint"
                );
            }
            self.failure_storage_error =
                Some("Failure logs could not be saved. Symphony will retry.");
        }
    }

    fn retry(
        &mut self,
        issue: Issue,
        workspace_config: Arc<Config>,
        attempt: u32,
        error: Option<String>,
        kind: RetryKind,
    ) {
        let delay = if error.is_some() {
            let power = attempt.saturating_sub(1).min(63);
            Duration::from_millis(
                10_000u64
                    .saturating_mul(1u64 << power)
                    .min(self.config.agent.max_retry_backoff_ms),
            )
        } else {
            CONTINUE_DELAY
        };
        let error = error.map(|error| self.redact(error));
        let held = kind == RetryKind::Run && self.run_limit_reached(&issue.id);
        let known = self.known(&issue);
        known.status = "retrying";
        known.retry_attempt = Some(attempt);
        known.last_error = error.clone();
        self.record(
            &issue,
            "retry_scheduled",
            if held {
                RUN_LIMIT_REACHED
            } else {
                error.as_deref().unwrap_or(match kind {
                    RetryKind::Run => "Continuation queued",
                    RetryKind::Delivery => "Pull request delivery queued",
                })
            },
        );
        self.retries.insert(
            issue.id.clone(),
            Retry {
                due: Instant::now() + delay,
                due_at: Utc::now()
                    .checked_add_signed(TimeDelta::from_std(delay).unwrap_or(TimeDelta::MAX))
                    .unwrap_or(DateTime::<Utc>::MAX_UTC),
                issue,
                workspace_config,
                attempt,
                error,
                expedited: false,
                kind,
            },
        );
    }

    fn release(&mut self, issue: &Issue, message: &str) {
        self.delivery_dirty |= self.deliveries.remove(&issue.id).is_some();
        let known = self.known(issue);
        known.status = "released";
        known.retry_attempt = None;
        self.record(issue, "issue_released", message);
        self.trim_history();
    }

    fn cleanup(&mut self, issue: Issue, config: Arc<Config>) {
        if !self.cleaning.insert(issue.id.clone()) {
            return;
        }
        let id = issue.id.clone();
        let _ = self.set_issue_runs(&id, 0);
        let remote = self.remote.clone();
        let task = self.cleanup_jobs.spawn(async move {
            if let Err(error) = remove_workspace(&config, remote.as_deref(), &issue).await {
                tracing::warn!(issue_id = %issue.id, issue_identifier = %issue.identifier,
                    %error, "Terminal workspace cleanup failed");
            }
            issue.id
        });
        self.cleanup_ids.insert(task.id(), id);
    }

    fn cleanup_done(&mut self, result: Result<(Id, String), tokio::task::JoinError>) {
        let id = match result {
            Ok((task, issue)) => {
                self.cleanup_ids.remove(&task);
                Some(issue)
            }
            Err(error) => self.cleanup_ids.remove(&error.id()),
        };
        if let Some(id) = id {
            self.cleaning.remove(&id);
        }
    }

    fn clean_finished_workspaces(&mut self) {
        if !self.cleanup_sweep.is_empty() {
            return;
        }
        let config = self.config.clone();
        let remote = self.remote.clone();
        let tracker = self.tracker.clone();
        let busy = self
            .running
            .keys()
            .chain(self.retries.keys())
            .chain(self.deliveries.keys())
            .chain(self.cleaning.iter())
            .cloned()
            .collect::<HashSet<_>>();
        self.cleanup_report = Some(json!({"status": "running"}));
        self.cleanup_sweep.spawn(async move {
            let local = WorkspaceSettings::local(&config);
            let (issues, unknown) = if let Some(remote) = &remote {
                let ids = remote.list(&config).await?;
                let issues = tracker.fetch_issues_by_ids(&ids).await?;
                let unknown = ids.len().saturating_sub(issues.len());
                (issues, unknown)
            } else if config.tracker.project_slug.is_some() {
                (tracker.fetch_issues_by_states(&config.tracker.terminal_states).await?, 0)
            } else {
                let ids = Workspace::routed_issue_ids(&local)?;
                let issues = tracker.fetch_issues_by_ids(&ids).await?;
                let unknown = ids.len().saturating_sub(issues.len());
                (issues, unknown)
            };
            let mut report = CleanupReport { skipped: unknown, ..CleanupReport::default() };
            for issue in issues {
                if busy.contains(&issue.id) || !contains_state(&config.tracker.terminal_states, &issue.state) {
                    report.skipped += 1;
                    continue;
                }
                if remote.is_none() {
                    match Workspace::exists(&local, &WorkspaceIssue::from(&issue)) {
                        Ok(false) => continue,
                        Ok(true) => {}
                        Err(_) => {
                            report.failed += 1;
                            continue;
                        }
                    }
                }
                let refreshed = match tracker.fetch_issues_by_ids(std::slice::from_ref(&issue.id)).await {
                    Ok(issues) => issues.into_iter().next(),
                    Err(_) => {
                        report.failed += 1;
                        continue;
                    }
                };
                let Some(issue) = refreshed.filter(|issue| contains_state(&config.tracker.terminal_states, &issue.state)) else {
                    report.skipped += 1;
                    continue;
                };
                let target = WorkspaceIssue::from(&issue);
                let result = if let Some(remote) = &remote {
                    remote.remove(&config, target).await
                } else {
                    Workspace::remove(&local, &target).await
                };
                match result {
                    Ok(()) => report.cleaned += 1,
                    Err(error) => {
                        report.failed += 1;
                        tracing::warn!(issue_identifier = %issue.identifier, %error, "Requested workspace cleanup failed");
                    }
                }
            }
            Ok(report)
        });
        self.publish();
    }

    fn cleanup_sweep_done(
        &mut self,
        result: Result<Result<CleanupReport>, tokio::task::JoinError>,
    ) {
        self.cleanup_report = Some(match result {
            Ok(Ok(report)) => json!({"status": "done", "report": report}),
            Ok(Err(error)) => {
                tracing::warn!(%error, "Could not list finished workspaces");
                json!({"status": "failed"})
            }
            Err(_) => json!({"status": "failed"}),
        });
        self.publish();
    }

    fn collect_telemetry(&mut self) {
        self.roll_budget_day();
        let mut activity = Vec::new();
        for entry in self.running.values_mut() {
            let telemetry = entry.monitor.telemetry.clone();
            let mut data = telemetry.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(workspace) = data.workspace.take() {
                activity.push((entry.issue.clone(), None, Some(workspace.clone())));
                entry.workspace = Some(workspace);
            }
            if let Some(issue) = data.latest_issue.take()
                && entry.stop.is_none()
                && issue.updated_at >= entry.issue.updated_at
            {
                entry.refresh_issue(&self.config, issue);
            }
            if let Some(last) = data.last_activity {
                entry.last_activity = Some(last);
            }
            entry.turn_count = data.turns;
            if entry.usage != data.usage {
                let delta = data
                    .usage
                    .total_tokens
                    .saturating_sub(entry.usage.total_tokens);
                let input = data
                    .usage
                    .input_tokens
                    .saturating_sub(entry.usage.input_tokens);
                let output = data
                    .usage
                    .output_tokens
                    .saturating_sub(entry.usage.output_tokens);
                self.totals.input_tokens = self.totals.input_tokens.saturating_add(input);
                self.totals.output_tokens = self.totals.output_tokens.saturating_add(output);
                self.dashboard_history
                    .record_tokens(Utc::now(), input, output, delta);
                self.totals.total_tokens = self.totals.total_tokens.saturating_add(delta);
                self.totals.daily_tokens = self.totals.daily_tokens.saturating_add(delta);
                entry.usage = data.usage;
                self.ledger_dirty = true;
            }
            if let Some(update) = data.rate_limits.take()
                && self
                    .rate_limits
                    .as_ref()
                    .is_none_or(|current| update.0 >= current.0)
            {
                self.rate_limits = Some(update);
            }
            for event in data.events.drain(..) {
                if let Some(pid) = event.codex_app_server_pid {
                    entry.pid = Some(pid);
                }
                if let Some(session_id) = event.session_id {
                    entry.session_id = Some(session_id);
                }
                let message = redact(event.message, &entry.original_config.tracker.api_key);
                let event = Activity {
                    at: event.timestamp,
                    event: event.event.into(),
                    message,
                    issue_identifier: Some(entry.issue.identifier.clone()),
                };
                entry.last_event = Some(event.clone());
                if matches!(
                    event.event.as_str(),
                    "session_started"
                        | "turn_completed"
                        | "turn_failed"
                        | "turn_cancelled"
                        | "turn_ended_with_error"
                        | "startup_failed"
                        | "approval_declined"
                        | "unsupported_tool_call"
                        | "turn_input_required"
                ) {
                    tracing::info!(issue_id = %entry.issue.id, issue_identifier = %entry.issue.identifier,
                        session_id = entry.session_id.as_deref().unwrap_or(""), event = %event.event,
                        "Codex session update");
                    activity.push((entry.issue.clone(), Some(event), None));
                }
            }
        }
        for (issue, event, workspace) in activity {
            if let Some(workspace) = workspace {
                self.known(&issue).workspace = Some(workspace);
            }
            if let Some(event) = event {
                self.push_event(&issue, event);
            }
        }
    }

    fn enforce_budgets_and_stalls(&mut self) {
        let paused = self.budget_error().is_some();
        let timeout = self.config.codex.stall_timeout_ms;
        for entry in self
            .running
            .values_mut()
            .filter(|entry| entry.stop.is_none())
        {
            if paused {
                stop(entry, Stop::Budget);
            } else if timeout > 0
                && entry.last_activity.unwrap_or(entry.started).elapsed()
                    > Duration::from_millis(timeout as u64)
            {
                stop(entry, Stop::Stalled);
            }
        }
    }

    fn roll_budget_day(&mut self) {
        let today = Utc::now().date_naive();
        if today > self.totals.budget_day {
            self.totals.budget_day = today;
            self.totals.daily_tokens = 0;
            self.ledger_dirty = true;
        }
    }

    fn checkpoint(&mut self) {
        self.checkpoint_failures();
        self.checkpoint_deliveries();
        if self.ledger_dirty {
            match self.ledger.save(self.totals) {
                Ok(()) => {
                    self.ledger_dirty = false;
                    self.ledger_error = None;
                }
                Err(error) => {
                    if self.ledger_error.is_none() {
                        tracing::error!(%error, "Usage ledger could not be persisted");
                    }
                    self.ledger_error = Some("Usage ledger unavailable. Dispatch paused.".into());
                }
            }
        }
    }

    fn checkpoint_deliveries(&mut self) {
        if self.delivery_dirty {
            match self.ledger.save_deliveries(&self.deliveries) {
                Ok(()) => self.delivery_dirty = false,
                Err(error) => tracing::warn!(%error, "Could not save pending deliveries"),
            }
        }
    }

    fn budget_error(&self) -> Option<&str> {
        if let Some(error) = &self.ledger_error {
            return Some(error);
        }
        let agent = &self.config.agent;
        if agent
            .max_total_tokens
            .is_some_and(|limit| self.totals.total_tokens >= limit)
        {
            return Some("Total token budget reached");
        }
        if agent
            .max_daily_tokens
            .is_some_and(|limit| self.totals.daily_tokens >= limit)
        {
            return Some("Daily token budget reached");
        }
        None
    }

    fn has_global_capacity(&self) -> bool {
        !self.dispatch_paused
            && self.running.len() < self.config.agent.max_concurrent_agents
            && self.budget_error().is_none()
            && self.reload_error.is_none()
    }

    fn has_state_capacity(&self, state: &str) -> bool {
        self.state_slots(state) > 0
    }

    fn state_slots(&self, state: &str) -> usize {
        let state = normalize_name(state);
        let limit = self
            .config
            .agent
            .max_concurrent_agents_by_state
            .get(&state)
            .copied()
            .unwrap_or(self.config.agent.max_concurrent_agents);
        let occupied = self
            .running
            .values()
            .filter(|entry| normalize_name(&entry.issue.state) == state)
            .count();
        limit.saturating_sub(occupied)
    }

    fn is_claimed(&self, issue: &Issue) -> bool {
        // A saved delivery reserves its issue even before its retry has been restored.
        self.cleaning.contains(&issue.id)
            || self.deliveries.contains_key(&issue.id)
            || self.running.contains_key(&issue.id)
            || self.retries.contains_key(&issue.id)
            || self
                .running
                .values()
                .any(|entry| entry.issue.identifier == issue.identifier)
            || self
                .retries
                .values()
                .any(|entry| entry.issue.identifier == issue.identifier)
    }

    fn finish_poll(&mut self) {
        if self.poll_error.is_none() {
            self.last_poll_at = Some(Utc::now());
        }
        self.schedule_poll();
    }

    fn schedule_poll(&mut self) {
        self.next_poll = Instant::now() + Duration::from_millis(self.config.polling.interval_ms);
    }

    fn poll_failed(&mut self, phase: &str, error: impl std::fmt::Display) {
        let message = self.redact(format!("{phase}: {error}"));
        if self.poll_error.as_deref() != Some(&message) {
            tracing::warn!(error = %message, "Tracker cycle failed");
        }
        self.poll_error = Some(message);
    }

    fn reload(&mut self) {
        let source = match read_workflow(&self.workflow) {
            Ok(source) => source,
            Err(error) => {
                self.source = None;
                self.reload_failed(error);
                return;
            }
        };
        if self.source.as_ref() == Some(&source) {
            return;
        }
        let next = Config::parse(&self.workflow, &source).and_then(|mut config| {
            if self.config.workspace.dashboard_routes {
                config.workspace.repositories = self.config.workspace.repositories.clone();
                config.workspace.dashboard_routes = true;
            }
            let defaults = RunSettings::from_config(&config);
            defaults.resolve(&self.run_overrides)?.apply(&mut config)?;
            Ok((config, defaults))
        });
        self.source = Some(source);
        let (next, defaults) = match next {
            Ok(config) => config,
            Err(error) => {
                self.reload_failed(error);
                return;
            }
        };
        self.run_defaults = defaults;
        self.apply_config(next);
        self.reload_error = None;
        tracing::info!(revision = self.revision, "Workflow configuration reloaded");
    }

    fn apply_config(&mut self, next: Config) {
        if !self.cleanup_sweep.is_empty()
            && (next.tracker.project_slug != self.config.tracker.project_slug
                || next.tracker.endpoint != self.config.tracker.endpoint
                || next.tracker.terminal_states != self.config.tracker.terminal_states
                || next.workspace.root != self.config.workspace.root)
        {
            self.cleanup_sweep.abort_all();
        }
        if next.tracker.kind != self.config.tracker.kind
            || next.tracker.project_slug != self.config.tracker.project_slug
            || next.tracker.endpoint != self.config.tracker.endpoint
        {
            for entry in self.running.values_mut() {
                stop(entry, Stop::Released);
            }
            for (_, retry) in std::mem::take(&mut self.retries) {
                self.release(&retry.issue, "Tracker scope changed");
            }
        } else if next.workspace.repositories != self.config.workspace.repositories
            || next.awaiting_repository_routes() != self.config.awaiting_repository_routes()
        {
            let obsolete_route = |issue: &Issue| {
                next.awaiting_repository_routes()
                    || (issue.repository.is_none() && !next.workspace.repositories.is_empty())
                    || next.workspace.repository_for_labels(&issue.labels)
                        != issue.repository.as_ref()
            };
            for entry in self.running.values_mut() {
                if !matches!(entry.stop, Some(Stop::Terminal)) && obsolete_route(&entry.issue) {
                    stop(entry, Stop::Released);
                }
            }
            let obsolete_retries = self
                .retries
                .iter()
                .filter(|(_, retry)| obsolete_route(&retry.issue))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            for id in obsolete_retries {
                if let Some(retry) = self.retries.remove(&id) {
                    self.release(&retry.issue, "Repository routing changed");
                }
            }
        }
        if next.server.host != self.config.server.host
            || next.server.port != self.config.server.port
        {
            tracing::info!("HTTP listener settings changed. Restart to apply them.");
        }
        self.tracker_jobs.abort_all();
        self.revision = self.revision.wrapping_add(1);
        let next = Arc::new(next);
        self.tracker = self.tracker.reconfigure(next.clone());
        self.config = next;
        self.candidates = None;
        self.next_poll = Instant::now();
    }

    fn repository_settings(&self) -> Value {
        let config = &self.config;
        let workspace = &config.workspace;
        let version = json!([
            workspace.repositories,
            workspace.dashboard_routes,
            config.tracker.project_slug,
            config.tracker.required_labels,
        ]);
        json!({
            "version": format!("{:x}", Sha256::digest(version.to_string())),
            "source": if workspace.dashboard_routes { "dashboard" } else if workspace.repositories.is_empty() { "default" } else { "workflow" },
            "awaiting_routes": config.awaiting_repository_routes(),
            "required_labels": config.tracker.required_labels,
        })
    }

    fn run_settings_version(&self) -> String {
        let inputs = json!([self.run_defaults, self.run_overrides]);
        format!("{:x}", Sha256::digest(inputs.to_string()))
    }

    fn run_settings(&self) -> Value {
        json!({
            "generated_at": Utc::now(),
            "version": self.run_settings_version(),
            "values": RunSettings::from_config(&self.config),
            "active_states": self.config.tracker.active_states,
            "overridden": self.run_overrides.keys().collect::<Vec<_>>(),
        })
    }

    fn save_run_settings(
        &mut self,
        version: &str,
        changes: Option<RunOverrides>,
    ) -> Result<Value, RunSettingsError> {
        self.reload();
        if self.run_settings_version() != version {
            return Err(RunSettingsError::Conflict);
        }
        let (overrides, settings) = match changes {
            Some(changes) => self
                .run_defaults
                .update(self.run_overrides.clone(), changes)
                .map_err(|error| RunSettingsError::Invalid(error.to_string()))?,
            None => (RunOverrides::new(), self.run_defaults.clone()),
        };
        if self.run_overrides != overrides {
            let mut next = self.config.as_ref().clone();
            settings
                .apply(&mut next)
                .map_err(|error| RunSettingsError::Invalid(self.redact(error.to_string())))?;
            let persisted = self.ledger.save_run_settings(&overrides);
            if persisted.is_ok()
                || self
                    .ledger
                    .load_run_settings()
                    .is_ok_and(|saved| saved == overrides)
            {
                self.run_overrides = overrides;
                self.apply_config(next);
                self.publish();
            }
            if let Err(error) = persisted {
                tracing::error!(%error, "Could not persist run settings");
                return Err(RunSettingsError::Storage);
            }
        }
        Ok(self.run_settings())
    }

    fn save_repository_routes(
        &mut self,
        version: &str,
        routes: RepositoryRoutes,
    ) -> Result<Value, RepositoryUpdateError> {
        self.reload();
        if self.repository_settings()["version"].as_str() != Some(version) {
            return Err(RepositoryUpdateError::Conflict);
        }
        if !self.config.workspace.dashboard_routes || self.config.workspace.repositories != routes {
            let persisted = self.ledger.save_repository_routes(&routes);
            // If the rename succeeded and directory sync failed, keep dispatch aligned with the file.
            if persisted.is_ok()
                || self
                    .ledger
                    .load_repository_routes()
                    .is_ok_and(|saved| saved.as_ref() == Some(&routes))
            {
                let mut next = self.config.as_ref().clone();
                next.workspace.repositories = routes;
                next.workspace.dashboard_routes = true;
                self.apply_config(next);
                self.publish();
            }
            if let Err(error) = persisted {
                tracing::error!(%error, "Could not persist repository settings");
                return Err(RepositoryUpdateError::Storage);
            }
            tracing::info!(
                routes = self.config.workspace.repositories.len(),
                "Saved repository routing from dashboard"
            );
        }
        Ok(json!({
            "generated_at": Utc::now(),
            "repository_routes": self.config.workspace.repositories,
            "repository_settings": self.repository_settings(),
        }))
    }

    fn reload_failed(&mut self, error: anyhow::Error) {
        let message = self.redact(format!("Workflow reload: {error:#}"));
        if self.reload_error.as_deref() != Some(&message) {
            tracing::error!(error = %message, "Workflow reload failed. Using the last valid workflow.");
        }
        self.reload_error = Some(message);
    }

    fn redact(&self, message: String) -> String {
        redact(message, &self.config.tracker.api_key)
    }

    fn known(&mut self, issue: &Issue) -> &mut KnownIssue {
        if !self.history.contains_key(&issue.id) {
            self.history_order.push_back(issue.id.clone());
        }
        let known = self
            .history
            .entry(issue.id.clone())
            .or_insert_with(|| KnownIssue {
                issue: issue.clone(),
                workspace: None,
                attempts: 0,
                retry_attempt: None,
                status: "released",
                last_error: None,
                events: VecDeque::new(),
            });
        if known.issue.repository != issue.repository {
            known.workspace = None;
        }
        known.issue = issue.clone();
        known
    }

    fn record(&mut self, issue: &Issue, event: &str, message: &str) {
        tracing::info!(issue_id = %issue.id, issue_identifier = %issue.identifier,
            session_id = self.running.get(&issue.id).and_then(|running| running.session_id.as_deref()).unwrap_or(""),
            event, message, "Issue state changed");
        self.push_event(
            issue,
            Activity {
                at: Utc::now(),
                event: event.into(),
                message: message.into(),
                issue_identifier: Some(issue.identifier.clone()),
            },
        );
    }

    fn push_event(&mut self, issue: &Issue, event: Activity) {
        let entry = self.known(issue);
        if entry.events.len() >= 24 {
            entry.events.pop_back();
        }
        entry.events.push_front(event.clone());
        if self.events.len() == MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(event);
    }

    fn trim_history(&mut self) {
        let mut next = self.history_order.len();
        while self.history.len() > MAX_HISTORY && next > 0 {
            next -= 1;
            let Some(id) = self.history_order.pop_front() else {
                break;
            };
            if self.running.contains_key(&id) || self.retries.contains_key(&id) {
                self.history_order.push_back(id);
            } else {
                self.history.remove(&id);
            }
        }
    }

    fn queue_view(&self) -> Option<QueueView<'_>> {
        let queue = self.candidates.as_ref()?;
        let eligible = queue.issues.iter().filter(|issue| {
            !self.running.contains_key(&issue.issue_id)
                && !self.retries.contains_key(&issue.issue_id)
                && !self.cleaning.contains(&issue.issue_id)
        });
        let stale_after = Duration::from_millis(self.config.polling.interval_ms)
            .max(IDLE_QUEUE_INTERVAL)
            .saturating_mul(2);
        Some(QueueView {
            captured_at: queue.captured_at,
            stale: self.poll_error.is_some()
                || self.reload_error.is_some()
                || queue.captured.elapsed() > stale_after,
            count: eligible.clone().count(),
            urgent_count: eligible
                .clone()
                .filter(|issue| issue.priority == Some(1))
                .count(),
            repository_blocked: queue.repository_blocked,
            issues: eligible.take(QUEUE_DISPLAY_LIMIT).collect(),
        })
    }

    fn publish(&self) {
        let mut running = self.running.values().collect::<Vec<_>>();
        running.sort_by_key(|entry| entry.started);
        let mut retrying = self.retries.values().collect::<Vec<_>>();
        retrying.sort_by_key(|entry| (self.retry_held(entry), entry.due));
        let error = self
            .reload_error
            .as_deref()
            .or(self.poll_error.as_deref())
            .or(self.budget_error());
        let health = if error.is_some() {
            "degraded"
        } else if self.last_poll_at.is_some() {
            "healthy"
        } else {
            "starting"
        };
        let seconds = self.totals.seconds_running
            + running
                .iter()
                .map(|entry| entry.started.elapsed().as_secs_f64())
                .sum::<f64>();
        let now = Utc::now();
        let queue = self.queue_view();
        let outputs: HashMap<_, _> = self
            .archived_outputs
            .iter()
            .chain(running.iter().map(|entry| &entry.monitor.output))
            .map(|output| (output.id.clone(), output.clone()))
            .collect();
        let state = json!({
            "generated_at": now,
            "counts": { "running": running.len(), "retrying": retrying.len() },
            "dispatch_paused": self.dispatch_paused,
            "running": running.iter().map(|entry| entry.view()).collect::<Vec<_>>(),
            "retrying": retrying.iter().map(|entry| entry.view(self.retry_held(entry))).collect::<Vec<_>>(),
            "codex_totals": {
                "input_tokens": self.totals.input_tokens, "output_tokens": self.totals.output_tokens,
                "total_tokens": self.totals.total_tokens, "seconds_running": seconds,
            },
            "rate_limits": self.rate_limits.as_ref().map(|(_, limits)| limits),
            "health": {
                "status": health, "last_poll_at": self.last_poll_at, "last_error": error,
                "tracker": self.config.tracker.kind, "poll_interval_ms": self.config.polling.interval_ms,
                "tracker_scope": if self.config.tracker.project_slug.is_some() { "project" } else { "workspace" },
            },
            "repository_routes": self.config.workspace.repositories,
            "repository_settings": self.repository_settings(),
            "run_settings": self.run_settings(),
            "workspace_cleanup": self.cleanup_report,
            "limits": {
                "max_concurrent_agents": self.config.agent.max_concurrent_agents,
                "max_total_tokens": self.config.agent.max_total_tokens,
                "max_tokens_per_run": self.config.agent.max_tokens_per_run,
                "max_daily_tokens": self.config.agent.max_daily_tokens,
                "daily_tokens": self.totals.daily_tokens, "budget_day": self.totals.budget_day,
            },
            "recent_events": self.events,
            "dispatch_queue": queue,
            "run_flow": self.flow.view(),
            "usage_history": self.dashboard_history.usage_view(now),
            "completed_sessions": self.dashboard_history.sessions,
            "failed_sessions": self.failure_logs.iter().map(|log| &log.summary).collect::<Vec<_>>(),
            "output_ids": outputs.keys().collect::<Vec<_>>(),
            "failure_log_storage_error": self.failure_storage_error,
        });
        let mut latest_failures = HashMap::new();
        for log in self.failure_logs.iter() {
            latest_failures
                .entry(log.summary.issue_identifier.as_str())
                .or_insert(log.summary.id.as_str());
        }
        let mut issues = HashMap::new();
        for (id, record) in &self.history {
            let active = self.running.get(id);
            let retry = self.retries.get(id);
            let issue = active
                .map(|entry| &entry.issue)
                .or_else(|| retry.map(|entry| &entry.issue))
                .unwrap_or(&record.issue);
            let view = json!({
                "issue_identifier": issue.identifier, "issue_id": id, "issue_title": issue.title,
                "issue_url": issue.url, "repository": issue.repository, "status": record.status,
                "workspace": { "path": record.workspace },
                "attempts": { "restart_count": record.attempts.saturating_sub(1),
                    "current_retry_attempt": record.retry_attempt },
                "running": active.map(Running::view), "retry": retry.map(|retry| retry.view(self.retry_held(retry))),
                "latest_failure_id": latest_failures.get(issue.identifier.as_str()),
                "recent_events": record.events, "last_error": record.last_error,
                "tracked": { "state": issue.state, "labels": issue.labels, "priority": issue.priority },
            });
            issues.insert(issue.identifier.clone(), view);
        }
        if let Some(queue) = queue {
            for issue in queue.issues {
                issues
                    .entry(issue.issue_identifier.clone())
                    .or_insert_with(|| {
                        json!({
                            "issue_identifier": issue.issue_identifier, "issue_id": issue.issue_id,
                            "issue_title": issue.issue_title, "issue_url": issue.issue_url,
                            "repository": issue.repository, "status": "queued",
                            "latest_failure_id": latest_failures.get(issue.issue_identifier.as_str()),
                            "tracked": { "state": issue.state, "priority": issue.priority },
                        })
                    });
            }
        }
        self.snapshots.send_replace(Arc::new(Snapshot {
            state,
            issues,
            tracker: Some(self.tracker.clone()),
            failure_logs: self.failure_logs.clone(),
            outputs,
        }));
    }
}

async fn remove_workspace(
    config: &Config,
    remote: Option<&RemoteWorker>,
    issue: &Issue,
) -> Result<()> {
    if let Some(remote) = remote {
        for delay in [2, 5] {
            if remote
                .remove(config, WorkspaceIssue::from(issue))
                .await
                .is_ok()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        return remote.remove(config, WorkspaceIssue::from(issue)).await;
    }
    Workspace::remove(
        &WorkspaceSettings::local(config),
        &WorkspaceIssue::from(issue),
    )
    .await
}

impl Running {
    fn refresh_issue(&mut self, config: &Config, mut issue: Issue) {
        let terminal = contains_state(&config.tracker.terminal_states, &issue.state);
        let runnable = is_runnable(config, &issue);
        let route_changed = issue.repository != self.issue.repository;
        issue.repository.clone_from(&self.issue.repository);
        self.issue = issue;
        if terminal {
            stop(self, Stop::Terminal);
        } else if !runnable || route_changed {
            stop(self, Stop::Released);
        }
    }

    fn view(&self) -> Value {
        json!({
            "issue_id": self.issue.id, "issue_identifier": self.issue.identifier,
            "issue_title": self.issue.title, "issue_url": self.issue.url, "state": self.issue.state,
            "repository": self.issue.repository,
            "workspace": { "path": self.workspace }, "session_id": self.session_id,
            "output_id": self.monitor.output.id,
            "model": self.original_config.codex.model,
            "codex_app_server_pid": self.pid, "turn_count": self.turn_count,
            "last_event": self.last_event.as_ref().map(|event| &event.event),
            "last_message": self.last_event.as_ref().map(|event| &event.message),
            "last_event_at": self.last_event.as_ref().map(|event| event.at),
            "started_at": self.started_at, "tokens": self.usage, "stopping": self.stop.is_some(),
        })
    }
}

impl Retry {
    fn view(&self, held: bool) -> Value {
        json!({
            "issue_id": self.issue.id, "issue_identifier": self.issue.identifier,
            "issue_title": self.issue.title, "issue_url": self.issue.url, "state": self.issue.state,
            "repository": self.issue.repository,
            "attempt": self.attempt, "due_at": self.due_at, "error": self.error,
            "expedited": self.expedited,
            "delivery": self.kind == RetryKind::Delivery,
            "held": held,
        })
    }
}

fn stop(entry: &mut Running, reason: Stop) {
    if entry.stop.is_none() || matches!(reason, Stop::Terminal | Stop::Released) {
        entry.stop = Some(reason);
    }
    entry.cancel.cancel();
}

fn dispatch_order(left: &Issue, right: &Issue) -> Ordering {
    let priority = |issue: &Issue| {
        issue
            .priority
            .filter(|value| (1..=4).contains(value))
            .unwrap_or(5)
    };
    priority(left)
        .cmp(&priority(right))
        .then_with(|| match (left.created_at, right.created_at) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| left.identifier.cmp(&right.identifier))
}

pub fn is_runnable(config: &Config, issue: &Issue) -> bool {
    !issue.repository_blocked && tracker_eligible(config, issue)
}

pub fn is_deliverable(config: &Config, issue: &Issue) -> bool {
    !issue.repository_blocked
        && tracker_scope_matches(config, issue)
        && (contains_state(&config.tracker.active_states, &issue.state)
            || normalize_name(&issue.state) == "in review")
}

fn tracker_eligible(config: &Config, issue: &Issue) -> bool {
    contains_state(&config.tracker.active_states, &issue.state)
        && tracker_scope_matches(config, issue)
}

fn tracker_scope_matches(config: &Config, issue: &Issue) -> bool {
    issue.dispatchable
        && !contains_state(&config.tracker.terminal_states, &issue.state)
        && config.tracker.required_labels.iter().all(|label| {
            let label = normalize_name(label);
            !label.is_empty() && issue.labels.contains(&label)
        })
}

pub fn read_workflow(path: &Path) -> Result<String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    const MAX_SIZE: u64 = 1024 * 1024;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("missing_workflow_file: could not open {}", path.display()))?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "workflow must be a regular file"
    );
    let mut source = String::new();
    file.take(MAX_SIZE + 1).read_to_string(&mut source)?;
    anyhow::ensure!(source.len() as u64 <= MAX_SIZE, "workflow exceeds 1 MiB");
    Ok(source)
}

fn redact(message: String, secret: &str) -> String {
    let message = if secret.is_empty() {
        message
    } else {
        message.replace(secret, "[redacted]")
    };
    message
        .chars()
        .take(400)
        .filter(|ch| !ch.is_control())
        .collect()
}

#[cfg(test)]
mod dashboard_history_tests {
    use super::*;

    #[test]
    fn dashboard_history_aggregates_usage_and_expires_old_buckets() {
        let mut history = DashboardHistory::new();
        let start = DateTime::from_timestamp(USAGE_BUCKET_SECONDS * 2, 0).unwrap();
        history.record_tokens(start, 100, 10, 110);
        history.record_tokens(start + TimeDelta::seconds(1), 30, 5, 35);
        let view = history.usage_view(start);
        assert_eq!(view["points"].as_array().unwrap().len(), 1);
        assert_eq!(
            view["points"][0]["tokens"],
            json!({
                "input_tokens": 130, "output_tokens": 15, "total_tokens": 145,
            })
        );

        let expiry = start + TimeDelta::seconds(USAGE_BUCKET_SECONDS * USAGE_BUCKETS);
        assert!(
            history.usage_view(expiry)["points"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for index in 0..=USAGE_BUCKETS {
            history.record_tokens(
                start + TimeDelta::seconds(index * USAGE_BUCKET_SECONDS),
                1,
                1,
                2,
            );
        }
        assert_eq!(history.usage.len(), USAGE_BUCKETS as usize);
        assert_eq!(
            history.usage_view(expiry)["points"][0]["start"],
            start.timestamp() + USAGE_BUCKET_SECONDS
        );
    }
}
