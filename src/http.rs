use std::{
    collections::HashMap,
    env,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
};

use crate::{
    chat::{
        Chat, ChatError, ChatRequest, Decision, MAX_CHAT_BODY, Operator,
        history::{HistoryError, MAX_THREAD_BODY, ThreadHistory, ThreadUpdate},
    },
    config::{MAX_REPOSITORY_SETTINGS_BYTES, validate_repository_routes},
    orchestrator::{
        DashboardCommand, DispatchError, Refresh, RepositoryUpdate, RepositoryUpdateError,
        RunSettingsError, RunSettingsUpdate, Snapshot,
    },
    process::random_id,
    settings::{MAX_RUN_SETTINGS_BYTES, RunOverrides},
};

const COOKIE: &str = "symphony_session";
const SESSION_AGE: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_SESSIONS: usize = 128;

#[derive(Clone)]
struct AppState {
    snapshots: watch::Receiver<Arc<Snapshot>>,
    refresh: Arc<Refresh>,
    dashboard_commands: mpsc::Sender<DashboardCommand>,
    assets: PathBuf,
    auth: Arc<Auth>,
    chat: Arc<Chat>,
    thread_history: Arc<ThreadHistory>,
}

struct Auth {
    expected: Option<[u8; 32]>,
    sessions: Mutex<HashMap<[u8; 32], Instant>>,
}

pub async fn bind(
    host: IpAddr,
    port: u16,
    snapshots: watch::Receiver<Arc<Snapshot>>,
    refresh: Arc<Refresh>,
    dashboard_commands: mpsc::Sender<DashboardCommand>,
    chat: Arc<Chat>,
    thread_history: Arc<ThreadHistory>,
) -> Result<(TcpListener, Router)> {
    let token = env::var("SYMPHONY_DASHBOARD_TOKEN").unwrap_or_default();
    let token = token.trim();
    ensure!(
        token.is_empty() || (24..=1024).contains(&token.len()),
        "SYMPHONY_DASHBOARD_TOKEN must contain 24–1024 bytes"
    );
    ensure!(
        host.is_loopback() || !token.is_empty(),
        "a non-loopback HTTP listener requires SYMPHONY_DASHBOARD_TOKEN"
    );
    let state = AppState {
        snapshots,
        refresh,
        dashboard_commands,
        chat,
        thread_history,
        assets: env::var_os("SYMPHONY_DASHBOARD_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("dashboard/dist")),
        auth: Arc::new(Auth {
            expected: (!token.is_empty()).then(|| digest(token)),
            sessions: Mutex::default(),
        }),
    };
    let api = Router::new()
        .route("/state", get(state_view))
        .route("/session-failures/{id}", get(session_failure))
        .route("/session-output/{id}", get(session_output))
        .route("/{identifier}", get(issue_view))
        .route("/refresh", post(refresh_now))
        .route("/retries/now", post(retry_now))
        .route("/retries/{identifier}/run-once", post(run_once))
        .route("/workspaces/cleanup", post(clean_workspaces))
        .route("/dispatch/pause", put(set_dispatch_pause))
        .route("/dispatch/{identifier}", post(dispatch_issue))
        .route(
            "/chat",
            post(chat_turn).layer(DefaultBodyLimit::max(MAX_CHAT_BODY)),
        )
        .route("/chat/decision", post(chat_decision))
        .route("/chat/threads", get(list_threads))
        .route(
            "/chat/threads/{id}",
            put(save_thread)
                .layer(DefaultBodyLimit::max(MAX_THREAD_BODY))
                .delete(delete_thread),
        )
        .route(
            "/settings/repositories",
            put(update_repositories).layer(DefaultBodyLimit::max(MAX_REPOSITORY_SETTINGS_BYTES)),
        )
        .route(
            "/settings/run",
            put(update_run_settings).layer(DefaultBodyLimit::max(MAX_RUN_SETTINGS_BYTES)),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .route("/auth", post(sign_in).delete(sign_out))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed);
    let router = Router::new()
        .route("/", get(index))
        .route("/assets/{file}", get(asset))
        .route("/healthz", get(health))
        .nest("/api/v1", api)
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state);
    let listener = TcpListener::bind(SocketAddr::new(host, port))
        .await
        .context("could not bind Symphony's HTTP listener")?;
    Ok((listener, router))
}

async fn state_view(State(app): State<AppState>) -> Response {
    let mut view = app.snapshots.borrow().state.clone();
    if view.is_null() {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "starting",
            "Symphony is starting",
        );
    }
    view["auth_required"] = json!(app.auth.expected.is_some());
    view["chat_available"] = json!(app.chat.available());
    Json(view).into_response()
}

async fn list_threads(State(app): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || app.thread_history.list()).await {
        Ok(Ok(threads)) => Json(threads).into_response(),
        _ => thread_storage_error(),
    }
}

async fn save_thread(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(update): Json<ThreadUpdate>,
) -> Response {
    match tokio::task::spawn_blocking(move || app.thread_history.save(&id, update)).await {
        Ok(Ok(revision)) => Json(json!({ "revision": revision })).into_response(),
        Ok(Err(HistoryError::Invalid)) => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_thread",
            "This conversation could not be saved in its current format.",
        ),
        Ok(Err(HistoryError::Conflict)) => api_error(
            StatusCode::CONFLICT,
            "thread_changed",
            "This thread was updated in another tab.",
        ),
        Ok(Err(HistoryError::Full)) => api_error(
            StatusCode::INSUFFICIENT_STORAGE,
            "thread_history_full",
            "The server’s saved conversation history is full.",
        ),
        _ => thread_storage_error(),
    }
}

#[derive(Deserialize)]
struct DeleteThread {
    revision: u64,
}

async fn delete_thread(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(input): Query<DeleteThread>,
) -> Response {
    match tokio::task::spawn_blocking(move || app.thread_history.delete(&id, input.revision)).await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(HistoryError::Conflict)) => api_error(
            StatusCode::CONFLICT,
            "thread_changed",
            "This thread was updated in another tab. Review the latest version before deleting it.",
        ),
        Ok(Err(HistoryError::Invalid)) => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_thread",
            "The thread identifier or revision is invalid.",
        ),
        _ => thread_storage_error(),
    }
}

fn thread_storage_error() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "thread_storage_unavailable",
        "Could not access saved threads. Try again.",
    )
}

async fn chat_turn(
    State(app): State<AppState>,
    Extension(operator): Extension<Operator>,
    request: Result<Json<ChatRequest>, JsonRejection>,
) -> Response {
    let Json(request) = match request {
        Ok(request) => request,
        Err(error) => return api_error(error.status(), "invalid_request", "Send a chat question."),
    };
    let snapshot = Arc::clone(&app.snapshots.borrow());
    match app.chat.answer(operator, &snapshot, request).await {
        Ok(reply) => Json(reply).into_response(),
        Err(error) => chat_error(error),
    }
}

async fn chat_decision(
    State(app): State<AppState>,
    Extension(operator): Extension<Operator>,
    request: Result<Json<Decision>, JsonRejection>,
) -> Response {
    let Json(request) = match request {
        Ok(request) => request,
        Err(error) => {
            return api_error(
                error.status(),
                "invalid_request",
                "Send a proposal decision.",
            );
        }
    };
    let snapshot = Arc::clone(&app.snapshots.borrow());
    match app.chat.decide(operator, &snapshot, request).await {
        Ok(Some(result)) => {
            app.refresh.queue();
            Json(result).into_response()
        }
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => chat_error(error),
    }
}

fn chat_error(error: ChatError) -> Response {
    let (status, code) = match error {
        ChatError::Input(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_chat_request"),
        ChatError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "chat_unavailable"),
        ChatError::Conflict(_) => (StatusCode::CONFLICT, "chat_proposal_conflict"),
        ChatError::Upstream(_) => (StatusCode::BAD_GATEWAY, "chat_upstream_error"),
    };
    api_error(status, code, error.message())
}

async fn session_failure(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    let snapshot = app.snapshots.borrow();
    if let Some(log) = snapshot
        .failure_logs
        .iter()
        .find(|log| log.summary.id == id)
    {
        return Json(log).into_response();
    }
    api_error(
        StatusCode::NOT_FOUND,
        "failure_log_not_found",
        "This session failure log is no longer available.",
    )
}

async fn session_output(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    let output = app.snapshots.borrow().outputs.get(&id).cloned();
    let Some(output) = output else {
        return api_error(
            StatusCode::NOT_FOUND,
            "session_output_unavailable",
            "Output is no longer available for this run.",
        );
    };
    match tokio::task::spawn_blocking(move || output.view()).await {
        Ok(transcript) => Json(transcript).into_response(),
        Err(_) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_output_error",
            "Could not load the Codex output.",
        ),
    }
}

async fn issue_view(State(app): State<AppState>, Path(identifier): Path<String>) -> Response {
    let snapshot = app.snapshots.borrow();
    if let Some(issue) = snapshot.issues.get(&identifier) {
        Json(issue.clone()).into_response()
    } else {
        api_error(
            StatusCode::NOT_FOUND,
            "issue_not_found",
            "Issue is unknown to Symphony",
        )
    }
}

async fn refresh_now(State(app): State<AppState>) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "queued": true, "coalesced": app.refresh.queue(), "requested_at": Utc::now(),
            "operations": ["poll", "reconcile"],
        })),
    )
        .into_response()
}

async fn retry_now(State(app): State<AppState>) -> Response {
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::RetryNow { reply })
        .is_ok()
        && let Ok(Ok(count)) = tokio::time::timeout(Duration::from_secs(8), result).await
    {
        return Json(json!({ "count": count })).into_response();
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "retry_unavailable",
        "Could not confirm retries. Refresh the queue and try again.",
    )
}

async fn clean_workspaces(State(app): State<AppState>) -> Response {
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::CleanWorkspaces { reply })
        .is_ok()
        && matches!(
            tokio::time::timeout(Duration::from_secs(8), result).await,
            Ok(Ok(()))
        )
    {
        return StatusCode::ACCEPTED.into_response();
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "workspace_cleanup_unavailable",
        "Could not confirm workspace cleanup. Check the status and try again.",
    )
}

async fn run_once(State(app): State<AppState>, Path(identifier): Path<String>) -> Response {
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::RunOnce { identifier, reply })
        .is_ok()
    {
        match tokio::time::timeout(Duration::from_secs(8), result).await {
            Ok(Ok(Ok(()))) => return StatusCode::NO_CONTENT.into_response(),
            Ok(Ok(Err(DispatchError::Conflict(message)))) => {
                return api_error(StatusCode::CONFLICT, "run_once_conflict", message);
            }
            _ => {}
        }
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "run_once_unavailable",
        "Could not confirm the run. Check Agent sessions before trying again.",
    )
}

#[derive(Deserialize)]
struct DispatchPause {
    paused: bool,
}

async fn set_dispatch_pause(
    State(app): State<AppState>,
    Json(input): Json<DispatchPause>,
) -> Response {
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::Pause {
            paused: input.paused,
            reply,
        })
        .is_ok()
        && matches!(
            tokio::time::timeout(Duration::from_secs(8), result).await,
            Ok(Ok(()))
        )
    {
        return StatusCode::NO_CONTENT.into_response();
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "dispatch_unavailable",
        "Could not confirm the dispatch state. Refresh and try again.",
    )
}

async fn dispatch_issue(
    State(app): State<AppState>,
    Path(identifier): Path<String>,
    Json(()): Json<()>,
) -> Response {
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::Dispatch { identifier, reply })
        .is_ok()
    {
        match tokio::time::timeout(Duration::from_secs(8), result).await {
            Ok(Ok(Ok(()))) => return StatusCode::NO_CONTENT.into_response(),
            Ok(Ok(Err(DispatchError::Conflict(message)))) => {
                return api_error(StatusCode::CONFLICT, "dispatch_conflict", message);
            }
            _ => {}
        }
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "dispatch_unavailable",
        "Could not confirm dispatch. Refresh the queue before trying again.",
    )
}

#[derive(Deserialize)]
struct RepositoryRouteInput {
    label: String,
    repository: String,
}

#[derive(Deserialize)]
struct RepositorySettingsInput {
    version: String,
    routes: Vec<RepositoryRouteInput>,
}

async fn update_repositories(
    State(app): State<AppState>,
    request: Result<Json<RepositorySettingsInput>, JsonRejection>,
) -> Response {
    let Json(request) = match request {
        Ok(request) => request,
        Err(error) => {
            return api_error(
                error.status(),
                "invalid_request",
                "Send a repository settings version and route list",
            );
        }
    };
    let routes = match validate_repository_routes(
        request
            .routes
            .into_iter()
            .map(|route| (route.label, route.repository)),
    ) {
        Ok(routes) => routes,
        Err(error) => {
            return api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_repository_routes",
                &error.to_string(),
            );
        }
    };
    let (reply, result) = oneshot::channel();
    if app
        .dashboard_commands
        .try_send(DashboardCommand::Repositories(RepositoryUpdate {
            version: request.version,
            routes,
            reply,
        }))
        .is_err()
    {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "settings_unavailable",
            "Repository settings are busy. Try again.",
        );
    }
    match tokio::time::timeout(Duration::from_secs(8), result).await {
        Ok(Ok(Ok(saved))) => Json(saved).into_response(),
        Ok(Ok(Err(RepositoryUpdateError::Conflict))) => api_error(
            StatusCode::CONFLICT,
            "repository_settings_changed",
            "Repository settings changed. Load the latest settings before saving.",
        ),
        Ok(Ok(Err(RepositoryUpdateError::Storage))) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "repository_storage_error",
            "Could not confirm that repository settings were saved. Check the current settings before retrying.",
        ),
        _ => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "settings_unavailable",
            "Could not confirm the save. Check the current settings before retrying.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RunSettingsChange {
    Fields(RunOverrides),
    Restore(()),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunSettingsInput {
    version: String,
    changes: RunSettingsChange,
}

async fn update_run_settings(
    State(app): State<AppState>,
    request: Result<Json<RunSettingsInput>, JsonRejection>,
) -> Response {
    let Json(input) = match request {
        Ok(input) => input,
        Err(error) => {
            return api_error(
                error.status(),
                "invalid_request",
                "Send a run settings version and changes.",
            );
        }
    };
    let (reply, result) = oneshot::channel();
    let command = RunSettingsUpdate {
        version: input.version,
        changes: match input.changes {
            RunSettingsChange::Fields(changes) => Some(changes),
            RunSettingsChange::Restore(()) => None,
        },
        reply,
    };
    if app
        .dashboard_commands
        .try_send(DashboardCommand::RunSettings(command))
        .is_ok()
    {
        match tokio::time::timeout(Duration::from_secs(8), result).await {
            Ok(Ok(Ok(saved))) => return Json(saved).into_response(),
            Ok(Ok(Err(RunSettingsError::Conflict))) => {
                return api_error(
                    StatusCode::CONFLICT,
                    "run_settings_changed",
                    "Run settings changed. Load the latest settings before saving.",
                );
            }
            Ok(Ok(Err(RunSettingsError::Invalid(message)))) => {
                return api_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_run_settings",
                    &message,
                );
            }
            Ok(Ok(Err(RunSettingsError::Storage))) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "run_settings_storage_error",
                    "Could not confirm the save. Check the current settings before retrying.",
                );
            }
            _ => {}
        }
    }
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "run_settings_unavailable",
        "Could not confirm the save. Check the current settings before retrying.",
    )
}

async fn health(State(app): State<AppState>) -> Response {
    let snapshot = app.snapshots.borrow();
    let fresh = snapshot.state["generated_at"]
        .as_str()
        .and_then(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).ok())
        .is_some_and(|timestamp| (Utc::now() - timestamp.with_timezone(&Utc)).num_seconds() < 30);
    if fresh {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "starting\n").into_response()
    }
}

#[derive(Deserialize)]
struct SignIn {
    token: String,
}

async fn sign_in(
    State(app): State<AppState>,
    headers: HeaderMap,
    credentials: Result<Json<SignIn>, JsonRejection>,
) -> Response {
    if app.auth.expected.is_none() {
        return StatusCode::NO_CONTENT.into_response();
    }
    let Ok(Json(credentials)) = credentials else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Send a JSON dashboard token",
        );
    };
    if !app.auth.token_valid(credentials.token.trim()) {
        return unauthorized();
    }
    let Ok(key) = random_id() else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_unavailable",
            "Could not create a session",
        );
    };
    let now = Instant::now();
    let mut sessions = app
        .auth
        .sessions
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    sessions.retain(|_, expires| *expires > now);
    if sessions.len() >= MAX_SESSIONS
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, expires)| **expires)
            .map(|(key, _)| *key)
    {
        sessions.remove(&oldest);
    }
    sessions.insert(digest(&key), now + SESSION_AGE);
    cookie_response(&headers, &key, SESSION_AGE.as_secs())
}

async fn sign_out(State(app): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(session) = session_cookie(&headers) {
        app.auth
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&digest(session));
    }
    cookie_response(&headers, "", 0)
}

fn cookie_response(headers: &HeaderMap, key: &str, max_age: u64) -> Response {
    let secure = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin.starts_with("https://"));
    let secure_flag = if secure { "; Secure" } else { "" };
    let cookie = format!(
        "{COOKIE}={key}; Max-Age={max_age}; Path=/api/v1; HttpOnly; SameSite=Strict{secure_flag}"
    );
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn authorize(State(app): State<AppState>, mut request: Request, next: Next) -> Response {
    let headers = request.headers();
    let operator = if app.auth.expected.is_none() {
        [0; 32]
    } else if let Some(session) = session_cookie(headers).filter(|key| app.auth.session_valid(key))
    {
        digest(session)
    } else if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| app.auth.token_valid(token))
    {
        digest(token)
    } else {
        return unauthorized();
    };
    request.extensions_mut().insert(Operator(operator));
    next.run(request).await
}

impl Auth {
    fn token_valid(&self, supplied: &str) -> bool {
        self.expected
            .is_some_and(|key| bool::from(key.ct_eq(&digest(supplied))))
    }

    fn session_valid(&self, key: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&digest(key))
            .is_some_and(|expiry| *expiry > Instant::now())
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|line| line.split(';'))
        .find_map(|entry| {
            let (name, value) = entry.trim().split_once('=')?;
            (name == COOKIE && value.len() == 64).then_some(value)
        })
}

async fn protect(State(app): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok());
    let loopback_origin = host.as_ref().is_some_and(|authority| {
        let name = authority.host().trim_matches(['[', ']']);
        name.eq_ignore_ascii_case("localhost")
            || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    let api = request.uri().path().starts_with("/api/");
    let same_origin = headers.get(header::ORIGIN).is_none_or(|value| {
        value
            .to_str()
            .ok()
            .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
            .is_some_and(|origin| {
                matches!(origin.scheme_str(), Some("http" | "https"))
                    && origin
                        .authority()
                        .zip(host.as_ref())
                        .is_some_and(|(origin, host)| {
                            origin.as_str().eq_ignore_ascii_case(host.as_str())
                        })
            })
    });
    let browser_same_origin = headers
        .get("sec-fetch-site")
        .is_none_or(|site| site == "same-origin" || site == "none");
    let mut result = if api
        && ((!loopback_origin && app.auth.expected.is_none())
            || !same_origin
            || !browser_same_origin)
    {
        api_error(
            StatusCode::FORBIDDEN,
            "invalid_origin",
            "Use the dashboard's own origin",
        )
    } else {
        next.run(request).await
    };
    let headers = result.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
    ));
    if api {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    result
}

async fn index(State(app): State<AppState>) -> Response {
    static_file(
        app.assets.join("index.html"),
        "text/html; charset=utf-8",
        false,
    )
    .await
}

async fn asset(State(app): State<AppState>, Path(file): Path<String>) -> Response {
    if file.starts_with('.')
        || file.len() > 256
        || !file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return not_found().await;
    }
    let mime = match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("js") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => return not_found().await,
    };
    static_file(app.assets.join("assets").join(file), mime, true).await
}

async fn static_file(path: PathBuf, mime: &'static str, immutable: bool) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(
                header::CACHE_CONTROL,
                if immutable {
                    "public, max-age=31536000, immutable"
                } else {
                    "no-cache"
                },
            )
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) if immutable => not_found().await,
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Dashboard assets are unavailable",
        )
            .into_response(),
    }
}

fn unauthorized() -> Response {
    let mut response = api_error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Enter the dashboard access token",
    );
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"Symphony\""),
    );
    response
}

async fn method_not_allowed() -> Response {
    api_error(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "HTTP method is not supported",
    )
}

async fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "not_found", "Endpoint not found")
}

fn api_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}
