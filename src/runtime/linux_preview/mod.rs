//! Linux preview 0.1 audio session (docs/linux-preview.md): supervises one
//! `mixyard-pw-worker`, turns the accepted profile draft into worker `apply`/`control`
//! ops and enforces mic consent and output arming through `links` ops. Consent and
//! arming live only in this process's memory; nothing here is persisted.
mod process;
pub mod protocol;
pub mod session;
#[cfg(test)]
mod tests;

use super::client::{Availability, Backend, BackendReason, EndpointCounts};
use crate::{
    profiles::{self, Edit, Store},
    session_plan::{self, Graph},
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
/// Runtime-side deadlines: an `apply`/`control`/`levels` reply or a `stop` later than
/// this ends the worker (the worker itself answers `apply-timeout` after 2 s).
const OP_DEADLINE: Duration = Duration::from_secs(3);
/// A started worker that is not connected and probed by then has failed.
const READY_DEADLINE: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS: usize = 3;
const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_LEVELS: usize = 4096;
const RATES: [u32; 2] = [44_100, 48_000];
/// The engine host's block cap.
const MAX_FRAMES: usize = 8192;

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
    /// The current store revision, sent with `stale-revision`.
    pub store_revision: Option<u64>,
    /// `busy` for a revoke, disarm or stop that stays queued and still runs.
    pub queued: bool,
}
fn fail(code: &'static str, message: impl Into<String>) -> Error {
    Error {
        code,
        message: message.into(),
        store_revision: None,
        queued: false,
    }
}
pub type Outcome = Result<Value, Error>;

pub enum Response {
    Now(Outcome),
    /// Answer later via `Session::take`, always within the 2 s IPC budget.
    Later(u64),
}

/// A resolved real device node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub node_serial: u64,
    pub node_name: String,
}

/// A consent grant or an arming, bound to (config id, device UID, resolved serial).
#[derive(Clone, Debug, PartialEq)]
struct Grant {
    uid: String,
    link: Link,
}

/// What the worker acknowledged last for the engine host.
struct Acked {
    config: Config,
    rate: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OpKind {
    Apply,
    Control,
    Levels,
}

struct Op {
    id: u64,
    kind: OpKind,
    seq: u64,
    sent_at: Instant,
    state: Option<Acked>,
}

struct LinksOp {
    id: u64,
    seq: u64,
    sent_at: Instant,
    keys: Vec<String>,
}

struct Running {
    worker: Worker,
    ready: Option<Ready>,
    rate: u32,
    restarted: bool,
    next_id: u64,
    /// One apply/control/levels op at a time.
    inflight: Option<Op>,
    /// `links` ops in flight.
    links: Vec<LinksOp>,
    acked: Option<Acked>,
    /// `Session::state_seq` of the last apply/control sent (successfully or not).
    sent_seq: u64,
    links_sent_seq: u64,
    control_supported: bool,
    generation: u64,
    stop_sent: Option<(u64, Instant)>,
    healthy_since: Option<Instant>,
    started: Instant,
}
impl Running {
    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

/// Why the worker went away.
enum Down {
    /// Unexpected exit, protocol violation or hang: restart within the crash budget.
    Crash,
    /// The runtime killed it to guarantee a removal: restart, not counted.
    Deliberate,
    /// Not retried until the next `audio-apply`.
    Fatal(&'static str),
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
    /// Until the worker acknowledged a `links` op with `seq` or later.
    Links {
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

const MUTATIONS: [&str; 5] = [
    "audio-apply",
    "audio-set",
    "audio-stop",
    "mic-consent",
    "arm-output",
];

struct Queued {
    ticket: u64,
    command: String,
    args: Option<Value>,
    deadline: Instant,
    removal: bool,
    /// Already answered `busy` (removals only); runs anyway.
    answered: bool,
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
    /// Deadline kills in the last 60 s (their own budget).
    kills: VecDeque<Instant>,
    restart_at: Option<Instant>,
    /// The accepted config (`desiredRevision`); kept by `audio-stop`.
    desired: Option<Config>,
    applied: Option<u64>,
    /// The last apply/control was rejected or timed out: endpoints are `error`.
    /// The last apply/control was rejected or timed out (its code): endpoints are `error`.
    apply_failed: Option<String>,
    consent: BTreeMap<String, Grant>,
    armed: BTreeMap<String, Grant>,
    bindings: BTreeMap<String, Bound>,
    /// Endpoint states the worker reported: key → (state, reason).
    overrides: BTreeMap<String, (String, Option<String>)>,
    resolving: Option<Resolving>,
    resolve_wanted: bool,
    /// Increments whenever the desired config changes.
    state_seq: u64,
    /// Increments whenever consent or arming changes.
    links_seq: u64,
    waiters: Vec<Waiter>,
    /// Mutations waiting for the running one to complete.
    queue: VecDeque<Queued>,
    /// The ticket a queued mutation answers on, while it executes.
    reserved: Option<u64>,
    /// Tickets already answered `busy` whose later outcome is discarded.
    abandoned: std::collections::BTreeSet<u64>,
    done: BTreeMap<u64, Outcome>,
    next_ticket: u64,
    xruns: u64,
    /// Foreign-link removals reported since the worker started.
    foreign_links: u64,
}

const STATES: [&str; 8] = [
    "ready",
    "missing",
    "needs-consent",
    "disarmed",
    "binding-mismatch",
    "ambiguous",
    "unsupported-layout",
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

/// `sha256:` + hex over the compact JSON of `profiles::sensitive_paths(config)`,
/// the same digest preview reports as `sensitivePathsDigest`.
pub fn sensitive_digest(config: &Config) -> String {
    use sha2::{Digest, Sha256};
    let paths = profiles::sensitive_paths(config);
    let bytes = serde_json::to_vec(&paths).expect("sensitive paths serialize");
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn mic_uid(config: &Config, source: &str) -> Option<String> {
    config
        .sources
        .iter()
        .find(|s| s.id == source)
        .and_then(|s| match &s.selector {
            Selector::Mic { device_uid } => Some(device_uid.clone()),
            _ => None,
        })
}
fn device_uid(config: &Config, output: &str) -> Option<String> {
    config
        .outputs
        .iter()
        .find(|o| o.id == output)
        .and_then(|o| match &o.target {
            Target::Device { device_uid } => Some(device_uid.clone()),
            _ => None,
        })
}
fn link_entries(prefix: &str, grants: &BTreeMap<String, Grant>) -> Vec<Value> {
    grants
        .iter()
        .map(|(id, g)| {
            json!({"key": format!("{prefix}:{id}"), "nodeSerial": g.link.node_serial,
                "nodeName": g.link.node_name})
        })
        .collect()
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
            kills: VecDeque::new(),
            restart_at: None,
            desired: None,
            applied: None,
            apply_failed: None,
            consent: BTreeMap::new(),
            armed: BTreeMap::new(),
            bindings: BTreeMap::new(),
            overrides: BTreeMap::new(),
            resolving: None,
            resolve_wanted: false,
            state_seq: 1,
            links_seq: 1,
            waiters: Vec::new(),
            queue: VecDeque::new(),
            reserved: None,
            abandoned: std::collections::BTreeSet::new(),
            done: BTreeMap::new(),
            next_ticket: 1,
            xruns: 0,
            foreign_links: 0,
        }
    }

    // ---- status -------------------------------------------------------------------

    fn ready(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.ready.is_some() && w.stop_sent.is_none())
    }

    /// Running, connected, probed, and the current worker acknowledged a state.
    fn available(&self) -> bool {
        self.ready() && self.applied.is_some()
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
        // What the worker reports for an endpoint that exists or is linked.
        let reported = |key: &str| -> (String, Option<String>) {
            if let Some(code) = &self.apply_failed {
                return ("error".into(), Some(code.clone()));
            }
            self.overrides
                .get(key)
                .cloned()
                .unwrap_or_else(|| ("ready".into(), None))
        };
        // Without consent/arming the endpoint is intentionally silent; binding
        // problems are only the reason then.
        let device = |key: &str, granted: bool, silent: &str| -> (String, Option<String>) {
            let binding = match self.bindings.get(key) {
                None | Some(Bound::Missing) => Some("missing"),
                Some(Bound::Ambiguous) => Some("ambiguous"),
                Some(Bound::Ready { .. }) => None,
            };
            match (granted, binding) {
                (false, reason) => (
                    silent.into(),
                    reason.map(String::from).or_else(|| {
                        self.overrides
                            .get(key)
                            .filter(|(s, _)| s != "ready")
                            .map(|(s, _)| s.clone())
                    }),
                ),
                (true, Some(state)) => (state.into(), None),
                (true, None) => reported(key),
            }
        };
        let entry = |key: String, (state, reason): (String, Option<String>), extra: Value| {
            let mut entry = json!({"key": key, "state": state});
            if let Some(reason) = reason {
                entry["reason"] = json!(reason);
            }
            if let Value::Object(extra) = extra {
                entry.as_object_mut().unwrap().extend(extra);
            }
            entry
        };
        let mut endpoints = Vec::new();
        for source in &config.sources {
            let key = format!("source:{}", source.id);
            endpoints.push(match &source.selector {
                Selector::Mic { .. } => {
                    let grant = self.consent.get(&source.id);
                    let state = device(&key, grant.is_some(), "needs-consent");
                    entry(
                        key,
                        state,
                        json!({"consent": grant.is_some(),
                        "nodeSerial": grant.map(|g| g.link.node_serial)}),
                    )
                }
                _ => {
                    let state = reported(&key);
                    entry(key, state, json!({}))
                }
            });
        }
        for output in &config.outputs {
            let key = format!("output:{}", output.id);
            endpoints.push(match &output.target {
                Target::Device { .. } => {
                    let grant = self.armed.get(&output.id);
                    let state = device(&key, grant.is_some(), "disarmed");
                    entry(
                        key,
                        state,
                        json!({"armed": grant.is_some(),
                        "nodeSerial": grant.map(|g| g.link.node_serial)}),
                    )
                }
                _ => {
                    let state = reported(&key);
                    entry(key, state, json!({}))
                }
            });
        }
        endpoints
    }

    /// Conservative: true whenever a capture link may exist, including during a revoke.
    fn mic_capture_active(&self) -> bool {
        self.worker.is_some()
            && (!self.consent.is_empty()
                || self.waiters.iter().any(|w| {
                    matches!(
                        w.wait,
                        Wait::Links {
                            removal: true,
                            then: After::Consent(_),
                            ..
                        }
                    )
                }))
    }

    /// The `status`/events availability object (8 KiB frame).
    pub fn availability(&self) -> Availability {
        let available = self.available();
        let applied = self.applied.filter(|_| available);
        let desired = self.desired.as_ref().map(|c| c.revision);
        let mut counts = EndpointCounts::default();
        for endpoint in self.endpoints() {
            match endpoint["state"].as_str().unwrap_or("error") {
                "ready" => counts.ready += 1,
                "missing" => counts.missing += 1,
                "needs-consent" => counts.needs_consent += 1,
                "disarmed" => counts.disarmed += 1,
                "binding-mismatch" => counts.binding_mismatch += 1,
                "ambiguous" => counts.ambiguous += 1,
                "unsupported-layout" => counts.unsupported_layout += 1,
                _ => counts.error += 1,
            }
        }
        let blocking =
            counts.binding_mismatch + counts.ambiguous + counts.unsupported_layout + counts.error;
        let availability = Availability {
            backend_available: available,
            backend_reason: self.reason().map(|reason| match reason {
                "idle" => BackendReason::Idle,
                "starting" => BackendReason::Starting,
                "stopped" => BackendReason::Stopped,
                "restarting" => BackendReason::Restarting,
                "buggy-libpipewire" => BackendReason::BuggyLibpipewire,
                "unsupported-rate" => BackendReason::UnsupportedRate,
                "no-session" => BackendReason::NoSession,
                _ => BackendReason::Failed,
            }),
            audio_revision: applied,
            desired_revision: desired,
            applied_revision: applied,
            audio_applied: available && applied.is_some() && applied == desired && blocking == 0,
            endpoint_counts: counts,
            mic_capture_active: self.mic_capture_active(),
            foreign_link_removals: self.foreign_links,
            ..Availability::idle(Backend::PipewireSession)
        };
        debug_assert_eq!(availability.check(), Ok(()), "{availability:?}");
        availability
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
            "endpoints": self.endpoints(), "xruns": self.xruns})
    }

    // ---- requests -----------------------------------------------------------------

    /// Mutations run one at a time, each to completion (worker reply, timeout or
    /// kill); later ones wait in order within the IPC request budget.
    pub fn request(&mut self, command: &str, raw: Option<&Value>) -> Response {
        // Revoke, disarm and stop only remove links: they go ahead of queued
        // mutations, never ahead of the one in flight.
        let removal = command == "audio-stop"
            || (command == "mic-consent"
                && raw.and_then(|a| a.get("grant")) == Some(&Value::Bool(false)))
            || (command == "arm-output"
                && raw.and_then(|a| a.get("armed")) == Some(&Value::Bool(false)));
        if MUTATIONS.contains(&command) && (self.busy() || (!removal && !self.queue.is_empty())) {
            let ticket = self.next_ticket;
            self.next_ticket += 1;
            let queued = Queued {
                ticket,
                command: command.into(),
                args: raw.cloned(),
                deadline: Instant::now() + REQUEST_DEADLINE,
                removal,
                answered: false,
            };
            if removal {
                let at = self.queue.iter().take_while(|q| q.removal).count();
                self.queue.insert(at, queued);
            } else {
                self.queue.push_back(queued);
            }
            return Response::Later(ticket);
        }
        self.execute(command, raw)
    }

    /// A mutation is still running: its worker op, resolution or link change is open.
    fn busy(&self) -> bool {
        if self.resolving.is_some()
            || self.resolve_wanted
            || self.waiters.iter().any(|w| !matches!(w.wait, Wait::Levels))
        {
            return true;
        }
        self.worker.as_ref().is_some_and(|w| {
            // Starting (or restarting) runs until its first apply is acknowledged.
            w.stop_sent.is_some()
                || w.ready.is_none()
                || w.acked.as_ref().is_some_and(|a| a.rate != w.rate)
                || (w.ready.is_some()
                    && (w
                        .inflight
                        .as_ref()
                        .is_some_and(|op| op.kind != OpKind::Levels)
                        || (self.desired.is_some() && w.sent_seq != self.state_seq)
                        || !w.links.is_empty()
                        || w.links_sent_seq != self.links_seq))
        })
    }

    fn run_queue(&mut self, now: Instant) {
        while !self.busy() {
            let Some(queued) = self.queue.pop_front() else {
                return;
            };
            // An answered removal runs on a fresh ticket whose outcome nobody takes.
            self.reserved = (!queued.answered).then_some(queued.ticket);
            let response = self.execute(&queued.command, queued.args.as_ref());
            self.reserved = None;
            match response {
                Response::Now(outcome) if !queued.answered => {
                    self.done.insert(queued.ticket, outcome);
                }
                Response::Later(ticket) if queued.answered => {
                    self.abandoned.insert(ticket);
                }
                _ => {}
            }
        }
        for mut queued in std::mem::take(&mut self.queue) {
            if now < queued.deadline || queued.answered {
                self.queue.push_back(queued);
            } else if queued.removal {
                // A removal is never dropped: it answers `busy` now and still runs.
                let mut busy = fail(
                    "busy",
                    "queued behind a running audio change; the removal still runs within the bound",
                );
                busy.queued = true;
                self.done.insert(queued.ticket, Err(busy));
                queued.answered = true;
                self.queue.push_back(queued);
            } else {
                self.done.insert(
                    queued.ticket,
                    Err(fail("busy", "another audio change is still running; retry")),
                );
            }
        }
        // Later outcomes of answered removals have no one waiting for them.
        let abandoned = &mut self.abandoned;
        self.done.retain(|ticket, _| {
            let keep = !abandoned.contains(ticket);
            if !keep {
                abandoned.remove(ticket);
            }
            keep
        });
    }

    fn execute(&mut self, command: &str, raw: Option<&Value>) -> Response {
        let now = Instant::now();
        let result = match command {
            "audio-apply" => args(raw).and_then(|a| self.apply(a, now)),
            "audio-set" => args(raw).and_then(|a| self.set(a)),
            "audio-stop" => args::<NoArgs>(raw).map(|_| self.stop(now)),
            "audio-status" => args::<NoArgs>(raw).map(|_| Ok(self.audio_status())),
            "audio-levels" => args::<NoArgs>(raw).and_then(|_| self.levels(now)),
            "mic-consent" => args(raw).and_then(|a| self.mic_consent(a, now)),
            "arm-output" => args(raw).and_then(|a| self.arm_output(a, now)),
            _ => Err(fail("unsupported-command", "not an audio command")),
        };
        match result {
            Ok(Ok(value)) => Response::Now(Ok(value)),
            Ok(Err(ticket)) => Response::Later(ticket),
            Err(e) => Response::Now(Err(e)),
        }
    }

    pub fn take(&mut self, ticket: u64) -> Option<Outcome> {
        self.done.remove(&ticket)
    }

    fn wait(&mut self, deadline: Instant, wait: Wait) -> u64 {
        let ticket = self.reserved.take().unwrap_or_else(|| {
            self.next_ticket += 1;
            self.next_ticket - 1
        });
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
                queued: false,
            });
        }
        let draft = snapshot
            .draft
            .ok_or_else(|| fail("no-draft", "the profile store has no current draft"))?;
        Ok((store, draft))
    }

    fn apply(&mut self, args: ApplyArgs, now: Instant) -> Result<Result<Value, u64>, Error> {
        let (_, draft) = self.read_draft(args.store_revision)?;
        if sensitive_digest(&draft) != args.reviewed_sensitive_paths {
            return Err(fail(
                "review-required",
                "reviewedSensitivePaths does not match the draft's sensitivePaths; preview and review again",
            ));
        }
        session_plan::check(&draft).map_err(|e| match e.code {
            "duplicate-endpoint" | "unsupported-rate" => fail(e.code, e.message),
            code => fail("unsupported-config", format!("{code}: {}", e.message)),
        })?;
        if self.worker.is_none() && self.restart_at.is_none() {
            // Also the explicit retry after `failed` or a fatal reason.
            self.restarts.clear();
            self.kills.clear();
            self.spawn(false, now)
                .map_err(|e| fail("backend-unavailable", e))?;
        }
        let revision = draft.revision;
        self.accept(draft);
        Ok(Ok(json!({ "accepted": revision })))
    }

    /// Make `config` the desired state; void consent and arming whose tuple changed.
    fn accept(&mut self, config: Config) {
        let before = (self.consent.len(), self.armed.len());
        self.consent
            .retain(|id, grant| mic_uid(&config, id).as_ref() == Some(&grant.uid));
        self.armed
            .retain(|id, grant| device_uid(&config, id).as_ref() == Some(&grant.uid));
        if before != (self.consent.len(), self.armed.len()) {
            self.links_seq += 1;
        }
        self.desired = Some(config);
        self.state_seq += 1;
        self.resolve_wanted = true;
    }

    fn set(&mut self, args: SetArgs) -> Result<Result<Value, u64>, Error> {
        if args.sends.is_empty() && args.mixes.is_empty() && args.outputs.is_empty() {
            return Err(fail(
                "malformed-request",
                "audio-set needs at least one entry",
            ));
        }
        if let Some(code) = &self.apply_failed {
            return Err(fail(
                "apply-pending",
                format!("the last apply failed ({code}); run audio-apply again first"),
            ));
        }
        let (store, draft) = self.read_draft(args.store_revision)?;
        // Only gain/mute may differ from the accepted config: a fader never pushes
        // unreviewed routing live. Nothing accepted yet means nothing was reviewed.
        let accepted = self.desired.as_ref();
        if accepted.is_none_or(|a| session_plan::control_delta(a, &draft).is_none()) {
            return Err(fail(
                "review-required",
                "the draft has routing changes; review them and use audio-apply first",
            ));
        }
        let mut next = draft.clone();
        let unknown = |what: String| fail("unknown-endpoint", format!("no {what} in the draft"));
        let neither = |gain: Option<f64>, mute: Option<bool>| gain.is_none() && mute.is_none();
        for set in &args.sends {
            if neither(set.gain, set.mute) {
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
            if neither(set.gain, set.mute) {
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
            if neither(set.gain, set.mute) {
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
        // The same policy the engine enforces (gain range, mix headroom, output peak).
        next.validate().map_err(|e| fail("malformed-request", e))?;
        let snapshot = store
            .edit(args.store_revision, Edit::Draft(next))
            .map_err(|e| match e.code {
                "store-conflict" => Error {
                    code: "stale-revision",
                    message: e.message.clone(),
                    store_revision: store.read().ok().map(|s| s.store_revision),
                    queued: false,
                },
                _ => fail("store-unavailable", e.message.clone()),
            })?;
        let written = snapshot.draft.expect("a draft was just written");
        let accepted = written.revision;
        // Running: a `control` follows. Stopped: accepted, the worker is not started.
        self.accept(written);
        Ok(Ok(
            json!({"storeRevision": snapshot.store_revision, "accepted": accepted}),
        ))
    }

    fn stop(&mut self, now: Instant) -> Result<Value, u64> {
        self.applied = None;
        self.apply_failed = None;
        self.consent.clear();
        self.armed.clear();
        self.overrides.clear();
        self.bindings.clear();
        self.resolving = None;
        self.resolve_wanted = false;
        self.restart_at = None;
        self.restarts.clear();
        self.kills.clear();
        self.links_seq += 1;
        self.reason = "stopped";
        let Some(running) = &mut self.worker else {
            return Ok(json!({"stopped": true}));
        };
        if running.ready.is_none() {
            // Not connected yet: nothing it owns can exist beyond its connection.
            self.worker = None;
            self.finish_all();
            return Ok(json!({"stopped": true}));
        }
        if running.stop_sent.is_none() {
            let id = running.id();
            running.worker.send(&json!({"op": "stop", "id": id}));
            running.stop_sent = Some((id, now));
        }
        Err(self.wait(now + OP_DEADLINE, Wait::Stop))
    }

    /// Runtime shutdown: stop audio first (no reply needed).
    pub fn shutdown(&mut self) {
        let _ = self.stop(Instant::now());
        self.waiters.retain(|w| !matches!(w.wait, Wait::Stop));
    }

    /// Tests: every op and `links` change sent so far has been answered.
    #[cfg(test)]
    fn settled(&self) -> bool {
        self.worker.as_ref().is_none_or(|w| {
            w.inflight.is_none()
                && w.links.is_empty()
                && w.links_sent_seq == self.links_seq
                && w.sent_seq == self.state_seq
        })
    }

    /// True when no worker remains (shutdown may finish).
    pub fn quiescent(&self) -> bool {
        self.worker.is_none()
    }

    fn levels(&mut self, now: Instant) -> Result<Result<Value, u64>, Error> {
        if !self.available() {
            return Err(fail("backend-unavailable", "audio is not running"));
        }
        Ok(Err(self.wait(now + REQUEST_DEADLINE, Wait::Levels)))
    }

    fn mic_consent(
        &mut self,
        args: ConsentArgs,
        now: Instant,
    ) -> Result<Result<Value, u64>, Error> {
        let config = self.desired.as_ref();
        if config.and_then(|c| mic_uid(c, &args.source_id)).is_none() {
            return Err(fail(
                "unknown-endpoint",
                format!(
                    "{} is not a mic source of the accepted config",
                    args.source_id
                ),
            ));
        }
        if !args.grant {
            let had = self.consent.remove(&args.source_id).is_some();
            return Ok(self.remove(had, After::Consent(args.source_id), now));
        }
        self.request_grant(After::Consent(args.source_id), now)
    }

    fn arm_output(&mut self, args: ArmArgs, now: Instant) -> Result<Result<Value, u64>, Error> {
        let config = self.desired.as_ref();
        if config
            .and_then(|c| device_uid(c, &args.output_id))
            .is_none()
        {
            return Err(fail(
                "unknown-endpoint",
                format!(
                    "{} is not a device output of the accepted config",
                    args.output_id
                ),
            ));
        }
        if !args.armed {
            let had = self.armed.remove(&args.output_id).is_some();
            return Ok(self.remove(had, After::Arm(args.output_id), now));
        }
        self.request_grant(After::Arm(args.output_id), now)
    }

    /// Grants and arms bind to the applied config only: nothing outstanding, the
    /// accepted revision acknowledged, and the last apply not failed.
    fn grant_blocked(&self) -> Option<Error> {
        if !self.available() {
            return Some(fail("backend-unavailable", "audio is not running"));
        }
        // Mutations are serialized, so nothing of ours is outstanding here.
        let current = self.applied == self.desired.as_ref().map(|c| c.revision);
        if !current || self.apply_failed.is_some() {
            return Some(fail(
                "apply-pending",
                "the accepted config is not applied yet; retry after it is",
            ));
        }
        None
    }

    fn request_grant(&mut self, then: After, now: Instant) -> Result<Result<Value, u64>, Error> {
        if let Some(error) = self.grant_blocked() {
            return Err(error);
        }
        // Bind to a resolution that starts after this request.
        self.resolve_wanted = true;
        Ok(Err(self.wait(
            now + REQUEST_DEADLINE,
            Wait::Resolve { since: now, then },
        )))
    }

    /// Reply after the worker confirmed the link is gone, or now if none can exist.
    fn remove(&mut self, had: bool, then: After, now: Instant) -> Result<Value, u64> {
        if !had || !self.ready() {
            return Ok(self.grant_reply(&then));
        }
        self.links_seq += 1;
        let seq = self.links_seq;
        Err(self.wait(
            now + REMOVAL_DEADLINE,
            Wait::Links {
                seq,
                removal: true,
                then,
            },
        ))
    }

    fn grant_reply(&self, then: &After) -> Value {
        let endpoints = self.endpoints();
        // Not listed (the worker is down): an ungranted endpoint is silent by intent.
        let state = |key: String, silent: &str| {
            endpoints
                .iter()
                .find(|e| e["key"] == key)
                .map_or(json!(silent), |e| e["state"].clone())
        };
        match then {
            After::Consent(id) => json!({"sourceId": id, "consent": self.consent.contains_key(id),
                "state": state(format!("source:{id}"), "needs-consent")}),
            After::Arm(id) => json!({"outputId": id, "armed": self.armed.contains_key(id),
                "state": state(format!("output:{id}"), "disarmed")}),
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

    /// Spawned from the IPC loop's thread, which lives as long as the runtime
    /// (the worker's PR_SET_PDEATHSIG fires when the spawning thread exits).
    fn spawn(&mut self, restarted: bool, now: Instant) -> Result<(), String> {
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
                    links: Vec::new(),
                    acked: None,
                    sent_seq: 0,
                    links_sent_seq: 0,
                    control_supported: true,
                    generation: 0,
                    stop_sent: None,
                    healthy_since: None,
                    started: now,
                });
                // A new worker starts with no real-device links, and so do we
                // (consent and arming never survive a worker).
                self.foreign_links = 0;
                debug_assert!(self.consent.is_empty() && self.armed.is_empty());
                self.worker.as_mut().expect("just spawned").links_sent_seq = self.links_seq;
                Ok(())
            }
            Err(e) => {
                self.reason = "failed";
                Err(format!("cannot start {}: {e}", path.display()))
            }
        }
    }

    /// The worker is gone (or must go). Consent and arming never survive it.
    fn down(&mut self, now: Instant, why: &str, down: Down) {
        eprintln!("mixyard-runtime: audio worker ended: {why}");
        let stopping = self.worker.as_ref().is_some_and(|w| w.stop_sent.is_some());
        if let Some(mut running) = self.worker.take() {
            running.worker.kill();
        }
        self.applied = None;
        self.consent.clear();
        self.armed.clear();
        self.overrides.clear();
        self.links_seq += 1;
        self.finish_all();
        if stopping || self.desired.is_none() {
            self.reason = "stopped";
            return;
        }
        match down {
            Down::Fatal(reason) => self.reason = reason,
            Down::Deliberate => {
                // Deadline kills have their own budget: 3 within 60 s → `failed`.
                while self
                    .kills
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
                {
                    self.kills.pop_front();
                }
                if self.kills.len() >= MAX_RESTARTS {
                    self.reason = "failed";
                    return;
                }
                self.kills.push_back(now);
                self.reason = "restarting";
                self.restart_at = Some(now);
            }
            Down::Crash => {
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
        }
    }

    /// Answer every waiter after the worker is gone. Removals and stop succeeded with it.
    fn finish_all(&mut self) {
        for waiter in std::mem::take(&mut self.waiters) {
            let outcome = match waiter.wait {
                Wait::Stop => Ok(json!({"stopped": true})),
                Wait::Links {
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
                if let Err(e) = self.spawn(true, now) {
                    eprintln!("mixyard-runtime: {e}");
                }
            }
        }
        self.read_worker(now);
        self.poll_resolve(now);
        self.send_links(now);
        self.send_next(now);
        self.expire(now);
        self.run_queue(now);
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
                    return;
                }
            };
            let message = match line {
                Line::Data(bytes) => protocol::parse(&bytes),
                Line::Closed(why) => {
                    return self.down(now, why, Down::Crash);
                }
            };
            match message {
                Ok(message) => self.handle(now, message),
                Err(e) => return self.down(now, &format!("protocol violation: {e}"), Down::Crash),
            }
        }
    }

    fn handle(&mut self, now: Instant, message: Message) {
        let running = self.worker.as_mut().expect("worker present");
        match message {
            Message::Ready(ready) => {
                if ready.protocol != protocol::PROTOCOL || running.ready.is_some() {
                    return self.down(now, "unexpected ready event", Down::Fatal("failed"));
                }
                if !RATES.contains(&ready.rate) {
                    return self.down(now, "graph rate", Down::Fatal("unsupported-rate"));
                }
                running.rate = ready.rate;
                running.ready = Some(ready);
                running.healthy_since = Some(now);
            }
            Message::Fatal { code, message } => {
                let reason = match code.as_str() {
                    "buggy-libpipewire" => "buggy-libpipewire",
                    "no-session" => "no-session",
                    "unsupported-rate" => "unsupported-rate",
                    _ => "failed",
                };
                self.down(now, &format!("{code}: {message}"), Down::Fatal(reason));
            }
            Message::Rate { rate } => {
                if !RATES.contains(&rate) {
                    return self.down(now, "graph rate", Down::Fatal("unsupported-rate"));
                }
                // `send_next` re-applies at the new graph rate.
                running.rate = rate;
            }
            Message::Xruns { count } => self.xruns = count,
            Message::ForeignLink {
                key,
                side,
                removals,
                silenced,
            } => {
                eprintln!(
                    "mixyard-runtime: the worker removed a foreign link at {key} ({side}), {removals} so far{}",
                    if silenced { "; silenced" } else { "" }
                );
                self.foreign_links += 1;
                let foreign = (String::from("error"), Some(String::from("foreign-link")));
                if silenced {
                    self.overrides.insert(key, foreign);
                } else if self.overrides.get(&key) == Some(&foreign) {
                    self.overrides.remove(&key);
                }
            }
            Message::Endpoint { key, state, reason } => {
                if !STATES.contains(&state.as_str()) {
                    return self.down(now, "unknown endpoint state", Down::Crash);
                }
                self.overrides.insert(key, (state, reason));
                // A device may have left or come back: re-resolve every binding.
                self.resolve_wanted = true;
            }
            Message::Reply { id, reply } => {
                if running.stop_sent.is_some_and(|(stop, _)| stop == id) {
                    // Owned objects are gone; the worker exits next.
                    return;
                }
                if let Some(index) = running.links.iter().position(|l| l.id == id) {
                    let op = running.links.remove(index);
                    return self.links_done(now, op, reply);
                }
                match running.inflight.take() {
                    Some(op) if op.id == id => self.op_done(now, op, reply),
                    _ => self.down(now, "reply without a matching request", Down::Crash),
                }
            }
        }
    }

    fn links_done(&mut self, now: Instant, op: LinksOp, reply: Reply) {
        let seq = op.seq;
        match reply {
            Reply::Links(failed) => {
                // Keys whose link could not be created report why; the rest are linked.
                for key in op.keys {
                    match failed.iter().find(|f| f.key == key) {
                        Some(f) if STATES.contains(&f.code.as_str()) => {
                            self.overrides.insert(key, (f.code.clone(), None));
                        }
                        Some(f) => {
                            self.overrides
                                .insert(key, ("error".into(), Some(f.code.clone())));
                        }
                        None => {
                            self.overrides.remove(&key);
                        }
                    }
                }
                for waiter in std::mem::take(&mut self.waiters) {
                    match waiter.wait {
                        Wait::Links { seq: s, then, .. } if s <= seq => {
                            let reply = self.grant_reply(&then);
                            self.done.insert(waiter.ticket, Ok(reply));
                        }
                        wait => self.waiters.push(Waiter { wait, ..waiter }),
                    }
                }
            }
            Reply::Failed { code, .. } if code == "apply-timeout" => {
                self.down(now, "the worker reported apply-timeout", Down::Deliberate);
            }
            Reply::Failed { code, message } => {
                // Fail closed: a removal the worker could not confirm ends the worker.
                if self.waiters.iter().any(
                    |w| matches!(w.wait, Wait::Links { seq: s, removal: true, .. } if s <= seq),
                ) {
                    return self.down(now, "a link removal failed", Down::Deliberate);
                }
                for waiter in std::mem::take(&mut self.waiters) {
                    match waiter.wait {
                        Wait::Links { seq: s, then, .. } if s <= seq => {
                            self.withdraw(&then);
                            self.done.insert(
                                waiter.ticket,
                                Err(fail("worker-failed", format!("{code}: {message}"))),
                            );
                        }
                        wait => self.waiters.push(Waiter { wait, ..waiter }),
                    }
                }
            }
            other => self.down(
                now,
                &format!("unexpected links reply {other:?}"),
                Down::Crash,
            ),
        }
    }

    /// Take back a grant the worker did not confirm; the next `links` op removes it.
    fn withdraw(&mut self, then: &After) {
        match then {
            After::Consent(id) => self.consent.remove(id),
            After::Arm(id) => self.armed.remove(id),
        };
        self.links_seq += 1;
    }

    fn op_done(&mut self, now: Instant, op: Op, reply: Reply) {
        let running = self.worker.as_mut().expect("worker present");
        match (op.kind, reply) {
            (OpKind::Apply | OpKind::Control, Reply::Applied { revision }) => {
                running.acked = op.state;
                self.applied = Some(revision);
                // Only a successful apply ends the `apply-pending` lock of a failed one.
                if op.kind == OpKind::Apply {
                    self.apply_failed = None;
                }
            }
            (OpKind::Control, Reply::Failed { code, .. }) if code == "unsupported" => {
                // Until the engine's live control is wired in, a full apply carries gains.
                running.control_supported = false;
                running.sent_seq = 0;
            }
            (_, Reply::Failed { code, .. }) if code == "apply-timeout" => {
                // Every worker timeout ends the worker; the restart re-applies the accepted
                // config, so there is never a second host to reason about.
                self.apply_failed = Some(code);
                self.down(now, "the worker reported apply-timeout", Down::Deliberate);
            }
            (_, Reply::Failed { code, message })
                if code == "malformed-request" || code == "unknown-op" =>
            {
                // We sent something the worker does not understand: a bug on one side.
                self.down(
                    now,
                    &format!("the worker refused our op: {code}: {message}"),
                    Down::Crash,
                );
            }
            (OpKind::Apply | OpKind::Control, Reply::Failed { code, message }) => {
                // A rejection (plan-invalid, host-rejected, apply-failed, control-invalid,
                // control-policy, engine-inactive, not-applied, busy): the worker keeps
                // running what it ran, appliedRevision stays, endpoints show `error` with
                // the code, and grants, arms and faders wait for a successful apply.
                eprintln!(
                    "mixyard-runtime: the worker did not apply {:?} (seq {}): {code}: {message}",
                    op.kind, op.seq
                );
                self.apply_failed = Some(code);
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
            (kind, reply) => {
                self.down(
                    now,
                    &format!("unexpected reply {reply:?} to {kind:?}"),
                    Down::Crash,
                );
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
                Err(e) => return self.resolved(now, keys, Err(e)),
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
        self.resolved(resolving.started, resolving.keys, result);
    }

    fn resolved(&mut self, started: Instant, keys: Vec<String>, result: Result<Vec<Bound>, &str>) {
        if let Err(e) = result {
            eprintln!("mixyard-runtime: device resolution failed: {e}");
        }
        // A failed resolution binds nothing: fail closed.
        let bound = result.unwrap_or_else(|_| vec![Bound::Missing; keys.len()]);
        self.bindings = keys.into_iter().zip(bound).collect();
        // Void every grant whose node (serial or name) no longer matches.
        let bindings = &self.bindings;
        let valid = |key: String, grant: &Grant| {
            matches!(bindings.get(&key), Some(Bound::Ready { node_serial, node_name })
                if *node_serial == grant.link.node_serial && *node_name == grant.link.node_name)
        };
        let before = (self.consent.len(), self.armed.len());
        self.consent
            .retain(|id, grant| valid(format!("source:{id}"), grant));
        self.armed
            .retain(|id, grant| valid(format!("output:{id}"), grant));
        if before != (self.consent.len(), self.armed.len()) {
            self.links_seq += 1;
        }
        for waiter in std::mem::take(&mut self.waiters) {
            let Wait::Resolve { since, then } = waiter.wait else {
                self.waiters.push(waiter);
                continue;
            };
            if since > started {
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
            let blocked = self.grant_blocked();
            let outcome = match (self.bindings.get(&key).cloned(), uid) {
                (_, None) => Err(fail(
                    "unknown-endpoint",
                    "the endpoint left the accepted config",
                )),
                (_, Some(_)) if blocked.is_some() => Err(blocked.unwrap()),
                (
                    Some(Bound::Ready {
                        node_serial,
                        node_name,
                    }),
                    Some(uid),
                ) => {
                    let grant = Grant {
                        uid,
                        link: Link {
                            node_serial,
                            node_name,
                        },
                    };
                    match &then {
                        After::Consent(id) => self.consent.insert(id.clone(), grant),
                        After::Arm(id) => self.armed.insert(id.clone(), grant),
                    };
                    self.links_seq += 1;
                    self.waiters.push(Waiter {
                        ticket: waiter.ticket,
                        deadline: waiter.deadline,
                        wait: Wait::Links {
                            seq: self.links_seq,
                            removal: false,
                            then,
                        },
                    });
                    continue;
                }
                (Some(Bound::Ambiguous), _) => Err(fail(
                    "binding-mismatch",
                    "two devices match this deviceUid; disconnect one",
                )),
                _ => Err(fail("binding-mismatch", "the device is not present")),
            };
            self.done.insert(waiter.ticket, outcome);
        }
    }

    /// Real-device link changes go out at once: the worker runs `links` before queued ops.
    fn send_links(&mut self, now: Instant) {
        let seq = self.links_seq;
        let Some(running) = &mut self.worker else {
            return;
        };
        if running.ready.is_none() || running.stop_sent.is_some() || running.links_sent_seq == seq {
            return;
        }
        let id = running.id();
        let line = json!({"op": "links", "id": id,
            "captures": link_entries("source", &self.consent),
            "playbacks": link_entries("output", &self.armed)});
        let keys = self
            .consent
            .keys()
            .map(|id| format!("source:{id}"))
            .chain(self.armed.keys().map(|id| format!("output:{id}")))
            .collect();
        running.links_sent_seq = seq;
        running.links.push(LinksOp {
            id,
            seq,
            sent_at: now,
            keys,
        });
        if !running.worker.send(&line) {
            self.down(now, "worker stdin closed", Down::Crash);
        }
    }

    fn send_next(&mut self, now: Instant) {
        let seq = self.state_seq;
        let Some(running) = &mut self.worker else {
            return;
        };
        if running.ready.is_none() || running.inflight.is_some() || running.stop_sent.is_some() {
            return;
        }
        // Void before apply: a link change (voided consent or arming) is confirmed by
        // the worker before any apply or control goes out.
        if !running.links.is_empty() || running.links_sent_seq != self.links_seq {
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
        let rate_changed = running
            .acked
            .as_ref()
            .is_some_and(|a| a.rate != running.rate);
        if (running.sent_seq != seq || rate_changed) && self.resolving.is_none() {
            let state = Acked {
                config: config.clone(),
                rate: running.rate,
            };
            let control = running
                .acked
                .as_ref()
                .filter(|a| running.control_supported && a.rate == state.rate)
                .and_then(|a| session_plan::control_delta(&a.config, config));
            running.sent_seq = seq;
            let id = running.id();
            let (kind, line) = match control {
                Some(control)
                    if control.sends.is_empty()
                        && control.mixes.is_empty()
                        && control.outputs.is_empty() =>
                {
                    // Nothing audible changed (the engine rejects an empty batch): the
                    // state the worker acknowledged already equals this revision, so
                    // it is applied, also after a rejected apply the worker skipped.
                    running.acked = Some(state);
                    self.applied = Some(config.revision);
                    self.apply_failed = None;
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
                        // The worker runs larger cycles in sub-blocks of at most 8192 frames.
                        max_frames: running
                            .ready
                            .as_ref()
                            .map_or(MAX_FRAMES, |r| (r.quantum_limit as usize).min(MAX_FRAMES)),
                    };
                    match session_plan::build(config, &graph, running.generation) {
                        Ok(plan) => (
                            OpKind::Apply,
                            json!({"op": "apply", "id": id, "revision": config.revision, "plan": plan}),
                        ),
                        Err(e) => {
                            eprintln!(
                                "mixyard-runtime: cannot build the session plan: {}: {}",
                                e.code, e.message
                            );
                            self.apply_failed = Some(e.code.to_string());
                            return;
                        }
                    }
                }
            };
            if !running.worker.send(&line) {
                return self.down(
                    now,
                    "worker stdin closed or plan exceeds 2 MiB",
                    Down::Crash,
                );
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
        // Ready, not stopping, and a state was acknowledged: the session is available.
        if self.applied.is_some() && self.waiters.iter().any(|w| matches!(w.wait, Wait::Levels)) {
            let id = running.id();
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
        // Runtime deadlines: a `links` unconfirmed after 1.5 s, or an apply, control,
        // levels or stop after 3 s, ends the worker; its links die with its connection.
        // It restarts outside the crash budget, except after a stop.
        if self.worker.as_ref().is_some_and(|w| {
            w.links
                .iter()
                .any(|l| now.duration_since(l.sent_at) >= REMOVAL_DEADLINE)
                || w.inflight
                    .as_ref()
                    .is_some_and(|op| now.duration_since(op.sent_at) >= OP_DEADLINE)
                || w.stop_sent
                    .is_some_and(|(_, sent)| now.duration_since(sent) >= OP_DEADLINE)
        }) {
            return self.down(now, "a worker op missed its deadline", Down::Deliberate);
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|w| w.ready.is_none() && now.duration_since(w.started) >= READY_DEADLINE)
        {
            return self.down(now, "the worker was not ready within 5 s", Down::Crash);
        }
        if !self.waiters.iter().any(|w| now >= w.deadline) {
            return;
        }
        // A stop, revoke or disarm that was not confirmed in time ends the worker
        // (fail closed): its links die with its PipeWire connection.
        if self.waiters.iter().any(|w| {
            now >= w.deadline && matches!(w.wait, Wait::Stop | Wait::Links { removal: true, .. })
        }) {
            return self.down(
                now,
                "a stop or link removal was not confirmed within 1.5 s",
                Down::Deliberate,
            );
        }
        for waiter in std::mem::take(&mut self.waiters) {
            if now < waiter.deadline {
                self.waiters.push(waiter);
                continue;
            }
            let outcome = match waiter.wait {
                Wait::Links { then, .. } => {
                    self.withdraw(&then);
                    Err(fail(
                        "worker-failed",
                        "the worker did not confirm the link in time",
                    ))
                }
                Wait::Resolve { .. } => Err(fail(
                    "binding-mismatch",
                    "device resolution did not finish in time",
                )),
                _ => Err(fail("worker-failed", "the worker did not reply in time")),
            };
            self.done.insert(waiter.ticket, outcome);
        }
    }
}
