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
    agent::{Event, EventSink, Session, TokenUsage},
    config::Config,
    orchestrator::is_runnable,
    tracker::{Issue, Tracker},
    workspace::Workspace,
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
}

impl Monitor {
    pub fn new(signal: Arc<Notify>) -> Self {
        Self {
            telemetry: Arc::default(),
            signal,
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
}

impl Worker {
    pub async fn run(mut self) -> Result<()> {
        let prompt = self.config.render_prompt(&self.issue, self.attempt)?;
        let workspace = Workspace::prepare(
            &self.config,
            &self.issue.id,
            &self.issue.identifier,
            &self.cancel,
        )
        .await?;
        self.monitor
            .update(|data| data.workspace = Some(workspace.path.clone()));
        let result = match workspace.before_run(&self.config, &self.cancel).await {
            Ok(()) => self.run_session(&workspace, &prompt).await,
            Err(error) => Err(error),
        };
        workspace.after_run(&self.config).await;
        result
    }

    async fn run_session(&mut self, workspace: &Workspace, prompt: &str) -> Result<()> {
        let monitor = self.monitor.clone();
        let cancellation = self.cancel.clone();
        let token_limit = self.config.agent.max_tokens_per_run;
        let events: EventSink = Box::new(move |mut event| {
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
        let mut session = Session::start(
            &self.config,
            &workspace.validated_path()?,
            &workspace.temp_directory()?,
            &format!("{}: {}", self.issue.identifier, self.issue.title),
            &self.cancel,
            events,
        )
        .await?;
        let result = self.run_turns(&mut session, prompt).await;
        session.shutdown().await;
        result
    }

    async fn run_turns(&mut self, session: &mut Session, prompt: &str) -> Result<()> {
        for turn in 0..self.config.agent.max_turns {
            let guidance = if turn == 0 { prompt } else { CONTINUE };
            session.turn(guidance, &self.cancel).await?;
            let ids = [self.issue.id.clone()];
            let refreshed = tokio::select! {
                _ = self.cancel.cancelled() => anyhow::bail!("Worker cancelled"),
                result = self.tracker.fetch_issues_by_ids(&ids) => result?,
            };
            let Some(issue) = refreshed.into_iter().next() else {
                return Ok(());
            };
            self.monitor
                .update(|data| data.latest_issue = Some(issue.clone()));
            if !is_runnable(&self.config, &issue) {
                break;
            }
            self.issue = issue;
        }
        Ok(())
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
