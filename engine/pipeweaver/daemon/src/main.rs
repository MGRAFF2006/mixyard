mod handler;
mod machine;
mod media;
mod platform;
mod profile_file;
mod servers;
mod settings;
mod stop;

use crate::handler::messaging::DaemonMessage;
use crate::handler::primary_worker::start_primary_worker;
use crate::platform::{spawn_runtime, spawn_tray};
use crate::servers::http_server::spawn_http_server;
use crate::servers::ipc_server::{ErrorState, bind_socket, spawn_ipc_server};
use crate::settings::load_settings;
use crate::stop::Stop;
use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use directories::ProjectDirs;
use file_rotate::compression::Compression;
use file_rotate::suffix::AppendCount;
use file_rotate::{ContentLimit, FileRotate};
use log::{LevelFilter, error, info};
use pipeweaver_ipc::commands::{DaemonCommand, HttpSettings};
use pipeweaver_ipc::socket_path::DAEMON_STOPPED;
use simplelog::{
    ColorChoice, CombinedLogger, ConfigBuilder, SharedLogger, TermLogger, TerminalMode, WriteLogger,
};
use std::env;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{RwLock, broadcast, mpsc, oneshot, watch};
use tokio::time;
use tokio::{join, task};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HASH: &str = env!("GIT_HASH");

const BACKGROUND_PARAM: &str = "--background";

// Definitions used during node / filter declarations
// Mixyard identity: node names become `mixyard_<name>`, descriptions "Mixyard <name>".
const APP_ID: &str = "io.mixyard.daemon";
const APP_NAME: &str = "Mixyard";
const APP_NAME_ID: &str = "mixyard";
const APP_DAEMON_NAME: &str = "mixyard-daemon";
// Config, data and runtime directories. Distinct from the `mixyard` directories that the
// Mixyard CLI and profile store use, so the two never share files.
const APP_DIRS_ID: &str = "mixyard-daemon";
const ICON: &[u8] = include_bytes!("../resources/icons/mixyard-large.png");

// The control API knows a client only by the local user who owns its connection, so it listens on
// loopback only and there is no option to change that (remote controllers will get a separate read-only status interface). 6498 sits
// next to the Mixyard web console's 6499 and avoids Pipeweaver's 14565, so both can be installed.
const HTTP_BIND_ADDRESS: &str = "127.0.0.1";
const DEFAULT_HTTP_PORT: u16 = 6498;

/// Mixyard: the port of the UI and its API, as `--port` or `MIXYARD_PORT` chose it.
static HTTP_PORT: OnceLock<u16> = OnceLock::new();
pub(crate) fn http_port() -> u16 {
    *HTTP_PORT.get().unwrap_or(&DEFAULT_HTTP_PORT)
}

pub(crate) fn http_settings() -> HttpSettings {
    HttpSettings {
        enabled: true,
        bind_address: HTTP_BIND_ADDRESS.to_string(),
        cors_enabled: false,
        port: http_port(),
    }
}

#[derive(Parser, Debug)]
#[command(about, version, author)]
pub struct Args {
    /// Launch without starting the UI
    #[arg(long, alias = "startup")]
    pub background: bool,

    /// Port of the UI on 127.0.0.1, 1024 or higher
    #[arg(long, env = "MIXYARD_PORT", default_value_t = DEFAULT_HTTP_PORT,
        value_parser = clap::value_parser!(u16).range(1024..))]
    pub port: u16,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let _ = HTTP_PORT.set(args.port);

    let dirs = ProjectDirs::from("io", "mixyard", APP_DIRS_ID)
        .ok_or(anyhow!("Unable to locate project directory"))?;

    // Set up Logging
    let mut log_targets: Vec<Box<dyn SharedLogger>> = vec![];
    let log_dir = dirs.data_dir().join("logs");
    create_dir_all(&log_dir).context("Could not create logs directory")?;

    // We need to ignore a couple of packages log output so create a builder.
    let mut log_config = ConfigBuilder::new();

    // The tracing package, when used, will output to INFO from zbus every second
    log_config.add_filter_ignore_str("tracing");

    // Actix is a little noisy on startup and shutdown, so quiet it a bit :)
    log_config.add_filter_ignore_str("actix_server::accept");
    log_config.add_filter_ignore_str("actix_server::worker");
    log_config.add_filter_ignore_str("actix_server::server");
    log_config.add_filter_ignore_str("actix_server::builder");
    log_config.add_filter_ignore_str("zbus");

    let log_file = log_dir.join("mixyard-daemon.log");
    println!("Logging to file: {log_file:?}");

    let file_rotate = FileRotate::new(
        log_file,
        AppendCount::new(5),
        ContentLimit::Bytes(1024 * 1024 * 2),
        Compression::OnRotate(1),
        #[cfg(unix)]
        None,
    );
    log_targets.push(WriteLogger::new(
        LevelFilter::Debug,
        log_config.build(),
        file_rotate,
    ));
    log_targets.push(TermLogger::new(
        LevelFilter::Debug,
        log_config.build(),
        TerminalMode::Mixed,
        ColorChoice::Auto,
    ));

    CombinedLogger::init(log_targets)?;

    log_panics::init();

    info!("Starting {} v{} - {}", APP_NAME, VERSION, HASH);

    let global_settings = Arc::new(RwLock::new(load_settings()));

    let shutdown = Stop::new();
    let (broadcast_tx, broadcast_rx) = broadcast::channel(256);

    // Create the Global Manager Channels...
    let (manager_send, manager_recv) = mpsc::channel(32);
    let (manager_alive_tx, manager_alive_rx) = watch::channel(false);

    // Mixyard: SIGTERM and SIGHUP are handled from here on, before there is a socket to leave
    // behind; a stop during the start ends the daemon as soon as the start has got that far.
    let runtime = task::spawn(spawn_runtime(shutdown.clone())?);

    // Prepare the IPC Socket
    let mut stop = shutdown.clone();
    let ipc_socket = tokio::select! {
        bound = bind_socket() => bound,
        // Mixyard: a stop while it waits for the last daemon to end: nothing has started yet.
        () = stop.recv() => return Ok(()),
    };
    if let Err(e) = ipc_socket {
        match e.downcast_ref() {
            Some(ErrorState::AlreadyRunning) => {
                info!("{} already running, triggering interface.", APP_NAME);
                return Ok(());
            }
            _ => {
                error!("Error Starting Daemon: {}", e);
                bail!("Error Starting Daemon: {}", e);
            }
        }
    }

    let (ipc_socket, lock) = ipc_socket?;
    LOCK.get_or_init(|| lock);
    let communications_handle = tokio::spawn(spawn_ipc_server(
        ipc_socket,
        manager_send.clone(),
        broadcast_tx.clone(),
        manager_alive_rx.clone(),
        shutdown.clone(),
    ));

    // Prepare the HTTP Server
    let (httpd_tx, httpd_rx) = tokio::sync::oneshot::channel();
    // Mixyard: room for a few readings of every strip and mix, which come in one go.
    let (meter_tx, meter_rx) = broadcast::channel(256);
    drop(broadcast_rx);
    drop(meter_rx);

    tokio::spawn(spawn_http_server(
        manager_send.clone(),
        httpd_tx,
        broadcast_tx.clone(),
        meter_tx.clone(),
        manager_alive_rx.clone(),
        http_settings(),
    ));
    let http_server = httpd_rx.await??;

    let config_dir = dirs.config_dir().to_path_buf();
    let task = task::spawn(start_primary_worker(
        manager_recv,
        shutdown.clone(),
        broadcast_tx.clone(),
        meter_tx.clone(),
        manager_alive_tx,
        config_dir,
        global_settings.clone(),
    ));

    if !args.background {
        let (tx, rx) = oneshot::channel();
        let message = DaemonMessage::RunDaemon(DaemonCommand::OpenInterface, tx);
        let _ = manager_send.send(message).await;
        // Mixyard: a stop during the start must not wait for an engine that never comes up.
        let mut stop = shutdown.clone();
        tokio::select! {
            _ = rx => {}
            _ = stop.recv() => {}
        }
    }

    let tray_icon = task::spawn(spawn_tray(
        shutdown.clone(),
        manager_send.clone(),
        broadcast_tx.subscribe(),
        manager_alive_rx.clone(),
    ));

    // Wait for a Shutdown Trigger
    let _ = shutdown.clone().recv().await;

    // Join on the Threads until they all end. Mixyard: within a deadline that starts now, so a
    // worker stuck in a PipeWire request that never returns cannot keep the daemon alive.
    let joined = time::timeout(SHUTDOWN_DEADLINE, async {
        join!(
            task,
            communications_handle,
            runtime,
            tray_icon,
            http_server.stop(false)
        )
    })
    .await;
    let Ok((worker, ipc, _, _, _)) = joined else {
        exit_failed(anyhow!(
            "the daemon did not stop within {SHUTDOWN_DEADLINE:?}"
        ));
    };

    // Mixyard: the exit status tells a clean shutdown from a failed one. A worker that refused
    // to start (its profile could not be read or kept), an audio engine that did not stop
    // cleanly, and a worker or IPC server that panicked end the daemon with an error.
    match worker {
        Ok(Ok(())) => {}
        // Exit here rather than return: an engine that did not stop may still hold a runtime
        // thread in a blocking join, and dropping the runtime would wait for it forever.
        Ok(Err(e)) => exit_failed(e),
        Err(e) => exit_failed(anyhow!("the primary worker failed: {}", e)),
    }
    if let Err(e) = ipc {
        exit_failed(anyhow!("the IPC server failed: {}", e));
    }
    if let Some(mut lock) = LOCK.get() {
        let _ = write!(lock, "{DAEMON_STOPPED}");
    }
    Ok(())
}

/// Mixyard: how long a shutdown may take once signalled. Longer than the worker's own bounded
/// waits for the engine (sending it Quit, then its stop result: 15 s each).
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(35);

/// Mixyard: this daemon's lock file ([`pipeweaver_ipc::socket_path::DAEMON_LOCK`]), held until the
/// process ends.
static LOCK: OnceLock<File> = OnceLock::new();

/// Mixyard: report `e` as returning it from `main` would, and exit with status 1 at once,
/// without waiting for runtime threads.
fn exit_failed(e: anyhow::Error) -> ! {
    error!("{:#}", e);
    log::logger().flush();
    // Not eprintln!, which panics when the terminal is gone.
    let _ = writeln!(std::io::stderr(), "Error: {:?}", e);
    // `mixyard stop` cannot read this process's exit status, only that it ended.
    if let Some(mut lock) = LOCK.get() {
        let _ = write!(lock, "{e:#}");
    }
    std::process::exit(1)
}
