//! `mixyard stop` against a stand-in daemon, whose timing the test controls.
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

/// Listens on the socket in argv[1] and answers one request per connection with the next of the
/// answers in argv[3:] ("" closes the connection without one). After the last it removes the
/// socket, as the daemon does first, and ends argv[2] seconds later, or at once with the error
/// the daemon leaves when it could not stop cleanly if argv[2] is "fail".
const DAEMON: &str = r#"
import os, socket, sys, time
path, linger, answers = sys.argv[1], sys.argv[2], sys.argv[3:]
s = socket.socket(socket.AF_UNIX)
s.bind(path)
s.listen()
print("ready", flush=True)
for answer in answers:
    c, _ = s.accept()
    size = int.from_bytes(c.recv(4, socket.MSG_WAITALL), "big")
    assert c.recv(size, socket.MSG_WAITALL) == b'{"Daemon":"Stop"}'
    if answer:
        c.sendall(len(answer).to_bytes(4, "big") + answer.encode())
    c.close()
os.unlink(path)
if linger == "fail":
    with open(os.path.join(os.path.dirname(path), "stop-error"), "w") as f:
        f.write("the engine hung")
    sys.exit(1)
time.sleep(float(linger))
"#;

struct Fixture {
    root: PathBuf,
    daemon: Child,
}

impl Fixture {
    fn new(name: &str, linger: &str, answers: &[&str]) -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let root = root.join(format!("mixyard-stop-{name}-{}", std::process::id()));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700).recursive(true);
        private.create(root.join("mixyard-daemon")).unwrap();
        let mut daemon = Command::new("python3")
            .args(["-I", "-c", DAEMON])
            .arg(root.join("mixyard-daemon/daemon.socket"))
            .arg(linger)
            .args(answers)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        Self { root, daemon }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mixyard"));
        command
            .arg("stop")
            .env("XDG_RUNTIME_DIR", &self.root)
            .env("HOME", &self.root);
        command
    }

    fn stop(&self) -> Output {
        self.command().output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_stopped(output: &Output) {
    let _ = std::io::stderr().write_all(&output.stderr);
    assert!(output.status.success());
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["stopped"], true);
    assert_eq!(answer["wasRunning"], true);
}

#[test]
fn stop_waits_for_the_process_not_only_the_socket() {
    let fixture = Fixture::new("waits", "2", &[r#""Ok""#]);
    let started = Instant::now();
    assert_stopped(&fixture.stop());
    assert!(started.elapsed() >= Duration::from_secs(2));
}

#[test]
fn stop_asks_again_when_the_engine_went_down_under_the_request() {
    // What the daemon sends as its PipeWire manager stops, and a connection closed unanswered.
    for (name, first) in [
        ("refused", r#"{"Err":"PipeWire manager stopped"}"#),
        ("closed", ""),
    ] {
        let fixture = Fixture::new(name, "0", &[first, r#""Ok""#]);
        assert_stopped(&fixture.stop());
    }
}

#[test]
fn every_stop_reports_a_daemon_that_ended_without_stopping_cleanly() {
    let fixture = Fixture::new("failed", "fail", &[r#""Ok""#, r#""Ok""#]);
    let stops = [(); 2].map(|()| {
        (fixture.command())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for stop in stops {
        let output = stop.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(4));
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "stop-failed");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("the engine hung"));
    }
}
