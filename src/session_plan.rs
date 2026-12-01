//! Pure builders for the Linux session worker (docs/linux-preview.md,
//! "Worker protocol v1"): the `apply` PLAN including the engine
//! `mx_host_create` request, and the gain/mute-only `control` delta.
//! No I/O; not desktop-gated so the engine crate can cross-check it.

use crate::{
    AudioFormat, BackendLimits, Config, Evidence, Gain, Inventory, Observation, Origin,
    OutputObservation, Platform, ResolutionStatus, Selector, Target,
};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Session graph rates the preview accepts.
pub const SUPPORTED_RATES_HZ: [u32; 2] = [44_100, 48_000];
/// Largest block the session can hand the filter (`quantum-limit`).
pub const MAX_FRAMES: usize = 8192;
/// The engine's `mx_host_create` request limit; PLAN.host must fit.
pub const MAX_HOST_REQUEST_BYTES: usize = 1024 * 1024;
/// Limits of the session worker's protocol parser
/// (`adapters/linux/session-worker/src/protocol.h`): engine sources, engine
/// outputs and each virtual node list (`MXW_MAX_ENDPOINTS`,
/// `MXW_MAX_PORT_SPECS`); entries per control list (`MXW_MAX_CONTROLS`); keys
/// and control ids (`MXW_KEY_MAX` 256 incl. NUL); descriptions
/// (`MXW_TEXT_MAX` 512 incl. NUL). Texts must not contain control characters.
pub const WORKER_MAX_ENDPOINTS: usize = 64;
pub const WORKER_MAX_CONTROLS: usize = 256;
pub const WORKER_MAX_KEY_BYTES: usize = 255;
pub const WORKER_MAX_TEXT_BYTES: usize = 511;
/// Sources are always captured as interleaved stereo f32.
const SOURCE_CHANNELS: u16 = 2;

/// Why a PLAN cannot be built. `code` is returned over IPC unchanged:
///
/// - `unsupported-rate`: the graph rate is not 44100 or 48000 Hz;
/// - `invalid-graph`: the graph block size is outside 1..=8192 frames;
/// - `duplicate-endpoint`: two outputs share a `virtual-input` endpointId,
///   or two owned nodes would get the same name;
/// - `invalid-config`: the config fails core validation or planning, has
///   revision 0 or no mix;
/// - `too-large`: the engine request exceeds its budget or 1 MiB;
/// - `worker-limit`: the config is valid but exceeds the session worker's
///   limits (endpoint or control counts, key, id or description length,
///   control characters); see `WORKER_MAX_*`;
/// - `invalid-generation`: the generation is 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanError {
    pub code: &'static str,
    pub message: String,
}
impl PlanError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for PlanError {}

/// The session graph the worker reported in its `ready` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Graph {
    pub rate_hz: u32,
    pub max_frames: usize,
}

pub fn source_key(id: &str) -> String {
    format!("source:{id}")
}
pub fn output_key(id: &str) -> String {
    format!("output:{id}")
}

/// PLAN `name`: the last node-name component for a config id, the id itself
/// when it matches `[A-Za-z0-9_-]{1,64}`, otherwise `h` + the first 16
/// lowercase hex digits of its SHA-256 (docs/linux-preview.md, "Owned
/// objects"). It never contains dots, so never `sink.` or `mic.`; the worker
/// adds those.
pub fn name_part(id: &str) -> String {
    let plain = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if plain {
        return id.to_string();
    }
    let hash = Sha256::digest(id.as_bytes());
    let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("h{hex}")
}

fn channel_labels(channels: u16) -> Vec<&'static str> {
    // The engine requires its canonical identity mapping: MONO or FL,FR.
    if channels == 1 {
        vec!["MONO"]
    } else {
        vec!["FL", "FR"]
    }
}

/// Synthetic inventory in which every configured source and output is
/// observed exactly once under its endpoint key.
fn inventory(config: &Config, rate_hz: u32) -> Inventory {
    let mixes: BTreeMap<&str, u16> = config
        .mixes
        .iter()
        .map(|mix| (mix.id.as_str(), mix.channels))
        .collect();
    Inventory {
        schema_version: 2,
        revision: 1,
        platform: Platform::Linux,
        evidence: Evidence::Simulated,
        sources: config
            .sources
            .iter()
            .map(|source| Observation {
                observed_id: source_key(&source.id),
                selector: source.selector.clone(),
                origin: Origin::External,
                format: Some(AudioFormat {
                    channels: SOURCE_CHANNELS,
                    sample_rate_hz: rate_hz,
                }),
            })
            .collect(),
        outputs: config
            .outputs
            .iter()
            .map(|output| OutputObservation {
                observed_id: output_key(&output.id),
                target: output.target.clone(),
                // Unknown mixes are rejected by plan() right after this.
                format: mixes.get(output.mix.as_str()).map(|&channels| AudioFormat {
                    channels,
                    sample_rate_hz: rate_hz,
                }),
            })
            .collect(),
        media_sessions: vec![],
        limits: BackendLimits::default(),
    }
}

/// Builds the worker's `apply` PLAN for `config` on `graph`. Real-device
/// links (consented mics, armed sinks) are not part of it; they travel only
/// in the worker's `links` op.
pub fn build(config: &Config, graph: &Graph, generation: u64) -> Result<Value, PlanError> {
    if !SUPPORTED_RATES_HZ.contains(&graph.rate_hz) {
        return Err(PlanError::new(
            "unsupported-rate",
            format!(
                "graph rate {} Hz; 0.1 supports 44100 and 48000 Hz",
                graph.rate_hz
            ),
        ));
    }
    if graph.max_frames == 0 || graph.max_frames > MAX_FRAMES {
        return Err(PlanError::new(
            "invalid-graph",
            format!(
                "graph block of {} frames is outside 1..={MAX_FRAMES}",
                graph.max_frames
            ),
        ));
    }
    if generation == 0 {
        return Err(PlanError::new(
            "invalid-generation",
            "positive generation required",
        ));
    }
    let mut seen = BTreeSet::new();
    for output in &config.outputs {
        if let Target::VirtualInput { endpoint_id } = &output.target {
            if !seen.insert(endpoint_id) {
                return Err(PlanError::new(
                    "duplicate-endpoint",
                    format!("two outputs target virtual input {endpoint_id}"),
                ));
            }
        }
    }
    if config.revision == 0 {
        return Err(PlanError::new(
            "invalid-config",
            "positive config revision required",
        ));
    }
    if config.mixes.is_empty() {
        return Err(PlanError::new(
            "invalid-config",
            "at least one mix required",
        ));
    }
    let mut config = config.clone();
    for mix in &mut config.mixes {
        mix.sample_rate_hz = graph.rate_hz;
    }
    let inventory = inventory(&config, graph.rate_hz);
    // plan() validates the config and gives the engine's slot order.
    let plan = crate::plan(&config, &inventory).map_err(|e| PlanError::new("invalid-config", e))?;
    if plan
        .sources
        .iter()
        .any(|s| s.status != ResolutionStatus::Selected)
        || plan
            .outputs
            .iter()
            .any(|o| o.status != ResolutionStatus::Selected)
    {
        return Err(PlanError::new(
            "invalid-config",
            "every source and output must resolve to its own key",
        ));
    }
    let mix_channels: BTreeMap<&str, u16> = config
        .mixes
        .iter()
        .map(|mix| (mix.id.as_str(), mix.channels))
        .collect();
    let mix_names: BTreeMap<&str, &str> = config
        .mixes
        .iter()
        .map(|mix| (mix.id.as_str(), mix.name.as_str()))
        .collect();

    worker_limits(&config)?;

    // `name` is only the last node-name part: the worker names the node
    // `mixyard.<instance>.<kind>.<name>` and accepts `[A-Za-z0-9_-]{1,64}`.
    // Names must be unique per kind, even if a plain id equals another id's
    // hash; a sink and a mic may share one.
    let mut names = BTreeSet::new();
    let mut unique = |kind: &str, name: String| {
        if names.insert(format!("{kind}.{name}")) {
            Ok(name)
        } else {
            Err(PlanError::new(
                "duplicate-endpoint",
                format!("two owned nodes would be named {kind}.{name}"),
            ))
        }
    };
    let mut virtual_sinks = Vec::new();
    let mut source_specs = Vec::new();
    for source in &plan.sources {
        if matches!(
            source.selector,
            Selector::App { .. } | Selector::CallReturn { .. }
        ) {
            virtual_sinks.push(json!({
                "key": source_key(&source.source),
                "name": unique("sink", name_part(&source.source))?,
                "description": description(format!("Mixyard: {}", source.source))?,
            }));
        }
        source_specs.push(json!({
            "observedId": source_key(&source.source),
            "encoding": "f32-le",
            "sampleRateHz": graph.rate_hz,
            "channels": channel_labels(SOURCE_CHANNELS),
            "mapping": channel_labels(SOURCE_CHANNELS),
        }));
    }
    let mut virtual_mics = Vec::new();
    let mut output_specs = Vec::new();
    for output in &plan.outputs {
        if let Target::VirtualInput { endpoint_id } = &output.target {
            virtual_mics.push(json!({
                "key": output_key(&output.id),
                "name": unique("mic", name_part(endpoint_id))?,
                "description": description(format!("Mixyard Mic: {}", mix_names[output.mix.as_str()]))?,
            }));
        }
        let channels = mix_channels[output.mix.as_str()];
        output_specs.push(json!({
            "observedId": output_key(&output.id),
            "sampleRateHz": graph.rate_hz,
            "channels": channel_labels(channels),
            "mapping": channel_labels(channels),
        }));
    }

    let limits = limits(&config, graph.max_frames).ok_or_else(|| {
        PlanError::new(
            "too-large",
            "engine budget overflows; reduce the configuration",
        )
    })?;
    let host = json!({
        "config": config,
        "inventory": inventory,
        "generation": generation,
        "clockId": 1,
        "maxFrames": graph.max_frames,
        "limits": limits,
        "sources": source_specs,
        "outputs": output_specs,
        // A missing or empty input is silence for that cycle, never a
        // terminal source loss (docs/linux-preview.md, real-time rules).
        "missingInput": "silence",
    });
    let host_bytes = serde_json::to_vec(&host)
        .expect("host request serializes to JSON")
        .len();
    if host_bytes > MAX_HOST_REQUEST_BYTES {
        return Err(PlanError::new(
            "too-large",
            format!("engine request of {host_bytes} bytes exceeds {MAX_HOST_REQUEST_BYTES}; reduce the configuration"),
        ));
    }
    Ok(json!({
        "virtualSinks": virtual_sinks,
        "virtualMics": virtual_mics,
        "host": host,
    }))
}

fn worker_text(what: &str, value: &str, max: usize) -> Result<(), PlanError> {
    let control = value.chars().any(|c| c.is_ascii_control());
    if value.is_empty() || value.len() > max || control {
        return Err(PlanError::new(
            "worker-limit",
            format!(
                "{what} has {} bytes{}; the session worker accepts 1..={max} bytes without control characters",
                value.len(),
                if control { " with control characters" } else { "" }
            ),
        ));
    }
    Ok(())
}

fn description(text: String) -> Result<String, PlanError> {
    worker_text("a node description", &text, WORKER_MAX_TEXT_BYTES)?;
    Ok(text)
}

/// Counts and texts the session worker can represent. Ids are not echoed
/// in messages because they may be long.
fn worker_limits(config: &Config) -> Result<(), PlanError> {
    for (what, count, max) in [
        ("sources", config.sources.len(), WORKER_MAX_ENDPOINTS),
        ("outputs", config.outputs.len(), WORKER_MAX_ENDPOINTS),
        ("sends", config.sends.len(), WORKER_MAX_CONTROLS),
        ("mixes", config.mixes.len(), WORKER_MAX_CONTROLS),
    ] {
        if count > max {
            return Err(PlanError::new(
                "worker-limit",
                format!("{count} {what}; the session worker accepts at most {max}"),
            ));
        }
    }
    // Keys carry source and output ids; control entries carry those and mix ids.
    for source in &config.sources {
        worker_text(
            "a source key",
            &source_key(&source.id),
            WORKER_MAX_KEY_BYTES,
        )?;
    }
    for output in &config.outputs {
        worker_text(
            "an output key",
            &output_key(&output.id),
            WORKER_MAX_KEY_BYTES,
        )?;
    }
    for mix in &config.mixes {
        worker_text("a mix id", &mix.id, WORKER_MAX_KEY_BYTES)?;
    }
    Ok(())
}

/// The graph-independent checks of `build`, for `audio-apply` before it
/// accepts a config. Builds at 48000 Hz with the largest block, which gives
/// the largest limits and request; a supported graph changes nothing else.
pub fn check(config: &Config) -> Result<(), PlanError> {
    let graph = Graph {
        rate_hz: 48_000,
        max_frames: MAX_FRAMES,
    };
    build(config, &graph, 1).map(|_| ())
}

/// Engine limits sized exactly for `config` at `max_frames` (F), mirroring
/// the checks in `adapters/engine/src/lib.rs` (`MxHost::new`) and
/// `audio::Processor64::compile`. With S = 2 * sources (stereo sources),
/// M = sum of mix channels and O = sum of output channels (each output has
/// its mix's channels):
///
/// - maxSources/maxMixes/maxSends/maxOutputs = the config's counts;
/// - maxBufferSamples = F * (2M + O)  (mix buffer + accumulator, output buffer);
/// - maxTotalBytes = 8F(M + 4S + 2O) + 16FS + 8 * maxBufferSamples
///   (the engine's PCM/state sum; nothing is left for DSP);
/// - maxDspWorkUnitsPerBlock = 0 (the preview attaches no DSP chains).
///
/// `tests/session_plan.rs` in the engine crate proves the engine accepts it.
fn limits(config: &Config, max_frames: usize) -> Option<Value> {
    let source_channels = config.sources.len().checked_mul(SOURCE_CHANNELS as usize)?;
    let mut mix_channels = 0usize;
    for mix in &config.mixes {
        mix_channels = mix_channels.checked_add(mix.channels as usize)?;
    }
    let mut output_channels = 0usize;
    for output in &config.outputs {
        let mix = config.mixes.iter().find(|m| m.id == output.mix)?;
        output_channels = output_channels.checked_add(mix.channels as usize)?;
    }
    let buffer_samples = mix_channels
        .checked_mul(2)?
        .checked_add(output_channels)?
        .checked_mul(max_frames)?;
    let scalar = mix_channels
        .checked_add(source_channels.checked_mul(4)?)?
        .checked_add(output_channels.checked_mul(2)?)?;
    let total_bytes = scalar
        .checked_mul(max_frames)?
        .checked_mul(8)?
        .checked_add(source_channels.checked_mul(max_frames)?.checked_mul(16)?)?
        .checked_add(buffer_samples.checked_mul(8)?)?;
    Some(json!({
        "maxSources": config.sources.len(),
        "maxMixes": config.mixes.len(),
        "maxSends": config.sends.len(),
        "maxOutputs": config.outputs.len(),
        "maxBufferSamples": buffer_samples,
        "maxTotalBytes": total_bytes,
        "maxDspWorkUnitsPerBlock": 0,
    }))
}

/// Absolute gain/mute values for the worker's `control` op, keyed by config ids.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Control {
    pub sends: Vec<SendLevel>,
    pub mixes: Vec<MixLevel>,
    pub outputs: Vec<OutputLevel>,
}
impl Control {
    pub fn is_empty(&self) -> bool {
        self.sends.is_empty() && self.mixes.is_empty() && self.outputs.is_empty()
    }
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SendLevel {
    pub source: String,
    pub mix: String,
    pub gain: f64,
    pub mute: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MixLevel {
    pub mix: String,
    pub gain: f64,
    pub mute: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OutputLevel {
    pub output: String,
    pub gain: f64,
    pub mute: bool,
}

/// `config` without its revision and level values. Two configs with equal
/// structure have the same entries in the same order.
fn structure(config: &Config) -> Value {
    let mut config = config.clone();
    config.revision = 0;
    for send in &mut config.sends {
        send.gain = 0.0;
        send.mute = false;
    }
    for mix in &mut config.mixes {
        mix.master = Gain {
            gain: 0.0,
            mute: false,
        };
    }
    for output in &mut config.outputs {
        output.gain = 0.0;
        output.mute = false;
    }
    serde_json::to_value(config).expect("config serializes to JSON")
}

/// The live `control` that turns `previous` into `next`, or None when
/// anything besides send gain/mute, mix master gain/mute and output
/// gain/mute differs (send set, topology, names, groups, selectors, targets,
/// even entry order); then a full apply is needed.
///
/// Every entry carries absolute `gain` and `mute`, as `mx_host_control_v1`
/// requires. Identical levels give `Some` with an empty `Control`; the
/// runtime never sends an empty control and acknowledges the revision itself.
///
/// Assumes `next` already passed `Config::validate` (gain range, headroom
/// and output peak); the engine applies the batch all-or-nothing.
pub fn control_delta(previous: &Config, next: &Config) -> Option<Control> {
    if structure(previous) != structure(next) {
        return None;
    }
    let mut control = Control::default();
    for (before, after) in previous.sends.iter().zip(&next.sends) {
        if before.gain != after.gain || before.mute != after.mute {
            control.sends.push(SendLevel {
                source: after.source.clone(),
                mix: after.mix.clone(),
                gain: after.gain,
                mute: after.mute,
            });
        }
    }
    for (before, after) in previous.mixes.iter().zip(&next.mixes) {
        if before.master != after.master {
            control.mixes.push(MixLevel {
                mix: after.id.clone(),
                gain: after.master.gain,
                mute: after.master.mute,
            });
        }
    }
    for (before, after) in previous.outputs.iter().zip(&next.outputs) {
        if before.gain != after.gain || before.mute != after.mute {
            control.outputs.push(OutputLevel {
                output: after.id.clone(),
                gain: after.gain,
                mute: after.mute,
            });
        }
    }
    Some(control)
}

#[cfg(test)]
mod tests;
