use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::Result;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{
    agent::{Event, Session, SessionObserver, TokenUsage},
    config::Config,
    delivery::{self, DELIVERY_PROMPT},
    orchestrator::is_runnable,
    output::Transcript,
    remote::RemoteWorker,
    session_log::{Diagnostics, Phase},
    tracker::{Issue, Tracker},
    workspace::{Workspace, WorkspaceIssue, WorkspaceSettings},
};

const CONTINUE: &str = "Continue the existing issue from the current workspace and conversation. Follow the workflow and finish any remaining work. Stop once the requested changes and handoff are complete.";

#[derive(Default)]
pub struct Telemetry {
    pub workspace: Option<PathBuf>,
    pub last_activity: Option<Instant>,
    pub events: VecDeque<Event>,
    pub usage: TokenUsage,
    pub last_reported: TokenUsage,
    pub rate_limits: Option<(chrono::DateTime<chrono::Utc>, serde_json::Value)>,
    pub turns: u32,
    pub latest_issue: Option<Issue>,
}

#[derive(Clone)]
pub struct Monitor {
    pub telemetry: Arc<Mutex<Telemetry>>,
    pub signal: Arc<Notify>,
    pub diagnostics: Diagnostics,
    pub output: Arc<Transcript>,
}

impl Monitor {
    pub fn new(signal: Arc<Notify>, output: Arc<Transcript>) -> Self {
        Self {
            telemetry: Arc::default(),
            signal,
            diagnostics: Diagnostics::default(),
            output,
        }
    }

    pub fn update(&self, apply: impl FnOnce(&mut Telemetry)) {
        apply(
            &mut self
                .telemetry
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        self.signal.notify_one();
    }
}

pub struct Worker {
    pub issue: Issue,
    pub attempt: Option<u32>,
    pub config: Arc<Config>,
    pub tracker: Tracker,
    pub cancel: CancellationToken,
    pub monitor: Monitor,
    pub remote: Option<Arc<RemoteWorker>>,
}

#[derive(PartialEq, Eq)]
pub enum RunOutcome {
    Continue,
    Deliver,
}

impl Worker {
    pub async fn run(mut self) -> Result<RunOutcome> {
        self.monitor.diagnostics.phase(Phase::Prompt);
        let prompt = self.config.render_prompt(&self.issue, self.attempt)?;
        let target = WorkspaceIssue::from(&self.issue);
        let title = format!("{}: {}", self.issue.identifier, self.issue.title);
        if let Some(remote) = &self.remote {
            let mut session = Session::start_remote(
                &self.config,
                remote,
                target,
                &title,
                &self.cancel,
                self.observer(),
            )
            .await?;
            self.monitor
                .update(|data| data.workspace = Some(session.workspace().to_owned()));
            let result = self.run_turns(&mut session, &prompt).await;
            session.shutdown().await;
            return result;
        }
        self.monitor.diagnostics.phase(Phase::Workspace);
        let mut settings = WorkspaceSettings::local(&self.config);
        settings.diagnostics = Some(self.monitor.diagnostics.clone());
        let workspace = Workspace::prepare(&settings, &target, &self.cancel)
            .await
            .inspect_err(|error| self.record_workspace_failure(error))?;
        self.monitor
            .update(|data| data.workspace = Some(workspace.path.clone()));
        self.monitor.diagnostics.phase(Phase::BeforeRun);
        let result = match workspace.before_run(&settings, &self.cancel).await {
            Ok(()) => self.run_session(&workspace, &title, &prompt).await,
            Err(error) => {
                self.record_workspace_failure(&error);
                Err(error)
            }
        };
        workspace.after_run(&settings).await;
        result
    }

    fn record_workspace_failure(&self, error: &anyhow::Error) {
        let log = &self.monitor.diagnostics;
        log.record_workspace_failure(log.workspace_failure(error));
    }

    async fn run_session(
        &mut self,
        workspace: &Workspace,
        title: &str,
        prompt: &str,
    ) -> Result<RunOutcome> {
        let mut session = Session::start(
            &self.config,
            &workspace.validated_path()?,
            &workspace.temp_directory()?,
            title,
            &self.cancel,
            self.observer(),
        )
        .await?;
        let result = self.run_turns(&mut session, prompt).await;
        session.shutdown().await;
        result
    }

    fn observer(&self) -> SessionObserver {
        let monitor = self.monitor.clone();
        let cancellation = self.cancel.clone();
        let token_limit = self.config.agent.max_tokens_per_run;
        let events = Box::new(move |mut event: Event| {
            monitor.update(|data| {
                data.last_activity = Some(Instant::now());
                if event.event == "session_started" {
                    data.turns = data.turns.saturating_add(1);
                }
                if let Some(usage) = event.usage {
                    apply_usage(&mut data.usage, &mut data.last_reported, usage);
                    if token_limit.is_some_and(|limit| data.usage.total_tokens >= limit) {
                        cancellation.cancel();
                    }
                }
                if let Some(limits) = event.rate_limits.take() {
                    data.rate_limits = Some((event.timestamp, limits));
                }
                if data.events.len() == 32 {
                    data.events.pop_front();
                }
                data.events.push_back(event);
            });
        });
        SessionObserver {
            events,
            diagnostics: self.monitor.diagnostics.clone(),
            output: self.monitor.output.clone(),
        }
    }

    async fn run_turns(&mut self, session: &mut Session, prompt: &str) -> Result<RunOutcome> {
        let can_deliver = self.config.tracker.completion_state().is_some()
            && delivery::repository(&self.config, &self.issue).is_some();
        let turn_limit = self.config.agent.max_turns;
        let mut turn = 0u32;
        while turn_limit == 0 || turn < turn_limit {
            let guidance = if turn == 0 { prompt } else { CONTINUE };
            let delivery_guidance;
            let guidance = if can_deliver {
                delivery_guidance = format!("{guidance}\n\n{DELIVERY_PROMPT}");
                &delivery_guidance
            } else {
                guidance
            };
            turn = turn.saturating_add(1);
            self.monitor.diagnostics.phase(Phase::Turn);
            self.monitor.diagnostics.turn(turn);
            session.turn(guidance, &self.cancel).await?;
            if can_deliver && session.delivery_requested() && !self.cancel.is_cancelled() {
                return Ok(RunOutcome::Deliver);
            }
            self.monitor.diagnostics.phase(Phase::Tracker);
            let ids = [self.issue.id.clone()];
            let refreshed = tokio::select! {
                _ = self.cancel.cancelled() => anyhow::bail!("Worker cancelled"),
                result = self.tracker.fetch_issues_by_ids(&ids) => result?,
            };
            let Some(issue) = refreshed.into_iter().next() else {
                return Ok(RunOutcome::Continue);
            };
            self.monitor
                .update(|data| data.latest_issue = Some(issue.clone()));
            if issue.repository != self.issue.repository || !is_runnable(&self.config, &issue) {
                break;
            }
            self.issue = issue;
        }
        Ok(RunOutcome::Continue)
    }
}

fn apply_usage(total: &mut TokenUsage, previous: &mut TokenUsage, current: TokenUsage) {
    accumulate(
        &mut total.input_tokens,
        &mut previous.input_tokens,
        current.input_tokens,
    );
    accumulate(
        &mut total.output_tokens,
        &mut previous.output_tokens,
        current.output_tokens,
    );
    accumulate(
        &mut total.total_tokens,
        &mut previous.total_tokens,
        current.total_tokens,
    );
}

fn accumulate(total: &mut u64, previous: &mut u64, current: u64) {
    *total = total.saturating_add(current.saturating_sub(*previous));
    *previous = (*previous).max(current);
}
