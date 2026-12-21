use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use tokio::process::Command;

use crate::{process::random_id, workspace::WorkspaceIssue};

use super::{Delivery, run_command};

pub(super) async fn prepare(
    checkout: &Path,
    storage: &Path,
    issue: &WorkspaceIssue,
    title: &str,
) -> Result<String, Delivery> {
    let git_dir = metadata_dir(checkout, storage)?;
    let mut actual = git(&git_dir);
    let previous = oid(run_command(actual.args(["rev-parse", "--verify", "HEAD"])).await)
        .ok_or(Delivery::WorkspaceUnavailable)?;

    let scratch = Scratch::new().await?;
    let objects = storage.join("objects");
    if !owned_directory(&objects) {
        return Err(Delivery::WorkspaceUnavailable);
    }
    let index = || {
        let mut cmd = git(&scratch.0);
        cmd.arg("--work-tree")
            .arg(checkout)
            .current_dir(checkout)
            .env("GIT_OBJECT_DIRECTORY", &objects);
        cmd
    };
    run_command(index().args(["read-tree", &previous]))
        .await
        .ok_or(Delivery::StageFailed)?;
    run_command(index().args(["add", "-A", "--", ".", ":(exclude).symphony-tmp"]))
        .await
        .ok_or(Delivery::StageFailed)?;
    let changed = run_command(index().args([
        "diff",
        "--cached",
        "--no-ext-diff",
        "--no-renames",
        "--raw",
        "-z",
        &previous,
    ]))
    .await
    .ok_or(Delivery::StageFailed)?;
    // Git emits metadata and path fields in pairs when rename detection is off.
    if changed
        .split_terminator('\0')
        .step_by(2)
        .any(|header| header.split_whitespace().nth(1) == Some("160000"))
    {
        return Err(Delivery::StagedCheckFailed);
    }
    run_command(index().args([
        "diff",
        "--cached",
        "--no-ext-diff",
        "--no-textconv",
        "--check",
        &previous,
    ]))
    .await
    .ok_or(Delivery::StagedCheckFailed)?;

    let head = if changed.is_empty() {
        previous.clone()
    } else {
        let tree =
            oid(run_command(index().arg("write-tree")).await).ok_or(Delivery::CommitFailed)?;
        let subject = format!(
            "{}: {}",
            issue.identifier,
            title
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect::<String>()
        );
        let commit =
            oid(
                run_command(index().args(["commit-tree", &tree, "-p", &previous, "-m", &subject]))
                    .await,
            )
            .ok_or(Delivery::CommitFailed)?;
        run_command(git(&git_dir).args(["update-ref", "HEAD", &commit, &previous]))
            .await
            .ok_or(Delivery::CommitFailed)?;
        commit
    };
    // Reconcile the index after updating HEAD, including when retrying a previously
    // committed handoff. read-tree writes the index without changing checkout files.
    run_command(
        index()
            .env("GIT_INDEX_FILE", git_dir.join("index"))
            .args(["read-tree", &head]),
    )
    .await
    .ok_or(Delivery::CommitFailed)?;
    Ok(head)
}

fn git(git_dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir("/")
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Symphony")
        .env("GIT_AUTHOR_EMAIL", "symphony@users.noreply.github.com")
        .env("GIT_COMMITTER_NAME", "Symphony")
        .env("GIT_COMMITTER_EMAIL", "symphony@users.noreply.github.com")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.commitGraph=false",
            "--git-dir",
        ])
        .arg(git_dir);
    if let Some(path) = env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

fn oid(output: Option<String>) -> Option<String> {
    let value = output?.trim().to_owned();
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(value)
}

fn owned_directory(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0
    }) && fs::canonicalize(path).is_ok_and(|canonical| canonical == path)
}

fn metadata_dir(checkout: &Path, storage: &Path) -> Result<PathBuf, Delivery> {
    let marker = checkout.join(".git");
    let dir = if marker == storage {
        marker
    } else {
        let pointer = git_file(&marker)?;
        let path = PathBuf::from(
            pointer
                .trim_end()
                .strip_prefix("gitdir: ")
                .ok_or(Delivery::WorkspaceUnavailable)?,
        );
        let linked_dir = storage.join("worktrees");
        if path.parent() != Some(linked_dir.as_path())
            || !owned_directory(&path)
            || git_file(&path.join("commondir"))?.trim_end() != "../.."
            || git_file(&path.join("gitdir"))?.trim_end()
                != marker.to_str().ok_or(Delivery::WorkspaceUnavailable)?
        {
            return Err(Delivery::WorkspaceUnavailable);
        }
        path
    };
    if !owned_directory(&dir) {
        return Err(Delivery::WorkspaceUnavailable);
    }
    git_file(&dir.join("HEAD"))?;
    match fs::symlink_metadata(dir.join("index")) {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(Delivery::WorkspaceUnavailable),
    }
    Ok(dir)
}

fn git_file(path: &Path) -> Result<String, Delivery> {
    if !fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 4096)
    {
        return Err(Delivery::WorkspaceUnavailable);
    }
    fs::read_to_string(path).map_err(|_| Delivery::WorkspaceUnavailable)
}

struct Scratch(PathBuf);

impl Scratch {
    async fn new() -> Result<Self, Delivery> {
        // Canonicalize the parent so Git paths compare the same way on macOS and Linux.
        let root = fs::canonicalize(env::temp_dir()).map_err(|_| Delivery::StageFailed)?;
        let path = root.join(format!(
            "symphony-stage-{}",
            random_id().map_err(|_| Delivery::StageFailed)?
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| Delivery::StageFailed)?;
        let scratch = Self(path);
        run_command(git(&scratch.0).args(["init", "--bare", "--template="]))
            .await
            .ok_or(Delivery::StageFailed)?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn in_dir(path: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        run_command(cmd.current_dir(path).args(args)).await.unwrap()
    }

    #[tokio::test]
    async fn commits_linked_worktree_changes_once_and_leaves_a_clean_index() {
        let fixture = Scratch::new().await.unwrap();
        let bare = &fixture.0;
        fs::create_dir_all(bare.join("info")).unwrap();
        fs::write(bare.join("info/exclude"), "/.symphony-tmp/\n").unwrap();
        let mut tree = git(bare);
        let tree = oid(run_command(tree.args(["mktree"])).await).unwrap();
        let base =
            oid(run_command(git(bare).args(["commit-tree", &tree, "-m", "Base"])).await).unwrap();
        let checkout = bare.join("checkout");
        run_command(
            git(bare)
                .args(["worktree", "add", "--detach"])
                .arg(&checkout)
                .arg(&base),
        )
        .await
        .unwrap();
        fs::write(checkout.join("test.txt"), "hi\n").unwrap();
        fs::create_dir(checkout.join(".symphony-tmp")).unwrap();
        fs::write(checkout.join(".symphony-tmp/internal"), "private").unwrap();
        let issue = WorkspaceIssue {
            id: "test".into(),
            identifier: "TEST-1".into(),
            repository: None,
        };
        let commit = prepare(&checkout, bare, &issue, "Add test").await.unwrap();
        assert_ne!(base, commit);
        assert_eq!(in_dir(&checkout, &["show", "HEAD:test.txt"]).await, "hi\n");
        assert!(
            in_dir(&checkout, &["status", "--porcelain"])
                .await
                .is_empty()
        );
        assert_eq!(
            prepare(&checkout, bare, &issue, "Add test").await.unwrap(),
            commit
        );
        fs::write(checkout.join("bad.txt"), "bad whitespace \n").unwrap();
        assert!(matches!(
            prepare(&checkout, bare, &issue, "Add test").await,
            Err(Delivery::StagedCheckFailed)
        ));
        assert_eq!(
            in_dir(&checkout, &["rev-parse", "HEAD"]).await.trim(),
            commit
        );
    }
}
