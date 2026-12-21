use std::{
    env,
    fmt::Write as _,
    fs::File,
    io::{self, Read},
    ops::{Deref, DerefMut},
    os::fd::AsRawFd,
    path::Path,
};
use tokio::process::{Child, Command};

const CHILD_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "COLORTERM",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CODEX_HOME",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSH_AUTH_SOCK",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_CONFIG_GLOBAL",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "PNPM_HOME",
];

pub fn shell(cwd: &Path, script: &str, strip_env: &[String]) -> Command {
    let mut command = Command::new("/bin/bash");
    command
        .args(["--noprofile", "--norc", "-lc", script])
        .current_dir(cwd)
        .env_clear()
        .env("GIT_TERMINAL_PROMPT", "0");
    for name in CHILD_ENV {
        if !strip_env.iter().any(|secret| secret == *name)
            && let Some(value) = env::var_os(name)
        {
            command.env(name, value);
        }
    }
    command
}

pub struct ProcessGroup {
    child: Child,
    group: Option<i32>,
}

impl ProcessGroup {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = command.process_group(0).kill_on_drop(true).spawn()?;
        let group = child.id().map(|id| id as i32);
        Ok(Self { child, group })
    }

    pub fn terminate(&mut self) {
        if let Some(group) = self.group.take() {
            // The private process group was created atomically when spawning the child.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl Deref for ProcessGroup {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.child
    }
}

impl DerefMut for ProcessGroup {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

pub fn sync_directory(path: &Path) -> io::Result<()> {
    let directory = File::open(path)?;
    loop {
        // Use fsync directly because F_FULLFSYNC is intended for files on macOS.
        if unsafe { libc::fsync(directory.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn random_id() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut result = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(result, "{byte:02x}");
    }
    Ok(result)
}
