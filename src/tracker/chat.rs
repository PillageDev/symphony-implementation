use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::Tracker;
use crate::chat::ChatError;

const PROJECTS: &str = r#"
query ChatProjects($filter: ProjectFilter!, $after: String) {
  projects(first: 20, after: $after, orderBy: updatedAt, filter: $filter) {
    nodes { id slugId name url progress health targetDate updatedAt status { name } }
    pageInfo { hasNextPage endCursor }
  }
}
"#;

const ISSUES: &str = r#"
query ChatIssues($filter: IssueFilter!, $after: String) {
  issues(first: 25, after: $after, orderBy: updatedAt, filter: $filter) {
    nodes {
      identifier title url priority dueDate updatedAt
      state { name type } project { name } assignee { name }
      inverseRelations(first: 8) {
        nodes { type issue { identifier title url state { name type } } }
        pageInfo { hasNextPage }
      }
    }
    pageInfo { hasNextPage endCursor }
  }
}
"#;

const ISSUE: &str = r#"
query ChatIssue($id: String!) {
  issue(id: $id) {
    id identifier title url description priority dueDate updatedAt archivedAt
    team { id key name }
    project { slugId name }
    state { id name type }
    assignee { name }
    labels(first: 30) { nodes { name } pageInfo { hasNextPage } }
    comments(first: 5) { nodes { body createdAt user { name } } pageInfo { hasNextPage } }
    inverseRelations(first: 12) {
      nodes { type issue { identifier title url state { name type } } }
      pageInfo { hasNextPage }
    }
  }
}
"#;

const TEAMS: &str = r#"
query ChatTeams($filter: TeamFilter!, $after: String) {
  teams(first: 30, after: $after, filter: $filter) {
    nodes { id key name }
    pageInfo { hasNextPage endCursor }
  }
}
"#;

const LABELS: &str = r#"
query ChatLabels($filter: IssueLabelFilter!, $after: String) {
  issueLabels(first: 100, after: $after, filter: $filter) {
    nodes { name isGroup team { key name } parent { name } }
    pageInfo { hasNextPage endCursor }
  }
}
"#;

const STATES: &str = r#"
query ChatStates($filter: WorkflowStateFilter!) {
  workflowStates(first: 2, filter: $filter) { nodes { id name } }
}
"#;

const CREATE: &str = r#"
mutation ChatCreate($input: IssueCreateInput!) {
  issueCreate(input: $input) { success issue { identifier url } }
}
"#;

const UPDATE: &str = r#"
mutation ChatUpdate($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) { success issue { identifier url } }
}
"#;

const COMMENT: &str = r#"
mutation ChatComment($input: CommentCreateInput!) {
  commentCreate(input: $input) { success comment { url } }
}
"#;

#[derive(Deserialize)]
pub struct Lookup {
    pub query: Option<String>,
    pub project: Option<String>,
    pub status: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalInput {
    CreateIssue {
        team: String,
        project: Option<String>,
        title: String,
        description: Option<String>,
        priority: Option<u8>,
    },
    UpdateIssue {
        issue: String,
        title: Option<String>,
        description: Option<String>,
        priority: Option<u8>,
        status: Option<String>,
    },
    Comment {
        issue: String,
        body: String,
    },
}

pub struct PendingWrite {
    endpoint: String,
    scope: Option<String>,
    expected: Option<IssueVersion>,
    query: &'static str,
    variables: Value,
    result_key: &'static str,
    pub preview: WritePreview,
}

#[derive(Clone, Serialize)]
pub struct WritePreview {
    pub operation: &'static str,
    pub target: String,
    pub changes: Vec<Change>,
    pub url: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Change {
    pub field: &'static str,
    pub value: String,
}

struct IssueVersion {
    id: String,
    updated_at: String,
}

#[derive(Serialize)]
pub struct WriteResult {
    pub message: &'static str,
    pub url: Option<String>,
}

impl Tracker {
    pub async fn chat_projects(&self, lookup: Lookup) -> Result<Value, ChatError> {
        let mut filter = json!({});
        if let Some(slug) = &self.config.tracker.project_slug {
            filter["slugId"] = json!({"eq": slug});
        }
        if let Some(query) = optional(lookup.query, 160)? {
            filter["name"] = json!({"containsIgnoreCase": query});
        }
        self.chat_page(PROJECTS, "projects", filter, lookup.cursor)
            .await
    }

    pub async fn chat_issues(&self, lookup: Lookup) -> Result<Value, ChatError> {
        let project = optional(lookup.project, 160)?;
        let mut filter = self.scoped_filter(json!({}));
        if let Some(project) = project {
            filter["project"]["or"] = json!([
                {"slugId": {"eq": project}},
                {"name": {"eqIgnoreCase": project}},
            ]);
        }
        if let Some(query) = optional(lookup.query, 160)? {
            filter["title"] = json!({"containsIgnoreCase": query});
        }
        if let Some(status) = optional(lookup.status, 80)? {
            filter["state"] = json!({"name": {"eqIgnoreCase": status}});
        }
        self.chat_page(ISSUES, "issues", filter, lookup.cursor)
            .await
    }

    pub async fn chat_labels(&self, lookup: Lookup) -> Result<Value, ChatError> {
        let mut filter = json!({});
        if let Some(name) = optional(lookup.query, 160)? {
            filter["name"] = json!({"containsIgnoreCase": name});
        }
        self.chat_page(LABELS, "issueLabels", filter, lookup.cursor)
            .await
    }

    pub async fn chat_teams(&self, lookup: Lookup) -> Result<Value, ChatError> {
        let Some(query) = optional(lookup.query, 160)? else {
            return self
                .chat_page(TEAMS, "teams", json!({}), lookup.cursor)
                .await;
        };
        let filter = json!({"or": [{"key": {"eqIgnoreCase": query}}, {"name": {"containsIgnoreCase": query}}]});
        self.chat_page(TEAMS, "teams", filter, lookup.cursor).await
    }

    pub async fn chat_issue(&self, id: &str) -> Result<Value, ChatError> {
        let mut issue = self.visible_issue(id).await?;
        truncate(&mut issue["description"], 4_000);
        if let Some(comments) = issue["comments"]["nodes"].as_array_mut() {
            for comment in comments {
                truncate(&mut comment["body"], 1_000);
            }
        }
        Ok(issue)
    }

    async fn visible_issue(&self, id: &str) -> Result<Value, ChatError> {
        let id = bounded(id, 80)?;
        let mut data = self.request(ISSUE, json!({"id": id})).await?;
        let issue = data["issue"].take();
        if !issue.is_object()
            || !issue["archivedAt"].is_null()
            || self
                .config
                .tracker
                .project_slug
                .as_deref()
                .is_some_and(|slug| {
                    issue.pointer("/project/slugId").and_then(Value::as_str) != Some(slug)
                })
        {
            return Err(ChatError::Input(
                "The issue is unavailable in the configured Linear scope.",
            ));
        }
        Ok(issue)
    }

    async fn chat_page(
        &self,
        query: &str,
        key: &str,
        filter: Value,
        cursor: Option<String>,
    ) -> Result<Value, ChatError> {
        let cursor = optional(cursor, 1024)?;
        let mut data = self
            .request(query, json!({"filter": filter, "after": cursor}))
            .await?;
        let page = data[key].take();
        if !page["nodes"].is_array() || !page["pageInfo"]["hasNextPage"].is_boolean() {
            return Err(ChatError::Upstream("Linear returned an invalid list."));
        }
        Ok(page)
    }

    pub async fn chat_propose(&self, proposal: ProposalInput) -> Result<PendingWrite, ChatError> {
        match proposal {
            ProposalInput::CreateIssue {
                team,
                project,
                title,
                description,
                priority,
            } => {
                let title = bounded(&title, 240)?;
                let description = optional(description, 4_000)?;
                let team = bounded(&team, 80)?;
                let selection = self
                    .chat_page(TEAMS, "teams", json!({"key": {"eqIgnoreCase": team}}), None)
                    .await?;
                let team = unique(&selection["nodes"], "Use the exact Linear team key.")?;
                let mut input = json!({"teamId": required(team, "id")?, "title": title});
                let mut target = required(team, "name")?.to_owned();
                let mut changes = vec![change("Title", title)];
                if let Some(project) =
                    optional(project, 160)?.or_else(|| self.config.tracker.project_slug.clone())
                {
                    let filter = json!({"or": [
                        {"slugId": {"eq": project}}, {"name": {"eqIgnoreCase": project}},
                    ]});
                    let selection = self.chat_page(PROJECTS, "projects", filter, None).await?;
                    let project = unique(
                        &selection["nodes"],
                        "Use an unambiguous Linear project name or slug.",
                    )?;
                    self.check_project(project)?;
                    input["projectId"] = json!(required(project, "id")?);
                    target = format!("{target} / {}", required(project, "name")?);
                }
                if let Some(description) = description {
                    input["description"] = json!(description);
                    changes.push(change("Description", description));
                }
                add_priority(&mut input, &mut changes, priority)?;
                Ok(self.pending(
                    CREATE,
                    "issueCreate",
                    json!({"input": input}),
                    None,
                    WritePreview {
                        operation: "Create issue",
                        target,
                        changes,
                        url: None,
                    },
                ))
            }
            ProposalInput::UpdateIssue {
                issue,
                title,
                description,
                priority,
                status,
            } => {
                let issue = self.visible_issue(&issue).await?;
                let expected = issue_version(&issue)?;
                let mut input = json!({});
                let mut changes = Vec::new();
                if let Some(title) = optional(title, 240)? {
                    input["title"] = json!(title);
                    changes.push(change("Title", title));
                }
                if let Some(description) = description {
                    let description = description.trim();
                    if description.len() > 4_000 {
                        return Err(ChatError::Input("The issue description is too long."));
                    }
                    input["description"] = json!(description);
                    changes.push(change(
                        "Description",
                        if description.is_empty() {
                            "(clear description)"
                        } else {
                            description
                        },
                    ));
                }
                add_priority(&mut input, &mut changes, priority)?;
                if let Some(status) = optional(status, 80)? {
                    let team = required(&issue["team"], "id")?;
                    let state = self
                        .request(
                            STATES,
                            json!({"filter": {
                                "team": {"id": {"eq": team}}, "name": {"eqIgnoreCase": status},
                            }}),
                        )
                        .await?;
                    let state = unique(
                        &state["workflowStates"]["nodes"],
                        "That status was not found on the issue's team.",
                    )?;
                    input["stateId"] = json!(required(state, "id")?);
                    changes.push(change("Status", required(state, "name")?));
                }
                if changes.is_empty() {
                    return Err(ChatError::Input(
                        "Specify a title, description, priority, or status to update.",
                    ));
                }
                Ok(self.pending(
                    UPDATE,
                    "issueUpdate",
                    json!({"id": expected.id, "input": input}),
                    Some(expected),
                    issue_preview("Update issue", &issue, changes)?,
                ))
            }
            ProposalInput::Comment { issue, body } => {
                let body = bounded(&body, 4_000)?;
                let issue = self.visible_issue(&issue).await?;
                let expected = issue_version(&issue)?;
                Ok(self.pending(
                    COMMENT,
                    "commentCreate",
                    json!({"input": {"issueId": expected.id, "body": body}}),
                    Some(expected),
                    issue_preview("Post comment", &issue, vec![change("Comment", body)])?,
                ))
            }
        }
    }

    fn check_project(&self, project: &Value) -> Result<(), ChatError> {
        if self
            .config
            .tracker
            .project_slug
            .as_deref()
            .is_some_and(|slug| project["slugId"].as_str() != Some(slug))
        {
            return Err(ChatError::Input(
                "The project is outside the configured Linear scope.",
            ));
        }
        Ok(())
    }

    fn pending(
        &self,
        query: &'static str,
        result_key: &'static str,
        variables: Value,
        expected: Option<IssueVersion>,
        preview: WritePreview,
    ) -> PendingWrite {
        PendingWrite {
            query,
            variables,
            result_key,
            expected,
            preview,
            endpoint: self.config.tracker.endpoint.clone(),
            scope: self.config.tracker.project_slug.clone(),
        }
    }

    pub async fn apply_chat_write(&self, pending: PendingWrite) -> Result<WriteResult, ChatError> {
        if self.config.tracker.endpoint != pending.endpoint
            || self.config.tracker.project_slug != pending.scope
        {
            return Err(ChatError::Conflict(
                "The Linear configuration changed. Ask for a new proposal.",
            ));
        }
        if let Some(expected) = &pending.expected {
            let issue = self.visible_issue(&expected.id).await?;
            if issue["updatedAt"].as_str() != Some(expected.updated_at.as_str()) {
                return Err(ChatError::Conflict(
                    "The issue changed in Linear. Ask for a new proposal.",
                ));
            }
        }
        let data = self
            .request(pending.query, pending.variables)
            .await
            .map_err(|error| match error {
                super::TrackerError::Authorization => ChatError::Upstream(
                    "The Linear API key does not have permission for this change.",
                ),
                super::TrackerError::RateLimit => ChatError::Upstream(
                    "Linear rate limited the change. Ask for a new proposal later.",
                ),
                _ => ChatError::Upstream(
                    "Could not confirm the write. Check Linear before requesting it again.",
                ),
            })?;
        let result = &data[pending.result_key];
        if result["success"].as_bool() != Some(true) {
            return Err(ChatError::Upstream(
                "Linear did not confirm the write. Check the issue before requesting it again.",
            ));
        }
        let (message, target) = match pending.result_key {
            "issueCreate" => ("Issue created in Linear.", &result["issue"]),
            "issueUpdate" => ("Issue updated in Linear.", &result["issue"]),
            _ => ("Comment posted in Linear.", &result["comment"]),
        };
        Ok(WriteResult {
            message,
            url: safe_link(target["url"].as_str()),
        })
    }
}

fn issue_version(issue: &Value) -> Result<IssueVersion, ChatError> {
    Ok(IssueVersion {
        id: required(issue, "id")?.to_owned(),
        updated_at: required(issue, "updatedAt")?.to_owned(),
    })
}

fn issue_preview(
    operation: &'static str,
    issue: &Value,
    changes: Vec<Change>,
) -> Result<WritePreview, ChatError> {
    Ok(WritePreview {
        operation,
        target: format!(
            "{} · {}",
            required(issue, "identifier")?,
            required(issue, "title")?
        ),
        changes,
        url: safe_link(issue["url"].as_str()),
    })
}

fn change(field: &'static str, value: impl Into<String>) -> Change {
    Change {
        field,
        value: value.into(),
    }
}

fn add_priority(
    input: &mut Value,
    changes: &mut Vec<Change>,
    priority: Option<u8>,
) -> Result<(), ChatError> {
    if let Some(priority) = priority {
        let name = ["No priority", "Urgent", "High", "Medium", "Low"]
            .get(usize::from(priority))
            .ok_or(ChatError::Input("Linear priority must be between 0 and 4."))?;
        input["priority"] = json!(priority);
        changes.push(change("Priority", *name));
    }
    Ok(())
}

fn unique<'a>(nodes: &'a Value, message: &'static str) -> Result<&'a Value, ChatError> {
    match nodes.as_array().map(Vec::as_slice) {
        Some([node]) => Ok(node),
        _ => Err(ChatError::Input(message)),
    }
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str, ChatError> {
    value[field]
        .as_str()
        .filter(|field| !field.is_empty())
        .ok_or(ChatError::Upstream("Linear returned incomplete data."))
}

fn optional(value: Option<String>, limit: usize) -> Result<Option<String>, ChatError> {
    value
        .map(|value| bounded(&value, limit).map(str::to_owned))
        .transpose()
}

fn bounded(value: &str, limit: usize) -> Result<&str, ChatError> {
    let value = value.trim();
    if value.is_empty() || value.len() > limit {
        return Err(ChatError::Input(
            "A Linear field is empty or exceeds its length limit.",
        ));
    }
    Ok(value)
}

fn truncate(value: &mut Value, limit: usize) {
    if let Some(text) = value.as_str().filter(|text| text.chars().count() > limit) {
        *value = json!(format!("{}…", text.chars().take(limit).collect::<String>()));
    }
}

pub fn safe_link(value: Option<&str>) -> Option<String> {
    let url = Url::parse(value?).ok()?;
    (url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}
