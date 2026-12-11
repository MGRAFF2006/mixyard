//! Live gain/mute control for a running host.
//!
//! A control thread validates a batch against the canonical policy (the same
//! `mixyard::plan` that admitted the host), computes every compiled send/output
//! coefficient and hands the complete snapshot to the audio thread through a
//! lock-free triple buffer. The audio thread adopts the newest snapshot at the
//! start of its next block and reports the adopted sequence through a seqlock.
//! The audio side never locks, allocates or performs I/O.
use super::*;
use std::cell::UnsafeCell;
use std::collections::BTreeSet;
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Bit in `Live::back` marking a published snapshot the audio thread has not read.
const FRESH: usize = 4;
const SLOT: usize = 3;

/// Gain ramp length for a host rate: 5 ms, at least one frame.
pub(super) fn ramp_frames(sample_rate_hz: u32) -> usize {
    (sample_rate_hz / 200).max(1) as usize
}

/// One complete set of effective coefficients, in processor order.
pub(super) struct Targets {
    pub sequence: u64,
    pub sends: Vec<f64>,
    pub outputs: Vec<f64>,
}

/// Control-thread state. Only `mx_host_control_v1` touches it, under the mutex.
struct Control {
    config: Config,
    inventory: Inventory,
    /// `(source id, mix id)` of each compiled send, in processor send order.
    send_ids: Vec<(String, String)>,
    sequence: u64,
    /// Triple-buffer slot the writer owns.
    write: usize,
}

pub(super) struct Live {
    control: Mutex<Control>,
    slots: [UnsafeCell<Targets>; 3],
    /// Slot index of the newest published snapshot, plus `FRESH` if unread.
    back: AtomicUsize,
    /// Seqlock over (applied_sequence, applied_frame); odd while writing.
    version: AtomicU64,
    applied_sequence: AtomicU64,
    applied_frame: AtomicU64,
    inactive: AtomicBool,
}

// SAFETY: each `slots` entry is owned by exactly one of writer, reader or
// `back` at any time. Ownership moves only through AcqRel swaps on `back`, so a
// slot is never read and written concurrently. Everything else is atomic or
// behind the mutex.
unsafe impl Sync for Live {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendLevel {
    source: String,
    mix: String,
    gain: f64,
    mute: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MixLevel {
    mix: String,
    gain: f64,
    mute: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputLevel {
    output: String,
    gain: f64,
    mute: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlRequest {
    #[serde(default)]
    sends: Vec<SendLevel>,
    #[serde(default)]
    mixes: Vec<MixLevel>,
    #[serde(default)]
    outputs: Vec<OutputLevel>,
}

/// Sends may boost up to `mixyard::MAX_SEND_GAIN` (+12 dB); mix masters and
/// output gains attenuate only (`max` 1). The planner re-checks both.
fn level(gain: f64, mute: bool, max: f64) -> Result<mixyard::Gain, (i32, String)> {
    if !gain.is_finite() || !(0.0..=max).contains(&gain) {
        return Err((
            MX_POLICY,
            format!("control: gain must be finite and in [0,{max}]"),
        ));
    }
    Ok(mixyard::Gain { gain, mute })
}

/// Effective coefficients from a plan, in processor order.
fn targets(
    plan: &mixyard::Plan,
    send_ids: &[(String, String)],
) -> Result<(Vec<f64>, Vec<f64>), String> {
    let sends = send_ids
        .iter()
        .map(|(source, mix)| {
            plan.sends
                .iter()
                .find(|send| &send.source == source && &send.mix == mix)
                .map(|send| send.effective_gain)
                .ok_or_else(|| format!("control: compiled send {source}->{mix} left the plan"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let outputs = plan
        .outputs
        .iter()
        .map(|output| output.effective_gain)
        .collect();
    Ok((sends, outputs))
}

impl Live {
    pub(super) fn new(
        config: Config,
        inventory: Inventory,
        processor: &Processor64,
    ) -> Result<Self, String> {
        let plan = processor.plan();
        let send_ids: Vec<_> = processor
            .send_edges()
            .map(|(source, mix)| {
                (
                    plan.sources[source].source.clone(),
                    plan.mixes[mix].id.clone(),
                )
            })
            .collect();
        let (sends, outputs) = targets(plan, &send_ids)?;
        let slot = || {
            UnsafeCell::new(Targets {
                sequence: 0,
                sends: sends.clone(),
                outputs: outputs.clone(),
            })
        };
        Ok(Self {
            control: Mutex::new(Control {
                config,
                inventory,
                send_ids,
                sequence: 0,
                write: 0,
            }),
            slots: [slot(), slot(), slot()],
            back: AtomicUsize::new(1),
            version: AtomicU64::new(0),
            applied_sequence: AtomicU64::new(0),
            applied_frame: AtomicU64::new(0),
            inactive: AtomicBool::new(false),
        })
    }

    /// The slot the audio thread initially owns; the writer owns 0, `back` 1.
    pub(super) const FIRST_READ: usize = 2;

    /// Control thread. Validates the whole batch, then publishes one snapshot.
    fn update(&self, request: ControlRequest) -> Result<u64, (i32, String)> {
        if request.sends.is_empty() && request.mixes.is_empty() && request.outputs.is_empty() {
            return Err((MX_INVALID, "control: no changes".into()));
        }
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if self.inactive.load(Ordering::Acquire) {
            return Err((MX_INACTIVE, "control: host revoked".into()));
        }
        let mut config = control.config.clone();
        let invalid = |text: String| (MX_INVALID, text);
        let mut seen = BTreeSet::new();
        for change in &request.sends {
            if !seen.insert(("send", change.source.as_str(), change.mix.as_str())) {
                return Err(invalid(format!(
                    "control: duplicate send {}->{}",
                    change.source, change.mix
                )));
            }
            let send = config
                .sends
                .iter_mut()
                .find(|send| send.source == change.source && send.mix == change.mix)
                .ok_or_else(|| {
                    invalid(format!(
                        "control: unknown send {}->{}",
                        change.source, change.mix
                    ))
                })?;
            let level = level(change.gain, change.mute, mixyard::MAX_SEND_GAIN)?;
            send.gain = level.gain;
            send.mute = level.mute;
        }
        for change in &request.mixes {
            if !seen.insert(("mix", change.mix.as_str(), "")) {
                return Err(invalid(format!("control: duplicate mix {}", change.mix)));
            }
            let mix = config
                .mixes
                .iter_mut()
                .find(|mix| mix.id == change.mix)
                .ok_or_else(|| invalid(format!("control: unknown mix {}", change.mix)))?;
            mix.master = level(change.gain, change.mute, 1.0)?;
        }
        for change in &request.outputs {
            if !seen.insert(("output", change.output.as_str(), "")) {
                return Err(invalid(format!(
                    "control: duplicate output {}",
                    change.output
                )));
            }
            let output = config
                .outputs
                .iter_mut()
                .find(|output| output.id == change.output)
                .ok_or_else(|| invalid(format!("control: unknown output {}", change.output)))?;
            let level = level(change.gain, change.mute, 1.0)?;
            output.gain = level.gain;
            output.mute = level.mute;
        }
        // The same planner that admitted the host: gain ranges, exclusions and
        // consent are checked on the complete resulting state. A peak above
        // full scale is a plan warning, not a rejection.
        let plan = mixyard::plan(&config, &control.inventory).map_err(|e| (MX_POLICY, e))?;
        let (sends, outputs) = targets(&plan, &control.send_ids).map_err(|e| (MX_POLICY, e))?;
        let sequence = control
            .sequence
            .checked_add(1)
            .ok_or((MX_INVALID, "control: sequence exhausted".to_string()))?;
        // SAFETY: the writer exclusively owns slot `write` (see `Sync` above).
        let slot = unsafe { &mut *self.slots[control.write].get() };
        slot.sequence = sequence;
        slot.sends.copy_from_slice(&sends);
        slot.outputs.copy_from_slice(&outputs);
        control.write = self.back.swap(control.write | FRESH, Ordering::AcqRel) & SLOT;
        control.config = config;
        control.sequence = sequence;
        Ok(sequence)
    }

    /// Audio thread only. Takes ownership of the newest unread snapshot.
    /// Wait-free: one load and at most one swap.
    ///
    /// # Safety
    /// Exactly one audio thread calls this, with its own `read` slot index.
    pub(super) unsafe fn take(&self, read: &mut usize) -> Option<&Targets> {
        if self.back.load(Ordering::Acquire) & FRESH == 0 {
            return None;
        }
        *read = self.back.swap(*read, Ordering::AcqRel) & SLOT;
        Some(&*self.slots[*read].get())
    }

    /// Audio thread only: `sequence` was used by a block starting at `frame`.
    pub(super) fn publish_applied(&self, sequence: u64, frame: u64) {
        let version = self.version.load(Ordering::Relaxed);
        self.version
            .store(version.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.applied_sequence.store(sequence, Ordering::Relaxed);
        self.applied_frame.store(frame, Ordering::Relaxed);
        self.version
            .store(version.wrapping_add(2), Ordering::Release);
    }

    fn applied(&self) -> (u64, u64) {
        loop {
            let before = self.version.load(Ordering::Acquire);
            if before & 1 == 0 {
                let sequence = self.applied_sequence.load(Ordering::Relaxed);
                let frame = self.applied_frame.load(Ordering::Relaxed);
                fence(Ordering::Acquire);
                if self.version.load(Ordering::Relaxed) == before {
                    return (sequence, frame);
                }
            }
            std::hint::spin_loop();
        }
    }

    /// Any thread. Later control calls return MX_INACTIVE.
    pub(super) fn deactivate(&self) {
        self.inactive.store(true, Ordering::Release);
    }
}

/// # Safety
/// Live context; any one or more non-audio threads, concurrently with the
/// graph owner's process/output calls but never with destroy. Byte and error
/// buffers are valid for their stated sizes.
#[no_mangle]
pub unsafe extern "C" fn mx_host_control_v1(
    host: *mut MxHost,
    bytes: *const u8,
    length: usize,
    sequence: *mut u64,
    error: *mut c_char,
    capacity: usize,
) -> i32 {
    error_text(error, capacity, "");
    if !sequence.is_null() {
        *sequence = 0;
    }
    let Some(host) = host.cast_const().as_ref() else {
        error_text(error, capacity, "control: null host");
        return MX_INVALID;
    };
    if sequence.is_null() || bytes.is_null() || length == 0 || length > MAX_REQUEST {
        error_text(
            error,
            capacity,
            "control: invalid arguments or request length",
        );
        return MX_INVALID;
    }
    let request =
        match serde_json::from_slice::<ControlRequest>(slice::from_raw_parts(bytes, length)) {
            Ok(request) => request,
            Err(message) => {
                error_text(
                    error,
                    capacity,
                    &format!("control: invalid request: {message}"),
                );
                return MX_INVALID;
            }
        };
    match host.live.update(request) {
        Ok(value) => {
            *sequence = value;
            MX_OK
        }
        Err((code, message)) => {
            error_text(error, capacity, &message);
            code
        }
    }
}

/// # Safety
/// Live context and valid out-pointers; any thread, concurrently with process.
#[no_mangle]
pub unsafe extern "C" fn mx_host_control_applied_v1(
    host: *const MxHost,
    sequence: *mut u64,
    first_frame: *mut u64,
) -> i32 {
    if sequence.is_null() || first_frame.is_null() {
        return MX_INVALID;
    }
    *sequence = 0;
    *first_frame = 0;
    let Some(host) = host.as_ref() else {
        return MX_INVALID;
    };
    let (applied, frame) = host.live.applied();
    *sequence = applied;
    *first_frame = frame;
    MX_OK
}
