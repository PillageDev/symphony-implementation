use std::{fmt, io};

use serde::{Deserialize, Serialize};

use super::{Hint, Hook};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStep {
    Root,
    Lease,
    RepositoryDirectory,
    GitStorage,
    Recovery,
    CreateDirectory,
    CloneRepository,
    CreateWorktree,
    AfterCreate,
    BeforeRun,
    ValidateCheckout,
    FinalizeCheckout,
    AppServerPaths,
}

impl WorkspaceStep {
    pub fn label(self) -> &'static str {
        match self {
            Self::Root => "Open the configured workspace root",
            Self::Lease => "Acquire the workspace lock",
            Self::RepositoryDirectory => "Open the repository workspace directory",
            Self::GitStorage => "Open worktree Git storage",
            Self::Recovery => "Recover the previous checkout",
            Self::CreateDirectory => "Create the checkout directory",
            Self::CloneRepository => "Clone the Git repository",
            Self::CreateWorktree => "Clone the bare repository and create its worktree",
            Self::AfterCreate => "Run the after_create hook",
            Self::BeforeRun => "Run the before_run hook",
            Self::ValidateCheckout => "Validate the checkout and its Git directory",
            Self::FinalizeCheckout => "Finalize checkout initialization",
            Self::AppServerPaths => "Prepare paths for the Codex process",
        }
    }
}

impl Hook {
    pub(super) fn workspace_step(self) -> Option<WorkspaceStep> {
        Some(match self {
            Self::RepositoryClone => WorkspaceStep::CloneRepository,
            Self::RepositoryWorktree => WorkspaceStep::CreateWorktree,
            Self::AfterCreate => WorkspaceStep::AfterCreate,
            Self::BeforeRun => WorkspaceStep::BeforeRun,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceProblem {
    InvalidDirectory,
    UnsafeOwnership,
    UnsafeLock,
    UnsafeMarker,
    InvalidRoot,
    PathEscaped,
    Busy,
    PermissionDenied,
    MissingPath,
    AlreadyExists,
    ReadOnly,
    NoSpace,
    SymlinkLoop,
    TimedOut,
    Cancelled,
    OsError(i32),
    Unspecified,
}

impl WorkspaceProblem {
    pub(super) fn from_error(error: &anyhow::Error) -> Self {
        if let Some(problem) = error.downcast_ref::<Self>() {
            return *problem;
        }

        if let Some(error) = error.downcast_ref::<io::Error>() {
            return match (error.kind(), error.raw_os_error()) {
                (io::ErrorKind::WouldBlock, _) => Self::Busy,
                (io::ErrorKind::PermissionDenied, _) => Self::PermissionDenied,
                (io::ErrorKind::NotFound, _) => Self::MissingPath,
                (io::ErrorKind::AlreadyExists, _) => Self::AlreadyExists,
                (io::ErrorKind::TimedOut, _) => Self::TimedOut,
                (_, Some(libc::EROFS)) => Self::ReadOnly,
                (_, Some(libc::ENOSPC | libc::EDQUOT)) => Self::NoSpace,
                (_, Some(libc::ELOOP)) => Self::SymlinkLoop,
                (_, Some(code)) => Self::OsError(code),
                _ => Self::Unspecified,
            };
        }
        if error
            .chain()
            .any(|cause| cause.is::<tokio::time::error::Elapsed>())
        {
            return Self::TimedOut;
        }
        Self::Unspecified
    }
}

impl fmt::Display for WorkspaceProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidDirectory => {
                "Expected a real directory; the path is a symlink or another file type"
            }
            Self::UnsafeOwnership => {
                "Directory must be owned by the worker user and cannot be group- or world-writable"
            }
            Self::UnsafeLock => {
                "Workspace lock must be a private regular file owned by the worker user"
            }
            Self::UnsafeMarker => {
                "Workspace initialization marker must be a regular file owned by the worker user"
            }
            Self::InvalidRoot => {
                "The workspace root must be an absolute directory below the filesystem root"
            }
            Self::PathEscaped => "A workspace or Git directory resolved outside its expected path",
            Self::Busy => "Another worker holds the workspace lock",
            Self::PermissionDenied => {
                "The worker user does not have permission to access this path"
            }
            Self::MissingPath => "A required directory or executable was not found",
            Self::AlreadyExists => "A file or directory already occupies the expected path",
            Self::ReadOnly => "The workspace is on a read-only filesystem",
            Self::NoSpace => "The workspace filesystem is out of space or over quota",
            Self::SymlinkLoop => {
                "The path contains a symlink loop or a symlink where a regular file is required"
            }
            Self::TimedOut => "Workspace setup exceeded its time limit",
            Self::Cancelled => "Workspace setup was interrupted",
            Self::OsError(code) => {
                return write!(f, "Workspace operation failed with OS error {code}");
            }
            Self::Unspecified => {
                "The workspace operation failed without a recognized filesystem or Git error"
            }
        };
        f.write_str(message)
    }
}

impl std::error::Error for WorkspaceProblem {}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct WorkspaceFailure {
    pub step: WorkspaceStep,
    pub problem: WorkspaceProblem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<Hook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<Hint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
}

impl WorkspaceFailure {
    pub(super) fn reason(self) -> String {
        let detail = if !matches!(self.problem, WorkspaceProblem::Unspecified) {
            Some(self.problem.to_string())
        } else {
            self.hint.map(|hint| hint.message().to_owned())
        };
        let status = match (self.hook, self.exit_code, self.signal) {
            (Some(hook), Some(code), _) => {
                Some(format!("{} exited with code {code}", hook.label()))
            }
            (Some(hook), None, Some(signal)) => {
                Some(format!("{} stopped with signal {signal}", hook.label()))
            }
            _ => None,
        };
        match (status, detail) {
            (Some(status), Some(detail)) => format!("{status} · {detail}"),
            (Some(status), None) => status,
            (None, Some(detail)) => detail,
            (None, None) => self.problem.to_string(),
        }
    }
}
