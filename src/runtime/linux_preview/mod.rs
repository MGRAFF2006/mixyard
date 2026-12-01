//! Linux preview 0.1 audio session (docs/linux-preview.md): supervises one
//! `mixyard-pw-worker`, turns the accepted profile draft into worker `apply`/`control`
//! ops and enforces mic consent and output arming. Consent and arming live only in
//! this process's memory; nothing here is persisted.
mod process;
pub mod protocol;
pub mod session;
#[cfg(test)]
mod tests;

use crate::{
    profiles::{self, Edit, Store},
    session_plan::{self, Graph, Link},
    Config, Selector, Target,
};
use process::{Line, Worker};
use protocol::{Message, Ready, Reply};
use serde::Deserialize;
use serde_json::{json, Value};
use session::{Bound, Kind, Resolve};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};

/// Revoke, disarm and stop that the worker does not acknowledge in time end the worker.
const REMOVAL_DEADLINE: Duration = Duration::from_millis(1500);
/// Other waiting IPC requests are answered within the 2 s IPC request budget.
const REQUEST_DEADLINE: Duration = Duration::from_millis(1800);
const RESOLVE_DEADLINE: Duration = Duration::from_millis(1200);
/// The worker answers apply/control within 2 s (or `apply-timeout`); silence beyond this is a hang.
const OP_DEADLINE: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS: usize = 3;
const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_LEVELS: usize = 4096;

/// Trusted launch configuration from the `mixyard-runtime serve` command line.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Absolute worker executable; default `mixyard-pw-worker` next to the runtime.
    pub worker: Option<PathBuf>,
    /// Profile store directory; default `profiles::default_directory()`.
    pub store: Option<PathBuf>,
}

pub type Resolver = fn(Vec<(Kind, String)>) -> Result<Box<dyn Resolve>, &'static str>;

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub store_revision: Option<u64>,
}
fn fail(code: &'static str, message: impl Into<String>) -> Error {
    Error {
        code,
        message: message.into(),
        store_revision: None,
    }
}
pub type Outcome = Result<Value, Error>;

pub enum Response {
    Now(Outcome),
    /// Answer later via `Session::take`, always within the 2 s IPC budget.
    Later(u64),
}

/// A consent grant or an arming, bound to (config id, device UID, resolved serial).
#[derive(Clone, Debug, PartialEq)]
struct Grant {
    uid: String,
    link: Link,
}

struct Sent {
    config: Config,
    captures: BTreeMap<String, Link>,
    playbacks: BTreeMap<String, Link>,
    rate: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OpKind {
    Apply,
    Control,
    Levels,
    Stop,
}

struct Op {
    id: u64,
    kind: OpKind,
    seq: u64,
    sent_at: Instant,
    state: Option<Sent>,
}

struct Running {
    worker: Worker,
    ready: Option<Ready>,
    rate: u32,
    restarted: bool,
    next_id: u64,
    inflight: Option<Op>,
    /// The state the worker acknowledged last.
    acked: Option<Sent>,
    /// `Session::seq` of the last state op sent (successfully or not).
    sent_seq: u64,
    control_supported: bool,
    generation: u64,
    stop_sent: Option<Instant>,
    healthy_since: Option<Instant>,
}

enum After {
    Consent(String),
    Arm(String),
}

enum Wait {
    /// A consent grant or an arming waiting for a resolution started after `since`.
    Resolve {
        since: Instant,
        then: After,
    },
    /// Until the worker acknowledged a state with `seq` or later.
    Seq {
        seq: u64,
        removal: bool,
        then: After,
    },
    Stop,
    Levels,
}

struct Waiter {
    ticket: u64,
    deadline: Instant,
    wait: Wait,
}

struct Resolving {
    job: Box<dyn Resolve>,
    keys: Vec<String>,
    started: Instant,
}

pub struct Session {
    instance: String,
    options: Options,
    resolver: Resolver,
    worker: Option<Running>,
    /// Why no worker is running (ignored while one runs).
    reason: &'static str,
    restarts: VecDeque<Instant>,
    restart_at: Option<Instant>,
    desired: Option<Config>,
    applied: Option<u64>,
    consent: BTreeMap<String, Grant>,
    armed: BTreeMap<String, Grant>,
    bindings: BTreeMap<String, Bound>,
    overrides: BTreeMap<String, String>,
    resolving: Option<Resolving>,
    resolve_wanted: bool,
    /// Increments whenever the desired state, consent or arming changes.
    seq: u64,
    waiters: Vec<Waiter>,
    done: BTreeMap<u64, Outcome>,
    next_ticket: u64,
    xruns: u64,
    foreign_links: u64,
}

const STATES: [&str; 7] = [
    "ready",
    "missing",
    "needs-consent",
    "disarmed",
    "binding-mismatch",
    "ambiguous",
    "error",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplyArgs {
    store_revision: u64,
    reviewed_sensitive_paths: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSend {
    source: String,
    mix: String,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    mute: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetMix {
    mix: String,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    mute: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetOutput {
    output: String,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    mute: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetArgs {
    store_revision: u64,
    #[serde(default)]
    sends: Vec<SetSend>,
    #[serde(default)]
    mixes: Vec<SetMix>,
    #[serde(default)]
    outputs: Vec<SetOutput>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConsentArgs {
    source_id: String,
    grant: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ArmArgs {
    output_id: String,
    armed: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn args<T: for<'de> Deserialize<'de>>(args: Option<&Value>) -> Result<T, Error> {
    serde_json::from_value(args.cloned().unwrap_or_else(|| json!({})))
        .map_err(|e| fail("malformed-request", format!("invalid args: {e}")))
}

/// Same formula as preview's `sensitivePathsDigest`.
pub fn sensitive_digest(config: &Config) -> String {
    use sha2::{Digest, Sha256};
    let paths = profiles::sensitive_paths(config);
    let bytes = serde_json::to_vec(&paths).expect("sensitive paths serialize");
    let hash = Sha256::digest(bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

fn mic_uid(config: &Config, source: &str) -> Option<String> {
    config.sources.iter().find(|s| s.id == source).and_then(|s| match &s.selector {
        Selector::Mic { device_uid } => Some(device_uid.clone()),
        _ => None,
    })
}
fn device_uid(config: &Config, output: &str) -> Option<String> {
    config.outputs.iter().find(|o| o.id == output).and_then(|o| match &o.target {
        Target::Device { device_uid } => Some(device_uid.clone()),
        _ => None,
    })
}

impl Session {
    pub fn new(instance: &str, options: Options) -> Self {
        Self::with_resolver(instance, options, session::start_resolve)
    }

    pub fn with_resolver(instance: &str, options: Options, resolver: Resolver) -> Self {
        Self {
            instance: instance.into(),
            options,
            resolver,
            worker: None,
            reason: "idle",
            restarts: VecDeque::new(),
            restart_at: None,
            desired: None,
            applied: None,
            consent: BTreeMap::new(),
            armed: BTreeMap::new(),
            bindings: BTreeMap::new(),
            overrides: BTreeMap::new(),
            resolving: None,
            resolve_wanted: false,
            seq: 1,
            waiters: Vec::new(),
            done: BTreeMap::new(),
            next_ticket: 1,
            xruns: 0,
            foreign_links: 0,
        }
    }

    // ---- status -------------------------------------------------------------------

    fn available(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.ready.is_some() && w.stop_sent.is_none())
            && self.applied.is_some()
    }

    fn reason(&self) -> Option<&'static str> {
        if self.available() {
            return None;
        }
        Some(match &self.worker {
            Some(w) if w.stop_sent.is_some() => "stopped",
            Some(w) if w.restarted => "restarting",
            Some(_) => "starting",
            None => self.reason,
        })
    }

    fn endpoints(&self) -> Vec<Value> {
        let Some(config) = self.desired.as_ref().filter(|_| self.available()) else {
            return vec![];
        };
        let state = |key: &str, granted: bool, silent: &'static str| -> &str {
            match self.bindings.get(key) {
                None | Some(Bound::Missing) => "missing",
                Some(Bound::Ambiguous) => "ambiguous",
                Some(Bound::Ready { .. }) if !granted => silent,
                Some(Bound::Ready { .. }) => self.overrides.get(key).map_or("ready", |s| s),
            }
        };
        let mut endpoints = Vec::new();
        for source in &config.sources {
            let key = format!("source:{}", source.id);
            endpoints.push(match &source.selector {
                Selector::Mic { .. } => {
                    let grant = self.consent.get(&source.id);
                    json!({"key": key, "state": state(&key, grant.is_some(), "needs-consent"),
                        "consent": grant.is_some(), "nodeSerial": grant.map(|g| g.link.node_serial)})
                }
                _ => json!({"key": key, "state": self.overrides.get(&key).map_or("ready", |s| s)}),
            });
        }
        for output in &config.outputs {
            let key = format!("output:{}", output.id);
            endpoints.push(match &output.target {
                Target::Device { .. } => {
                    let grant = self.armed.get(&output.id);
                    json!({"key": key, "state": state(&key, grant.is_some(), "disarmed"),
                        "armed": grant.is_some(), "nodeSerial": grant.map(|g| g.link.node_serial)})
                }
                _ => json!({"key": key, "state": self.overrides.get(&key).map_or("ready", |s| s)}),
            });
        }
        endpoints
    }

    /// The `status`/events availability object (8 KiB frame).
    pub fn availability(&self) -> Value {
        let available = self.available();
        let applied = self.applied.filter(|_| available);
        let desired = self.desired.as_ref().map(|c| c.revision);
        let mut counts = BTreeMap::new();
        for state in STATES {
            counts.insert(state, 0u64);
        }
        for endpoint in self.endpoints() {
            *counts
                .get_mut(endpoint["state"].as_str().unwrap_or("error"))
                .unwrap_or(&mut 0) += 1;
        }
        json!({"daemonReachable": true, "backendAvailable": available,
            "backend": "pipewire-session", "backendReason": self.reason(),
            "audioRevision": applied, "desiredRevision": desired, "appliedRevision": applied,
            "audioApplied": available && applied.is_some() && applied == desired,
            "nativeAudioProof": "unverified",
            "capabilities": {"apply": true, "mute": true, "nativeActionDispatch": false},
            "endpointCounts": {"ready": counts["ready"], "missing": counts["missing"],
                "needsConsent": counts["needs-consent"], "disarmed": counts["disarmed"],
                "bindingMismatch": counts["binding-mismatch"], "ambiguous": counts["ambiguous"],
                "error": counts["error"]}})
    }

    fn audio_status(&self) -> Value {
        let graph = self
            .worker
            .as_ref()
            .and_then(|w| w.ready.as_ref().map(|r| (r, w.rate)))
            .map(|(r, rate)| {
                json!({"rate": rate, "quantum": r.quantum, "quantumLimit": r.quantum_limit,
                    "libpipewire": r.libpipewire, "server": r.server})
            });
        json!({"availability": self.availability(), "graph": graph,
            "endpoints": self.endpoints(), "xruns": self.xruns, "foreignLinks": self.foreign_links})
    }

    // ---- requests -----------------------------------------------------------------

    /// True for commands whose reply may exceed the 8 KiB frame (bounded at 1 MiB).
    pub fn large_reply(command: &str) -> bool {
        matches!(command, "audio-status" | "audio-levels")
    }

    pub fn request(&mut self, command: &str, raw: Option<&Value>) -> Response {
        let now = Instant::now();
        let result = match command {
            "audio-apply" => args(raw).and_then(|a| self.apply(a)),
            "audio-set" => args(raw).and_then(|a| self.set(a)),
            "audio-stop" => args::<NoArgs>(raw).map(|_| self.stop(now)),
            "audio-status" => args::<NoArgs>(raw).map(|_| Some(self.audio_status())),
            "audio-levels" => args::<NoArgs>(raw).and_then(|_| self.levels(now)),
            "mic-consent" => args(raw).and_then(|a| self.mic_consent(a, now)),
            "arm-output" => args(raw).and_then(|a| self.arm_output(a, now)),
            _ => Err(fail("unsupported-command", "not an audio command")),
        };
        match result {
            Ok(Some(value)) => Response::Now(Ok(value)),
            Ok(None) => Response::Later(self.next_ticket - 1),
            Err(e) => Response::Now(Err(e)),
        }
    }

    pub fn take(&mut self, ticket: u64) -> Option<Outcome> {
        self.done.remove(&ticket)
    }

    fn wait(&mut self, deadline: Instant, wait: Wait) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.waiters.push(Waiter {
            ticket,
            deadline,
            wait,
        });
        ticket
    }

    fn store(&self) -> Result<Store, Error> {
        let directory = match &self.options.store {
            Some(path) => path.clone(),
            None => profiles::default_directory()
                .map_err(|e| fail("store-unavailable", e.message.clone()))?,
        };
        Store::new(directory).map_err(|e| fail("store-unavailable", e.message.clone()))
    }

    fn read_draft(&self, store_revision: u64) -> Result<(Store, Config), Error> {
        let store = self.store()?;
        let snapshot = store
            .read_bounded(MAX_STORE_BYTES)
            .map_err(|e| fail("store-unavailable", e.message.clone()))?;
        if snapshot.store_revision != store_revision {
            return Err(Error {
                code: "stale-revision",
                message: format!(
                    "expected store revision {store_revision}, current is {}; reread and review",
                    snapshot.store_revision
                ),
                store_revision: Some(snapshot.store_revision),
            });
        }
        let draft = snapshot
            .draft
            .ok_or_else(|| fail("no-draft", "the profile store has no current draft"))?;
        Ok((store, draft))
    }

    fn apply(&mut self, args: ApplyArgs) -> Result<Option<Value>, Error> {
        let (_, draft) = self.read_draft(args.store_revision)?;
        if sensitive_digest(&draft) != args.reviewed_sensitive_paths {
            return Err(fail(
                "review-required",
                "reviewedSensitivePaths does not match the draft's sensitivePaths; preview and review again",
            ));
        }
        if self.worker.is_none() && self.restart_at.is_none() {
            // An explicit apply also retries after `failed`.
            self.restarts.clear();
            self.spawn(false)
                .map_err(|e| fail("backend-unavailable", e))?;
        }
        let revision = draft.revision;
        self.accept(draft);
        Ok(Some(json!({"accepted": revision})))
    }

    /// Make `config` the desired state; void consent and arming whose tuple changed.
    fn accept(&mut self, config: Config) {
        self.consent
            .retain(|id, grant| mic_uid(&config, id).as_ref() == Some(&grant.uid));
        self.armed
            .retain(|id, grant| device_uid(&config, id).as_ref() == Some(&grant.uid));
        self.desired = Some(config);
        self.seq += 1;
        self.resolve_wanted = true;
    }

    fn set(&mut self, args: SetArgs) -> Result<Option<Value>, Error> {
        if args.sends.is_empty() && args.mixes.is_empty() && args.outputs.is_empty() {
            return Err(fail("malformed-request", "audio-set needs at least one entry"));
        }
        let (store, draft) = self.read_draft(args.store_revision)?;
        let mut next = draft.clone();
        let unknown = |what: String| fail("unknown-endpoint", format!("no {what} in the draft"));
        let none = |gain: Option<f64>, mute: Option<bool>| gain.is_none() && mute.is_none();
        for set in &args.sends {
            if none(set.gain, set.mute) {
                return Err(fail("malformed-request", "each entry needs gain or mute"));
            }
            let send = next
                .sends
                .iter_mut()
                .find(|s| s.source == set.source && s.mix == set.mix)
                .ok_or_else(|| unknown(format!("send {} -> {}", set.source, set.mix)))?;
            send.gain = set.gain.unwrap_or(send.gain);
            send.mute = set.mute.unwrap_or(send.mute);
        }
        for set in &args.mixes {
            if none(set.gain, set.mute) {
                return Err(fail("malformed-request", "each entry needs gain or mute"));
            }
            let mix = next
                .mixes
                .iter_mut()
                .find(|m| m.id == set.mix)
                .ok_or_else(|| unknown(format!("mix {}", set.mix)))?;
            mix.master.gain = set.gain.unwrap_or(mix.master.gain);
            mix.master.mute = set.mute.unwrap_or(mix.master.mute);
        }
        for set in &args.outputs {
            if none(set.gain, set.mute) {
                return Err(fail("malformed-request", "each entry needs gain or mute"));
            }
            let output = next
                .outputs
                .iter_mut()
                .find(|o| o.id == set.output)
                .ok_or_else(|| unknown(format!("output {}", set.output)))?;
            output.gain = set.gain.unwrap_or(output.gain);
            output.mute = set.mute.unwrap_or(output.mute);
        }
        next.validate()
            .map_err(|e| fail("malformed-request", e))?;
        let snapshot = store
            .edit(args.store_revision, Edit::Draft(next))
            .map_err(|e| match e.code.as_str() {
                "store-conflict" => Error {
                    code: "stale-revision",
                    message: e.message.clone(),
                    store_revision: store.read().ok().map(|s| s.store_revision),
                },
                _ => fail("store-unavailable", e.message.clone()),
            })?;
        let written = snapshot.draft.expect("a draft was just written");
        // Only a draft that is the accepted one may follow live: never apply unreviewed edits.
        let follows = self.desired.as_ref().map(|c| c.revision) == Some(draft.revision)
            && self.worker.is_some();
        let accepted = follows.then_some(written.revision);
        if follows {
            self.accept(written);
        }
        Ok(Some(
            json!({"storeRevision": snapshot.store_revision, "accepted": accepted}),
        ))
    }

    fn stop(&mut self, now: Instant) -> Option<Value> {
        self.desired = None;
        self.applied = None;
        self.consent.clear();
        self.armed.clear();
        self.overrides.clear();
        self.bindings.clear();
        self.resolving = None;
        self.resolve_wanted = false;
        self.restart_at = None;
        self.restarts.clear();
        self.seq += 1;
        self.reason = "stopped";
        let Some(running) = &mut self.worker else {
            return Some(json!({"stopped": true}));
        };
        if running.ready.is_none() {
            // Not connected yet: nothing owned exists beyond its own connection.
            self.worker = None;
            self.fail_waiters();
            return Some(json!({"stopped": true}));
        }
        if running.stop_sent.is_none() {
            let id = running.next_id;
            running.next_id += 1;
            running.worker.send(&json!({"op": "stop", "id": id}));
            running.stop_sent = Some(now);
            running.inflight = Some(Op {
                id,
                kind: OpKind::Stop,
                seq: self.seq,
                sent_at: now,
                state: None,
            });
        }
        self.wait(now + REMOVAL_DEADLINE, Wait::Stop);
        None
    }

    /// Runtime shutdown: stop audio first (no reply needed).
    pub fn shutdown(&mut self) {
        let _ = self.stop(Instant::now());
        self.waiters.retain(|w| !matches!(w.wait, Wait::Stop));
    }

    /// True when no worker remains (shutdown may finish).
    pub fn quiescent(&self) -> bool {
        self.worker.is_none()
    }

    fn levels(&mut self, now: Instant) -> Result<Option<Value>, Error> {
        if !self.available() {
            return Err(fail("backend-unavailable", "audio is not running"));
        }
        self.wait(now + REQUEST_DEADLINE, Wait::Levels);
        Ok(None)
    }

    fn mic_consent(&mut self, args: ConsentArgs, now: Instant) -> Result<Option<Value>, Error> {
        let config = self.desired.as_ref();
        if config.and_then(|c| mic_uid(c, &args.source_id)).is_none() {
            return Err(fail(
                "unknown-endpoint",
                format!("{} is not a mic source of the accepted config", args.source_id),
            ));
        }
        if !args.grant {
            let had = self.consent.remove(&args.source_id).is_some();
            return Ok(self.after_removal(had, After::Consent(args.source_id), now));
        }
        if !self.available() {
            return Err(fail("backend-unavailable", "audio is not running"));
        }
        self.resolve_wanted = true;
        self.wait(
            now + REQUEST_DEADLINE,
            Wait::Resolve {
                since: now,
                then: After::Consent(args.source_id),
            },
        );
        Ok(None)
    }

    fn arm_output(&mut self, args: ArmArgs, now: Instant) -> Result<Option<Value>, Error> {
        let config = self.desired.as_ref();
        if config.and_then(|c| device_uid(c, &args.output_id)).is_none() {
            return Err(fail(
                "unknown-endpoint",
                format!("{} is not a device output of the accepted config", args.output_id),
            ));
        }
        if !args.armed {
            let had = self.armed.remove(&args.output_id).is_some();
            return Ok(self.after_removal(had, After::Arm(args.output_id), now));
        }
        if !self.available() {
            return Err(fail("backend-unavailable", "audio is not running"));
        }
        self.resolve_wanted = true;
        self.wait(
            now + REQUEST_DEADLINE,
            Wait::Resolve {
                since: now,
                then: After::Arm(args.output_id),
            },
        );
        Ok(None)
    }

    /// Reply after the worker removed the link, or immediately if none can exist.
    fn after_removal(&mut self, had: bool, then: After, now: Instant) -> Option<Value> {
        if !had || !self.worker.as_ref().is_some_and(|w| w.ready.is_some()) {
            return Some(self.grant_reply(&then));
        }
        self.seq += 1;
        let seq = self.seq;
        self.wait(
            now + REMOVAL_DEADLINE,
            Wait::Seq {
                seq,
                removal: true,
                then,
            },
        );
        None
    }

    fn grant_reply(&self, then: &After) -> Value {
        let endpoints = self.endpoints();
        let state = |key: String| {
            endpoints
                .iter()
                .find(|e| e["key"] == key)
                .map_or(json!("missing"), |e| e["state"].clone())
        };
        match then {
            After::Consent(id) => json!({"sourceId": id, "consent": self.consent.contains_key(id),
                "state": state(format!("source:{id}"))}),
            After::Arm(id) => json!({"outputId": id, "armed": self.armed.contains_key(id),
                "state": state(format!("output:{id}"))}),
        }
    }

    // ---- worker lifecycle ---------------------------------------------------------

    fn worker_path(&self) -> Result<PathBuf, String> {
        match &self.options.worker {
            Some(path) => Ok(path.clone()),
            None => std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("mixyard-pw-worker")))
                .ok_or_else(|| "cannot locate mixyard-pw-worker next to the runtime".into()),
        }
    }

    fn spawn(&mut self, restarted: bool) -> Result<(), String> {
        let path = self.worker_path()?;
        match Worker::spawn(&path, &self.instance) {
            Ok(worker) => {
                self.worker = Some(Running {
                    worker,
                    ready: None,
                    rate: 0,
                    restarted,
                    next_id: 1,
                    inflight: None,
                    acked: None,
                    sent_seq: 0,
                    control_supported: true,
                    generation: 0,
                    stop_sent: None,
                    healthy_since: None,
                });
                Ok(())
            }
            Err(e) => {
                self.reason = "failed";
                Err(format!("cannot start {}: {e}", path.display()))
            }
        }
    }

    /// The worker ended without a requested stop, broke the protocol or hung.
    fn crashed(&mut self, now: Instant, why: &str, fatal: Option<&str>) {
        eprintln!("mixyard-runtime: audio worker failed: {why}");
        let stopping = self.worker.as_ref().is_some_and(|w| w.stop_sent.is_some());
        if let Some(mut running) = self.worker.take() {
            running.worker.kill();
        }
        self.applied = None;
        self.consent.clear();
        self.armed.clear();
        self.overrides.clear();
        self.seq += 1;
        self.fail_waiters();
        if stopping || self.desired.is_none() {
            self.reason = "stopped";
            return;
        }
        if let Some(code) = fatal {
            self.reason = match code {
                "buggy-libpipewire" => "buggy-libpipewire",
                "no-session" => "no-session",
                _ => "failed",
            };
            return;
        }
        while self
            .restarts
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            self.restarts.pop_front();
        }
        if self.restarts.len() >= MAX_RESTARTS {
            self.reason = "failed";
            return;
        }
        let delay = Duration::from_secs(1 << self.restarts.len());
        self.restarts.push_back(now);
        self.restart_at = Some(now + delay);
        self.reason = "restarting";
    }

    /// Answer every waiter after the worker is gone. Removals succeeded with it.
    fn fail_waiters(&mut self) {
        for waiter in std::mem::take(&mut self.waiters) {
            let outcome = match waiter.wait {
                Wait::Stop => Ok(json!({"stopped": true})),
                Wait::Seq {
                    removal: true,
                    then,
                    ..
                } => Ok(self.grant_reply(&then)),
                _ => Err(fail("worker-failed", "the audio worker stopped")),
            };
            self.done.insert(waiter.ticket, outcome);
        }
    }

    pub fn poll(&mut self) {
        let now = Instant::now();
        if self.restart_at.is_some_and(|t| now >= t) {
            self.restart_at = None;
            if self.desired.is_some() {
                if let Err(e) = self.spawn(true) {
                    eprintln!("mixyard-runtime: {e}");
                }
            }
        }
        self.read_worker(now);
        self.poll_resolve(now);
        self.send_next(now);
        self.expire(now);
    }

    fn read_worker(&mut self, now: Instant) {
        loop {
            let Some(running) = &mut self.worker else {
                return;
            };
            let line = match running.worker.next_line() {
                Some(line) => line,
                // Read what it wrote before exiting (a fatal reason, a stop reply).
                None if running.worker.exited().is_some() => running.worker.last_line(),
                None => {
                    if running
                    .inflight
                    .as_ref()
                    .is_some_and(|op| now.duration_since(op.sent_at) > OP_DEADLINE)
                {
                        self.crashed(now, "no reply within 5 s", None);
                    }
                    return;
                }
            };
            let message = match line {
                Line::Data(bytes) => protocol::parse(&bytes),
                Line::Closed(why) => {
                    let why = why.to_string();
                    if running.stop_sent.is_some() {
                        self.stopped();
                    } else {
                        self.crashed(now, &why, None);
                    }
                    return;
                }
            };
            match message {
                Ok(message) => self.handle(now, message),
                Err(e) => {
                    self.crashed(now, &format!("protocol violation: {e}"), None);
                    return;
                }
            }
        }
    }

    /// The worker exited after an explicit stop.
    fn stopped(&mut self) {
        if let Some(mut running) = self.worker.take() {
            running.worker.kill();
        }
        self.applied = None;
        self.reason = "stopped";
        self.fail_waiters();
    }

    fn handle(&mut self, now: Instant, message: Message) {
        let running = self.worker.as_mut().expect("worker present");
        match message {
            Message::Ready(ready) => {
                if ready.protocol != protocol::PROTOCOL || running.ready.is_some() {
                    return self.crashed(now, "unexpected ready event", Some("failed"));
                }
                running.rate = ready.rate;
                running.ready = Some(ready);
                running.healthy_since = Some(now);
            }
            Message::Fatal { code, message } => {
                return self.crashed(now, &format!("{code}: {message}"), Some(&code));
            }
            Message::Rate { rate } => {
                // Re-apply at the new graph rate.
                running.rate = rate;
            }
            Message::Xruns { count } => self.xruns = count,
            Message::ForeignLink(detail) => {
                eprintln!("mixyard-runtime: worker removed a foreign link: {detail}");
                self.foreign_links += 1;
            }
            Message::Endpoint { key, state } => {
                if !STATES.contains(&state.as_str()) {
                    return self.crashed(now, "unknown endpoint state", None);
                }
                self.overrides.insert(key, state);
                self.resolve_wanted = true;
            }
            Message::Reply { id, reply } => {
                let Some(op) = running.inflight.take().filter(|op| op.id == id) else {
                    return self.crashed(now, "reply without a matching request", None);
                };
                self.finish(now, op, reply);
            }
        }
    }

    fn finish(&mut self, now: Instant, op: Op, reply: Reply) {
        let running = self.worker.as_mut().expect("worker present");
        match (op.kind, reply) {
            (OpKind::Apply | OpKind::Control, Reply::Applied { revision }) => {
                running.acked = op.state;
                self.applied = Some(revision);
                let seq = op.seq;
                for waiter in std::mem::take(&mut self.waiters) {
                    match waiter.wait {
                        Wait::Seq { seq: s, then, .. } if s <= seq => {
                            let reply = self.grant_reply(&then);
                            self.done.insert(waiter.ticket, Ok(reply));
                        }
                        wait => self.waiters.push(Waiter { wait, ..waiter }),
                    }
                }
            }
            (OpKind::Control, Reply::Failed { code, .. }) if code == "unsupported" => {
                // Until the engine's live control lands, a full apply carries gains.
                running.control_supported = false;
                running.sent_seq = 0;
            }
            (OpKind::Apply | OpKind::Control, Reply::Failed { code, message }) => {
                if code == "apply-timeout" {
                    return self.crashed(now, "apply-timeout", None);
                }
                eprintln!("mixyard-runtime: worker rejected {:?}: {code}: {message}", op.kind);
                // Fail closed: a removal the worker could not confirm ends the worker.
                if self.waiters.iter().any(|w| {
                    matches!(w.wait, Wait::Seq { seq, removal: true, .. } if seq <= op.seq)
                }) {
                    return self.crashed(now, "a removal was not confirmed", None);
                }
                for waiter in std::mem::take(&mut self.waiters) {
                    match waiter.wait {
                        Wait::Seq { seq, then, .. } if seq <= op.seq => {
                            // Withdraw the grant that could not be linked.
                            match then {
                                After::Consent(id) => self.consent.remove(&id),
                                After::Arm(id) => self.armed.remove(&id),
                            };
                            self.seq += 1;
                            self.done.insert(
                                waiter.ticket,
                                Err(fail("worker-failed", format!("{code}: {message}"))),
                            );
                        }
                        wait => self.waiters.push(Waiter { wait, ..waiter }),
                    }
                }
            }
            (OpKind::Levels, Reply::Levels(mut levels)) => {
                levels.truncate(MAX_LEVELS);
                let levels: Vec<_> = levels
                    .into_iter()
                    .map(|l| json!({"key": l.key, "peak": l.peak, "rms": l.rms}))
                    .collect();
                self.answer_levels(Ok(json!({ "levels": levels })));
            }
            (OpKind::Levels, Reply::Failed { code, message }) => {
                self.answer_levels(Err(fail("worker-failed", format!("{code}: {message}"))));
            }
            (OpKind::Stop, _) => {
                // Owned objects are gone; the worker exits next.
            }
            (kind, reply) => {
                self.crashed(now, &format!("unexpected reply {reply:?} to {kind:?}"), None);
            }
        }
    }

    fn answer_levels(&mut self, outcome: Outcome) {
        for waiter in std::mem::take(&mut self.waiters) {
            if matches!(waiter.wait, Wait::Levels) {
                self.done.insert(waiter.ticket, outcome.clone());
            } else {
                self.waiters.push(waiter);
            }
        }
    }

    fn poll_resolve(&mut self, now: Instant) {
        if self.resolving.is_none() {
            if !self.resolve_wanted {
                return;
            }
            self.resolve_wanted = false;
            let Some(config) = &self.desired else {
                return;
            };
            let mut keys = Vec::new();
            let mut wants = Vec::new();
            for source in &config.sources {
                if let Selector::Mic { device_uid } = &source.selector {
                    keys.push(format!("source:{}", source.id));
                    wants.push((Kind::Capture, device_uid.clone()));
                }
            }
            for output in &config.outputs {
                if let Target::Device { device_uid } = &output.target {
                    keys.push(format!("output:{}", output.id));
                    wants.push((Kind::Playback, device_uid.clone()));
                }
            }
            match (self.resolver)(wants) {
                Ok(job) => {
                    self.resolving = Some(Resolving {
                        job,
                        keys,
                        started: now,
                    })
                }
                Err(e) => return self.resolved(now, now, keys, Err(e)),
            }
        }
        let resolving = self.resolving.as_mut().expect("resolution present");
        let result = if now.duration_since(resolving.started) > RESOLVE_DEADLINE {
            Err("device resolution exceeded 1200 ms")
        } else {
            match resolving.job.poll() {
                Ok(None) => return,
                Ok(Some(bound)) if bound.len() == resolving.keys.len() => Ok(bound),
                Ok(Some(_)) => Err("resolver returned a different number of results"),
                Err(e) => Err(e),
            }
        };
        let resolving = self.resolving.take().expect("resolution present");
        self.resolved(now, resolving.started, resolving.keys, result);
    }

    fn resolved(
        &mut self,
        now: Instant,
        started: Instant,
        keys: Vec<String>,
        result: Result<Vec<Bound>, &'static str>,
    ) {
        if let Err(e) = result {
            eprintln!("mixyard-runtime: device resolution failed: {e}");
        }
        // A failed resolution binds nothing: fail closed.
        let bound = result.unwrap_or_else(|_| vec![Bound::Missing; keys.len()]);
        self.bindings = keys.into_iter().zip(bound).collect();
        // Void every grant whose serial (or node) no longer matches.
        let bindings = &self.bindings;
        let valid = |key: String, grant: &Grant| {
            matches!(bindings.get(&key), Some(Bound::Ready { node_serial, node_name })
                if *node_serial == grant.link.node_serial && *node_name == grant.link.node_name)
        };
        let before = self.consent.len() + self.armed.len();
        self.consent
            .retain(|id, grant| valid(format!("source:{id}"), grant));
        self.armed
            .retain(|id, grant| valid(format!("output:{id}"), grant));
        if self.consent.len() + self.armed.len() != before {
            self.seq += 1;
        }
        for waiter in std::mem::take(&mut self.waiters) {
            let Wait::Resolve { since, then } = waiter.wait else {
                self.waiters.push(waiter);
                continue;
            };
            if since > started {
                // Needs a resolution that started after the request.
                self.resolve_wanted = true;
                self.waiters.push(Waiter {
                    wait: Wait::Resolve { since, then },
                    ..waiter
                });
                continue;
            }
            let (key, uid) = match (&then, &self.desired) {
                (After::Consent(id), Some(c)) => (format!("source:{id}"), mic_uid(c, id)),
                (After::Arm(id), Some(c)) => (format!("output:{id}"), device_uid(c, id)),
                _ => (String::new(), None),
            };
            let outcome = match (self.bindings.get(&key), uid) {
                (Some(Bound::Ready { node_serial, node_name }), Some(uid))
                    if self.available() =>
                {
                    let grant = Grant {
                        uid,
                        link: Link {
                            node_serial: *node_serial,
                            node_name: node_name.clone(),
                        },
                    };
                    match &then {
                        After::Consent(id) => self.consent.insert(id.clone(), grant),
                        After::Arm(id) => self.armed.insert(id.clone(), grant),
                    };
                    self.seq += 1;
                    let seq = self.seq;
                    self.waiters.push(Waiter {
                        ticket: waiter.ticket,
                        deadline: waiter.deadline,
                        wait: Wait::Seq {
                            seq,
                            removal: false,
                            then,
                        },
                    });
                    continue;
                }
                (_, None) => Err(fail("unknown-endpoint", "the endpoint left the accepted config")),
                (Some(Bound::Ambiguous), _) => Err(fail(
                    "binding-mismatch",
                    "two devices match this deviceUid; disconnect one",
                )),
                (Some(Bound::Ready { .. }), _) => {
                    Err(fail("backend-unavailable", "audio is not running"))
                }
                _ => Err(fail("binding-mismatch", "the device is not present")),
            };
            self.done.insert(waiter.ticket, outcome);
        }
        let _ = now;
    }

    fn send_next(&mut self, now: Instant) {
        let seq = self.seq;
        let Some(running) = &mut self.worker else {
            return;
        };
        if running.ready.is_none() || running.inflight.is_some() || running.stop_sent.is_some() {
            return;
        }
        if running
            .healthy_since
            .is_some_and(|t| now.duration_since(t) > RESTART_WINDOW)
        {
            self.restarts.clear();
        }
        let Some(config) = &self.desired else {
            return;
        };
        let rate_changed = running.acked.as_ref().is_some_and(|a| a.rate != running.rate);
        if (running.sent_seq != seq || rate_changed) && self.resolving.is_none() {
            let link = |grants: &BTreeMap<String, Grant>| {
                grants
                    .iter()
                    .map(|(id, g)| (id.clone(), g.link.clone()))
                    .collect::<BTreeMap<_, _>>()
            };
            let state = Sent {
                config: config.clone(),
                captures: link(&self.consent),
                playbacks: link(&self.armed),
                rate: running.rate,
            };
            let id = running.next_id;
            running.next_id += 1;
            let control = running
                .acked
                .as_ref()
                .filter(|a| {
                    running.control_supported
                        && a.rate == state.rate
                        && a.captures == state.captures
                        && a.playbacks == state.playbacks
                })
                .and_then(|a| session_plan::control_delta(&a.config, config));
            let (kind, line) = match control {
                Some(control)
                    if control.sends.is_empty()
                        && control.mixes.is_empty()
                        && control.outputs.is_empty() =>
                {
                    // Nothing audible changed (the engine rejects an empty batch): the state
                    // the worker acknowledged already equals this revision.
                    running.sent_seq = seq;
                    running.acked = Some(state);
                    self.applied = Some(config.revision);
                    return;
                }
                Some(control) => (
                    OpKind::Control,
                    json!({"op": "control", "id": id, "revision": config.revision,
                        "sends": control.sends, "mixes": control.mixes, "outputs": control.outputs}),
                ),
                None => {
                    running.generation += 1;
                    let graph = Graph {
                        rate_hz: state.rate,
                        max_frames: running.ready.as_ref().map_or(8192, |r| r.quantum_limit as usize),
                    };
                    match session_plan::build(
                        config,
                        &graph,
                        running.generation,
                        &state.captures,
                        &state.playbacks,
                    ) {
                        Ok(plan) => (
                            OpKind::Apply,
                            json!({"op": "apply", "id": id, "revision": config.revision, "plan": plan}),
                        ),
                        Err(e) => {
                            eprintln!("mixyard-runtime: cannot build the session plan: {e}");
                            running.sent_seq = seq;
                            return;
                        }
                    }
                }
            };
            running.sent_seq = seq;
            if !running.worker.send(&line) {
                return self.crashed(now, "worker stdin closed or plan exceeds 2 MiB", None);
            }
            if kind == OpKind::Apply {
                self.overrides.clear();
            }
            running.inflight = Some(Op {
                id,
                kind,
                seq,
                sent_at: now,
                state: Some(state),
            });
            return;
        }
        // Ready, not stopping and a state was acknowledged: the session is available.
        if self.applied.is_some() && self.waiters.iter().any(|w| matches!(w.wait, Wait::Levels)) {
            let id = running.next_id;
            running.next_id += 1;
            running.worker.send(&json!({"op": "levels", "id": id}));
            running.inflight = Some(Op {
                id,
                kind: OpKind::Levels,
                seq,
                sent_at: now,
                state: None,
            });
        }
    }

    fn expire(&mut self, now: Instant) {
        if !self.waiters.iter().any(|w| now >= w.deadline) {
            return;
        }
        // A removal or stop that was not confirmed in time ends the worker (fail closed);
        // its links die with its PipeWire connection.
        if self.waiters.iter().any(|w| {
            now >= w.deadline && matches!(w.wait, Wait::Stop | Wait::Seq { removal: true, .. })
        }) {
            let stopping = matches!(&self.worker, Some(w) if w.stop_sent.is_some());
            if stopping {
                self.stopped();
            } else {
                self.crashed(now, "a removal was not confirmed within 1.5 s", None);
            }
            return;
        }
        for waiter in std::mem::take(&mut self.waiters) {
            if now < waiter.deadline {
                self.waiters.push(waiter);
                continue;
            }
            let outcome = match waiter.wait {
                Wait::Seq { then, .. } => {
                    // A grant that was not confirmed is withdrawn again.
                    match then {
                        After::Consent(id) => self.consent.remove(&id),
                        After::Arm(id) => self.armed.remove(&id),
                    };
                    self.seq += 1;
                    Err(fail("worker-failed", "the worker did not confirm the link in time"))
                }
                Wait::Resolve { .. } => {
                    Err(fail("binding-mismatch", "device resolution did not finish in time"))
                }
                _ => Err(fail("worker-failed", "the worker did not reply in time")),
            };
            self.done.insert(waiter.ticket, outcome);
        }
    }
}
