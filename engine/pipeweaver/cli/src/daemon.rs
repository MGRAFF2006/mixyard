//! The running engine daemon, over its private local socket. This is the
//! daemon's own IPC contract (`mixyard-engine-ipc`), the same one
//! `mixyard-client` and the daemon use.

use anyhow::{Context, anyhow};
use pipeweaver_ipc::client::Client;
use pipeweaver_ipc::clients::ipc::IPCClient;
use pipeweaver_ipc::commands::{
    APICommand, DaemonCommand, DaemonRequest, DaemonResponse, DaemonStatus, ENGINE_NOT_READY,
    PWCommandResponse, ResumedDevice,
};
use pipeweaver_ipc::socket_path::{DAEMON_LOCK, DAEMON_STOPPED, socket_path};
use pipeweaver_shared::{DeviceType, EffectLevels};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::runtime::Runtime;
use ulid::Ulid;

/// One command can wait on PipeWire: a consent grant waits up to 5 s for a capture
/// bridge plus 5 s per link, and the daemon handles one command at a time.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Why there is no daemon to talk to.
#[derive(Debug)]
pub enum Unavailable {
    /// No daemon listens on the socket.
    NotRunning(String),
    /// The daemon runs, but its audio engine does not: it starts, or starts again after PipeWire
    /// went away.
    EngineNotReady,
    /// The socket's location is unsafe or unknown, or the connection failed otherwise.
    Unreachable(String),
}

impl Unavailable {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotRunning(_) => "not-running",
            Self::EngineNotReady => "engine-not-ready",
            Self::Unreachable(_) => "unreachable",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotRunning(m) | Self::Unreachable(m) => m,
            Self::EngineNotReady => {
                "The daemon runs, but its audio engine is not ready: it is starting, or starting \
                 again after PipeWire went away. Try again in a few seconds; the daemon's log \
                 says more."
            }
        }
    }
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Unavailable {}

/// What became of a command of [`Engine::run_at`].
pub enum Ran {
    Done,
    Refused(String),
    /// It did not run: the profile is no longer the one it was decided on.
    Outdated,
}

pub struct Engine {
    runtime: Runtime,
    client: IPCClient,
    pub socket: PathBuf,
}

impl Engine {
    pub fn connect() -> Result<Self, Unavailable> {
        let socket = socket_path().map_err(|e| Unavailable::Unreachable(format!("{e:#}")))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Unavailable::Unreachable(e.to_string()))?;
        let not_running = || {
            Unavailable::NotRunning(format!(
                "No Mixyard daemon is running (nothing listens on {}). Start it with \
                 `mixyard-daemon`.",
                socket.display()
            ))
        };
        // Only a socket that is not there means no daemon; one that cannot be looked at may
        // well have a daemon behind it.
        match socket.symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(not_running()),
            Err(e) => {
                return Err(Unavailable::Unreachable(format!(
                    "Cannot look for the Mixyard daemon at {}: {e}",
                    socket.display()
                )));
            }
        }
        let connected = runtime.block_on(async {
            tokio::time::timeout(COMMAND_TIMEOUT, IPCClient::connect(&socket)).await
        });
        let client = match connected {
            Ok(Ok(client)) => client,
            Ok(Err(e)) => {
                let refused = e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    )
                });
                return Err(if refused {
                    not_running()
                } else {
                    Unavailable::Unreachable(format!(
                        "Cannot connect to the Mixyard daemon at {}: {e:#}",
                        socket.display()
                    ))
                });
            }
            Err(_) => {
                return Err(Unavailable::Unreachable(format!(
                    "The Mixyard daemon at {} did not accept the connection within {COMMAND_TIMEOUT:?}",
                    socket.display()
                )));
            }
        };
        Ok(Self {
            runtime,
            client,
            socket,
        })
    }

    fn request(&mut self, request: DaemonRequest) -> anyhow::Result<DaemonResponse> {
        let client = &mut self.client;
        let response = self
            .runtime
            .block_on(async { tokio::time::timeout(COMMAND_TIMEOUT, client.send(&request)).await });
        match response {
            Ok(result) => result,
            Err(_) => Err(anyhow!(
                "the daemon did not answer within {COMMAND_TIMEOUT:?}"
            )),
        }
    }

    pub fn status(&mut self) -> anyhow::Result<DaemonStatus> {
        self.request_status(DaemonRequest::GetStatus)
    }

    /// The status as of before the command that runs now, if one does.
    pub fn last_status(&mut self) -> anyhow::Result<DaemonStatus> {
        self.request_status(DaemonRequest::GetLastStatus)
    }

    fn request_status(&mut self, request: DaemonRequest) -> anyhow::Result<DaemonStatus> {
        match self.request(request)? {
            DaemonResponse::Status(status) => Ok(status),
            DaemonResponse::Err(e) if e == ENGINE_NOT_READY => {
                Err(Unavailable::EngineNotReady.into())
            }
            DaemonResponse::Err(e) => Err(anyhow!("the daemon refused its status: {e}")),
            other => Err(anyhow!("unexpected answer to a status request: {other:?}")),
        }
    }

    /// Run one engine command that was decided on the profile of `revision`, and take on the
    /// revision after it. If another program has changed the profile since, nothing runs.
    pub fn run_at(&mut self, revision: &mut u64, command: APICommand) -> anyhow::Result<Ran> {
        if *revision == 0 {
            // A daemon from before this request leaves the revision out.
            return Err(anyhow!("the daemon is older than this program; restart it"));
        }
        match self.request(DaemonRequest::PipewireAt(*revision, command))? {
            DaemonResponse::PipewireAt(_, PWCommandResponse::Err(e)) | DaemonResponse::Err(e) => {
                Ok(Ran::Refused(e))
            }
            DaemonResponse::PipewireAt(after, _) => {
                *revision = after;
                Ok(Ran::Done)
            }
            DaemonResponse::ProfileChanged => Ok(Ran::Outdated),
            other => Err(anyhow!("unexpected answer to a command: {other:?}")),
        }
    }

    /// Run one engine command. `Ok(Err(message))` is the daemon refusing it.
    pub fn run(&mut self, command: APICommand) -> anyhow::Result<Result<Option<Ulid>, String>> {
        match self.request(DaemonRequest::Pipewire(command))? {
            DaemonResponse::Pipewire(PWCommandResponse::Ok) => Ok(Ok(None)),
            DaemonResponse::Pipewire(PWCommandResponse::Id(id)) => Ok(Ok(Some(id))),
            DaemonResponse::Pipewire(PWCommandResponse::Err(e)) | DaemonResponse::Err(e) => {
                Ok(Err(e))
            }
            other => Err(anyhow!("unexpected answer to a command: {other:?}")),
        }
    }

    /// Bring these known devices back, each by its direction, name and listing.
    pub fn resume(
        &mut self,
        devices: Vec<(DeviceType, String, Ulid)>,
    ) -> anyhow::Result<Result<Vec<ResumedDevice>, String>> {
        let command = APICommand::ResumeDevices(devices);
        match self.request(DaemonRequest::Pipewire(command))? {
            DaemonResponse::Pipewire(PWCommandResponse::Resumed(devices)) => Ok(Ok(devices)),
            DaemonResponse::Pipewire(PWCommandResponse::Err(e)) | DaemonResponse::Err(e) => {
                Ok(Err(e))
            }
            other => Err(anyhow!("unexpected answer to a command: {other:?}")),
        }
    }

    /// The answer to [`APICommand::GetEffectLevels`].
    pub fn effect_levels(
        &mut self,
        command: APICommand,
    ) -> anyhow::Result<Result<EffectLevels, String>> {
        match self.request(DaemonRequest::Pipewire(command))? {
            DaemonResponse::Pipewire(PWCommandResponse::EffectLevels(levels)) => Ok(Ok(levels)),
            DaemonResponse::Pipewire(PWCommandResponse::Err(e)) | DaemonResponse::Err(e) => {
                Ok(Err(e))
            }
            other => Err(anyhow!("unexpected answer to a command: {other:?}")),
        }
    }

    /// Hold this while changing the engine and the desired draft together, so two
    /// `mixyard` processes cannot leave the engine on the older of two drafts. The lock
    /// file sits next to the socket, in the daemon's private runtime directory.
    pub fn lock(&self) -> anyhow::Result<std::fs::File> {
        let path = self.socket.with_file_name("cli.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("Cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                eprintln!("mixyard: waiting for another mixyard to finish with the engine");
                file.lock()
                    .with_context(|| format!("Cannot lock {}", path.display()))?;
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("Cannot lock {}", path.display()));
            }
        }
        Ok(file)
    }

    /// Ask the daemon to stop. It may close the connection before it answers, so an `Err` does
    /// not mean it keeps running: the caller checks whether it went away.
    pub fn stop(&mut self) -> anyhow::Result<()> {
        match self.request(DaemonRequest::Daemon(DaemonCommand::Stop))? {
            DaemonResponse::Ok => Ok(()),
            DaemonResponse::Err(e) => Err(anyhow!(e)),
            other => Err(anyhow!("unexpected answer to stop: {other:?}")),
        }
    }
}

/// The file the running daemon keeps locked until its process ends ([`DAEMON_LOCK`]). Its socket
/// goes as soon as it starts to stop; its devices are gone, and another daemon can start, only
/// once the process has ended (#180).
pub struct DaemonLock {
    file: File,
    path: PathBuf,
}

impl DaemonLock {
    /// The lock of the newest daemon, running or not; `None` if there is none (no daemon yet, or
    /// one from before this file).
    pub fn newest() -> Option<Self> {
        let path = socket_path().ok()?.with_file_name(DAEMON_LOCK);
        let file = File::open(&path).ok()?;
        Some(Self { file, path })
    }

    /// Whether no other daemon has started since.
    pub fn is_newest(&self) -> bool {
        match (self.file.metadata(), std::fs::metadata(&self.path)) {
            (Ok(own), Ok(newest)) => (own.dev(), own.ino()) == (newest.dev(), newest.ino()),
            _ => false,
        }
    }

    /// Whether the daemon's process has ended.
    pub fn ended(&self) -> bool {
        self.file.try_lock_shared().is_ok()
    }

    /// Why the daemon could not stop cleanly, once it has ended.
    pub fn failure(&mut self) -> Option<String> {
        let mut result = String::new();
        if let Err(e) = self.file.read_to_string(&mut result) {
            return Some(format!("its lock file cannot be read ({e})"));
        }
        match result.as_str() {
            DAEMON_STOPPED => None,
            "" => Some("it was killed or crashed before it was done".into()),
            _ => Some(result),
        }
    }
}
