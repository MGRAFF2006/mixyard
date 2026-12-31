use crate::handler::packet::{Messenger, handle_packet, needs_no_engine};
use crate::servers::http_server::{PatchEvent, next_event};
use crate::{APP_NAME, Stop};
use anyhow::{Context, Result, bail};
use interprocess::local_socket::tokio::prelude::{LocalSocketListener, LocalSocketStream};
use interprocess::local_socket::traits::tokio::{Listener, Stream};
use interprocess::local_socket::{GenericFilePath, ListenerOptions, ToFsName};
use log::{debug, info, warn};
use pipeweaver_ipc::clients::ipc::Socket;
use pipeweaver_ipc::commands::{
    DaemonCommand, DaemonRequest, DaemonResponse, ENGINE_NOT_READY, ENGINE_STOPPED,
};
use pipeweaver_ipc::socket_path::DAEMON_LOCK;
use std::fs::{self, File, TryLockError};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::select;
use tokio::sync::broadcast::Sender;
use tokio::sync::watch;
use tokio::time::sleep;

#[derive(Debug)]
pub enum ErrorState {
    AlreadyRunning,
}

impl std::fmt::Display for ErrorState {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ErrorState::AlreadyRunning => write!(f, "{APP_NAME} Already Running"),
        }
    }
}

impl std::error::Error for ErrorState {}

pub fn get_socket_path() -> Result<PathBuf> {
    pipeweaver_ipc::socket_path::socket_path()
}

/// Mixyard: create the socket's directory as 0700 and refuse one that another user owns, so no
/// other local user can connect to the control socket or plant one in its place.
fn prepare_socket_dir(socket_path: &Path) -> Result<()> {
    let dir = socket_path
        .parent()
        .context("IPC socket path has no parent directory")?;
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("Cannot create {}", dir.display())),
    }

    let meta =
        fs::symlink_metadata(dir).with_context(|| format!("Cannot inspect {}", dir.display()))?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != uid {
        bail!(
            "{} must be a directory owned by the current user (uid {uid})",
            dir.display()
        );
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("Cannot restrict {} to 0700", dir.display()))?;
    }
    Ok(())
}

async fn ipc_tidy() -> Result<()> {
    let socket_path = get_socket_path()?;
    debug!("Using IPC Path: {:?}", socket_path);

    if !Path::new(&socket_path).exists() {
        return Ok(());
    }
    let socket = socket_path.clone().to_fs_name::<GenericFilePath>()?;
    let connection = LocalSocketStream::connect(socket).await;

    if connection.is_err() {
        debug!("Connection Failed. Socket File is stale, removing..");
        fs::remove_file(socket_path)?;
        return Ok(());
    }

    debug!("Connected to socket, seeing if there's a Daemon on the other side..");
    let connection = connection?;

    let mut socket: Socket<DaemonResponse, DaemonRequest> = Socket::new(connection);
    if let Err(e) = socket.send(DaemonRequest::Ping).await {
        debug!("Unable to send messages: {}, removing socket..", e);
        fs::remove_file(socket_path)?;
        return Ok(());
    }

    debug!("Daemon is active, asking it to open the interface..");
    let message = DaemonRequest::Daemon(DaemonCommand::OpenInterface);
    socket.send(message).await?;
    socket.read().await;

    // If we get here, there's an active Daemon running!
    Err(ErrorState::AlreadyRunning.into())
}

/// Binds the socket and makes this daemon's [`DAEMON_LOCK`], to be kept until the process ends.
pub async fn bind_socket() -> Result<(LocalSocketListener, File)> {
    let socket_path = get_socket_path()?;
    prepare_socket_dir(&socket_path)?;
    // Mixyard: one daemon at a time from here to the bound socket, so that the lock file is that
    // of the daemon that got the socket.
    let starting = File::open(socket_path.parent().context("no socket directory")?)?;
    lock_soon(
        &starting,
        File::try_lock,
        "Another Mixyard daemon is starting",
    )
    .await?;
    ipc_tidy().await?;
    let lock_path = socket_path.with_file_name(DAEMON_LOCK);
    // A daemon that stops removes its socket first. Until its process has ended it still removes
    // its devices and saves its profile, so this one does not start beside it. Shared: a
    // `mixyard stop` that saw it end holds such a lock until it has written its answer.
    if let Ok(last) = File::open(&lock_path) {
        let busy = "The last Mixyard daemon is still stopping";
        lock_soon(&last, File::try_lock_shared, busy).await?;
    }
    let lock = daemon_lock(&lock_path).context("Cannot make the daemon's lock file")?;

    let name = socket_path.clone().to_fs_name::<GenericFilePath>()?;
    let opts = ListenerOptions::new().name(name.clone());
    let listener = opts.create_tokio()?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
        .context("Cannot restrict the IPC socket to 0600")?;

    info!("Bound IPC Socket @ {:?}", name);
    Ok((listener, lock))
}

/// Mixyard: takes a lock on `file`, for which another process may still need a while: a daemon that
/// stops has 35 s for it. Yields while it waits, so a stop signal is heard.
async fn lock_soon(
    file: &File,
    lock: impl Fn(&File) -> Result<(), TryLockError>,
    busy: &'static str,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut told = false;
    loop {
        match lock(file) {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {}
            Err(TryLockError::WouldBlock) => bail!("{busy}"),
            Err(TryLockError::Error(e)) => return Err(e).context("Cannot use the lock file"),
        }
        if !told {
            info!("{busy}, waiting for it");
            told = true;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Mixyard: a new file, as a `mixyard stop` may still have to read the last one.
fn daemon_lock(path: &Path) -> std::io::Result<File> {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e);
    }
    let file = (fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600))
    .open(path)?;
    file.lock()?;
    Ok(file)
}

pub async fn spawn_ipc_server(
    listener: LocalSocketListener,
    usb_tx: Messenger,
    broadcast_tx: Sender<PatchEvent>,
    manager_alive: watch::Receiver<bool>,
    mut shutdown_signal: Stop,
) {
    // Upstream removed "/tmp/<name>.socket" here, which is not the socket it bound.
    let socket_path = get_socket_path();
    debug!("Running IPC Server..");
    loop {
        select! {
            Ok(connection) = listener.accept() => {
                // Mixyard: every connection is served, whatever state the PipeWire manager is
                // in; handle_connection answers Stop always and refuses the rest per request
                // while the manager is down.
                let socket = Socket::new(connection);

                let usb_tx = usb_tx.clone();
                let broadcast_tx = broadcast_tx.clone();
                let alive = manager_alive.clone();
                let stop = shutdown_signal.clone();
                tokio::spawn(async move {
                    handle_connection(socket, broadcast_tx, usb_tx, alive, stop).await;
                });
            }
            () = shutdown_signal.recv() => {
                info!("[IPC] Stopping");
                if let Ok(socket_path) = &socket_path {
                    let _ = fs::remove_file(socket_path);
                }
                info!("[IPC] Stopped");
                return;
            }
        }
    }
}

async fn handle_connection(
    mut socket: Socket<DaemonRequest, DaemonResponse>,
    broadcast_tx: Sender<PatchEvent>,
    usb_tx: Messenger,
    mut manager_alive: watch::Receiver<bool>,
    stop: Stop,
) {
    let mut subscriber = broadcast_tx.subscribe();
    // Mixyard: the receiver is a clone of the listener's, which never marks a change as
    // seen; without this, a connection made while the manager is down would take that
    // old change as a new one and be closed before its first request (a Stop, say).
    manager_alive.borrow_and_update();

    loop {
        select! {
            changed = manager_alive.changed() => {
                if changed.is_ok() && !*manager_alive.borrow() {
                    let _ = socket
                        .send(DaemonResponse::Err(ENGINE_STOPPED.to_string()))
                        .await;
                    return;
                }
            }

            Some(event) = next_event(&mut subscriber) => {
                let patch = DaemonResponse::Patch(event.data);
                if let Err(e) = socket.send(patch).await {
                    warn!("Couldn't send PatchEvent to {:?}: {}", socket.address(), e);
                    return;
                }
            }
            msg = socket.read() => {
                // Mixyard: end the connection when the client hangs up.
                let Some(msg) = msg else {
                    break;
                };
                // Mixyard: stopping is the daemon's lifecycle, not the PipeWire worker's: it
                // works whatever state the worker is in. The reply goes out first.
                if let Ok(DaemonRequest::Daemon(DaemonCommand::Stop)) = msg {
                    let _ = socket.send(DaemonResponse::Ok).await;
                    stop.trigger();
                    return;
                }
                if !*manager_alive.borrow() && !msg.as_ref().is_ok_and(needs_no_engine) {
                    let refused = DaemonResponse::Err(ENGINE_NOT_READY.to_string());
                    if socket.send(refused).await.is_err() {
                        return;
                    }
                    continue;
                }
                match msg {
                    Ok(msg) => match handle_packet(msg, &usb_tx).await {
                        Ok(response) => {
                            if let Err(e) = socket.send(response).await {
                                warn!("Couldn't reply to {:?}: {}", socket.address(), e);
                                return;
                            }
                        }
                        Err(e) => {
                            if let Err(e) = socket.send(DaemonResponse::Err(e.to_string())).await {
                                warn!("Couldn't reply to {:?}: {}", socket.address(), e);
                                return;
                            }
                        }
                    },
                    Err(e) => {
                        warn!("Invalid message from {:?}: {}", socket.address(), e);
                        if let Err(e) = socket.send(DaemonResponse::Err(e.to_string())).await {
                            warn!("Could not reply to {:?}: {}", socket.address(), e);
                            return;
                        }
                    }
                }
            }
            else => {
                break;
            }
        }
    }

    debug!("Disconnected {:?}", socket.address());
}
