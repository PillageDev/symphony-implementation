use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode, header::HeaderMap};
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

use crate::{
    config::{Config, GitHubRepository},
    orchestrator::is_deliverable,
};

pub mod chat;

const PAGE_SIZE: usize = 50;
const MAX_RESPONSE_BYTES: usize = 12 * 1024 * 1024;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);

const LOOKUP: &str = r#"
query SymphonyIssues($filter: IssueFilter!, $first: Int!, $after: String) {
  issues(filter: $filter, first: $first, after: $after, includeArchived: true) {
    nodes {
      id identifier title description priority branchName url createdAt updatedAt archivedAt
      state { name }
      team { id }
      assignee { id email }
      labels(first: 100) { nodes { name } pageInfo { hasNextPage } }
      inverseRelations(first: 100) {
        nodes { type issue { id identifier state { name } } }
        pageInfo { hasNextPage }
      }
    }
    pageInfo { hasNextPage endCursor }
  }
}
"#;

const DONE_STATE: &str = r#"
query SymphonyDoneState($filter: WorkflowStateFilter!) {
  workflowStates(first: 2, filter: $filter) { nodes { id name type } }
}
"#;

const SET_DONE: &str = r#"
mutation SymphonySetDone($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) { success issue { id state { id name } } }
}
"#;

#[derive(Clone, Serialize)]
pub struct Issue {
    pub id: String,
    pub native_ref: Option<Value>,
    pub identifier: String,
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<i64>,
    pub state: String,
    #[serde(skip)]
    team_id: Option<String>,
    pub branch_name: Option<String>,
    pub url: Option<String>,
    pub assignee_id: Option<String>,
    pub labels: Vec<String>,
    pub repository: Option<GitHubRepository>,
    #[serde(skip)]
    pub repository_blocked: bool,
    pub blocked_by: Vec<Blocker>,
    pub dispatchable: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Serialize)]
pub struct Blocker {
    id: Option<String>,
    identifier: Option<String>,
    state: Option<String>,
}

#[derive(Clone)]
pub struct Tracker {
    client: Client,
    config: Arc<Config>,
    cooldown_until: Arc<Mutex<Option<Instant>>>,
}

#[derive(Clone, Copy, Debug)]
pub enum TrackerError {
    Configuration,
    Timeout,
    Transport,
    Authorization,
    RateLimit,
    Http(StatusCode),
    Graphql,
    Payload,
    Page,
    MalformedIssue,
}

impl std::fmt::Display for TrackerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Configuration => "Linear endpoint or credentials are missing or invalid",
            Self::Timeout => "Linear lookup timed out",
            Self::Transport => "Linear transport request failed",
            Self::Authorization => "Linear rejected the tracker credentials",
            Self::RateLimit => "Linear rate limited tracker requests",
            Self::Http(status) => return write!(f, "Linear returned HTTP {status}"),
            Self::Graphql => "Linear rejected the GraphQL query",
            Self::Payload => "Linear returned an invalid or oversized GraphQL response",
            Self::Page => "Linear pagination returned a missing or repeated cursor",
            Self::MalformedIssue => "Linear returned a malformed issue during ID refresh",
        };
        f.write_str(message)
    }
}

impl std::error::Error for TrackerError {}

impl Tracker {
    pub fn client() -> Result<Client, reqwest::Error> {
        Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(18))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent(concat!("symphony/", env!("CARGO_PKG_VERSION")))
            .build()
    }

    pub fn new(client: Client, config: Arc<Config>) -> Self {
        Self {
            client,
            config,
            cooldown_until: Arc::default(),
        }
    }

    pub fn reconfigure(&self, config: Arc<Config>) -> Self {
        let current = &self.config.tracker;
        let next = &config.tracker;
        let same_connection = next.endpoint == current.endpoint
            && next.api_key == current.api_key
            && next.provider == current.provider;
        Self {
            client: self.client.clone(),
            config,
            cooldown_until: if same_connection {
                self.cooldown_until.clone()
            } else {
                Arc::default()
            },
        }
    }

    pub async fn fetch_issues_by_states(
        &self,
        states: &[String],
    ) -> Result<Vec<Issue>, TrackerError> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let state_filters = states
            .iter()
            .map(|state| json!({"state":{"name":{"eqIgnoreCase":state.trim()}}}))
            .collect::<Vec<_>>();
        let states_filter = json!({"or": state_filters});
        let filter =
            if self.config.tracker.project_slug.is_some() {
                self.scoped_filter(states_filter)
            } else {
                let filters =
                    std::iter::once(states_filter)
                        .chain(self.config.tracker.required_labels.iter().map(
                            |label| json!({"labels": {"name": {"eqIgnoreCase": label.trim()}}}),
                        ))
                        .collect::<Vec<_>>();
                json!({"and": filters})
            };
        let result = tokio::time::timeout(LOOKUP_TIMEOUT, self.pages(filter, None))
            .await
            .map_err(|_| TrackerError::Timeout)??;
        Ok(result
            .into_values()
            .filter(|issue| contains_state(states, &issue.state))
            .collect())
    }

    pub async fn fetch_issues_by_ids(&self, ids: &[String]) -> Result<Vec<Issue>, TrackerError> {
        let ids: Vec<_> = ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        tokio::time::timeout(LOOKUP_TIMEOUT, async {
            let mut result = Vec::new();
            for chunk in ids.chunks(PAGE_SIZE) {
                let requested = chunk.iter().cloned().collect::<HashSet<_>>();
                let filter = self.scoped_filter(json!({"id": {"in": chunk}}));
                result.extend(self.pages(filter, Some(&requested)).await?.into_values());
            }
            Ok(result)
        })
        .await
        .map_err(|_| TrackerError::Timeout)?
    }

    pub async fn complete_delivery(
        &self,
        issue: &Issue,
        done: &str,
    ) -> anyhow::Result<(Option<Issue>, bool)> {
        use anyhow::{Context, ensure};
        let team = issue
            .team_id
            .as_deref()
            .context("Linear did not report the issue’s team.")?;
        let states = self
            .request(
                DONE_STATE,
                json!({
                    "filter": {"team": {"id": {"eq": team}}, "name": {"eqIgnoreCase": done}},
                }),
            )
            .await?;
        let states = states["workflowStates"]["nodes"]
            .as_array()
            .context("Linear did not return workflow states.")?;
        let [state] = states.as_slice() else {
            anyhow::bail!(
                "The configured Done state was not found uniquely on the issue’s Linear team."
            );
        };
        ensure!(
            state["type"].as_str() == Some("completed")
                && state["name"]
                    .as_str()
                    .is_some_and(|name| normalize_name(name) == normalize_name(done)),
            "The configured Done state must be a completed Linear state."
        );
        let state_id = nonempty(&state["id"]).context("Linear did not return a Done state ID.")?;

        let mut current = self
            .fetch_issues_by_ids(std::slice::from_ref(&issue.id))
            .await?;
        let Some(mut current) = current.pop() else {
            return Ok((None, false));
        };
        if normalize_name(&current.state) == normalize_name(done) {
            return Ok((Some(current), true));
        }
        if !is_deliverable(&self.config, &current)
            || (current.state != issue.state && normalize_name(&current.state) != "in review")
            || current.team_id != issue.team_id
            || current.repository != issue.repository
        {
            return Ok((Some(current), false));
        }
        let data = self
            .request(
                SET_DONE,
                json!({"id": current.id, "input": {"stateId": state_id}}),
            )
            .await?;
        let result = &data["issueUpdate"];
        ensure!(
            result["success"].as_bool() == Some(true)
                && result["issue"]["id"].as_str() == Some(current.id.as_str())
                && result["issue"]["state"]["id"].as_str() == Some(state_id.as_str()),
            "Linear did not confirm that the issue moved to Done."
        );
        current.state = done.to_owned();
        Ok((Some(current), true))
    }

    fn scoped_filter(&self, mut filter: Value) -> Value {
        if let Some(slug) = &self.config.tracker.project_slug {
            filter["project"] = json!({"slugId": {"eq": slug}});
        }
        filter
    }

    async fn pages(
        &self,
        filter: Value,
        requested: Option<&HashSet<String>>,
    ) -> Result<HashMap<String, Issue>, TrackerError> {
        let mut issues = HashMap::new();
        let mut seen_cursors = HashSet::new();
        let mut cursor = None;
        loop {
            let data = self
                .request(
                    LOOKUP,
                    json!({"filter": filter, "first": PAGE_SIZE, "after": cursor}),
                )
                .await?;
            let connection = &data["issues"];
            let rows = connection["nodes"]
                .as_array()
                .ok_or(TrackerError::Payload)?;
            for row in rows {
                if let Some(ids) = requested
                    && let Some(id) = row["id"].as_str()
                    && !ids.contains(id)
                {
                    continue;
                }
                let Some(issue) = normalize(row, &self.config) else {
                    if requested.is_some() {
                        return Err(TrackerError::MalformedIssue);
                    }
                    tracing::warn!("Skipped malformed Linear candidate");
                    continue;
                };
                issues.entry(issue.id.clone()).or_insert(issue);
            }
            match connection
                .pointer("/pageInfo/hasNextPage")
                .and_then(Value::as_bool)
            {
                Some(false) => return Ok(issues),
                Some(true) => {}
                None => return Err(TrackerError::Page),
            }
            let next = connection
                .pointer("/pageInfo/endCursor")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .ok_or(TrackerError::Page)?;
            if !seen_cursors.insert(next.to_owned()) {
                return Err(TrackerError::Page);
            }
            cursor = Some(next.to_owned());
        }
    }

    async fn request(&self, query: &str, variables: Value) -> Result<Value, TrackerError> {
        if self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|until| until > Instant::now())
        {
            return Err(TrackerError::RateLimit);
        }
        let settings = &self.config.tracker;
        let mut response = self
            .client
            .post(settings.endpoint.as_str())
            .header(reqwest::header::AUTHORIZATION, settings.api_key.as_str())
            .json(&json!({"query": query, "variables": variables}))
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.cooldown(response.headers());
            return Err(TrackerError::RateLimit);
        }
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(TrackerError::Authorization);
        }
        // Linear can send a GraphQL rate-limit error with HTTP 400.
        if !status.is_success() && status != StatusCode::BAD_REQUEST {
            return Err(TrackerError::Http(status));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
        {
            return Err(TrackerError::Payload);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(TrackerError::Payload);
            }
            body.extend_from_slice(&chunk);
        }
        let mut envelope: Value =
            serde_json::from_slice(&body).map_err(|_| TrackerError::Payload)?;
        if let Some(errors) = envelope["errors"]
            .as_array()
            .filter(|errors| !errors.is_empty())
        {
            let has_code = |codes: &[&str]| {
                errors.iter().any(|error| {
                    error
                        .pointer("/extensions/code")
                        .and_then(Value::as_str)
                        .is_some_and(|value| {
                            codes.iter().any(|code| value.eq_ignore_ascii_case(code))
                        })
                })
            };
            if has_code(&["RATELIMITED", "RATE_LIMITED", "RATELIMIT_EXCEEDED"]) {
                self.cooldown(response.headers());
                return Err(TrackerError::RateLimit);
            }
            if has_code(&["UNAUTHENTICATED", "FORBIDDEN", "AUTHENTICATION_ERROR"]) {
                return Err(TrackerError::Authorization);
            }
            return Err(TrackerError::Graphql);
        }
        if !status.is_success() {
            return Err(TrackerError::Http(status));
        }
        let data = envelope["data"].take();
        data.is_object()
            .then_some(data)
            .ok_or(TrackerError::Payload)
    }

    fn cooldown(&self, headers: &HeaderMap) {
        let numeric = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
        let millis = numeric("retry-after")
            .map(|seconds| seconds.saturating_mul(1000))
            .or_else(|| {
                numeric("x-ratelimit-requests-reset")
                    .map(|reset| reset.saturating_sub(Utc::now().timestamp_millis().max(0) as u64))
            })
            .unwrap_or(30_000)
            .clamp(1000, 300_000);
        let until = Instant::now() + Duration::from_millis(millis);
        let mut latest = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *latest = Some(latest.map_or(until, |previous| previous.max(until)));
    }
}

fn network_error(error: reqwest::Error) -> TrackerError {
    if error.is_timeout() {
        TrackerError::Timeout
    } else if error.is_builder() {
        TrackerError::Configuration
    } else {
        TrackerError::Transport
    }
}

fn normalize(raw: &Value, config: &Config) -> Option<Issue> {
    let id = nonempty(&raw["id"])?;
    let identifier = nonempty(&raw["identifier"])?;
    let title = nonempty(&raw["title"])?;
    let state = nonempty(&raw["state"]["name"])?;
    let assignee_id = nonempty(&raw["assignee"]["id"]);
    let assignee_matches = config.tracker.assignee.as_deref().is_none_or(|expected| {
        [assignee_id.as_deref(), raw["assignee"]["email"].as_str()]
            .into_iter()
            .flatten()
            .any(|value| value.eq_ignore_ascii_case(expected))
    });
    let mut blockers = Vec::new();
    if let Some(relations) = raw
        .pointer("/inverseRelations/nodes")
        .and_then(Value::as_array)
    {
        for row in relations.iter().filter(|row| {
            row["type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("blocks"))
        }) {
            let issue = &row["issue"];
            blockers.push(Blocker {
                id: nonempty(&issue["id"]),
                identifier: nonempty(&issue["identifier"]),
                state: nonempty(&issue["state"]["name"]),
            });
        }
    }
    let mut labels = BTreeSet::new();
    if let Some(nodes) = raw.pointer("/labels/nodes").and_then(Value::as_array) {
        labels.extend(nodes.iter().filter_map(|node| {
            let label = normalize_name(node["name"].as_str()?);
            (!label.is_empty()).then_some(label)
        }));
    }
    // An incomplete label set could hide a conflicting route.
    let repository = if raw
        .pointer("/labels/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        == Some(false)
    {
        config.workspace.repository_for_labels(&labels).cloned()
    } else {
        None
    };
    let repository_blocked = repository.is_none()
        && (!config.workspace.repositories.is_empty() || config.awaiting_repository_routes());
    let blocked = state.trim().eq_ignore_ascii_case("todo")
        && (raw
            .pointer("/inverseRelations/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            == Some(true)
            || blockers.iter().any(|blocker| {
                blocker
                    .state
                    .as_deref()
                    .is_none_or(|state| !contains_state(&config.tracker.terminal_states, state))
            }));
    let url = nonempty(&raw["url"]).filter(|value| {
        Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
    });
    Some(Issue {
        native_ref: Some(json!({"id": id})),
        id,
        identifier,
        title,
        description: raw["description"].as_str().map(str::to_owned),
        priority: raw["priority"].as_i64(),
        state,
        team_id: nonempty(&raw["team"]["id"]),
        branch_name: nonempty(&raw["branchName"]),
        url,
        assignee_id,
        labels: labels.into_iter().collect(),
        repository,
        repository_blocked,
        blocked_by: blockers,
        dispatchable: !blocked && assignee_matches && raw["archivedAt"].is_null(),
        created_at: timestamp(&raw["createdAt"]),
        updated_at: timestamp(&raw["updatedAt"]),
    })
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

pub fn normalize_name(value: &str) -> String {
    value.trim().to_lowercase()
}

pub fn contains_state(states: &[String], state: &str) -> bool {
    let state = normalize_name(state);
    states
        .iter()
        .any(|candidate| normalize_name(candidate) == state)
}
