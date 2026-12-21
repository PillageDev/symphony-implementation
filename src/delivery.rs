use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

use crate::{
    config::{Config, GitHubRepository},
    process::{ProcessGroup, random_id},
    tracker::Issue,
    workspace::{Workspace, WorkspaceIssue, WorkspaceSettings, workspace_key},
};

mod commit;

pub const READY_LINE: &str = "SYMPHONY_READY_TO_SHIP";
pub const DELIVERY_PROMPT: &str = r#"Finish the file changes and run the required checks. Leave only the files intended for this issue in the checkout. Symphony handles staging and committing, so skip git add and git commit. End your final answer with SYMPHONY_READY_TO_SHIP on its own line after your handoff summary when the changes and checks are ready. Symphony will commit the changes, open the pull request, wait for CI, merge it, and update Linear. If the changes or required checks are incomplete, omit the line."#;

pub fn repository(config: &Config, issue: &Issue) -> Option<GitHubRepository> {
    issue.repository.clone().or_else(|| {
        (!config
            .tracker
            .secret_env
            .iter()
            .any(|name| name == "SYMPHONY_REPOSITORY"))
        .then(|| env::var("SYMPHONY_REPOSITORY").ok())
        .flatten()
        .and_then(|value| GitHubRepository::from_reference(&value))
    })
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Delivery {
    Merged { number: u64 },
    WorkspaceUnavailable,
    StageFailed,
    StagedCheckFailed,
    CommitFailed,
    PushFailed,
    GitHubUnavailable,
    PullRequestUnavailable,
    PullRequestChanged,
    ChecksPending,
    ChecksFailed,
    MergePending,
}

impl Delivery {
    pub fn description(&self) -> &'static str {
        match self {
            Self::Merged { .. } => "Pull request merged",
            Self::WorkspaceUnavailable => "Could not verify the prepared checkout",
            Self::StageFailed => "Could not stage the intended changes from the issue checkout.",
            Self::StagedCheckFailed => {
                "The worker rejected a nested Git repository or the staged diff failed its whitespace check."
            }
            Self::CommitFailed => {
                "Could not write the handoff commit or update the checkout’s Git index."
            }
            Self::PushFailed => {
                "Could not push the delivery branch. Check GitHub credentials and branch access."
            }
            Self::GitHubUnavailable => {
                "Could not query GitHub. Check that gh is installed and authenticated on the worker."
            }
            Self::PullRequestUnavailable => "Could not open or verify the GitHub pull request",
            Self::PullRequestChanged => {
                "The pull request no longer matches the committed worktree. Inspect it before merging."
            }
            Self::ChecksPending => "Waiting for passing GitHub checks",
            Self::ChecksFailed => {
                "GitHub checks failed. Delivery will recheck them before merging."
            }
            Self::MergePending => {
                "GitHub has not confirmed the merge. Check branch protection and merge permissions."
            }
        }
    }
}

pub async fn deliver(
    settings: &WorkspaceSettings,
    issue: &WorkspaceIssue,
    repository: &GitHubRepository,
    title: &str,
) -> Delivery {
    match deliver_inner(settings, issue, repository, title).await {
        Ok(number) => Delivery::Merged { number },
        Err(status) => status,
    }
}

async fn deliver_inner(
    settings: &WorkspaceSettings,
    issue: &WorkspaceIssue,
    repository: &GitHubRepository,
    title: &str,
) -> Result<u64, Delivery> {
    let workspace = Workspace::existing(settings, issue)
        .map_err(|_| Delivery::WorkspaceUnavailable)?
        .ok_or(Delivery::WorkspaceUnavailable)?;
    let cwd = workspace
        .validated_path()
        .map_err(|_| Delivery::WorkspaceUnavailable)?;
    let storage = workspace
        .worktree_git_dir()
        .map_err(|_| Delivery::WorkspaceUnavailable)?
        .map(Path::to_owned)
        .unwrap_or_else(|| cwd.join(".git"));
    let head = commit::prepare(&cwd, &storage, issue, title).await?;
    let head = head.as_str();
    let branch = format!("symphony/{}", workspace_key(&issue.id));
    let repo = repository.name();
    let gh = |args| output(settings, Path::new("/"), "gh", args);
    let repo_info =
        pull_json(gh(args(&["repo", "view", repo, "--json", "defaultBranchRef"])).await)?;
    let base = repo_info
        .pointer("/defaultBranchRef/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && !name.starts_with('-'))
        .ok_or(Delivery::PullRequestUnavailable)?;
    let list = || {
        gh(args(&[
            "pr", "list", "--repo", repo, "--head", &branch, "--state", "all", "--limit", "2",
            "--json", "number",
        ]))
    };
    let mut pull = find_pull(list().await.ok_or(Delivery::GitHubUnavailable)?)?;
    if pull.is_none() {
        let push_ref = format!("{head}:refs/heads/{branch}");
        let scratch = PushDirectory::create(settings, &storage.join("objects")).await?;
        output(
            settings,
            &scratch.0,
            "git",
            args(&[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!gh auth git-credential",
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
                "-c",
                "http.followRedirects=false",
                "push",
                "--",
                &repository.url(),
                &push_ref,
            ]),
        )
        .await
        .ok_or(Delivery::PushFailed)?;
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let title = format!(
            "{}: {}",
            issue.identifier,
            title.chars().take(180).collect::<String>()
        );
        let body = format!("Completes Linear issue {}.", issue.identifier);
        // Re-read the branch PR even if GitHub accepted the creation before the client disconnected.
        let _ = gh(args(&[
            "pr", "create", "--repo", repo, "--head", &branch, "--base", base, "--title", &title,
            "--body", &body,
        ]))
        .await;
        pull = find_pull(list().await.ok_or(Delivery::GitHubUnavailable)?)?;
    }
    let number = pull.ok_or(Delivery::PullRequestUnavailable)?;
    let number_arg = number.to_string();
    let view = || {
        gh(args(&[
            "pr",
            "view",
            &number_arg,
            "--repo",
            repo,
            "--json",
            "state,baseRefName,headRefName,headRefOid,isCrossRepository,isDraft,statusCheckRollup",
        ]))
    };
    let item = pull_json(view().await)?;
    if !matches_refs(&item, base, &branch, head) {
        return Err(Delivery::PullRequestChanged);
    }
    if item["isDraft"].as_bool() != Some(false) {
        return Err(Delivery::PullRequestUnavailable);
    }
    checks(&item["statusCheckRollup"])?;
    match item["state"].as_str() {
        Some("MERGED") => return Ok(number),
        Some("OPEN") => {}
        _ => return Err(Delivery::PullRequestUnavailable),
    }
    // GitHub checks the expected commit again at merge time and enforces repository rules.
    let _ = gh(args(&[
        "pr",
        "merge",
        &number_arg,
        "--repo",
        repo,
        "--squash",
        "--match-head-commit",
        head,
    ]))
    .await;
    let merged = pull_json(view().await)?;
    if !matches_refs(&merged, base, &branch, head) {
        return Err(Delivery::PullRequestChanged);
    }
    if merged["state"].as_str() == Some("MERGED") {
        Ok(number)
    } else {
        Err(Delivery::MergePending)
    }
}

// Git transport runs with its own repository configuration. Only the object data
// comes from the agent's checkout.
struct PushDirectory(PathBuf);

impl PushDirectory {
    async fn create(settings: &WorkspaceSettings, objects: &Path) -> Result<Self, Delivery> {
        let objects = objects
            .to_str()
            .filter(|path| !path.contains(['\r', '\n']))
            .ok_or(Delivery::WorkspaceUnavailable)?;
        let metadata = fs::symlink_metadata(objects).map_err(|_| Delivery::WorkspaceUnavailable)?;
        if !metadata.is_dir() {
            return Err(Delivery::WorkspaceUnavailable);
        }
        let path = env::temp_dir().join(format!(
            "symphony-delivery-{}",
            random_id().map_err(|_| Delivery::PushFailed)?
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| Delivery::PushFailed)?;
        let scratch = Self(path);
        output(
            settings,
            &scratch.0,
            "git",
            args(&["init", "--bare", "--template="]),
        )
        .await
        .ok_or(Delivery::PushFailed)?;
        fs::write(
            scratch.0.join("objects/info/alternates"),
            format!("{objects}\n"),
        )
        .map_err(|_| Delivery::PushFailed)?;
        Ok(scratch)
    }
}

impl Drop for PushDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn pull_json(output: Option<String>) -> Result<Value, Delivery> {
    let output = output.ok_or(Delivery::GitHubUnavailable)?;
    serde_json::from_str(&output).map_err(|_| Delivery::PullRequestUnavailable)
}

fn find_pull(output: String) -> Result<Option<u64>, Delivery> {
    let rows: Vec<Value> =
        serde_json::from_str(&output).map_err(|_| Delivery::PullRequestUnavailable)?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] => row["number"]
            .as_u64()
            .filter(|number| *number > 0)
            .map(Some)
            .ok_or(Delivery::PullRequestUnavailable),
        _ => Err(Delivery::PullRequestUnavailable),
    }
}

fn matches_refs(item: &Value, base: &str, branch: &str, head: &str) -> bool {
    item["headRefOid"].as_str() == Some(head)
        && item["headRefName"].as_str() == Some(branch)
        && item["baseRefName"].as_str() == Some(base)
        && item["isCrossRepository"].as_bool() == Some(false)
}

fn checks(rollup: &Value) -> Result<(), Delivery> {
    let mut passed = false;
    let mut pending = false;
    for check in rollup.as_array().ok_or(Delivery::ChecksPending)? {
        match (
            check["status"].as_str(),
            check["conclusion"].as_str(),
            check["state"].as_str(),
        ) {
            (Some("COMPLETED"), Some("SUCCESS"), _) | (None, None, Some("SUCCESS")) => {
                passed = true
            }
            (Some("COMPLETED"), Some("SKIPPED" | "NEUTRAL"), _) => {}
            (Some("COMPLETED"), Some(_), _) | (None, None, Some("ERROR" | "FAILURE")) => {
                return Err(Delivery::ChecksFailed);
            }
            _ => pending = true,
        }
    }
    if pending || !passed {
        Err(Delivery::ChecksPending)
    } else {
        Ok(())
    }
}

async fn output(
    settings: &WorkspaceSettings,
    cwd: &Path,
    program: &str,
    args: Vec<String>,
) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_HOST", "github.com")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in [
        "HOME",
        "PATH",
        "XDG_CONFIG_HOME",
        "GH_CONFIG_DIR",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GIT_CONFIG_GLOBAL",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSH_AUTH_SOCK",
    ] {
        if !settings.secret_env.iter().any(|secret| secret == name)
            && let Some(value) = env::var_os(name)
        {
            command.env(name, value);
        }
    }
    run_command(&mut command).await
}

async fn run_command(command: &mut Command) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = ProcessGroup::spawn(command).ok()?;
    timeout(Duration::from_secs(20), async {
        const LIMIT: u64 = 256 * 1024;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() as u64 > LIMIT || !child.wait().await.ok()?.success() {
            return None;
        }
        String::from_utf8(bytes).ok()
    })
    .await
    .ok()?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_a_success_and_waits_for_every_reported_check() {
        let pass = json!({"status":"COMPLETED","conclusion":"SUCCESS"});
        assert!(checks(&json!([pass])).is_ok());
        assert!(matches!(checks(&json!([])), Err(Delivery::ChecksPending)));
        assert!(matches!(
            checks(&json!([pass, {"status":"IN_PROGRESS"}])),
            Err(Delivery::ChecksPending)
        ));
        assert!(matches!(
            checks(&json!([pass, {"state":"FAILURE"}])),
            Err(Delivery::ChecksFailed)
        ));
    }
}
