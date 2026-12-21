mod agent;
mod chat;
mod config;
mod delivery;
mod http;
mod ledger;
mod orchestrator;
mod output;
mod process;
mod remote;
mod session_log;
mod settings;
mod tracker;
mod worker;
mod workspace;

use std::{env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use config::Config;
use orchestrator::{Orchestrator, Refresh, Snapshot, read_workflow};

struct Args {
    workflow: PathBuf,
    port: Option<u16>,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("worker-stdio")) {
        let result = if env::args_os().len() == 2 {
            match protect_process() {
                Ok(()) => remote::serve().await,
                Err(error) => Err(error),
            }
        } else {
            Err(anyhow::anyhow!("worker-stdio does not accept arguments"))
        };
        // An SSH connection may close while an OS stdin read is pending. The
        // workspace lease and child process are already released by serve().
        if result.is_err() {
            tracing::error!("SSH worker could not complete its stdio operation");
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %format_args!("{error:#}"), "Symphony exited");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let Some(args) = parse_args()? else {
        return Ok(());
    };
    protect_process()?;
    let workflow = std::path::absolute(args.workflow).context("could not resolve workflow path")?;
    let source = read_workflow(&workflow)?;
    let config = Arc::new(Config::parse(&workflow, &source)?);
    config.validate_dispatch()?;
    let remote_worker = remote::RemoteWorker::from_env()?.map(Arc::new);
    let (publisher, subscriber) = watch::channel(Arc::new(Snapshot::default()));
    let refresh = Arc::new(Refresh::default());
    let (dashboard_updates, dashboard_commands) = tokio::sync::mpsc::channel(4);
    let service = Orchestrator::new(
        config.clone(),
        workflow.clone(),
        source,
        publisher,
        refresh.clone(),
        dashboard_commands,
        remote_worker,
    )?;
    let shutdown = CancellationToken::new();
    let signal = shutdown.clone();
    let mut signals = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = signals.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
        signal.cancel();
    });

    let server = if let Some(port) = args.port.or(config.server.port) {
        let (listener, router) = http::bind(
            config.server.host,
            port,
            subscriber,
            refresh,
            dashboard_updates,
            Arc::new(chat::Chat::new(&config)?),
            Arc::new(chat::history::ThreadHistory::new(service.ledger())),
        )
        .await?;
        tracing::info!(address = %listener.local_addr()?, "HTTP dashboard listening");
        let signal = shutdown.clone();
        Some(tokio::spawn(async move {
            let result = axum::serve(listener, router)
                .with_graceful_shutdown(signal.clone().cancelled_owned())
                .await;
            if result.is_err() {
                signal.cancel();
            }
            result
        }))
    } else {
        None
    };

    tracing::info!(path = %workflow.display(), "Starting Symphony");
    let result = service.run(shutdown.clone()).await;
    shutdown.cancel();
    if let Some(mut server) = server {
        match tokio::time::timeout(Duration::from_secs(5), &mut server).await {
            Ok(server) => server.context("HTTP task stopped unexpectedly")??,
            Err(_) => server.abort(),
        }
    }
    result
}

fn parse_args() -> Result<Option<Args>> {
    let mut workflow = None;
    let mut port = None;
    let mut options = true;
    let mut arguments = env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        let text = argument.to_str().unwrap_or_default();
        if options {
            match text {
                "-h" | "--help" => {
                    println!("Usage: symphony [--port PORT] [WORKFLOW_PATH]");
                    return Ok(None);
                }
                "-V" | "--version" => {
                    println!("symphony {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                "--" => {
                    options = false;
                    continue;
                }
                "--port" => {
                    let value = arguments.next().context("--port requires a value")?;
                    let value = value.to_str().context("port must be a number")?;
                    if port
                        .replace(value.parse::<u16>().context("port must be 0–65535")?)
                        .is_some()
                    {
                        bail!("--port can only be provided once");
                    }
                    continue;
                }
                _ if text.starts_with("--port=") => {
                    if port
                        .replace(text[7..].parse::<u16>().context("port must be 0–65535")?)
                        .is_some()
                    {
                        bail!("--port can only be provided once");
                    }
                    continue;
                }
                _ if text.starts_with('-') => bail!("unknown option {text}"),
                _ => {}
            }
        }
        if workflow.replace(PathBuf::from(argument)).is_some() {
            bail!("provide at most one workflow path");
        }
    }
    Ok(Some(Args {
        workflow: workflow.unwrap_or_else(|| PathBuf::from("WORKFLOW.md")),
        port,
    }))
}

fn protect_process() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        // A same-UID agent process must not read the daemon's environment through procfs.
        let status = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        if status != 0 {
            return Err(std::io::Error::last_os_error())
                .context("could not protect the Symphony process");
        }
    }
    Ok(())
}
