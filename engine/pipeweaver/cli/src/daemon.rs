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
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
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

    /// Ask the daemon to stop. It may close the connection before it answers, so an `Err` does
    /// not mean it keeps running: the caller checks whether it went away.
    pub fn stop(&mut self) -> anyhow::Result<Result<(), String>> {
        match self.request(DaemonRequest::Daemon(DaemonCommand::Stop)) {
            Ok(DaemonResponse::Ok) => Ok(Ok(())),
            Ok(DaemonResponse::Err(e)) => Ok(Err(e)),
            Ok(other) => Err(anyhow!("unexpected answer to stop: {other:?}")),
            Err(e) => Err(e),
        }
    }
}

/// The daemon's process. Its socket goes as soon as it starts to stop; its devices are gone, and
/// another daemon can start, only once the process has ended (#180).
pub struct DaemonProcess(OwnedFd);

impl DaemonProcess {
    /// The process listening on `socket`, or `None` when the kernel does not say (a daemon in
    /// another PID namespace, or no pidfd support). Take it while the daemon is known to run:
    /// from then on a reused process id cannot be mistaken for it.
    pub fn listening_on(socket: &Path) -> Option<Self> {
        let stream = UnixStream::connect(socket).ok()?;
        let mut peer = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `peer` and `len` outlive the call, and `len` is the size of `peer`.
        let read = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut peer).cast(),
                &mut len,
            )
        };
        if read != 0 || peer.pid <= 0 {
            return None;
        }
        // SAFETY: pidfd_open takes a process id and flags and touches no memory.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, peer.pid, 0) };
        // SAFETY: a non-negative result is a new descriptor nothing else owns.
        (fd >= 0).then(|| Self(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) }))
    }

    /// Whether the process has ended.
    pub fn ended(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` is one valid pollfd and outlives the call, which does not wait.
        unsafe { libc::poll(&mut poll, 1, 0) > 0 && poll.revents & libc::POLLIN != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::DaemonProcess;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// A process that removes its socket and then takes a moment to end, as the daemon does.
    const LISTENER: &str = "
import os, socket, sys
s = socket.socket(socket.AF_UNIX)
s.bind(sys.argv[1])
s.listen()
print('ready', flush=True)
sys.stdin.readline()
os.unlink(sys.argv[1])
print('unlinked', flush=True)
sys.stdin.readline()
";

    #[test]
    fn a_daemon_has_ended_only_once_its_process_is_gone() {
        let dir = std::env::temp_dir().join(format!("mixyard-cli-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("daemon.socket");
        assert!(DaemonProcess::listening_on(&socket).is_none());

        let mut child = Command::new("python3")
            .args(["-I", "-c", LISTENER])
            .arg(&socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "ready");
        let process = DaemonProcess::listening_on(&socket).expect("the listener's process");
        assert!(!process.ended());

        use std::io::Write;
        writeln!(stdin).unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "unlinked");
        assert!(!socket.exists());
        assert!(!process.ended(), "the socket is gone, the process is not");

        writeln!(stdin).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !process.ended() {
            assert!(Instant::now() < deadline, "the end was not seen");
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
