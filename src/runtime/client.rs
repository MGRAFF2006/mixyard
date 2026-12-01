//! Typed lifecycle subscription for a caller-owned background worker.
use super::{endpoint, frame, transport, CLIENT_TIMEOUT, IPC_VERSION, MAX_FRAME, TICK};
use serde::{de::Error, Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::{
    fmt,
    io::{self, Read, Write},
    thread,
    time::Instant,
};

/// What this build's audio backend supports. Not whether it is running now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capabilities {
    /// `audio-apply` is supported.
    pub apply: bool,
    /// `audio-set` (live gain/mute through draft and apply) is supported.
    pub mute: bool,
    #[serde(deserialize_with = "unavailable")]
    pub native_action_dispatch: bool,
}

impl Capabilities {
    /// Only the PipeWire session backend applies audio; nothing dispatches native actions.
    pub fn for_backend(backend: Backend) -> Self {
        let audio = backend == Backend::PipewireSession;
        Self {
            apply: audio,
            mute: audio,
            native_action_dispatch: false,
        }
    }
}

/// The build's backend kind, independent of whether it is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    PipewireSession,
    Unavailable,
}

/// Why the backend is not available. Present exactly when `backendAvailable` is false.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendReason {
    Idle,
    Starting,
    Stopped,
    Restarting,
    Failed,
    BuggyLibpipewire,
    UnsupportedRate,
    NoSession,
    NotAvailableInPreview,
}

/// Deprecated: always "unverified". Removed together with `audioRevision`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeAudioProof {
    Unverified,
}

/// Number of configured endpoints in each state (the per-endpoint list is `audio-status`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointCounts {
    pub ready: u32,
    pub missing: u32,
    pub needs_consent: u32,
    pub disarmed: u32,
    pub binding_mismatch: u32,
    pub ambiguous: u32,
    pub unsupported_layout: u32,
    pub error: u32,
}

/// The `status` result and the snapshot `availability`. Deserializing rejects
/// contradictory combinations; see [`Availability::check`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "AvailabilityFields")]
pub struct Availability {
    pub daemon_reachable: bool,
    pub backend_available: bool,
    pub backend: Backend,
    pub backend_reason: Option<BackendReason>,
    /// Deprecated: always equal to `applied_revision`.
    pub audio_revision: Option<u64>,
    pub desired_revision: Option<u64>,
    pub applied_revision: Option<u64>,
    pub audio_applied: bool,
    /// Deprecated: always `Unverified`.
    pub native_audio_proof: NativeAudioProof,
    pub capabilities: Capabilities,
    pub endpoint_counts: EndpointCounts,
    /// A capture link from a real microphone exists. It can briefly outlive
    /// `backend_available` during a restart, so it is not cross-checked.
    pub mic_capture_active: bool,
    /// Foreign links the worker destroyed, so clients can say that another
    /// tool keeps re-linking Mixyard.
    pub foreign_link_removals: u64,
}

impl Availability {
    /// A reachable runtime whose backend is not running and has applied nothing.
    pub fn idle(backend: Backend) -> Self {
        Self {
            daemon_reachable: true,
            backend_available: false,
            backend,
            backend_reason: Some(match backend {
                Backend::PipewireSession => BackendReason::Idle,
                Backend::Unavailable => BackendReason::NotAvailableInPreview,
            }),
            audio_revision: None,
            desired_revision: None,
            applied_revision: None,
            audio_applied: false,
            native_audio_proof: NativeAudioProof::Unverified,
            capabilities: Capabilities::for_backend(backend),
            endpoint_counts: EndpointCounts::default(),
            mic_capture_active: false,
            foreign_link_removals: 0,
        }
    }

    /// Rejects status that contradicts itself. The runtime only emits values that pass.
    pub fn check(&self) -> Result<(), &'static str> {
        let running = self.backend_available;
        if !self.daemon_reachable {
            return Err("daemonReachable must be true");
        }
        if running == self.backend_reason.is_some() {
            return Err("backendReason must be null exactly when backendAvailable is true");
        }
        if !running && self.applied_revision.is_some() {
            return Err("appliedRevision must be null while the backend is not available");
        }
        if self.audio_revision != self.applied_revision {
            return Err("audioRevision must equal appliedRevision");
        }
        if self.applied_revision.is_some() && self.desired_revision.is_none() {
            return Err("appliedRevision requires a desiredRevision");
        }
        // Silent (needs-consent, disarmed) and missing endpoints do not count against it.
        let counts = &self.endpoint_counts;
        let endpoints_ok = counts.binding_mismatch == 0
            && counts.ambiguous == 0
            && counts.unsupported_layout == 0
            && counts.error == 0;
        let applied = running
            && self.applied_revision.is_some()
            && self.applied_revision == self.desired_revision
            && endpoints_ok;
        // One-way: clients may see `false` in any state, but `true` only when it holds.
        if self.audio_applied && !applied {
            return Err("audioApplied requires backendAvailable && appliedRevision == desiredRevision && no binding-mismatch, ambiguous, unsupported-layout or error endpoint");
        }
        let unavailable = self.backend == Backend::Unavailable;
        if unavailable != (self.backend_reason == Some(BackendReason::NotAvailableInPreview)) {
            return Err(
                "backendReason not-available-in-preview belongs to backend unavailable only",
            );
        }
        if unavailable
            && (self.capabilities.apply
                || self.capabilities.mute
                || self.desired_revision.is_some()
                || self.mic_capture_active
                || self.endpoint_counts != EndpointCounts::default()
                || self.foreign_link_removals != 0)
        {
            return Err(
                "backend unavailable cannot apply, mute, accept a revision or have endpoints",
            );
        }
        if !unavailable && !(self.capabilities.apply && self.capabilities.mute) {
            return Err("backend pipewire-session supports audio-apply and audio-set");
        }
        if self.capabilities.native_action_dispatch {
            return Err("nativeActionDispatch is unsupported");
        }
        Ok(())
    }
}

/// Wire form of [`Availability`]: every field required (revisions may be null).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvailabilityFields {
    daemon_reachable: bool,
    backend_available: bool,
    backend: Backend,
    #[serde(deserialize_with = "nullable")]
    backend_reason: Option<BackendReason>,
    #[serde(deserialize_with = "nullable")]
    audio_revision: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    desired_revision: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    applied_revision: Option<u64>,
    audio_applied: bool,
    native_audio_proof: NativeAudioProof,
    capabilities: Capabilities,
    endpoint_counts: EndpointCounts,
    mic_capture_active: bool,
    foreign_link_removals: u64,
}

impl TryFrom<AvailabilityFields> for Availability {
    type Error = &'static str;

    fn try_from(f: AvailabilityFields) -> Result<Self, Self::Error> {
        let availability = Availability {
            daemon_reachable: f.daemon_reachable,
            backend_available: f.backend_available,
            backend: f.backend,
            backend_reason: f.backend_reason,
            audio_revision: f.audio_revision,
            desired_revision: f.desired_revision,
            applied_revision: f.applied_revision,
            audio_applied: f.audio_applied,
            native_audio_proof: f.native_audio_proof,
            capabilities: f.capabilities,
            endpoint_counts: f.endpoint_counts,
            mic_capture_active: f.mic_capture_active,
            foreign_link_removals: f.foreign_link_removals,
        };
        availability.check()?;
        Ok(availability)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Lifecycle {
    Running,
    Stopping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub sequence: u64,
    #[serde(deserialize_with = "reachable")]
    pub resync: bool,
    pub lifecycle: Lifecycle,
    pub availability: Availability,
    #[serde(deserialize_with = "unavailable")]
    pub history_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleEvent {
    pub sequence: u64,
    pub lifecycle: Lifecycle,
    #[serde(deserialize_with = "unavailable")]
    pub backend_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", deny_unknown_fields)]
pub enum RuntimeEvent {
    Snapshot(Snapshot),
    Lifecycle(LifecycleEvent),
}

fn reachable<'de, D: Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    if bool::deserialize(de)? {
        Ok(true)
    } else {
        Err(D::Error::custom("expected true for lifecycle runtime"))
    }
}

fn unavailable<'de, D: Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    if bool::deserialize(de)? {
        Err(D::Error::custom("unsupported lifecycle runtime capability"))
    } else {
        Ok(false)
    }
}

// Unlike a plain `Option` field, a missing key is an error; only explicit null is None.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(de)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Response {
    ipc_version: u32,
    request_id: String,
    #[serde(default, deserialize_with = "non_null")]
    result: Option<RuntimeEvent>,
    #[serde(default, deserialize_with = "non_null")]
    error: Option<ServerError>,
}

/// A bounded runtime rejection preserved as the source of an `io::Error`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerError {
    #[serde(deserialize_with = "error_code")]
    pub code: String,
    #[serde(deserialize_with = "error_message")]
    pub message: String,
    /// The current store revision, sent with `stale-revision`.
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub store_revision: Option<u64>,
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime {}: {}", self.code, self.message)
    }
}

impl std::error::Error for ServerError {}

fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

fn bounded_text<'de, D: Deserializer<'de>>(de: D, limit: usize) -> Result<String, D::Error> {
    let text = String::deserialize(de)?;
    if text.is_empty() || text.len() > limit {
        Err(D::Error::custom(
            "runtime error text exceeds supported bounds",
        ))
    } else {
        Ok(text)
    }
}

fn error_code<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    bounded_text(de, 64)
}

fn error_message<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    bounded_text(de, 1024)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// One nonblocking read per call; a partial frame has a deadline even after connect.
fn read_event(
    stream: &mut transport::Stream,
    input: &mut Vec<u8>,
    started: &mut Option<Instant>,
    request_id: &str,
) -> io::Result<Option<RuntimeEvent>> {
    if started.is_some_and(|start| start.elapsed() >= CLIENT_TIMEOUT) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    if !input.contains(&b'\n') {
        let mut buf = [0; 1024];
        let limit = buf.len().min(MAX_FRAME + 1 - input.len());
        match stream.read(&mut buf[..limit]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                started.get_or_insert_with(Instant::now);
                input.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    if let Some(end) = input.iter().position(|b| *b == b'\n') {
        if end > MAX_FRAME {
            return Err(invalid("runtime frame exceeds MAX_FRAME"));
        }
        let response: Response = serde_json::from_slice(&input[..end])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if response.ipc_version != IPC_VERSION || response.request_id != request_id {
            return Err(invalid("response version/requestId mismatch"));
        }
        input.drain(..=end);
        if input.is_empty() {
            *started = None;
        }
        match (response.result, response.error) {
            (Some(event), None) => Ok(Some(event)),
            (None, Some(error)) => Err(io::Error::other(error)),
            _ => Err(invalid("expected exactly one runtime result or error")),
        }
    } else if input.len() > MAX_FRAME {
        Err(invalid("runtime frame exceeds MAX_FRAME"))
    } else {
        Ok(None)
    }
}

/// One events connection, owned by the calling worker. Dropping it only disconnects.
/// Construct inside that worker: the private Windows transport need not be `Send`.
pub struct ReadOnlyClient {
    stream: Option<transport::Stream>,
    request_id: String,
    input: Vec<u8>,
    partial_started: Option<Instant>,
    snapshot: Snapshot,
}

impl ReadOnlyClient {
    /// Connect and consume a validated snapshot within the bounded startup deadline.
    /// No runtime is started, no status connection is opened, and no thread is spawned.
    pub fn connect(instance: &str) -> io::Result<Self> {
        let started = Instant::now();
        let mut stream = transport::connect(&endpoint(instance)?)?;
        let request_id = format!("readonly-{}", std::process::id());
        let request = frame(&json!({
            "ipcVersion": IPC_VERSION, "requestId": request_id, "command": "events"
        }));
        let mut sent = 0;
        while sent < request.len() {
            if started.elapsed() >= CLIENT_TIMEOUT {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match stream.write(&request[sent..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if sent < request.len() {
                thread::sleep(TICK);
            }
        }
        let mut input = Vec::new();
        let mut partial_started = None;
        loop {
            if started.elapsed() >= CLIENT_TIMEOUT {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match read_event(&mut stream, &mut input, &mut partial_started, &request_id)? {
                Some(RuntimeEvent::Snapshot(snapshot))
                    if snapshot.sequence == 1 && snapshot.lifecycle == Lifecycle::Running =>
                {
                    return Ok(Self {
                        stream: Some(stream),
                        request_id,
                        input,
                        partial_started,
                        snapshot,
                    });
                }
                Some(_) => return Err(invalid("expected initial running snapshot at sequence 1")),
                None => thread::sleep(TICK),
            }
        }
    }

    /// The snapshot consumed by connect, including honest unavailable audio status.
    pub fn initial_snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Never sleeps or waits for bytes. Idle is `Ok(None)`; partial frames expire.
    /// Stopping is delivered once and closes the stream. Later polls return
    /// `NotConnected`. Any protocol/I/O error also closes the stream immediately.
    pub fn poll(&mut self) -> io::Result<Option<RuntimeEvent>> {
        let stream = self.stream.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let result = read_event(
            stream,
            &mut self.input,
            &mut self.partial_started,
            &self.request_id,
        )
        .and_then(|event| match event {
            None => Ok(None),
            Some(RuntimeEvent::Lifecycle(ref lifecycle))
                if lifecycle.sequence == 2
                    && lifecycle.lifecycle == Lifecycle::Stopping
                    && self.input.is_empty() =>
            {
                Ok(event)
            }
            Some(_) => Err(invalid(
                "expected terminal stopping lifecycle at sequence 2",
            )),
        });
        if !matches!(result, Ok(None)) {
            self.stream.take();
        }
        result
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InventoryResponse {
    ipc_version: u32,
    request_id: String,
    #[serde(default, deserialize_with = "non_null")]
    result: Option<crate::Inventory>,
    #[serde(default, deserialize_with = "non_null")]
    error: Option<ServerError>,
}

impl ReadOnlyClient {
    /// One bounded, cancellable, read-only inventory connection. Does not start a
    /// runtime or substitute an empty inventory when the backend has none.
    pub fn inventory(
        instance: &str,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> io::Result<crate::Inventory> {
        use std::sync::atomic::Ordering;
        let start = Instant::now();
        let mut stream = transport::connect_cancellable(
            &endpoint(instance)?,
            cancelled,
            std::time::Duration::from_secs(2),
        )?;
        let request_id = format!("inventory-{}", std::process::id());
        let request =
            frame(&json!({"ipcVersion":IPC_VERSION,"requestId":request_id,"command":"inventory"}));
        let mut sent = 0;
        let mut input = Vec::new();
        let mut progress_operations = 0;
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if start.elapsed() >= std::time::Duration::from_secs(2) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut progressed = false;
            if sent < request.len() {
                match stream.write(&request[sent..]) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        sent += n;
                        progressed = true;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
            } else {
                let mut buf = [0; 65536];
                let limit = buf.len().min(super::MAX_INVENTORY_FRAME + 1 - input.len());
                let previous_len = input.len();
                match stream.read(&mut buf[..limit]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => {
                        input.extend_from_slice(&buf[..n]);
                        progressed = true;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                if let Some(offset) = input[previous_len..].iter().position(|b| *b == b'\n') {
                    let end = previous_len + offset;
                    if end > super::MAX_INVENTORY_FRAME || end + 1 != input.len() {
                        return Err(invalid("invalid inventory frame"));
                    }
                    let reply: InventoryResponse = serde_json::from_slice(&input[..end])
                        .map_err(|_| invalid("malformed inventory response"))?;
                    if reply.ipc_version != IPC_VERSION || reply.request_id != request_id {
                        return Err(invalid("inventory version/requestId mismatch"));
                    }
                    return match (reply.result, reply.error) {
                        (Some(inventory), None) => {
                            super::inventory::validate(&inventory).map_err(invalid)?;
                            if cancelled.load(Ordering::Acquire) {
                                return Err(io::ErrorKind::Interrupted.into());
                            }
                            if start.elapsed() >= std::time::Duration::from_secs(2) {
                                return Err(io::ErrorKind::TimedOut.into());
                            }
                            Ok(inventory)
                        }
                        (None, Some(error)) => Err(io::Error::other(error)),
                        _ => Err(invalid("expected exactly one inventory result or error")),
                    };
                }
                if input.len() > super::MAX_INVENTORY_FRAME {
                    return Err(invalid(
                        "inventory frame exceeds 1 MiB; reduce visible graph",
                    ));
                }
            }
            if progressed {
                // A successful short read is not a reason to idle. Small OS
                // buffers can require hundreds of reads for one bounded frame.
                progress_operations += 1;
                if progress_operations == 32 {
                    thread::yield_now();
                    progress_operations = 0;
                }
            } else {
                progress_operations = 0;
                let wait = if input.is_empty() {
                    TICK
                } else {
                    super::INVENTORY_TRANSFER_TICK
                };
                #[cfg(unix)]
                transport::wait_inventory(&stream, sent < request.len(), wait)?;
                #[cfg(windows)]
                thread::sleep(wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn idle_unavailable() -> Value {
        json!({
            "daemonReachable": true, "backendAvailable": false, "backend": "unavailable",
            "backendReason": "not-available-in-preview",
            "audioRevision": null, "desiredRevision": null, "appliedRevision": null,
            "audioApplied": false, "nativeAudioProof": "unverified",
            "capabilities": {"apply": false, "mute": false, "nativeActionDispatch": false},
            "endpointCounts": {"ready": 0, "missing": 0, "needsConsent": 0, "disarmed": 0,
                "bindingMismatch": 0, "ambiguous": 0, "unsupportedLayout": 0, "error": 0},
            "micCaptureActive": false, "foreignLinkRemovals": 0
        })
    }

    fn live_applied() -> Value {
        json!({
            "daemonReachable": true, "backendAvailable": true, "backend": "pipewire-session",
            "backendReason": null,
            "audioRevision": 7, "desiredRevision": 7, "appliedRevision": 7,
            "audioApplied": true, "nativeAudioProof": "unverified",
            "capabilities": {"apply": true, "mute": true, "nativeActionDispatch": false},
            "endpointCounts": {"ready": 2, "missing": 1, "needsConsent": 1, "disarmed": 1,
                "bindingMismatch": 0, "ambiguous": 0, "unsupportedLayout": 0, "error": 0},
            "micCaptureActive": true, "foreignLinkRemovals": 3
        })
    }

    fn parse(value: &Value) -> Result<Availability, serde_json::Error> {
        serde_json::from_value(value.clone())
    }

    fn with(mut value: Value, pointer: &str, field: Value) -> Value {
        *value.pointer_mut(pointer).unwrap() = field;
        value
    }

    #[test]
    fn idle_shapes_round_trip() {
        let unavailable = Availability::idle(Backend::Unavailable);
        assert_eq!(
            serde_json::to_value(&unavailable).unwrap(),
            idle_unavailable()
        );
        assert_eq!(parse(&idle_unavailable()).unwrap(), unavailable);

        let session = Availability::idle(Backend::PipewireSession);
        let value = serde_json::to_value(&session).unwrap();
        assert_eq!(value["backend"], "pipewire-session");
        assert_eq!(value["backendReason"], "idle");
        assert_eq!(value["capabilities"]["apply"], true);
        assert_eq!(value["capabilities"]["mute"], true);
        assert_eq!(parse(&value).unwrap(), session);
    }

    #[test]
    fn live_shapes_are_accepted() {
        let applied = parse(&live_applied()).unwrap();
        assert!(applied.audio_applied);
        assert_eq!(applied.foreign_link_removals, 3);
        // Silent (needs-consent, disarmed) and missing endpoints keep it applied.
        assert_eq!(applied.endpoint_counts.missing, 1);

        // A faulty endpoint makes a running, acknowledged config not applied.
        for count in ["bindingMismatch", "ambiguous", "unsupportedLayout", "error"] {
            let faulty = with(
                live_applied(),
                &format!("/endpointCounts/{count}"),
                json!(1),
            );
            let faulty = with(faulty, "/audioApplied", json!(false));
            assert!(!parse(&faulty).unwrap().audio_applied, "{count}");
        }

        // `false` is always acceptable (one-way), e.g. while running and acknowledged.
        let unapplied = with(live_applied(), "/audioApplied", json!(false));
        assert!(!parse(&unapplied).unwrap().audio_applied);

        // Running, a newer revision accepted but not yet acknowledged.
        let pending = with(live_applied(), "/desiredRevision", json!(8));
        let pending = with(pending, "/audioApplied", json!(false));
        assert!(!parse(&pending).unwrap().audio_applied);

        // Running before the first acknowledgement.
        let mut first = with(live_applied(), "/audioApplied", json!(false));
        for field in ["/audioRevision", "/appliedRevision"] {
            first = with(first, field, Value::Null);
        }
        assert!(parse(&first).is_ok());

        // A mic capture can outlive availability briefly during a restart.
        let restarting = with(first.clone(), "/backendAvailable", json!(false));
        let restarting = with(restarting, "/backendReason", json!("restarting"));
        assert!(parse(&restarting).unwrap().mic_capture_active);

        // Starting or restarting after accepting a revision.
        for reason in [
            "idle",
            "starting",
            "stopped",
            "restarting",
            "failed",
            "buggy-libpipewire",
            "unsupported-rate",
            "no-session",
        ] {
            let mut down = with(first.clone(), "/backendAvailable", json!(false));
            down = with(down, "/backendReason", json!(reason));
            assert!(parse(&down).is_ok(), "{reason}");
        }
    }

    #[test]
    fn contradictions_are_rejected() {
        let live = live_applied();
        let idle = idle_unavailable();
        let session_idle =
            serde_json::to_value(Availability::idle(Backend::PipewireSession)).unwrap();
        let cases = [
            // audioApplied without a matching, acknowledged revision or a running backend.
            with(
                with(live.clone(), "/appliedRevision", Value::Null),
                "/audioRevision",
                Value::Null,
            ),
            with(live.clone(), "/desiredRevision", Value::Null),
            with(
                with(live.clone(), "/appliedRevision", json!(6)),
                "/audioRevision",
                json!(6),
            ),
            with(session_idle.clone(), "/audioApplied", json!(true)),
            // An acknowledged revision without an accepted one.
            with(
                with(
                    with(live.clone(), "/desiredRevision", Value::Null),
                    "/audioApplied",
                    json!(false),
                ),
                "/backendReason",
                Value::Null,
            ),
            // The session backend always offers audio-apply and audio-set.
            with(session_idle.clone(), "/capabilities/apply", json!(false)),
            with(session_idle.clone(), "/capabilities/mute", json!(false)),
            // The unavailable backend has no endpoints, captures or link policing.
            with(idle.clone(), "/micCaptureActive", json!(true)),
            with(idle.clone(), "/endpointCounts/ready", json!(1)),
            with(idle.clone(), "/foreignLinkRemovals", json!(1)),
            // audioApplied true despite a faulty endpoint.
            with(live.clone(), "/endpointCounts/bindingMismatch", json!(1)),
            with(live.clone(), "/endpointCounts/ambiguous", json!(1)),
            with(live.clone(), "/endpointCounts/unsupportedLayout", json!(1)),
            with(live.clone(), "/endpointCounts/error", json!(1)),
            with(live.clone(), "/foreignLinkRemovals", json!(-1)),
            with(live.clone(), "/foreignLinkRemovals", Value::Null),
            // backendReason is null exactly when available.
            with(live.clone(), "/backendReason", json!("idle")),
            with(idle.clone(), "/backendReason", Value::Null),
            with(session_idle.clone(), "/backendReason", Value::Null),
            // appliedRevision while not running.
            with(
                with(session_idle.clone(), "/appliedRevision", json!(1)),
                "/audioRevision",
                json!(1),
            ),
            // Deprecated audioRevision must mirror appliedRevision.
            with(live.clone(), "/audioRevision", json!(6)),
            with(live.clone(), "/audioRevision", Value::Null),
            // The unavailable backend never runs, applies or mutes.
            with(
                with(live.clone(), "/backend", json!("unavailable")),
                "/capabilities/apply",
                json!(false),
            ),
            with(idle.clone(), "/capabilities/apply", json!(true)),
            with(idle.clone(), "/capabilities/mute", json!(true)),
            with(idle.clone(), "/desiredRevision", json!(1)),
            with(idle.clone(), "/backendReason", json!("idle")),
            with(
                session_idle.clone(),
                "/backendReason",
                json!("not-available-in-preview"),
            ),
            // Fixed values and closed vocabularies.
            with(
                live.clone(),
                "/capabilities/nativeActionDispatch",
                json!(true),
            ),
            with(idle.clone(), "/daemonReachable", json!(false)),
            with(idle.clone(), "/nativeAudioProof", json!("verified")),
            with(idle.clone(), "/backend", json!("native")),
            with(idle.clone(), "/micCaptureActive", Value::Null),
            with(
                session_idle.clone(),
                "/backendReason",
                json!("worker-failed"),
            ),
            with(live.clone(), "/endpointCounts/error", json!(-1)),
        ];
        for case in cases {
            assert!(parse(&case).is_err(), "{case}");
        }
    }

    #[test]
    fn unknown_and_missing_fields_are_rejected() {
        for pointer in ["", "/capabilities", "/endpointCounts"] {
            let mut value = idle_unavailable();
            value
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), json!(0));
            assert!(parse(&value).is_err(), "{pointer}");
        }
        for key in idle_unavailable().as_object().unwrap().keys() {
            let mut value = idle_unavailable();
            value.as_object_mut().unwrap().remove(key);
            assert!(parse(&value).is_err(), "{key}");
        }
        for key in ["ambiguous", "unsupportedLayout"] {
            let mut value = idle_unavailable();
            value["endpointCounts"].as_object_mut().unwrap().remove(key);
            assert!(parse(&value).is_err(), "{key}");
        }
    }

    #[test]
    fn server_error_store_revision_is_optional_but_not_null() {
        let stale: ServerError = serde_json::from_value(
            json!({"code": "stale-revision", "message": "reload", "storeRevision": 9}),
        )
        .unwrap();
        assert_eq!(stale.store_revision, Some(9));
        let plain: ServerError =
            serde_json::from_value(json!({"code": "busy", "message": "retry"})).unwrap();
        assert_eq!(plain.store_revision, None);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"code": "busy", "message": "retry"})
        );
        for bad in [
            json!({"code": "busy", "message": "retry", "storeRevision": null}),
            json!({"code": "busy", "message": "retry", "storeRevision": -1}),
            json!({"code": "busy", "message": "retry", "extra": 1}),
        ] {
            assert!(serde_json::from_value::<ServerError>(bad).is_err());
        }
    }
}
