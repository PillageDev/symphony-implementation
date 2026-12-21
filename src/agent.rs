use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    time::{Instant, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::Config,
    output::Transcript,
    process::{self, ProcessGroup},
    remote::{RemoteWorker, WorkerStream},
    session_log::{Diagnostics, Phase, Source, StderrCapture},
    workspace::WorkspaceIssue,
};

const MAX_FRAME_BYTES: usize = 10 * 1024 * 1024;
const MAX_MALFORMED_FRAMES: u8 = 16;
const EVENT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug)]
pub struct Event {
    pub event: &'static str,
    pub timestamp: DateTime<Utc>,
    pub codex_app_server_pid: Option<u32>,
    pub session_id: Option<String>,
    pub message: String,
    pub usage: Option<TokenUsage>,
    pub rate_limits: Option<Value>,
}

pub type EventSink = Box<dyn Fn(Event) + Send + Sync>;

pub struct SessionObserver {
    pub events: EventSink,
    pub diagnostics: Diagnostics,
    pub output: std::sync::Arc<Transcript>,
}

enum ReadDeadline {
    Request(Instant),
    Silence(Duration),
}

struct TurnCompletion {
    id: String,
    status: TurnStatus,
}

enum TurnStatus {
    Completed,
    Failed(&'static str),
    Interrupted,
}

struct Transport {
    child: ProcessGroup,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    cwd: String,
    git_dir: Option<PathBuf>,
    shutdown_timeout: Option<Duration>,
    stderr: Option<StderrCapture>,
}

#[derive(Serialize, Deserialize)]
pub struct AppServer {
    command: String,
    base_url: Option<String>,
    ephemeral_auth: bool,
}

impl AppServer {
    fn new(config: &Config, ephemeral_auth: bool) -> Self {
        Self {
            command: config.codex.command.clone(),
            base_url: config.codex.base_url.clone(),
            ephemeral_auth,
        }
    }
}

pub struct Session {
    child: ProcessGroup,
    pid: Option<u32>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    shutdown_timeout: Option<Duration>,
    cwd: String,
    approval_policy: Value,
    turn_sandbox: Option<Value>,
    read_timeout: Duration,
    turn_timeout: Duration,
    thread_id: String,
    last_turn_id: Option<String>,
    turn_in_flight: bool,
    pending_completion: Option<TurnCompletion>,
    delivery_turn: Option<String>,
    next_id: u64,
    malformed_frames: u8,
    last_activity_event: Option<Instant>,
    usage: Option<TokenUsage>,
    canonical_usage_seen: bool,
    events: EventSink,
    diagnostics: Diagnostics,
    output: std::sync::Arc<Transcript>,
    stderr: Option<StderrCapture>,
}

impl Session {
    pub async fn start(
        config: &Config,
        workspace: &Path,
        temp_directory: &Path,
        title: &str,
        cancel: &CancellationToken,
        observer: SessionObserver,
    ) -> Result<Self> {
        let api_key = login_key(config);
        observer.diagnostics.phase(Phase::Startup);
        let launch = Self::launch(
            config,
            workspace,
            temp_directory,
            api_key.is_some(),
            cancel,
            &observer.diagnostics,
        );
        Self::connect(config, title, api_key, cancel, launch, observer).await
    }

    pub async fn start_remote(
        config: &Config,
        worker: &RemoteWorker,
        issue: WorkspaceIssue,
        title: &str,
        cancel: &CancellationToken,
        observer: SessionObserver,
    ) -> Result<Self> {
        let api_key = login_key(config);
        observer.diagnostics.phase(Phase::Remote);
        let launch = worker
            .open(
                config,
                issue,
                AppServer::new(config, api_key.is_some()),
                cancel,
                &observer.diagnostics,
            )
            .await
            .map(
                |WorkerStream {
                     child,
                     stdin,
                     stdout,
                     cwd,
                     git_dir,
                     stderr,
                 }| Transport {
                    child,
                    stdin,
                    stdout,
                    cwd,
                    git_dir: Some(git_dir),
                    stderr,
                    shutdown_timeout: Some(
                        Duration::from_millis(config.hooks.timeout_ms) + Duration::from_secs(4),
                    ),
                },
            );
        if launch.is_ok() {
            observer.diagnostics.phase(Phase::Startup);
        }
        Self::connect(config, title, api_key, cancel, launch, observer).await
    }

    pub fn workspace(&self) -> &Path {
        Path::new(&self.cwd)
    }

    async fn connect(
        config: &Config,
        title: &str,
        api_key: Option<String>,
        cancel: &CancellationToken,
        launch: Result<Transport>,
        observer: SessionObserver,
    ) -> Result<Self> {
        let SessionObserver {
            events,
            diagnostics,
            output,
        } = observer;
        let Transport {
            child,
            stdin,
            stdout,
            cwd,
            git_dir,
            shutdown_timeout,
            stderr,
        } = match launch {
            Ok(transport) => transport,
            Err(error) => {
                events(Event {
                    event: "startup_failed",
                    timestamp: Utc::now(),
                    codex_app_server_pid: None,
                    session_id: None,
                    message: error.to_string(),
                    usage: None,
                    rate_limits: None,
                });
                return Err(error);
            }
        };
        let pid = if shutdown_timeout.is_none() {
            child.id()
        } else {
            None
        };
        let mut session = Self {
            child,
            pid,
            stdin,
            stdout,
            shutdown_timeout,
            cwd,
            approval_policy: config.codex.approval_policy.clone(),
            turn_sandbox: worker_sandbox(config, git_dir.as_deref()),
            read_timeout: Duration::from_millis(config.codex.read_timeout_ms),
            turn_timeout: Duration::from_millis(config.codex.turn_timeout_ms),
            thread_id: String::new(),
            last_turn_id: None,
            turn_in_flight: false,
            pending_completion: None,
            delivery_turn: None,
            next_id: 1,
            malformed_frames: 0,
            last_activity_event: None,
            usage: None,
            canonical_usage_seen: false,
            events,
            diagnostics,
            output,
            stderr,
        };
        if let Err(error) = session
            .initialize(config, title, api_key.as_deref(), cancel)
            .await
        {
            session.emit("startup_failed", error.to_string(), None, None);
            session.shutdown().await;
            return Err(error);
        }
        Ok(session)
    }

    fn launch(
        config: &Config,
        workspace: &Path,
        temp_directory: &Path,
        ephemeral_auth: bool,
        cancel: &CancellationToken,
        diagnostics: &Diagnostics,
    ) -> Result<Transport> {
        if cancel.is_cancelled() {
            bail!("turn_cancelled: the worker was cancelled before launch");
        }
        let cwd = workspace
            .to_str()
            .filter(|_| workspace.is_absolute() && workspace.is_dir())
            .ok_or_else(|| {
                anyhow!("invalid_workspace_cwd: expected an absolute workspace directory")
            })?
            .to_owned();

        let mut child = AppServer::new(config, ephemeral_auth).spawn(
            workspace,
            temp_directory,
            &config.tracker.secret_env,
        )?;
        let stderr = diagnostics.capture(child.stderr.take(), Source::Codex);
        let stdin = child
            .stdin
            .take()
            .context("port_exit: missing app-server stdin")?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .context("port_exit: missing app-server stdout")?,
        );
        Ok(Transport {
            child,
            stdin,
            stdout,
            cwd,
            git_dir: None,
            shutdown_timeout: None,
            stderr,
        })
    }

    async fn initialize(
        &mut self,
        config: &Config,
        title: &str,
        api_key: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "symphony",
                    "title": "Symphony",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "capabilities": {
                    "optOutNotificationMethods": ["turn/diff/updated"]
                }
            }),
            cancel,
        )
        .await?;
        self.send(
            &json!({"method":"initialized"}),
            Instant::now() + self.read_timeout,
            cancel,
        )
        .await?;
        if let Some(api_key) = api_key {
            self.request(
                "account/login/start",
                json!({ "type": "apiKey", "apiKey": api_key }),
                cancel,
            )
            .await?;
        }
        let mut params = json!({
                    "cwd": self.cwd,
                    "approvalPolicy": self.approval_policy,
                    "sandbox": config.codex.thread_sandbox,
                    "config": {
                        "shell_environment_policy": {
                            "ignore_default_excludes": false,
                            "exclude": ["OPENAI_API_KEY", "CODEX_API_KEY"]
                        }
                    },
                    "ephemeral": false
        });
        if let Some(model) = &config.codex.model {
            params["model"] = json!(model);
        }
        let started = self.request("thread/start", params, cancel).await?;
        self.thread_id = identity(&started, "/thread/id", "thread/start")?.to_owned();

        let name: String = title
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        if !name.is_empty() {
            self.request(
                "thread/name/set",
                json!({ "threadId": self.thread_id, "name": name }),
                cancel,
            )
            .await?;
        }
        Ok(())
    }

    pub async fn turn(&mut self, prompt: &str, cancel: &CancellationToken) -> Result<()> {
        let result = self.run_turn(prompt, cancel).await;
        if let Some(turn_id) = self.last_turn_id.as_ref()
            && self.turn_in_flight
        {
            let id = self.next_id;
            self.next_id += 1;
            let request = json!({
                "id": id,
                "method": "turn/interrupt",
                "params": { "threadId": self.thread_id, "turnId": turn_id }
            });
            let _ = self
                .send(
                    &request,
                    Instant::now() + Duration::from_millis(250),
                    &CancellationToken::new(),
                )
                .await;
        }
        self.turn_in_flight = false;
        let event = match &result {
            Ok(()) => ("turn_completed", "Turn complete".to_owned()),
            Err(error) => {
                let message = error.to_string();
                let event = match message.split(':').next() {
                    Some("turn_failed") => "turn_failed",
                    Some("turn_cancelled") => "turn_cancelled",
                    Some("turn_input_required") => "turn_input_required",
                    _ => "turn_ended_with_error",
                };
                (event, message)
            }
        };
        self.emit(event.0, event.1, None, None);
        result
    }

    async fn run_turn(&mut self, prompt: &str, cancel: &CancellationToken) -> Result<()> {
        self.pending_completion = None;
        self.delivery_turn = None;
        let mut params = json!({
            "threadId": self.thread_id,
            "cwd": self.cwd,
            "approvalPolicy": self.approval_policy,
            "input": [{ "type": "text", "text": prompt, "text_elements": [] }]
        });
        if let Some(sandbox) = &self.turn_sandbox {
            params["sandboxPolicy"] = sandbox.clone();
        }
        let reply = self.request("turn/start", params, cancel).await?;
        let turn_id = identity(&reply, "/turn/id", "turn/start")?.to_owned();
        self.last_turn_id = Some(turn_id.clone());
        self.turn_in_flight = true;
        self.emit("session_started", "Turn started".to_owned(), None, None);

        if let Some(completion) = self.pending_completion.take()
            && completion.id == turn_id
        {
            self.turn_in_flight = false;
            return turn_result(completion.status);
        }

        loop {
            let Some(message) = self
                .receive(ReadDeadline::Silence(self.turn_timeout), cancel)
                .await?
            else {
                continue;
            };
            self.handle_message(&message, Instant::now() + self.read_timeout, cancel)
                .await?;
            if let Some(completion) = self.pending_completion.take()
                && completion.id == turn_id
            {
                self.turn_in_flight = false;
                return turn_result(completion.status);
            }
        }
    }

    pub fn delivery_requested(&self) -> bool {
        self.delivery_turn.is_some() && self.delivery_turn == self.last_turn_id
    }

    pub async fn shutdown(mut self) {
        let exited = if let Some(deadline) = self.shutdown_timeout {
            drop(self.stdin);
            timeout(deadline, self.child.wait()).await.is_ok()
        } else {
            false
        };
        if !exited {
            self.child.terminate();
            let _ = timeout(Duration::from_secs(3), self.child.wait()).await;
        }
        if let Some(stderr) = self.stderr.take() {
            stderr.finish().await;
        }
    }

    async fn request(
        &mut self,
        method: &'static str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let deadline = Instant::now() + self.read_timeout;
        self.send(
            &json!({ "id": id, "method": method, "params": params }),
            deadline,
            cancel,
        )
        .await?;
        loop {
            let Some(message) = self
                .receive(ReadDeadline::Request(deadline), cancel)
                .await?
            else {
                continue;
            };
            if message.get("method").is_none() && message["id"].as_u64() == Some(id) {
                if let Some(error) = message.get("error") {
                    let code = error["code"].as_i64().unwrap_or(-32603);
                    self.diagnostics
                        .request_rejected(method, code, error["message"].as_str());
                    bail!("response_error: {method} rejected the request (JSON-RPC code {code})");
                }
                return message.get("result").cloned().ok_or_else(|| {
                    anyhow!("response_error: {method} response is missing its result")
                });
            }
            self.handle_message(&message, deadline, cancel).await?;
        }
    }

    async fn send(
        &mut self,
        message: &Value,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut line = serde_json::to_vec(message)?;
        if line.len() >= MAX_FRAME_BYTES {
            bail!("response_error: outgoing app-server frame exceeds 10 MiB");
        }
        line.push(b'\n');
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("turn_cancelled: the worker was cancelled"),
            _ = tokio::time::sleep_until(deadline) => bail!("response_timeout: app-server stdin did not accept the request"),
            result = self.stdin.write_all(&line) => {
                result.map_err(|_| anyhow!("port_exit: app-server stdin closed"))?;
            }
        }
        Ok(())
    }

    async fn receive(
        &mut self,
        deadline: ReadDeadline,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>> {
        let mut frame = Vec::new();
        loop {
            let (read_at, timeout_error) = match deadline {
                ReadDeadline::Request(at) => (
                    at,
                    "response_timeout: the app-server did not respond in time",
                ),
                ReadDeadline::Silence(duration) => (
                    Instant::now() + duration,
                    "turn_timeout: the app-server stream went silent",
                ),
            };
            let available = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("turn_cancelled: the worker was cancelled"),
                _ = tokio::time::sleep_until(read_at) => bail!(timeout_error),
                result = self.stdout.fill_buf() => result.map_err(|_| anyhow!("port_exit: unable to read app-server stdout"))?,
            };
            if available.is_empty() {
                let status = timeout_at(
                    read_at.min(Instant::now() + Duration::from_millis(100)),
                    self.child.wait(),
                )
                .await
                .ok()
                .and_then(Result::ok);
                if let Some(status) = status {
                    let source = if self.shutdown_timeout.is_some() {
                        Source::Ssh
                    } else {
                        Source::Codex
                    };
                    self.diagnostics.exit(source, status);
                }
                if status.and_then(|status| status.code()) == Some(127) {
                    bail!("codex_not_found: the configured command was not found");
                }
                bail!("port_exit: app-server stdout closed");
            }
            let delimiter = available.iter().position(|&byte| byte == b'\n');
            let len = delimiter.map_or(available.len(), |index| index + 1);
            if frame.len() + len > MAX_FRAME_BYTES {
                bail!("response_error: app-server frame exceeds 10 MiB");
            }
            frame.extend_from_slice(&available[..len]);
            self.stdout.consume(len);
            if delimiter.is_some() {
                break;
            }
        }
        match serde_json::from_slice::<Value>(&frame) {
            Ok(message)
                if message["method"].is_string()
                    || (valid_request_id(&message["id"])
                        && (message.get("result").is_some() || message["error"].is_object())) =>
            {
                self.malformed_frames = 0;
                Ok(Some(message))
            }
            _ => {
                self.malformed_frames += 1;
                self.emit_activity("malformed", "Ignored invalid app-server JSON");
                if self.malformed_frames >= MAX_MALFORMED_FRAMES {
                    bail!("response_error: app-server sent too many invalid JSON-RPC messages");
                }
                Ok(None)
            }
        }
    }

    async fn handle_message(
        &mut self,
        message: &Value,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            self.emit_activity("other_message", "Received an unmatched app-server response");
            return Ok(());
        };
        if let Some(id) = message.get("id").filter(|id| valid_request_id(id)) {
            return self.handle_request(id, method, deadline, cancel).await;
        }

        let params = &message["params"];
        if let Some(thread) = params["threadId"].as_str()
            && !self.thread_id.is_empty()
            && thread != self.thread_id
        {
            return Ok(());
        }
        if !self.thread_id.is_empty()
            && params["threadId"].as_str() == Some(self.thread_id.as_str())
        {
            self.output.observe(method, params);
        }

        match method {
            "turn/completed" => {
                let id = identity(params, "/turn/id", "turn/completed")?;
                if !self.turn_in_flight && self.last_turn_id.as_deref() == Some(id) {
                    return Ok(());
                }
                if let Some(error) = params.pointer("/turn/error") {
                    self.record_provider_error(error);
                }
                let status = match params.pointer("/turn/status").and_then(Value::as_str) {
                    Some("completed") => TurnStatus::Completed,
                    Some("interrupted" | "cancelled" | "canceled") => TurnStatus::Interrupted,
                    _ => {
                        TurnStatus::Failed(turn_error(params.pointer("/turn/error/codexErrorInfo")))
                    }
                };
                self.pending_completion = Some(TurnCompletion {
                    id: id.to_owned(),
                    status,
                });
            }
            "thread/tokenUsage/updated" => {
                if let Some(usage) = params
                    .pointer("/tokenUsage/total")
                    .or_else(|| params.pointer("/token_usage/total"))
                    .and_then(token_fields)
                {
                    self.canonical_usage_seen = true;
                    self.update_usage(usage);
                }
            }
            "codex/event/token_count" | "codex/event" => {
                let payload = &params["msg"];
                if method == "codex/event/token_count" || payload["type"] == "token_count" {
                    if !self.canonical_usage_seen
                        && let Some(usage) = payload
                            .pointer("/info/total_token_usage")
                            .or_else(|| params.pointer("/info/total_token_usage"))
                            .or_else(|| params.get("total_token_usage"))
                            .and_then(token_fields)
                    {
                        self.update_usage(usage);
                    }
                    if let Some(limits) = payload
                        .get("rate_limits")
                        .or_else(|| params.get("rate_limits"))
                    {
                        self.update_rate_limits(limits);
                    }
                }
            }
            "account/rateLimits/updated" => self.update_rate_limits(&params["rateLimits"]),
            "item/agentMessage/delta" => self.emit_activity("notification", "Codex is responding"),
            "item/commandExecution/outputDelta" => {
                self.emit_activity("notification", "A command is producing output");
            }
            "item/fileChange/outputDelta" => {
                self.emit_activity("notification", "Codex is editing files");
            }
            "item/started" | "item/completed" => {
                if method == "item/completed"
                    && params["threadId"].as_str() == Some(self.thread_id.as_str())
                    && let Some(turn) = params["turnId"].as_str()
                {
                    let item = &params["item"];
                    self.delivery_turn = (item["type"].as_str() == Some("agentMessage")
                        && matches!(item["phase"].as_str(), None | Some("final_answer"))
                        && item["text"].as_str().is_some_and(delivery_response))
                    .then(|| turn.to_owned());
                }
                if method == "item/completed"
                    && params.pointer("/item/type").and_then(Value::as_str)
                        == Some("commandExecution")
                    && let Some(code) = params.pointer("/item/exitCode").and_then(Value::as_i64)
                {
                    self.diagnostics.command_failed(code);
                }
                let summary = match params.pointer("/item/type").and_then(Value::as_str) {
                    Some("commandExecution") if method == "item/completed" => "A command finished",
                    Some("commandExecution") => "Codex is running a command",
                    Some("fileChange") if method == "item/completed" => {
                        "Codex applied file changes"
                    }
                    Some("fileChange") => "Codex is editing files",
                    Some("agentMessage") => "Codex sent a response",
                    Some("mcpToolCall" | "dynamicToolCall") => "Codex is using a tool",
                    _ => "Codex is processing the turn",
                };
                self.emit_activity("notification", summary);
            }
            "error" => {
                self.record_provider_error(&params["error"]);
                self.emit_activity("notification", "The app-server reported an error");
            }
            _ => self.emit_activity("notification", "Received an app-server update"),
        }
        Ok(())
    }

    fn record_provider_error(&self, error: &Value) {
        self.diagnostics
            .classified_provider_error(error["message"].as_str());
        if let Some(info) = error["codexErrorInfo"].as_object() {
            for detail in info.values() {
                if let Some(status) = detail["httpStatusCode"].as_u64() {
                    self.diagnostics.http(status);
                }
            }
        }
    }

    async fn handle_request(
        &mut self,
        id: &Value,
        method: &str,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let (result, event, summary) = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => (
                json!({"decision":"decline"}),
                "approval_declined",
                "Declined an approval request",
            ),
            "execCommandApproval" | "applyPatchApproval" => (
                json!({"decision":{"denied":{"rejection":"Symphony does not elevate unattended actions"}}}),
                "approval_declined",
                "Declined an approval request",
            ),
            "item/permissions/requestApproval" => (
                json!({"permissions":{},"scope":"turn"}),
                "approval_declined",
                "Declined a request for additional permissions",
            ),
            "mcpServer/elicitation/request" => (
                json!({"action":"decline"}),
                "approval_declined",
                "Declined an interactive tool prompt",
            ),
            "item/tool/call" => (
                json!({
                    "success":false,
                    "contentItems":[{"type":"inputText","text":"This client does not provide that tool."}]
                }),
                "unsupported_tool_call",
                "Declined an unsupported dynamic tool call",
            ),
            "item/tool/requestUserInput" | "tool/requestUserInput" => {
                self.send(
                    &json!({"id": id, "error": {"code": -32000, "message": "Symphony runs unattended"}}),
                    deadline,
                    cancel,
                ).await?;
                bail!("turn_input_required: the app-server requested human input");
            }
            _ => {
                self.send(
                    &json!({"id": id, "error": {"code": -32601, "message": "Unsupported client request"}}),
                    deadline,
                    cancel,
                ).await?;
                self.emit_activity(
                    "other_message",
                    "Declined an unsupported app-server request",
                );
                return Ok(());
            }
        };
        self.send(&json!({"id": id, "result": result}), deadline, cancel)
            .await?;
        self.emit(event, summary.to_owned(), None, None);
        Ok(())
    }

    fn update_usage(&mut self, usage: TokenUsage) {
        let previous = self.usage.unwrap_or_default();
        let usage = TokenUsage {
            input_tokens: previous.input_tokens.max(usage.input_tokens),
            output_tokens: previous.output_tokens.max(usage.output_tokens),
            total_tokens: previous.total_tokens.max(usage.total_tokens),
        };
        if self.usage != Some(usage) {
            self.usage = Some(usage);
            self.emit(
                "token_usage",
                "Updated token usage".to_owned(),
                Some(usage),
                None,
            );
        } else {
            self.emit_activity("notification", "Received a token usage update");
        }
    }

    fn update_rate_limits(&self, limits: &Value) {
        let Some(limits) = limits.as_object() else {
            return;
        };
        // Rate-limit objects come from the model provider. A small size bound keeps
        // the latest snapshot cheap to hold and forward.
        if serde_json::to_vec(limits).is_ok_and(|json| json.len() <= 16 * 1024) {
            self.emit(
                "rate_limits",
                "Updated rate limits".to_owned(),
                None,
                Some(Value::Object(limits.clone())),
            );
        }
    }

    fn emit_activity(&mut self, event: &'static str, message: &str) {
        let now = Instant::now();
        if self
            .last_activity_event
            .is_none_or(|last| now - last >= EVENT_INTERVAL)
        {
            self.last_activity_event = Some(now);
            self.emit(event, message.to_owned(), None, None);
        }
    }

    fn emit(
        &self,
        event: &'static str,
        message: String,
        usage: Option<TokenUsage>,
        rate_limits: Option<Value>,
    ) {
        (self.events)(Event {
            event,
            timestamp: Utc::now(),
            codex_app_server_pid: self.pid,
            session_id: self
                .last_turn_id
                .as_ref()
                .map(|id| format!("{}-{id}", self.thread_id)),
            message,
            usage,
            rate_limits,
        });
    }
}

fn delivery_response(text: &str) -> bool {
    let Some((handoff, line)) = text.trim_end().rsplit_once('\n') else {
        return false;
    };
    !handoff.trim().is_empty() && line.trim() == crate::delivery::READY_LINE
}

impl AppServer {
    pub fn spawn(
        &self,
        workspace: &Path,
        temp_directory: &Path,
        strip_env: &[String],
    ) -> Result<ProcessGroup> {
        let base_url = self.base_url.as_deref();
        let use_gateway = base_url.is_some() && self.command.trim() == "codex app-server";
        let command = if use_gateway {
            r#"exec codex -c 'cli_auth_credentials_store="ephemeral"' -c 'model_provider="openai"' -c "$SYMPHONY_CODEX_BASE_CONFIG" app-server"#
        } else if self.ephemeral_auth {
            r#"exec codex -c 'cli_auth_credentials_store="ephemeral"' app-server"#
        } else {
            &self.command
        };
        let mut command = process::shell(workspace, command, strip_env);
        if let Some(url) = base_url {
            command.env("OPENAI_BASE_URL", url).env(
                "SYMPHONY_CODEX_BASE_CONFIG",
                format!("openai_base_url={}", json!(url)),
            );
        }
        if use_gateway || self.ephemeral_auth {
            command
                .env_remove("OPENAI_API_KEY")
                .env_remove("CODEX_API_KEY");
        }
        command
            .env("TMPDIR", temp_directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Drain separately; only classified diagnostics leave this process.
            .stderr(Stdio::piped());
        ProcessGroup::spawn(&mut command).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                anyhow!("codex_not_found: unable to launch the configured shell")
            } else {
                anyhow!(
                    "port_exit: unable to start the app-server process ({})",
                    error.kind()
                )
            }
        })
    }
}

fn login_key(config: &Config) -> Option<String> {
    (config.codex.command.trim() == "codex app-server")
        .then(|| config.codex_api_key())
        .flatten()
}

fn worker_sandbox(config: &Config, git_dir: Option<&Path>) -> Option<Value> {
    let mut policy = config.codex.turn_sandbox_policy.clone()?;
    if let Some(path) = git_dir
        && policy["type"] == "workspaceWrite"
        && let Some(roots) = policy["writableRoots"].as_array_mut()
    {
        roots.push(json!(path));
    }
    Some(policy)
}

fn identity<'a>(message: &'a Value, path: &str, method: &str) -> Result<&'a str> {
    message
        .pointer(path)
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .ok_or_else(|| anyhow!("response_error: {method} returned an invalid identifier"))
}

fn valid_request_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn turn_result(status: TurnStatus) -> Result<()> {
    match status {
        TurnStatus::Completed => Ok(()),
        TurnStatus::Interrupted => bail!("turn_cancelled: the app-server interrupted the turn"),
        TurnStatus::Failed(reason) => bail!("turn_failed: {reason}"),
    }
}

fn turn_error(info: Option<&Value>) -> &'static str {
    match info.and_then(Value::as_str) {
        Some("unauthorized") => "Model provider authentication failed",
        Some("usageLimitExceeded" | "sessionBudgetExceeded" | "rateLimitExceeded") => {
            "Model provider usage limit reached"
        }
        Some(
            "apiKeySpendLimitExceeded"
            | "projectSpendLimitExceeded"
            | "organizationSpendLimitExceeded",
        ) => "Model provider spend limit reached",
        Some("contextWindowExceeded") => "Model context window exceeded",
        Some("sandboxError") => "The app-server sandbox could not run the requested action",
        Some("modelNotFound") => "The configured model is unavailable",
        Some("serverOverloaded") => "The model provider is overloaded",
        _ => "The app-server reported a failed turn",
    }
}

fn token_fields(value: &Value) -> Option<TokenUsage> {
    let read = |keys: &[&str]| {
        keys.iter()
            .find_map(|name| value.get(name).and_then(Value::as_u64))
    };
    let input = read(&["inputTokens", "input_tokens", "prompt_tokens"]);
    let output = read(&["outputTokens", "output_tokens", "completion_tokens"]);
    let total = read(&["totalTokens", "total_tokens"]);
    if input.is_none() && output.is_none() && total.is_none() {
        return None;
    }
    let input_tokens = input.unwrap_or_default();
    let output_tokens = output.unwrap_or_default();
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        total_tokens: total.unwrap_or_else(|| input_tokens.saturating_add(output_tokens)),
    })
}
