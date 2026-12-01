//! One `mixyard-pw-worker` child: piped stdin/stdout, a reader and a writer thread,
//! so the runtime's IPC loop never blocks on the worker.
use super::protocol::MAX_LINE;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
};

pub enum Line {
    Data(Vec<u8>),
    /// stdout closed, a read failed, or a line exceeded MAX_LINE.
    Closed(&'static str),
}

pub struct Worker {
    child: Child,
    lines: Receiver<Line>,
    input: Option<Sender<Vec<u8>>>,
}

impl Worker {
    pub fn spawn(program: &Path, instance: &str) -> io::Result<Self> {
        let mut child = Command::new(program)
            .args(["--instance", instance])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stdin = child.stdin.take().expect("piped stdin");
        let (line_tx, lines) = mpsc::channel();
        thread::Builder::new()
            .name("mixyard-worker-read".into())
            .spawn(move || read_lines(stdout, line_tx))?;
        let (input, input_rx) = mpsc::channel::<Vec<u8>>();
        thread::Builder::new()
            .name("mixyard-worker-write".into())
            .spawn(move || {
                // Ends when the runtime drops the sender (closing stdin) or the pipe breaks.
                for bytes in input_rx {
                    if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            child,
            lines,
            input: Some(input),
        })
    }

    /// Queue one protocol line. False if stdin is already closed.
    pub fn send(&self, value: &serde_json::Value) -> bool {
        let mut bytes = serde_json::to_vec(value).expect("JSON values serialize");
        if bytes.len() > MAX_LINE {
            return false;
        }
        bytes.push(b'\n');
        self.input.as_ref().is_some_and(|tx| tx.send(bytes).is_ok())
    }

    pub fn next_line(&self) -> Option<Line> {
        match self.lines.try_recv() {
            Ok(line) => Some(line),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Line::Closed("worker stdout reader ended")),
        }
    }

    /// After the process exited: the lines it wrote before exiting, then `Closed`.
    pub fn last_line(&self) -> Line {
        match self
            .lines
            .recv_timeout(std::time::Duration::from_millis(100))
        {
            Ok(line) => line,
            Err(_) => Line::Closed("worker exited"),
        }
    }

    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// SIGKILL and reap. The worker's PipeWire objects are created without linger,
    /// so its nodes and links disappear with its connection.
    pub fn kill(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
    }
}

fn read_lines(stdout: impl Read, tx: Sender<Line>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        // One byte over the limit tells an oversized line from a maximal one.
        match (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => {
                let _ = tx.send(Line::Closed("worker closed stdout"));
                return;
            }
            Ok(_) if line.last() != Some(&b'\n') => {
                let reason = if line.len() > MAX_LINE {
                    "worker line exceeds 2 MiB"
                } else {
                    "worker closed stdout mid-line"
                };
                let _ = tx.send(Line::Closed(reason));
                return;
            }
            Ok(_) => {
                line.pop();
                if tx.send(Line::Data(line)).is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = tx.send(Line::Closed("worker stdout read failed"));
                return;
            }
        }
    }
}
