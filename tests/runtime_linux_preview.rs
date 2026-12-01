//! Linux preview audio commands over the real runtime IPC with the fake worker
//! (tests/runtime_support/fake_pw_worker.py). Never touches PipeWire.
#![cfg(target_os = "linux")]
use mixyard::profiles::{Edit, Store};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(10);

struct Daemon {
    child: Child,
    instance: String,
    dir: PathBuf,
}
impl Daemon {
    fn start() -> Self {
        let instance = format!("preview-{}", std::process::id());
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("mixyard-preview-ipc-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/runtime_support/fake_pw_worker.py"
        );
        let worker = dir.join("worker");
        fs::write(
            &worker,
            format!(
                "#!/bin/sh\nFAKE_PW_LOG='{}' exec python3 '{script}' \"$@\"\n",
                dir.join("worker.log").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_mixyard-runtime"))
            .args(["serve", "--instance", &instance, "--worker"])
            .arg(&worker)
            .arg("--store")
            .arg(dir.join("store"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Self {
            child,
            instance,
            dir,
        };
        let start = Instant::now();
        while UnixStream::connect(daemon.socket()).is_err() {
            assert!(start.elapsed() < LIMIT, "runtime did not start");
            thread::sleep(Duration::from_millis(10));
        }
        daemon
    }
    fn socket(&self) -> String {
        mixyard::runtime::endpoint(&self.instance).unwrap()
    }
    fn send(&self, request: Value) -> Value {
        let mut stream = UnixStream::connect(self.socket()).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        let mut line = serde_json::to_vec(&request).unwrap();
        line.push(b'\n');
        stream.write_all(&line).unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
    }
    fn command(&self, command: &str, args: Value) -> Value {
        self.send(json!({"ipcVersion": 1, "requestId": "t", "command": command, "args": args}))
    }
    fn ops(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("worker.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let path = self.socket();
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(std::path::Path::new(&path).parent().unwrap());
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn config() -> mixyard::Config {
    serde_json::from_value(json!({
        "schemaVersion": 2, "revision": 1,
        "sources": [{"id": "music", "selector": {"kind": "app", "applicationId": "music"}}],
        "mixes": [{"id": "call", "name": "Call", "channels": 2}],
        "sends": [{"source": "music", "mix": "call", "gain": 0.5}],
        "outputs": [{"id": "call-out", "mix": "call",
            "target": {"kind": "virtual-input", "endpointId": "call"}, "gain": 1}]
    }))
    .unwrap()
}

#[test]
fn audio_commands_over_ipc_apply_report_and_stop_on_shutdown() {
    let mut d = Daemon::start();
    // Malformed args never reach the session.
    for args in [json!(5), json!({"storeRevision": 1, "extra": true})] {
        let reply = d.command("audio-apply", args);
        assert_eq!(reply["error"]["code"], "malformed-request", "{reply}");
    }
    let status = d.command("status", json!({}));
    assert_eq!(status["result"]["backendAvailable"], false, "{status}");
    assert!(d.ops().is_empty(), "serving IPC does not start audio");

    let store = Store::new(d.dir.join("store")).unwrap();
    let snapshot = store.edit(0, Edit::Draft(config())).unwrap();
    let draft = snapshot.draft.unwrap();
    let stale = d.command(
        "audio-apply",
        json!({"storeRevision": 0, "reviewedSensitivePaths": "x"}),
    );
    assert_eq!(stale["error"]["code"], "stale-revision");
    assert_eq!(stale["error"]["storeRevision"], 1);
    let digest = mixyard::runtime::linux_preview::sensitive_digest(&draft);
    let accepted = d.command(
        "audio-apply",
        json!({"storeRevision": 1, "reviewedSensitivePaths": digest}),
    );
    assert_eq!(accepted["result"], json!({"accepted": draft.revision}));

    let start = Instant::now();
    loop {
        let status = d.command("status", json!({}));
        if status["result"]["audioApplied"] == true {
            assert_eq!(status["result"]["appliedRevision"], draft.revision);
            break;
        }
        assert!(start.elapsed() < LIMIT, "{status}");
        thread::sleep(Duration::from_millis(20));
    }
    // `args` is optional: an omitted one is not a malformed request.
    let bare = d.send(json!({"ipcVersion": 1, "requestId": "t", "command": "audio-status"}));
    assert!(bare["result"]["endpoints"].is_array(), "{bare}");
    let full = d.command("audio-status", json!({}));
    assert_eq!(
        full["result"]["endpoints"],
        json!([{"key": "source:music", "state": "ready"}, {"key": "output:call-out", "state": "ready"}])
    );
    assert_eq!(full["result"]["graph"]["rate"], 48000);
    let levels = d.command("audio-levels", json!({}));
    assert_eq!(levels["result"]["levels"][0]["key"], "output:call-out");

    // Shutdown stops audio first: the worker gets `stop` before the runtime exits.
    let reply = d.command("shutdown", json!({}));
    assert_eq!(reply["result"]["shutdown"], "requested");
    let start = Instant::now();
    while d.child.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < LIMIT, "runtime did not exit");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(d.ops().last().unwrap()["op"], "stop");
}
