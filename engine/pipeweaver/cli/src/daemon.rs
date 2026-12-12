//! The running engine daemon, over its private local socket. This is the
//! daemon's own IPC contract (`mixyard-engine-ipc`), the same one
//! `mixyard-client` and the daemon use.

use anyhow::{Context, anyhow};
use pipeweaver_ipc::client::Client;
use pipeweaver_ipc::clients::ipc::IPCClient;
use pipeweaver_ipc::commands::{
    APICommand, DaemonCommand, DaemonRequest, DaemonResponse, DaemonStatus, PWCommandResponse,
};
use std::io::ErrorKind;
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
    /// The socket's location is unsafe or unknown, or the connection failed otherwise.
    Unreachable(String),
}

impl Unavailable {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotRunning(_) => "not-running",
            Self::Unreachable(_) => "unreachable",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotRunning(m) | Self::Unreachable(m) => m,
        }
    }
}

pub struct Engine {
    runtime: Runtime,
    client: IPCClient,
    pub socket: PathBuf,
}

impl Engine {
    pub fn connect() -> Result<Self, Unavailable> {
        let socket = pipeweaver_ipc::socket_path::socket_path()
            .map_err(|e| Unavailable::Unreachable(format!("{e:#}")))?;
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
        if !socket.exists() {
            return Err(not_running());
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
        match self.request(DaemonRequest::GetStatus)? {
            DaemonResponse::Status(status) => Ok(status),
            DaemonResponse::Err(e) => Err(anyhow!("the daemon refused its status: {e}")),
            other => Err(anyhow!("unexpected answer to a status request: {other:?}")),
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

    /// Ask the daemon to stop. It may close the connection before it answers.
    pub fn stop(&mut self) -> anyhow::Result<Result<(), String>> {
        match self.request(DaemonRequest::Daemon(DaemonCommand::Stop)) {
            Ok(DaemonResponse::Ok) => Ok(Ok(())),
            Ok(DaemonResponse::Err(e)) => Ok(Err(e)),
            Ok(other) => Err(anyhow!("unexpected answer to stop: {other:?}")),
            // The daemon closes its socket as it stops; the caller checks it went away.
            Err(_) => Ok(Ok(())),
        }
    }
}
