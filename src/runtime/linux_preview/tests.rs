//! Session tests against the fake worker (tests/runtime_support/fake_pw_worker.py).
//! No PipeWire is touched.
use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

static NEXT: AtomicU64 = AtomicU64::new(0);
/// Device UID → serial for the fake resolver. Tests use unique UIDs.
static SERIALS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
const WAIT: Duration = Duration::from_secs(4);

struct Fixed(Vec<Bound>);
impl Resolve for Fixed {
    fn poll(&mut self) -> Result<Option<Vec<Bound>>, &'static str> {
        Ok(Some(std::mem::take(&mut self.0)))
    }
}
fn resolver(wants: Vec<(Kind, String)>) -> Result<Box<dyn Resolve>, &'static str> {
    let serials = SERIALS.lock().unwrap();
    Ok(Box::new(Fixed(
        wants
            .into_iter()
            .map(|(_, uid)| match serials.get(&uid) {
                Some(0) => Bound::Ambiguous,
                Some(serial) => Bound::Ready {
                    node_serial: *serial,
                    node_name: uid.trim_start_matches("pipewire:node.name:").into(),
                },
                None => Bound::Missing,
            })
            .collect(),
    )))
}

struct Fixture {
    dir: PathBuf,
    log: PathBuf,
    store: Store,
    mic: String,
    speakers: String,
}
impl Fixture {
    fn new(mode: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().canonicalize().unwrap();
        let dir = root.join(format!("mixyard-preview-test-{}-{n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let log = dir.join("worker.log");
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/runtime_support/fake_pw_worker.py"
        );
        let worker = dir.join("worker");
        fs::write(
            &worker,
            format!(
                "#!/bin/sh\nFAKE_PW_LOG='{}' FAKE_PW_MODE='{mode}' exec python3 '{script}' \"$@\"\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
        let mic = format!("pipewire:node.name:mic-{}-{n}", std::process::id());
        let speakers = format!("pipewire:node.name:spk-{}-{n}", std::process::id());
        let mut serials = SERIALS.lock().unwrap();
        serials.insert(mic.clone(), 100 + n * 10);
        serials.insert(speakers.clone(), 101 + n * 10);
        Self {
            store: Store::new(dir.join("store")).unwrap(),
            dir,
            log,
            mic,
            speakers,
        }
    }
    fn session(&self) -> Session {
        Session::with_resolver(
            "test",
            Options {
                worker: Some(self.dir.join("worker")),
                store: Some(self.dir.join("store")),
            },
            resolver,
        )
    }
    fn config(&self, speakers: &str) -> Config {
        serde_json::from_value(json!({
            "schemaVersion": 2, "revision": 1,
            "sources": [
                {"id": "mic", "selector": {"kind": "mic", "deviceUid": self.mic}},
                {"id": "music", "selector": {"kind": "app", "applicationId": "music"}}
            ],
            "mixes": [
                {"id": "call", "name": "Call", "channels": 2},
                {"id": "mon", "name": "Monitor", "channels": 2}
            ],
            "sends": [
                {"source": "mic", "mix": "call", "gain": 0.5},
                {"source": "music", "mix": "call", "gain": 0.5},
                {"source": "music", "mix": "mon", "gain": 0.5}
            ],
            "outputs": [
                {"id": "call-out", "mix": "call", "target": {"kind": "virtual-input", "endpointId": "call"}, "gain": 1},
                {"id": "speakers", "mix": "mon", "target": {"kind": "device", "deviceUid": speakers}, "gain": 1}
            ]
        }))
        .unwrap()
    }
    /// Write `config` as the draft; returns (store revision, config revision).
    fn draft(&self, config: Config) -> (u64, u64) {
        let current = self.store.read().unwrap().store_revision;
        let snapshot = self.store.edit(current, Edit::Draft(config)).unwrap();
        (
            snapshot.store_revision,
            snapshot.draft.as_ref().unwrap().revision,
        )
    }
    fn ops(&self) -> Vec<Value> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn last(&self, op: &str) -> Value {
        self.ops()
            .into_iter()
            .rev()
            .find(|o| o["op"] == op)
            .unwrap_or_else(|| panic!("no {op} op in {:?}", self.ops()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run(session: &mut Session, command: &str, args: Value) -> Outcome {
    match session.request(command, Some(&args)) {
        Response::Now(outcome) => outcome,
        Response::Later(ticket) => {
            let start = Instant::now();
            loop {
                session.poll();
                if let Some(outcome) = session.take(ticket) {
                    return outcome;
                }
                assert!(start.elapsed() < WAIT, "{command} did not answer");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
fn settle(session: &mut Session, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        session.poll();
        let status = serde_json::to_value(session.availability()).unwrap();
        if done(&status) {
            return status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "{what}: {status}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn applied(status: &Value) -> bool {
    status["audioApplied"] == true
}
fn apply(f: &Fixture, session: &mut Session, config: Config) -> u64 {
    apply_until(f, session, config, applied)
}
fn apply_until(
    f: &Fixture,
    session: &mut Session,
    config: Config,
    done: impl Fn(&Value) -> bool,
) -> u64 {
    let (store_revision, revision) = f.draft(config);
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    let reply = run(
        session,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    assert_eq!(reply, json!({"accepted": revision}));
    let start = Instant::now();
    loop {
        session.poll();
        let status = serde_json::to_value(session.availability()).unwrap();
        if done(&status) && status["appliedRevision"] == revision && session.settled() {
            return revision;
        }
        assert!(start.elapsed() < WAIT, "apply acknowledged: {status}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn code(outcome: Outcome) -> &'static str {
    outcome.expect_err("expected an error").code
}

#[test]
fn accepted_then_applied_and_gain_changes_use_control() {
    let f = Fixture::new("");
    let mut s = f.session();
    let idle = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(idle["backendReason"], "idle");
    assert_eq!(idle["backendAvailable"], false);
    assert!(f.ops().is_empty(), "serving does not start audio");

    let (store_revision, revision) = f.draft(f.config(&f.speakers));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    let reply = run(
        &mut s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    );
    assert_eq!(reply, Ok(json!({"accepted": revision})));
    // Accepted is not applied.
    let accepted = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(accepted["desiredRevision"], revision);
    assert_eq!(accepted["appliedRevision"], Value::Null);
    assert_eq!(accepted["audioApplied"], false);
    assert_eq!(accepted["backendReason"], "starting");
    let status = settle(&mut s, "first apply", applied);
    assert_eq!(status["appliedRevision"], revision);
    assert_eq!(status["backendReason"], Value::Null);
    // Without consent and arming the mic is silent and the speakers are not linked.
    assert_eq!(status["endpointCounts"]["needsConsent"], 1);
    assert_eq!(status["endpointCounts"]["disarmed"], 1);
    // Real-device links travel only in `links`, never in `apply`.
    assert!(f.last("apply")["plan"].get("captures").is_none());
    assert!(
        f.ops()
            .iter()
            .all(|o| o["op"] != "links"
                || (o["captures"] == json!([]) && o["playbacks"] == json!([])))
    );

    // A live gain change: audio-set writes the draft once and sends control.
    let store_revision = f.store.read().unwrap().store_revision;
    let reply = run(
        &mut s,
        "audio-set",
        json!({"storeRevision": store_revision, "sends": [{"source": "music", "mix": "mon", "gain": 0.25, "mute": false}]}),
    )
    .unwrap();
    let new_revision = reply["accepted"].as_u64().unwrap();
    assert!(new_revision > revision);
    assert_eq!(reply["storeRevision"], store_revision + 1);
    settle(&mut s, "control acknowledged", |s| {
        applied(s) && s["appliedRevision"] == new_revision
    });
    let control = f.ops().last().unwrap().clone();
    assert_eq!(control["op"], "control");
    assert_eq!(
        control["sends"],
        json!([{"source": "music", "mix": "mon", "gain": 0.25, "mute": false}])
    );
    assert_eq!(f.ops().iter().filter(|o| o["op"] == "apply").count(), 1);
    // The store holds the committed value.
    let draft = f.store.read().unwrap().draft.unwrap();
    assert_eq!(draft.sends[2].gain, 0.25);

    // A stale writer is told the current revision.
    let stale = run(
        &mut s,
        "audio-set",
        json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "mute": true}]}),
    )
    .unwrap_err();
    assert_eq!(stale.code, "stale-revision");
    assert_eq!(stale.store_revision, Some(store_revision + 1));

    // A topology change is a full apply.
    let mut config = f.config(&f.speakers);
    config.sends.pop();
    apply(&f, &mut s, config);
    assert_eq!(f.ops().last().unwrap()["op"], "apply");
}

#[test]
fn rejects_stale_unreviewed_and_invalid_requests() {
    let f = Fixture::new("");
    let mut s = f.session();
    let digest = "sha256:0";
    assert_eq!(
        code(run(
            &mut s,
            "audio-apply",
            json!({"storeRevision": 0, "reviewedSensitivePaths": digest})
        )),
        "no-draft"
    );
    let (store_revision, _) = f.draft(f.config(&f.speakers));
    assert_eq!(
        code(run(
            &mut s,
            "audio-apply",
            json!({"storeRevision": store_revision + 1, "reviewedSensitivePaths": digest})
        )),
        "stale-revision"
    );
    assert_eq!(
        code(run(
            &mut s,
            "audio-apply",
            json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest})
        )),
        "review-required"
    );
    assert_eq!(
        code(run(
            &mut s,
            "audio-apply",
            json!({"storeRevision": store_revision})
        )),
        "malformed-request"
    );
    assert_eq!(
        code(run(&mut s, "audio-stop", json!({"unexpected": 1}))),
        "malformed-request"
    );
    // A fader before anything was reviewed and accepted is refused.
    assert_eq!(
        code(run(
            &mut s,
            "audio-set",
            json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "gain": 0.5}]})
        )),
        "review-required"
    );
    // Nothing was accepted, written or started.
    assert_eq!(f.store.read().unwrap().store_revision, store_revision);
    assert!(f.ops().is_empty());
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["desiredRevision"],
        Value::Null
    );
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "unknown-endpoint"
    );
    assert_eq!(
        code(run(&mut s, "audio-levels", json!({}))),
        "backend-unavailable"
    );

    apply(&f, &mut s, f.config(&f.speakers));
    let store_revision = f.store.read().unwrap().store_revision;
    for (args, expected) in [
        (
            json!({"storeRevision": store_revision}),
            "malformed-request",
        ),
        (
            json!({"storeRevision": store_revision, "sends": [{"source": "music", "mix": "mon"}]}),
            "malformed-request",
        ),
        (
            json!({"storeRevision": store_revision, "outputs": [{"output": "nope", "gain": 0.5}]}),
            "unknown-endpoint",
        ),
        (
            json!({"storeRevision": store_revision, "outputs": [{"output": "speakers", "gain": 2.0}]}),
            "malformed-request",
        ),
    ] {
        assert_eq!(code(run(&mut s, "audio-set", args)), expected);
    }
    assert_eq!(f.store.read().unwrap().store_revision, store_revision);
    // A draft with routing changes needs review and audio-apply, not a fader.
    let mut routed = f.config(&f.speakers);
    routed.sends.pop();
    let (store_revision, _) = f.draft(routed);
    assert_eq!(
        code(run(
            &mut s,
            "audio-set",
            json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "gain": 0.5}]})
        )),
        "review-required"
    );
    assert_eq!(f.store.read().unwrap().store_revision, store_revision);
    assert_eq!(
        code(run(
            &mut s,
            "arm-output",
            json!({"outputId": "call-out", "armed": true})
        )),
        "unknown-endpoint"
    );
}

#[test]
fn consent_and_arming_are_bound_to_id_uid_and_serial() {
    let f = Fixture::new("");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    let serial = SERIALS.lock().unwrap()[&f.mic];

    let granted = run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    assert_eq!(
        granted,
        json!({"sourceId": "mic", "consent": true, "state": "ready"})
    );
    // The reply came after the worker confirmed the link.
    let links = f.last("links");
    assert_eq!(links["captures"][0]["key"], "source:mic");
    assert_eq!(links["captures"][0]["nodeSerial"], serial);
    assert_eq!(links["playbacks"], json!([]));

    let armed = run(
        &mut s,
        "arm-output",
        json!({"outputId": "speakers", "armed": true}),
    )
    .unwrap();
    assert_eq!(
        armed,
        json!({"outputId": "speakers", "armed": true, "state": "ready"})
    );
    assert_eq!(f.last("links")["playbacks"][0]["key"], "output:speakers");
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["micCaptureActive"],
        true
    );
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["endpointCounts"]["ready"], 4);
    let full = run(&mut s, "audio-status", json!({})).unwrap();
    assert_eq!(full["endpoints"][0]["consent"], true);
    assert_eq!(full["endpoints"][3]["armed"], true);

    // Revoking removes the capture link before the reply.
    let revoked = run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": false}),
    )
    .unwrap();
    assert_eq!(revoked["consent"], false);
    assert_eq!(revoked["state"], "needs-consent");
    assert_eq!(f.last("links")["captures"], json!([]));
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["micCaptureActive"],
        false
    );

    // Retargeting the output to another device voids the arming: B is never linked.
    let other = format!("{}-b", f.speakers);
    SERIALS.lock().unwrap().insert(other.clone(), 9999);
    let before = f.ops().len();
    apply(&f, &mut s, f.config(&other));
    // Void before apply: the reduced links set is confirmed before the apply.
    let ops: Vec<_> = f.ops()[before..].iter().map(|o| o["op"].clone()).collect();
    assert_eq!(ops, json!(["links", "apply"]).as_array().unwrap().clone());
    assert_eq!(f.last("links")["playbacks"], json!([]));
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["endpointCounts"]["disarmed"],
        1
    );
    assert!(f.ops().iter().all(|o| !o.to_string().contains("9999")));

    // A replugged mic (new serial) needs fresh consent.
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    SERIALS.lock().unwrap().insert(f.mic.clone(), serial + 1000);
    apply(&f, &mut s, f.config(&other));
    assert_eq!(f.last("links")["captures"], json!([]));
    let full = run(&mut s, "audio-status", json!({})).unwrap();
    assert_eq!(full["endpoints"][0]["state"], "needs-consent");
    assert!(full["endpoints"][0].get("reason").is_none());

    // An absent or ambiguous device cannot be consented. Unconsented, it stays
    // `needs-consent` with the binding problem as the reason.
    SERIALS.lock().unwrap().remove(&f.mic);
    apply(&f, &mut s, f.config(&other));
    let full = run(&mut s, "audio-status", json!({})).unwrap();
    assert_eq!(full["endpoints"][0]["state"], "needs-consent");
    assert_eq!(full["endpoints"][0]["reason"], "missing");
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["audioApplied"],
        true
    );
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "binding-mismatch"
    );
    SERIALS.lock().unwrap().insert(f.mic.clone(), 0);
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "binding-mismatch"
    );
}

#[test]
fn stop_removes_everything_and_clears_consent() {
    let f = Fixture::new("");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    assert_eq!(
        run(&mut s, "audio-stop", json!({})),
        Ok(json!({"stopped": true}))
    );
    assert_eq!(f.ops().last().unwrap()["op"], "stop");
    assert!(s.quiescent());
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["backendAvailable"], false);
    assert_eq!(status["backendReason"], "stopped");
    assert_eq!(status["appliedRevision"], Value::Null);
    assert_eq!(status["audioApplied"], false);
    assert_eq!(status["micCaptureActive"], false);
    // The accepted config stays accepted; audio-set on it does not start the worker.
    let accepted = status["desiredRevision"].as_u64().unwrap();
    let store_revision = f.store.read().unwrap().store_revision;
    let set = run(
        &mut s,
        "audio-set",
        json!({"storeRevision": store_revision, "outputs": [{"output": "speakers", "gain": 0.5, "mute": false}]}),
    )
    .unwrap();
    assert!(set["accepted"].as_u64().unwrap() > accepted);
    assert!(s.quiescent());
    assert_eq!(f.ops().last().unwrap()["op"], "stop");
    // Stopping again is a no-op; a new apply starts without consent.
    assert_eq!(
        run(&mut s, "audio-stop", json!({})),
        Ok(json!({"stopped": true}))
    );
    let before = f.ops().len();
    apply(&f, &mut s, f.config(&f.speakers));
    assert!(f.ops()[before..].iter().all(|o| o["op"] != "links"));
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["endpointCounts"]["needsConsent"],
        1
    );
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["micCaptureActive"],
        false
    );
}

#[test]
fn unconfirmed_stop_kills_the_worker() {
    let f = Fixture::new("ignore-stop");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    let start = Instant::now();
    assert_eq!(
        run(&mut s, "audio-stop", json!({})),
        Ok(json!({"stopped": true}))
    );
    assert!(start.elapsed() >= REMOVAL_DEADLINE);
    assert!(s.quiescent());
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["backendReason"],
        "stopped"
    );
}

#[test]
fn unconfirmed_revoke_kills_the_worker_before_replying() {
    let f = Fixture::new("ignore-links-after=1");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    // The worker no longer answers: the revoke ends it, so no link can survive.
    let revoked = run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": false}),
    )
    .unwrap();
    assert_eq!(revoked["consent"], false);
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["backendAvailable"], false);
    assert_eq!(status["backendReason"], "restarting");
}

#[test]
fn crash_restarts_with_consent_and_arming_cleared() {
    let f = Fixture::new("crash-once-on-links=2");
    let mut s = f.session();
    let revision = apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    // The second links op (arming) crashes the worker.
    assert_eq!(
        code(run(
            &mut s,
            "arm-output",
            json!({"outputId": "speakers", "armed": true})
        )),
        "worker-failed"
    );
    let before_crash = f.ops().len();
    let down = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(down["backendAvailable"], false);
    assert_eq!(down["appliedRevision"], Value::Null);
    assert_eq!(down["backendReason"], "restarting");
    let started = Instant::now();
    let up = settle(&mut s, "restart", applied);
    assert!(started.elapsed() >= Duration::from_millis(900), "backoff");
    assert_eq!(up["appliedRevision"], revision);
    // The restarted worker starts with no real-device links and gets none.
    let after = &f.ops()[before_crash..];
    assert!(after.iter().any(|o| o["op"] == "apply"));
    assert!(after.iter().all(|o| o["op"] != "links"), "{after:?}");
    assert_eq!(up["micCaptureActive"], false);
    assert_eq!(up["endpointCounts"]["needsConsent"], 1);
    assert_eq!(up["endpointCounts"]["disarmed"], 1);
}

#[test]
fn repeated_crashes_end_in_failed() {
    let f = Fixture::new("crash-once-on-apply=1");
    // Remove the once-marker after each crash so every apply crashes.
    let mut s = f.session();
    let (store_revision, _) = f.draft(f.config(&f.speakers));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    run(
        &mut s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    let marker = f.log.with_extension("log.crashed");
    let start = Instant::now();
    loop {
        let _ = fs::remove_file(&marker);
        s.poll();
        if serde_json::to_value(s.availability()).unwrap()["backendReason"] == "failed" {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{}",
            serde_json::to_value(s.availability()).unwrap()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // 1 + 3 restarts, with 1 + 2 + 4 s of backoff between them.
    assert_eq!(f.ops().len(), 4);
    assert!(start.elapsed() >= Duration::from_secs(7));
    assert!(s.quiescent());
}

#[test]
fn fatal_worker_reports_its_reason_without_restarting() {
    let f = Fixture::new("fatal=buggy-libpipewire");
    let mut s = f.session();
    let (store_revision, _) = f.draft(f.config(&f.speakers));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    run(
        &mut s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    let status = settle(&mut s, "fatal", |s| {
        s["backendReason"] == "buggy-libpipewire"
    });
    assert_eq!(status["backendAvailable"], false);
    std::thread::sleep(Duration::from_millis(1200));
    s.poll();
    assert!(s.quiescent(), "a fatal worker is not restarted");
}

#[test]
fn missing_worker_is_backend_unavailable() {
    let f = Fixture::new("");
    let mut s = Session::with_resolver(
        "test",
        Options {
            worker: Some(f.dir.join("absent")),
            store: Some(f.dir.join("store")),
        },
        resolver,
    );
    let (store_revision, _) = f.draft(f.config(&f.speakers));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    assert_eq!(
        code(run(
            &mut s,
            "audio-apply",
            json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest})
        )),
        "backend-unavailable"
    );
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["backendReason"],
        "failed"
    );
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["desiredRevision"],
        Value::Null
    );
}

#[test]
fn control_unsupported_falls_back_to_apply() {
    let f = Fixture::new("control-unsupported");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    let store_revision = f.store.read().unwrap().store_revision;
    let reply = run(
        &mut s,
        "audio-set",
        json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "gain": 0.5, "mute": true}]}),
    )
    .unwrap();
    let revision = reply["accepted"].clone();
    settle(&mut s, "fallback apply", |s| {
        applied(s) && s["appliedRevision"] == revision
    });
    let ops = f.ops();
    assert_eq!(ops[ops.len() - 2]["op"], "control");
    assert_eq!(ops[ops.len() - 1]["op"], "apply");
}

#[test]
fn rejected_apply_is_not_reported_as_applied() {
    let f = Fixture::new("reject-apply");
    let mut s = f.session();
    let (store_revision, _) = f.draft(f.config(&f.speakers));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    run(
        &mut s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    let start = Instant::now();
    while f.ops().is_empty() || start.elapsed() < Duration::from_millis(300) {
        s.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    // The worker runs but never acknowledged a state: not available, not applied,
    // and the rejected revision is not retried in a loop.
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["backendAvailable"], false);
    assert_eq!(status["audioApplied"], false);
    assert_eq!(status["appliedRevision"], Value::Null);
    assert_eq!(status["backendReason"], "starting");
    assert_eq!(f.ops().len(), 1);
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "backend-unavailable"
    );
}

#[test]
fn levels_are_bounded_replies_from_the_worker() {
    let f = Fixture::new("");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    let levels = run(&mut s, "audio-levels", json!({})).unwrap();
    assert_eq!(
        levels,
        json!({"levels": [{"key": "output:call-out", "peak": 0.5, "rms": 0.25}]})
    );
}

#[test]
fn unlinkable_device_and_fought_foreign_link_are_reported() {
    let f =
        Fixture::new("links-fail=output:speakers:unsupported-layout,foreign-link=output:call-out");
    let mut s = f.session();
    apply_until(&f, &mut s, f.config(&f.speakers), |s| {
        s["foreignLinkRemovals"] == 1
    });
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["endpointCounts"]["error"], 1);
    // A silenced output is not "applied" audio.
    assert_eq!(status["audioApplied"], false);
    let armed = run(
        &mut s,
        "arm-output",
        json!({"outputId": "speakers", "armed": true}),
    )
    .unwrap();
    assert_eq!(
        armed,
        json!({"outputId": "speakers", "armed": true, "state": "unsupported-layout"})
    );
    let full = run(&mut s, "audio-status", json!({})).unwrap();
    assert_eq!(full["endpoints"][2]["state"], "error");
    assert_eq!(full["endpoints"][2]["reason"], "foreign-link");
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["endpointCounts"]["unsupportedLayout"],
        1
    );
}

fn apply_next(f: &Fixture, s: &mut Session) -> u64 {
    let mut config = f.config(&f.speakers);
    config.sends.pop();
    let (store_revision, revision) = f.draft(config);
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    run(
        s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    revision
}

#[test]
fn grants_wait_for_the_applied_config() {
    let f = Fixture::new("reject-apply-after=1");
    let mut s = f.session();
    let first = apply(&f, &mut s, f.config(&f.speakers));
    // A newly accepted config that is not acknowledged yet: no grant.
    let revision = apply_next(&f, &mut s);
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "apply-pending"
    );
    // The worker rejects it: appliedRevision stays at what runs, endpoints are
    // `error`, nothing is retried, and grants, arms and faders stay locked.
    let status = settle(&mut s, "rejection", |s| s["endpointCounts"]["error"] != 0);
    assert_eq!(status["appliedRevision"], first);
    assert_ne!(status["appliedRevision"], revision);
    assert_eq!(status["audioApplied"], false);
    let full = run(&mut s, "audio-status", json!({})).unwrap();
    assert_eq!(full["endpoints"][1]["reason"], "engine-rejected");
    assert_eq!(
        code(run(
            &mut s,
            "arm-output",
            json!({"outputId": "speakers", "armed": true})
        )),
        "apply-pending"
    );
    let store_revision = f.store.read().unwrap().store_revision;
    assert_eq!(
        code(run(
            &mut s,
            "audio-set",
            json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "gain": 0.5}]})
        )),
        "apply-pending"
    );
    std::thread::sleep(Duration::from_millis(100));
    s.poll();
    assert_eq!(f.ops().iter().filter(|o| o["op"] == "apply").count(), 2);
    // Revoke and disarm are always allowed.
    assert_eq!(
        run(
            &mut s,
            "arm-output",
            json!({"outputId": "speakers", "armed": false})
        )
        .unwrap()["armed"],
        false
    );
    // Re-applying the config the worker still runs needs no worker op and
    // unlocks grants again.
    let again = apply(&f, &mut s, f.config(&f.speakers));
    let status = settle(&mut s, "recovered", |s| s["audioApplied"] == true);
    assert_eq!(status["appliedRevision"], again);
    assert_eq!(status["endpointCounts"]["error"], 0);
    assert_eq!(f.ops().iter().filter(|o| o["op"] == "apply").count(), 2);
    let granted = run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    assert_eq!(granted["consent"], true, "{granted}");
}

#[test]
fn worker_apply_timeout_kills_and_reapplies_the_accepted_config() {
    let f = Fixture::new("timeout-apply-after=1");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    let revision = apply_next(&f, &mut s);
    // The timeout ends the worker; the restart re-applies the accepted revision
    // without consent, outside the crash budget, and the gate clears.
    let up = settle(&mut s, "restart re-apply", |s| {
        applied(s) && s["appliedRevision"] == revision
    });
    assert_eq!(up["micCaptureActive"], false);
    assert_eq!(up["endpointCounts"]["needsConsent"], 1);
    assert!(s.restarts.is_empty());
    assert_eq!(s.kills.len(), 1);
    let store_revision = f.store.read().unwrap().store_revision;
    assert!(run(
        &mut s,
        "audio-set",
        json!({"storeRevision": store_revision, "mixes": [{"mix": "mon", "gain": 0.5}]})
    )
    .is_ok());
}

#[test]
fn removals_jump_ahead_of_queued_mutations() {
    let f = Fixture::new("");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    // In flight: an arm. Queued: an apply, then a revoke that jumps ahead of it.
    let arm = match s.request(
        "arm-output",
        Some(&json!({"outputId": "speakers", "armed": true})),
    ) {
        Response::Later(t) => t,
        Response::Now(o) => panic!("{o:?}"),
    };
    let mut config = f.config(&f.speakers);
    config.sends.pop();
    let (store_revision, _) = f.draft(config);
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    let queued_apply = match s.request(
        "audio-apply",
        Some(&json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest})),
    ) {
        Response::Later(t) => t,
        Response::Now(o) => panic!("{o:?}"),
    };
    let revoke = match s.request(
        "mic-consent",
        Some(&json!({"sourceId": "mic", "grant": false})),
    ) {
        Response::Later(t) => t,
        Response::Now(o) => panic!("{o:?}"),
    };
    let mut order = Vec::new();
    let start = Instant::now();
    while order.len() < 3 || !s.settled() {
        s.poll();
        for (name, t) in [("arm", arm), ("apply", queued_apply), ("revoke", revoke)] {
            if s.take(t).is_some() {
                order.push(name);
            }
        }
        assert!(start.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(order[0], "arm");
    // The worker saw: the arm's links, the revoke's links, then the apply.
    let ops = f.ops();
    let tail: Vec<_> = ops[ops.len() - 3..].iter().collect();
    assert_eq!(tail[0]["op"], "links");
    assert_eq!(tail[0]["playbacks"][0]["key"], "output:speakers");
    assert_eq!(tail[1]["op"], "links");
    assert_eq!(tail[1]["captures"], json!([]));
    assert_eq!(tail[2]["op"], "apply");
}

#[test]
fn unconfirmed_grant_kills_the_worker_and_is_not_given() {
    let f = Fixture::new("ignore-links-after=0");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    assert_eq!(
        code(run(
            &mut s,
            "mic-consent",
            json!({"sourceId": "mic", "grant": true})
        )),
        "worker-failed"
    );
    let status = serde_json::to_value(s.availability()).unwrap();
    assert_eq!(status["backendReason"], "restarting");
    assert_eq!(status["micCaptureActive"], false);
    // A deliberate kill restarts at once and does not use the crash budget.
    let up = settle(&mut s, "restart", applied);
    assert_eq!(up["endpointCounts"]["needsConsent"], 1);
    assert!(s.restarts.is_empty());
}

#[test]
fn audio_mutations_run_one_at_a_time() {
    let f = Fixture::new("");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    // An arm is resolving/linking; a retargeting apply queued behind it runs only
    // after the arm completed, so the old device's link is voided before the apply.
    let arm = match s.request(
        "arm-output",
        Some(&json!({"outputId": "speakers", "armed": true})),
    ) {
        Response::Later(ticket) => ticket,
        Response::Now(outcome) => panic!("arm answered at once: {outcome:?}"),
    };
    let other = format!("{}-c", f.speakers);
    SERIALS.lock().unwrap().insert(other.clone(), 7777);
    let (store_revision, _) = f.draft(f.config(&other));
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    let queued = match s.request(
        "audio-apply",
        Some(&json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest})),
    ) {
        Response::Later(ticket) => ticket,
        Response::Now(outcome) => panic!("apply was not queued: {outcome:?}"),
    };
    let start = Instant::now();
    let (mut armed, mut accepted) = (None, None);
    while armed.is_none() || accepted.is_none() {
        s.poll();
        if let Some(o) = s.take(arm) {
            assert!(accepted.is_none(), "the apply ran before the arm completed");
            armed = Some(o);
        }
        if let Some(o) = s.take(queued) {
            accepted = Some(o);
        }
        assert!(start.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(armed.unwrap().unwrap()["armed"], true);
    assert!(accepted.unwrap().is_ok());
    let status = settle(&mut s, "retarget applied", |s| {
        applied(s) && s["endpointCounts"]["disarmed"] == 1
    });
    assert_eq!(status["micCaptureActive"], false);
    // The voiding links went out before the retargeting apply.
    let ops = f.ops();
    let last_apply = ops.iter().rposition(|o| o["op"] == "apply").unwrap();
    let last_links = ops.iter().rposition(|o| o["op"] == "links").unwrap();
    assert!(last_links < last_apply);
    assert_eq!(ops[last_links]["playbacks"], json!([]));
    assert!(ops.iter().all(|o| !o.to_string().contains("7777")));
}

#[test]
fn hung_apply_is_killed_after_three_seconds_and_restarted() {
    let f = Fixture::new("hang-apply-after=1");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    let mut config = f.config(&f.speakers);
    config.sends.pop();
    let (store_revision, _) = f.draft(config);
    let digest = sensitive_digest(&f.store.read().unwrap().draft.unwrap());
    run(
        &mut s,
        "audio-apply",
        json!({"storeRevision": store_revision, "reviewedSensitivePaths": digest}),
    )
    .unwrap();
    let start = Instant::now();
    settle(&mut s, "kill", |s| s["backendReason"] == "restarting");
    assert!(start.elapsed() >= OP_DEADLINE - Duration::from_millis(100));
    // Killed deliberately: restarted at once, outside the crash budget.
    assert!(s.restarts.is_empty());
}

#[test]
fn removal_behind_a_hung_op_answers_busy_and_still_runs() {
    let f = Fixture::new("hang-apply-after=1");
    let mut s = f.session();
    apply(&f, &mut s, f.config(&f.speakers));
    run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": true}),
    )
    .unwrap();
    apply_next(&f, &mut s); // in flight, never answered
    let start = Instant::now();
    let busy = run(
        &mut s,
        "mic-consent",
        json!({"sourceId": "mic", "grant": false}),
    )
    .unwrap_err();
    assert_eq!(busy.code, "busy");
    assert!(busy.queued);
    // The hung apply is killed at its 3 s deadline; the capture link dies with the
    // worker and the queued revoke still runs afterwards.
    settle(&mut s, "capture gone", |s| s["micCaptureActive"] == false);
    assert!(
        start.elapsed() < Duration::from_millis(3300),
        "{:?}",
        start.elapsed()
    );
    settle(&mut s, "restarted", applied);
    let start = Instant::now();
    while !s.queue.is_empty() || !s.settled() {
        s.poll();
        assert!(start.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(s.done.is_empty() && s.abandoned.is_empty());
    assert_eq!(
        serde_json::to_value(s.availability()).unwrap()["endpointCounts"]["needsConsent"],
        1
    );
}
