use std::{
    collections::VecDeque,
    os::unix::process::ExitStatusExt,
    process::ExitStatus,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::ChildStderr,
    task::JoinHandle,
};

use crate::tracker::TrackerError;

mod workspace_failure;
pub use workspace_failure::{WorkspaceFailure, WorkspaceProblem, WorkspaceStep};

pub const MAX_FAILURES: usize = 128;
const MAX_ENTRIES: usize = 40;
const MAX_DIAGNOSTIC_LINE: usize = 4 * 1024;
const REMOTE_PREFIX: &str = "symphony-diagnostic: ";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Prompt,
    Workspace,
    BeforeRun,
    Remote,
    Startup,
    Turn,
    Tracker,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prompt => "Prepare the workflow prompt",
            Self::Workspace => "Prepare the workspace",
            Self::BeforeRun => "Run the before_run hook",
            Self::Remote => "Connect to the SSH worker",
            Self::Startup => "Start and initialize Codex",
            Self::Turn => "Run the Codex turn",
            Self::Tracker => "Refresh the issue from Linear",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hook {
    RepositoryClone,
    RepositoryWorktree,
    AfterCreate,
    BeforeRun,
    AfterRun,
    BeforeRemove,
}

impl Hook {
    fn label(self) -> &'static str {
        match self {
            Self::RepositoryClone => "Repository clone",
            Self::RepositoryWorktree => "Git worktree setup",
            Self::AfterCreate => "after_create hook",
            Self::BeforeRun => "before_run hook",
            Self::AfterRun => "after_run hook",
            Self::BeforeRemove => "before_remove hook",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "repository_clone" => Self::RepositoryClone,
            "repository_worktree" => Self::RepositoryWorktree,
            "after_create" => Self::AfterCreate,
            "before_run" => Self::BeforeRun,
            "after_run" => Self::AfterRun,
            "before_remove" => Self::BeforeRemove,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Codex,
    Ssh,
    Hook(Hook),
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Ssh => "SSH",
            Self::Hook(hook) => hook.label(),
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hint {
    HostKey,
    SshAuthentication,
    Authentication,
    AccessDenied,
    RateLimited,
    ModelUnavailable,
    ContextLimit,
    SpendLimit,
    ProviderUnavailable,
    Network,
    Certificate,
    MissingCommand,
    MissingRepository,
    DiskFull,
    Permission,
    Sandbox,
    Timeout,
    Protocol,
    OutputClosed,
    Interrupted,
    InputRequired,
    UnsupportedRequest,
    Unclassified,
}

impl Hint {
    fn message(self) -> &'static str {
        match self {
            Self::HostKey => "SSH host key verification failed",
            Self::SshAuthentication => "The SSH server rejected public-key authentication",
            Self::Authentication => "Authentication failed",
            Self::AccessDenied => "The request was denied or access is insufficient",
            Self::RateLimited => "A rate limit or usage quota was reached",
            Self::ModelUnavailable => "The configured model is unavailable",
            Self::ContextLimit => "The model context limit was exceeded",
            Self::SpendLimit => "A provider spend limit was reached",
            Self::ProviderUnavailable => "The provider is overloaded or unavailable",
            Self::Network => "Could not reach the configured service",
            Self::Certificate => "Certificate validation failed",
            Self::MissingCommand => "The configured command was not found",
            Self::MissingRepository => "The repository or requested ref was not found",
            Self::DiskFull => "The filesystem is out of space or over quota",
            Self::Permission => "The process was denied permission",
            Self::Sandbox => "The Codex sandbox could not run the requested action",
            Self::Timeout => "The operation timed out",
            Self::Protocol => "The process returned an invalid or rejected protocol response",
            Self::OutputClosed => "The process closed its output unexpectedly",
            Self::Interrupted => "The Codex turn was interrupted",
            Self::InputRequired => "The turn required operator input",
            Self::UnsupportedRequest => "The app-server requested an unsupported operation",
            Self::Unclassified => {
                "Diagnostic output was received without a recognized error category"
            }
        }
    }
}

fn http_status(lowercase: &str) -> Option<u16> {
    ["http ", "status code ", "status ", "status=", "status: "]
        .into_iter()
        .find_map(|marker| {
            let (_, suffix) = lowercase.split_once(marker)?;
            let digits = suffix
                .as_bytes()
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits != 3 {
                return None;
            }
            suffix[..digits]
                .parse::<u16>()
                .ok()
                .filter(|status| (400..=599).contains(status))
        })
}

fn classify(text: &str) -> Option<Hint> {
    let text = text.to_ascii_lowercase();
    let contains = |patterns: &[&str]| patterns.iter().any(|pattern| text.contains(pattern));
    let status = http_status(&text);
    let http = |code| status == Some(code);
    Some(
        if contains(&[
            "host key verification failed",
            "remote host identification has changed",
        ]) {
            Hint::HostKey
        } else if contains(&[
            "permission denied (publickey",
            "too many authentication failures",
        ]) {
            Hint::SshAuthentication
        } else if http(401)
            || contains(&[
                "unauthorized",
                "invalid api key",
                "authentication failed",
                "could not read username",
                "could not read password",
                "invalid username or token",
            ])
        {
            Hint::Authentication
        } else if http(403) || contains(&["access denied", "insufficient permissions"]) {
            Hint::AccessDenied
        } else if http(429)
            || contains(&[
                "rate limit",
                "usage limit",
                "insufficient_quota",
                "too many requests",
            ])
        {
            Hint::RateLimited
        } else if contains(&["spend limit", "spend_limit"]) {
            Hint::SpendLimit
        } else if contains(&[
            "model_not_found",
            "model is unavailable",
            "model not found",
            "model does not exist",
        ]) {
            Hint::ModelUnavailable
        } else if contains(&[
            "context window",
            "context length",
            "context_window_exceeded",
        ]) {
            Hint::ContextLimit
        } else if [500, 502, 503, 504].into_iter().any(http)
            || contains(&["overloaded", "service unavailable"])
        {
            Hint::ProviderUnavailable
        } else if contains(&[
            "repository not found",
            "couldn't find remote ref",
            "not a valid object name",
        ]) {
            Hint::MissingRepository
        } else if contains(&["no space left", "disk quota exceeded"]) {
            Hint::DiskFull
        } else if contains(&[
            "codex_not_found",
            "command not found",
            "executable file not found",
        ]) {
            Hint::MissingCommand
        } else if contains(&["sandbox", "operation not permitted"]) {
            Hint::Sandbox
        } else if contains(&["permission denied", "read-only file system"]) {
            Hint::Permission
        } else if contains(&[
            "certificate verification",
            "certificate verify failed",
            "invalid peer certificate",
        ]) {
            Hint::Certificate
        } else if contains(&[
            "timed out",
            "timeout",
            "went silent",
            "did not respond in time",
        ]) {
            Hint::Timeout
        } else if contains(&[
            "connection refused",
            "network is unreachable",
            "no route to host",
            "could not resolve host",
            "could not resolve hostname",
            "temporary failure in name resolution",
            "connection reset",
            "transport request failed",
            "error sending request",
        ]) {
            Hint::Network
        } else if contains(&["turn_input_required"]) {
            Hint::InputRequired
        } else if contains(&["turn_cancelled", "interrupted the turn"]) {
            Hint::Interrupted
        } else if contains(&["unsupported app-server request", "unsupported tool call"]) {
            Hint::UnsupportedRequest
        } else if contains(&["port_exit", "stdout closed", "stdin closed"]) {
            Hint::OutputClosed
        } else if contains(&[
            "response_error",
            "json-rpc",
            "worker rejected the protocol",
            "no valid ssh worker response",
        ]) {
            Hint::Protocol
        } else {
            return None;
        },
    )
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Note {
    WorkspaceStep {
        step: WorkspaceStep,
    },
    WorkspaceFailure {
        failure: WorkspaceFailure,
    },
    LegacyWorkspaceFailure,
    Phase {
        phase: Phase,
    },
    Hook {
        hook: Hook,
    },
    Turn {
        number: u32,
    },
    Hint {
        source: Source,
        hint: Hint,
    },
    Exit {
        source: Source,
        code: Option<i32>,
        signal: Option<i32>,
    },
    Rejected {
        operation: RpcOperation,
        code: i64,
    },
    Http {
        status: u16,
    },
    CommandFailed {
        code: i64,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RpcOperation {
    Initialize,
    Login,
    StartThread,
    NameThread,
    StartTurn,
    Other,
}

impl RpcOperation {
    fn label(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Login => "account/login/start",
            Self::StartThread => "thread/start",
            Self::NameThread => "thread/name/set",
            Self::StartTurn => "turn/start",
            Self::Other => "request",
        }
    }
}

impl Note {
    fn message(self) -> String {
        match self {
            Self::Phase { phase } => phase.label().into(),
            Self::WorkspaceStep { step } => step.label().into(),
            Self::WorkspaceFailure { failure } => {
                format!("{}: {}", failure.step.label(), failure.reason())
            }
            Self::LegacyWorkspaceFailure => {
                "The SSH worker returned no structured filesystem error".into()
            }
            Self::Hook { hook } => format!("Running {}", hook.label()),
            Self::Turn { number } => format!("Started turn {number}"),
            Self::Hint { source, hint } => format!("{}: {}", source.label(), hint.message()),
            Self::Exit {
                source,
                code: Some(code),
                ..
            } => format!("{} exited with code {code}", source.label()),
            Self::Exit {
                source,
                signal: Some(signal),
                ..
            } => format!("{} stopped with signal {signal}", source.label()),
            Self::Exit { source, .. } => format!("{} exited without an exit code", source.label()),
            Self::Rejected { operation, code } => format!(
                "Codex rejected {} (JSON-RPC code {code})",
                operation.label()
            ),
            Self::Http { status } => {
                let detail = match status {
                    401 => " (authentication failed)",
                    403 => " (access denied)",
                    404 => " (endpoint or model not found)",
                    429 => " (rate limit or quota)",
                    500..=599 => " (provider error)",
                    _ => "",
                };
                format!("Model endpoint returned HTTP {status}{detail}")
            }
            Self::CommandFailed { code } => {
                format!("A command in the turn exited with code {code}")
            }
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Entry {
    pub at: DateTime<Utc>,
    pub message: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct FailureSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_id: Option<String>,
    pub issue_identifier: String,
    pub session_id: Option<String>,
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub stage: String,
    pub reason: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct FailureLog {
    #[serde(flatten)]
    pub summary: FailureSummary,
    pub entries: Vec<Entry>,
}

#[derive(Default)]
struct Trace {
    phase: Option<Phase>,
    workspace_step: Option<WorkspaceStep>,
    hook: Option<Hook>,
    entries: VecDeque<(DateTime<Utc>, Note)>,
}

#[derive(Clone, Default)]
pub struct Diagnostics {
    state: Arc<Mutex<Trace>>,
    // Remote workers forward only typed events over SSH stderr. The protocol stays on stdout.
    forward: bool,
}

impl Diagnostics {
    pub fn remote() -> Self {
        Self {
            forward: true,
            ..Self::default()
        }
    }

    fn record(&self, note: Note) {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            match note {
                Note::Phase { phase } => {
                    state.phase = Some(phase);
                    state.workspace_step = None;
                    state.hook = None;
                }
                Note::WorkspaceStep { step } => {
                    state.workspace_step = Some(step);
                    state.hook = None;
                }
                Note::Hook { hook } => {
                    if let Some(step) = hook.workspace_step() {
                        state.workspace_step = Some(step);
                        state.hook = Some(hook);
                    }
                }
                _ => {}
            }
            state.entries.push_back((Utc::now(), note));
            if state.entries.len() > MAX_ENTRIES {
                state.entries.pop_front();
            }
        }
        if self.forward
            && let Ok(encoded) = serde_json::to_string(&note)
        {
            use std::io::Write;
            // Do not panic or terminate the remote session if SSH has disconnected.
            let _ = writeln!(std::io::stderr().lock(), "{REMOTE_PREFIX}{encoded}");
        }
    }

    pub fn phase(&self, phase: Phase) {
        self.record(Note::Phase { phase });
    }

    pub fn remote_phase_hint(&self, phase: Phase) {
        let needs_phase = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            matches!(state.phase, None | Some(Phase::Remote)) && state.workspace_step.is_none()
        };
        if needs_phase {
            self.phase(phase);
        }
    }

    pub fn workspace_step(&self, step: WorkspaceStep) {
        self.record(Note::WorkspaceStep { step });
    }

    fn known_workspace_failure(
        state: &Trace,
        problem: WorkspaceProblem,
    ) -> Option<WorkspaceFailure> {
        let step = state.workspace_step?;
        let hook = state.hook;
        let mut failure = WorkspaceFailure {
            step,
            problem,
            hook,
            hint: None,
            exit_code: None,
            signal: None,
        };
        if let Some(hook) = hook {
            for (_, note) in state.entries.iter().rev() {
                match note {
                    Note::Hint {
                        source: Source::Hook(current),
                        hint,
                    } if hook.label() == current.label()
                        && *hint != Hint::Unclassified
                        && failure.hint.is_none() =>
                    {
                        failure.hint = Some(*hint);
                    }
                    Note::Exit {
                        source: Source::Hook(current),
                        code,
                        signal,
                    } if hook.label() == current.label()
                        && failure.exit_code.is_none()
                        && failure.signal.is_none() =>
                    {
                        failure.exit_code = *code;
                        failure.signal = *signal;
                    }
                    Note::Hook { hook: current } if current.workspace_step().is_some() => break,
                    Note::Phase { .. } | Note::WorkspaceStep { .. } => break,
                    _ => {}
                }
            }
        }
        Some(failure)
    }

    pub fn workspace_failure(&self, error: &anyhow::Error) -> WorkspaceFailure {
        let problem = WorkspaceProblem::from_error(error);
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::known_workspace_failure(&state, problem).unwrap_or(WorkspaceFailure {
            step: WorkspaceStep::ValidateCheckout,
            problem,
            hook: None,
            hint: None,
            exit_code: None,
            signal: None,
        })
    }

    pub fn record_workspace_failure(&self, failure: WorkspaceFailure) {
        self.record(Note::WorkspaceFailure { failure });
    }

    pub fn legacy_workspace_failure(&self) {
        self.record(Note::LegacyWorkspaceFailure);
    }

    pub fn hook(&self, hook: Hook) {
        self.record(Note::Hook { hook });
    }

    pub fn turn(&self, number: u32) {
        self.record(Note::Turn { number });
    }

    pub fn exit(&self, source: Source, status: ExitStatus) {
        self.record(Note::Exit {
            source,
            code: status.code(),
            signal: status.signal(),
        });
    }

    pub fn request_rejected(&self, method: &str, code: i64, message: Option<&str>) {
        let operation = match method {
            "initialize" => RpcOperation::Initialize,
            "account/login/start" => RpcOperation::Login,
            "thread/start" => RpcOperation::StartThread,
            "thread/name/set" => RpcOperation::NameThread,
            "turn/start" => RpcOperation::StartTurn,
            _ => RpcOperation::Other,
        };
        self.record(Note::Rejected { operation, code });
        self.classified_provider_error(message);
    }

    pub fn classified_provider_error(&self, message: Option<&str>) {
        if let Some(message) = message {
            if let Some(status) = http_status(&message.to_ascii_lowercase()) {
                self.http(u64::from(status));
            } else if let Some(hint) = classify(message) {
                self.record(Note::Hint {
                    source: Source::Codex,
                    hint,
                });
            }
        }
    }

    pub fn http(&self, status: u64) {
        if (400..=599).contains(&status) {
            self.record(Note::Http {
                status: status as u16,
            });
        }
    }

    pub fn command_failed(&self, code: i64) {
        if code != 0 {
            self.record(Note::CommandFailed { code });
        }
    }

    pub fn report(
        &self,
        error: Option<&anyhow::Error>,
        forced: Option<&str>,
    ) -> (String, String, Vec<Entry>) {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let relevant = || {
            state
                .entries
                .iter()
                .rev()
                .take_while(|(_, note)| !matches!(note, Note::Phase { .. }))
        };
        let workspace = relevant().find_map(|(_, note)| match note {
            Note::WorkspaceFailure { failure } => Some(*failure),
            _ => None,
        });
        let legacy = relevant().any(|(_, note)| matches!(note, Note::LegacyWorkspaceFailure));
        let legacy_details = legacy
            .then(|| Self::known_workspace_failure(&state, WorkspaceProblem::Unspecified))
            .flatten();
        let workspace = workspace.or(legacy_details);
        let stage = workspace
            .map(|failure| failure.step.label())
            .or_else(|| state.phase.map(Phase::label))
            .unwrap_or("Run the worker");
        let categorized = error.and_then(|error| {
            error
                .downcast_ref::<TrackerError>()
                .map(ToString::to_string)
                .or_else(|| {
                    classify(&format!("{error:#}"))
                        .filter(|hint| !matches!(hint, Hint::Protocol | Hint::OutputClosed))
                        .map(|hint| hint.message().to_owned())
                })
        });
        let phase_entries = || {
            state
                .entries
                .iter()
                .rev()
                .take_while(|(_, note)| !matches!(note, Note::Phase { .. }))
        };
        let evidence = |prefer_hints: bool| {
            phase_entries().find_map(|(_, note)| match note {
                Note::Hint {
                    source: Source::Hook(Hook::AfterRun | Hook::BeforeRemove),
                    ..
                }
                | Note::Exit {
                    source: Source::Hook(Hook::AfterRun | Hook::BeforeRemove),
                    ..
                } => None,
                Note::Hint { hint, .. } if prefer_hints && *hint != Hint::Unclassified => {
                    Some(note.message())
                }
                Note::Http { .. } if prefer_hints => Some(note.message()),
                Note::Rejected { .. } | Note::Exit { .. } if !prefer_hints => Some(note.message()),
                _ => None,
            })
        };
        let reason = forced
            .map(str::to_owned)
            .or_else(|| workspace.map(WorkspaceFailure::reason))
            .or(categorized)
            .or_else(|| evidence(true))
            .or_else(|| evidence(false))
            .or_else(|| {
                error
                    .and_then(|error| classify(&format!("{error:#}")))
                    .map(|hint| hint.message().to_owned())
            })
            .unwrap_or_else(|| {
                if legacy {
                    "The SSH worker rejected workspace setup without reporting the cause. Update its Symphony binary to get the exact failing step.".into()
                } else {
                    format!("Failed during: {stage}")
                }
            });
        let entries = state
            .entries
            .iter()
            .map(|(at, note)| Entry {
                at: *at,
                message: note.message(),
            })
            .collect();
        (stage.into(), reason, entries)
    }

    pub fn capture(&self, stderr: Option<ChildStderr>, source: Source) -> Option<StderrCapture> {
        let mut reader = BufReader::new(stderr?);
        let log = self.clone();
        let mut last_hint = None;
        Some(StderrCapture(tokio::spawn(async move {
            let mut line = Vec::new();
            let mut truncated = false;
            loop {
                let Ok(bytes) = reader.fill_buf().await else {
                    break;
                };
                if bytes.is_empty() {
                    if !line.is_empty() && !truncated {
                        log.stderr_line(source, &line, &mut last_hint);
                    }
                    break;
                }
                let end = bytes.iter().position(|byte| *byte == b'\n');
                let len = end.unwrap_or(bytes.len());
                if !truncated && line.len() + len <= MAX_DIAGNOSTIC_LINE {
                    line.extend_from_slice(&bytes[..len]);
                } else {
                    truncated = true;
                }
                if end.is_some() {
                    if !truncated {
                        log.stderr_line(source, &line, &mut last_hint);
                    }
                    line.clear();
                    truncated = false;
                }
                reader.consume(len + usize::from(end.is_some()));
            }
        })))
    }

    fn stderr_line(&self, source: Source, line: &[u8], last: &mut Option<Hint>) {
        let text = String::from_utf8_lossy(line);
        if matches!(source, Source::Ssh)
            && let Some(encoded) = text.strip_prefix(REMOTE_PREFIX)
            && let Ok(note) = serde_json::from_str::<Note>(encoded)
        {
            self.record(note);
            return;
        }
        if matches!(source, Source::Ssh) && self.legacy_hook_event(&text) {
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        let hint = classify(&text).unwrap_or(Hint::Unclassified);
        if Some(hint) != *last && (hint != Hint::Unclassified || last.is_none()) {
            self.record(Note::Hint { source, hint });
            *last = Some(hint);
        }
    }
    fn legacy_hook_event(&self, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let fields = &value["fields"];
        let Some(hook) = fields["hook"].as_str().and_then(Hook::from_name) else {
            return false;
        };
        match fields["message"].as_str() {
            Some("Running workspace hook") => self.hook(hook),
            Some("Workspace hook failed") => {
                let Some(error) = fields["error"].as_str() else {
                    return true;
                };
                if let Some(code) = error
                    .strip_prefix("workspace hook exited with exit status: ")
                    .and_then(|value| value.parse::<u8>().ok())
                {
                    self.record(Note::Exit {
                        source: Source::Hook(hook),
                        code: Some(i32::from(code)),
                        signal: None,
                    });
                }
                if let Some(hint) = classify(error) {
                    self.record(Note::Hint {
                        source: Source::Hook(hook),
                        hint,
                    });
                }
            }
            _ => return false,
        }
        true
    }
}

pub struct StderrCapture(JoinHandle<()>);

impl StderrCapture {
    pub async fn finish(mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(250), &mut self.0).await;
    }
}

impl Drop for StderrCapture {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_classify_provider_and_ssh_failures_without_forwarding_output() {
        let log = Diagnostics::default();
        log.phase(Phase::Remote);
        let mut last = None;
        log.stderr_line(
            Source::Ssh,
            b"private-data Permission denied (publickey).",
            &mut last,
        );
        log.stderr_line(
            Source::Ssh,
            b"symphony-diagnostic: {\"kind\":\"phase\",\"phase\":\"startup\"}",
            &mut last,
        );
        log.request_rejected(
            "turn/start",
            -32603,
            Some("HTTP 429 on https://example.test/private-data"),
        );
        let (phase, reason, entries) = log.report(None, None);
        assert_eq!(phase, "Start and initialize Codex");
        assert!(reason.contains("HTTP 429") && reason.contains("rate limit"));
        assert!(entries[1].message.contains("public-key authentication"));
        assert!(
            entries
                .iter()
                .any(|entry| entry.message.contains("JSON-RPC code -32603"))
        );
        assert!(
            !serde_json::to_string(&entries)
                .unwrap()
                .contains("private-data")
        );
    }
    #[test]
    fn legacy_worker_hook_exit_is_recovered_without_copying_raw_output() {
        let log = Diagnostics::default();
        log.phase(Phase::Remote);
        let mut last = None;
        log.stderr_line(Source::Ssh, br#"{"fields":{"message":"Running workspace hook","hook":"repository_worktree","issue_id":"private-data"}}"#, &mut last);
        log.stderr_line(Source::Ssh, br#"{"fields":{"message":"Workspace hook failed","hook":"repository_worktree","error":"workspace hook exited with exit status: 128","issue_id":"private-data"}}"#, &mut last);
        log.remote_phase_hint(Phase::Workspace);
        log.legacy_workspace_failure();
        let (phase, reason, entries) =
            log.report(Some(&anyhow::anyhow!("remote setup failed")), None);
        assert_eq!(phase, "Clone the bare repository and create its worktree");
        assert_eq!(reason, "Git worktree setup exited with code 128");
        assert!(
            !serde_json::to_string(&entries)
                .unwrap()
                .contains("private-data")
        );
    }

    #[test]
    fn filesystem_error_retains_the_exact_workspace_checkpoint() {
        let log = Diagnostics::default();
        log.phase(Phase::Workspace);
        log.workspace_step(WorkspaceStep::Lease);
        let error = anyhow::Error::new(std::io::Error::from_raw_os_error(libc::EWOULDBLOCK));
        log.record_workspace_failure(log.workspace_failure(&error));
        let (stage, reason, _) = log.report(Some(&error), None);
        assert_eq!(stage, "Acquire the workspace lock");
        assert_eq!(reason, "Another worker holds the workspace lock");
    }

    #[test]
    fn older_worker_without_details_gets_actionable_fallback() {
        let log = Diagnostics::default();
        log.phase(Phase::Workspace);
        log.legacy_workspace_failure();
        let (_, reason, _) = log.report(None, None);
        assert!(reason.contains("Update its Symphony binary"));
    }
}
