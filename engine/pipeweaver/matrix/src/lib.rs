//! The N-mix matrix of the Mixyard engine daemon.
//!
//! Mixyard's audio core (`mixyard::audio::Processor`) renders every mix in one
//! PipeWire filter: each source feeds one stereo input pair, each mix leaves on
//! one stereo output pair, and every source-to-mix send has its own gain. A send
//! that does not exist is mix-minus: that source is never in that mix.
//!
//! This crate has no PipeWire dependency. The daemon's PipeWire thread owns a
//! [`Control`] and the filter's process callback owns the matching [`Rt`]:
//!
//! - Gain and mute changes travel to the callback as absolute, idempotent
//!   commands through a wait-free ring and ramp linearly over [`RAMP_MS`].
//! - A topology change (sources, mixes, which sends exist, ports, graph rate)
//!   compiles a new [`Core`] on the main loop and hands it over through a second
//!   ring. The callback swaps it in at the start of a cycle and returns the old
//!   one through a third ring, so it is freed on the main loop.
//! - The callback takes no locks, does no I/O and never allocates or frees.
//!   Errors never panic: the affected block is silent and a counter goes up.
//! - A source block with a NaN or infinite sample is dropped on its own; the
//!   other sources still play.

use mixyard::audio::{Limits, Pcm, Processor};
use mixyard::{
    AudioFormat, BackendLimits, Config, Evidence, Gain, Inventory, Mix, Observation, Origin,
    Platform, Selector, Send as PlanSend, Source,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Source input pairs one matrix can hold.
pub const MAX_SOURCES: usize = 64;
/// Mix output pairs one matrix can hold.
pub const MAX_MIXES: usize = 32;
/// Largest block the callback renders. PipeWire's largest quantum is 8192.
pub const MAX_FRAMES: usize = 8192;
/// Every gain or mute change ramps linearly over this time at the graph rate.
pub const RAMP_MS: u32 = 10;
/// A source sample beyond this (+120 dBFS), or not a number, drops the source
/// for that cycle: 64 such sources at +12 dB still sum to a finite value.
pub const MAX_INPUT: f32 = 1.0e6;

/// Room for every gain there can be, twice: one mute of a mix that goes into all others changes
/// most of them, which then ramp together.
const CMD_CAPACITY: usize = 2 * MAX_SOURCES * MAX_MIXES;
/// Cores published but not yet back on the main loop. The garbage ring holds
/// this many, so the callback can always return an old core without freeing it.
const CORES_IN_FLIGHT: usize = 4;
const NO_EDGE: u32 = u32::MAX;
const CHANNELS: usize = 2;

/// Index of an input or output port pair on the matrix filter. Ports are never
/// removed; a freed slot is reused by the next source or mix.
pub type Slot = u16;

/// Sources, mixes and which sends exist: what a compiled core depends on
/// besides ports and rate.
type Topology = (BTreeSet<Slot>, BTreeSet<Slot>, BTreeSet<(Slot, Slot)>);

/// One send: `source` into `mix` at linear `gain` (0 is silent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SendSpec {
    pub source: Slot,
    pub mix: Slot,
    pub gain: f32,
}

/// The complete desired matrix. Sources and mixes are slots; a pair without a
/// send is mix-minus.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub sources: Vec<Slot>,
    pub mixes: Vec<Slot>,
    pub sends: Vec<SendSpec>,
}

impl Spec {
    pub fn validate(&self) -> Result<(), String> {
        let mut sources = BTreeSet::new();
        for &slot in &self.sources {
            if slot as usize >= MAX_SOURCES || !sources.insert(slot) {
                return Err(format!("matrix: invalid or duplicate source slot {slot}"));
            }
        }
        let mut mixes = BTreeSet::new();
        for &slot in &self.mixes {
            if slot as usize >= MAX_MIXES || !mixes.insert(slot) {
                return Err(format!("matrix: invalid or duplicate mix slot {slot}"));
            }
        }
        let mut pairs = BTreeSet::new();
        for send in &self.sends {
            if !sources.contains(&send.source) || !mixes.contains(&send.mix) {
                return Err(format!(
                    "matrix: send {}->{} names an unknown slot",
                    send.source, send.mix
                ));
            }
            if !pairs.insert((send.source, send.mix)) {
                return Err(format!(
                    "matrix: duplicate send {}->{}",
                    send.source, send.mix
                ));
            }
            if !send.gain.is_finite() || send.gain < 0.0 {
                return Err(format!(
                    "matrix: send {}->{} gain must be finite and non-negative",
                    send.source, send.mix
                ));
            }
        }
        Ok(())
    }

    fn topology(&self) -> Topology {
        (
            self.sources.iter().copied().collect(),
            self.mixes.iter().copied().collect(),
            self.sends.iter().map(|s| (s.source, s.mix)).collect(),
        )
    }

    fn gains(&self) -> BTreeMap<(Slot, Slot), f32> {
        self.sends
            .iter()
            .map(|s| ((s.source, s.mix), s.gain))
            .collect()
    }
}

/// State the callback publishes for the main loop and the UI. All atomics.
#[derive(Debug)]
pub struct Shared {
    /// Largest absolute sample per mix slot since the last [`Shared::take_peak`],
    /// as f32 bits (non-negative floats order like their bits).
    mix_peaks: [AtomicU32; MAX_MIXES],
    /// The graph rate the callback saw when it differed from the core's rate.
    observed_rate: AtomicU32,
    pub cycles: AtomicU64,
    pub swaps: AtomicU64,
    pub commands: AtomicU64,
    /// Source blocks dropped because they held a NaN or infinite sample.
    pub dropped_sources: AtomicU64,
    /// Cycles written as silence: rate mismatch, oversized block or render error.
    pub silent_cycles: AtomicU64,
    /// Of those, cycles longer than [`MAX_FRAMES`] (a graph quantum above it).
    pub oversized_cycles: AtomicU64,
    pub render_errors: AtomicU64,
    /// Gain commands the callback has taken off the ring, applied or superseded.
    taken: AtomicU64,
    /// The core generation and `taken` as of the last cycle that rendered
    /// (not skipped or silenced): what [`Control::reached`] waits for.
    rendered_generation: AtomicU32,
    rendered_taken: AtomicU64,
    /// Audio time the callback has rendered, in nanoseconds at the rate it
    /// rendered at. Skipped or silenced cycles do not count: ramps do not
    /// advance in them.
    pub rendered_ns: AtomicU64,
    /// Old cores the callback had to leak instead of freeing on the RT thread.
    /// Stays 0 unless the in-flight accounting is broken.
    pub leaked_cores: AtomicU64,
    /// Cycles per source slot in which a compiled source had no input buffer
    /// on one of its ports (unlinked, or PipeWire delivered nothing).
    missing_inputs: [AtomicU64; MAX_SOURCES],
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            mix_peaks: std::array::from_fn(|_| AtomicU32::new(0)),
            observed_rate: AtomicU32::new(0),
            cycles: AtomicU64::new(0),
            swaps: AtomicU64::new(0),
            commands: AtomicU64::new(0),
            dropped_sources: AtomicU64::new(0),
            silent_cycles: AtomicU64::new(0),
            oversized_cycles: AtomicU64::new(0),
            render_errors: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            rendered_generation: AtomicU32::new(0),
            rendered_taken: AtomicU64::new(0),
            rendered_ns: AtomicU64::new(0),
            leaked_cores: AtomicU64::new(0),
            missing_inputs: std::array::from_fn(|_| AtomicU64::new(0)),
        })
    }

    /// Cycles in which source `slot` had no input buffer (see the field).
    pub fn missing_inputs(&self, slot: Slot) -> u64 {
        self.missing_inputs
            .get(slot as usize)
            .map_or(0, |count| count.load(Ordering::Relaxed))
    }

    /// Peak of one mix slot since the last call, then reset to zero.
    pub fn take_peak(&self, slot: Slot) -> f32 {
        self.mix_peaks
            .get(slot as usize)
            .map_or(0.0, |peak| f32::from_bits(peak.swap(0, Ordering::Relaxed)))
    }

    fn note_peak(&self, slot: usize, peak: f32) {
        if let Some(cell) = self.mix_peaks.get(slot) {
            cell.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Port buffers of the current cycle, one port at a time.
pub trait PortIo<P> {
    /// The input samples of `port` for this cycle, or None if it has none.
    fn input(&mut self, port: &P) -> Option<&[f32]>;
    /// The output buffer of `port` for this cycle, or None if it has none.
    fn output(&mut self, port: &P) -> Option<&mut [f32]>;
}

#[derive(Clone, Copy, Debug)]
struct Cmd {
    generation: u32,
    source: Slot,
    mix: Slot,
    gain: f32,
}

struct CoreSource {
    slot: usize,
    /// Index into the processor's plan sources.
    plan: usize,
    /// Interleaved stereo copy of this cycle's planar input.
    scratch: Vec<f32>,
}

/// A compiled matrix: the processor plus everything the callback needs to move
/// samples between ports and the processor. Built and freed on the main loop.
pub struct Core<P> {
    generation: u32,
    rate: u32,
    processor: Processor,
    sources: Vec<CoreSource>,
    /// Plan mix index per output slot, None for a slot without a mix.
    output_mix: Vec<Option<usize>>,
    /// Send index per `source_slot * MAX_MIXES + mix_slot`, NO_EDGE if absent.
    edge: Vec<u32>,
    inputs: Vec<Option<[P; 2]>>,
    outputs: Vec<Option<[P; 2]>>,
}

impl<P: Clone> Core<P> {
    fn compile(
        generation: u32,
        rate: u32,
        spec: &Spec,
        inputs: &[Option<[P; 2]>],
        outputs: &[Option<[P; 2]>],
    ) -> Result<Box<Self>, String> {
        spec.validate()?;
        let format = AudioFormat {
            channels: CHANNELS as u16,
            sample_rate_hz: rate,
        };
        let source_id = |slot: Slot| format!("s{slot}");
        let mix_id = |slot: Slot| format!("m{slot}");
        let selector = |slot: Slot| Selector::App {
            application_id: format!("matrix-input-{slot}"),
        };
        let config = Config {
            schema_version: 2,
            revision: 1,
            sources: spec
                .sources
                .iter()
                .map(|&slot| Source {
                    id: source_id(slot),
                    selector: selector(slot),
                })
                .collect(),
            mixes: spec
                .mixes
                .iter()
                .map(|&slot| Mix {
                    id: mix_id(slot),
                    name: mix_id(slot),
                    channels: CHANNELS as u16,
                    sample_rate_hz: rate,
                    master: Gain::default(),
                    exclude_groups: vec![],
                })
                .collect(),
            // Compiled at gain 0; the real gains (boost included) are set below
            // through the same entry point live changes use.
            sends: spec
                .sends
                .iter()
                .map(|send| PlanSend {
                    source: source_id(send.source),
                    mix: mix_id(send.mix),
                    gain: 0.0,
                    mute: false,
                })
                .collect(),
            outputs: vec![],
            media_controls: vec![],
        };
        let inventory = Inventory {
            schema_version: 2,
            revision: 1,
            platform: Platform::Linux,
            evidence: Evidence::NativeDiscovery,
            sources: spec
                .sources
                .iter()
                .map(|&slot| Observation {
                    observed_id: format!("matrix:{slot}"),
                    selector: selector(slot),
                    origin: Origin::External,
                    format: Some(format),
                })
                .collect(),
            outputs: vec![],
            media_sessions: vec![],
            limits: BackendLimits::default(),
        };
        let limits = Limits {
            max_frames: MAX_FRAMES,
            max_sources: MAX_SOURCES,
            max_mixes: MAX_MIXES,
            max_sends: MAX_SOURCES * MAX_MIXES,
            max_outputs: 0,
            // One f64 accumulator and one f32 mix buffer per mix.
            max_buffer_samples: MAX_FRAMES * CHANNELS * 2 * MAX_MIXES,
        };
        let mut processor = Processor::compile(&config, &inventory, rate, limits)?;
        let plan_source = |slot: Slot| {
            processor
                .plan()
                .sources
                .iter()
                .position(|s| s.source == source_id(slot))
                .ok_or_else(|| format!("matrix: source slot {slot} missing from plan"))
        };
        let plan_mix = |slot: Slot| {
            processor
                .plan()
                .mixes
                .iter()
                .position(|m| m.id == mix_id(slot))
                .ok_or_else(|| format!("matrix: mix slot {slot} missing from plan"))
        };
        let mut source_slot_of_plan = vec![0; spec.sources.len()];
        let mut sources = Vec::with_capacity(spec.sources.len());
        for &slot in &spec.sources {
            let plan = plan_source(slot)?;
            source_slot_of_plan[plan] = slot;
            sources.push(CoreSource {
                slot: slot as usize,
                plan,
                scratch: prefaulted(vec![0.0; MAX_FRAMES * CHANNELS]),
            });
        }
        let mut mix_slot_of_plan = vec![0; spec.mixes.len()];
        let mut output_mix = vec![None; outputs.len().max(MAX_MIXES)];
        for &slot in &spec.mixes {
            let plan = plan_mix(slot)?;
            mix_slot_of_plan[plan] = slot;
            output_mix[slot as usize] = Some(plan);
        }
        let mut edge = vec![NO_EDGE; MAX_SOURCES * MAX_MIXES];
        let edges: Vec<(usize, usize)> = processor.send_edges().collect();
        for (index, (source, mix)) in edges.into_iter().enumerate() {
            let key =
                source_slot_of_plan[source] as usize * MAX_MIXES + mix_slot_of_plan[mix] as usize;
            edge[key] = index as u32;
        }
        for send in &spec.sends {
            let index = edge[send.source as usize * MAX_MIXES + send.mix as usize];
            if index == NO_EDGE {
                return Err(format!(
                    "matrix: send {}->{} was not compiled",
                    send.source, send.mix
                ));
            }
            processor
                .set_send_gain(index as usize, send.gain as f64, 0)
                .map_err(|e| format!("matrix: send gain rejected: {e:?}"))?;
        }
        Ok(Box::new(Self {
            generation,
            rate,
            processor,
            sources,
            output_mix,
            edge,
            inputs: inputs.to_vec(),
            outputs: outputs.to_vec(),
        }))
    }
}

/// Fetch, and discard, this cycle's buffer of every input port not yet
/// `fetched`. PipeWire returns an input buffer to the port's mixer only after
/// the callback took it; a linked port that is skipped for a few cycles runs
/// the mixer out of buffers and stays silent until the graph renegotiates.
fn discard_inputs<P>(
    inputs: &[Option<[P; 2]>],
    fetched: &[bool; MAX_SOURCES],
    io: &mut impl PortIo<P>,
) {
    for (slot, ports) in inputs.iter().enumerate() {
        if fetched.get(slot).copied().unwrap_or(false) {
            continue;
        }
        for port in ports.iter().flatten() {
            let _ = io.input(port);
        }
    }
}

impl<P> Core<P> {
    /// A cycle that renders nothing: every input consumed, every output zero.
    fn skip(&self, io: &mut impl PortIo<P>) {
        discard_inputs(&self.inputs, &[false; MAX_SOURCES], io);
        self.silence(io);
    }

    fn silence(&self, io: &mut impl PortIo<P>) {
        for ports in self.outputs.iter().flatten() {
            for port in ports {
                if let Some(buffer) = io.output(port) {
                    buffer.fill(0.0);
                }
            }
        }
    }
}

fn ramp_frames(rate: u32) -> usize {
    (rate as u64 * RAMP_MS as u64 / 1000) as usize
}

/// Start a newly adopted core's sends where the old core's are now: a send both
/// cores render continues its fade where it is, with the frames it has left, if
/// both head to the same gain, and otherwise ramps over [`RAMP_MS`] from there
/// to its compiled gain; a new send fades in from silence. (A send only the old
/// core had stops at once; it goes with a removed source or mix.)
/// A fixed loop over the edge table: no allocation, locks or I/O.
fn carry_gains<P>(old: &mut Core<P>, new: &mut Core<P>) {
    let ramp = ramp_frames(new.rate);
    for key in 0..new.edge.len() {
        let index = new.edge[key];
        if index == NO_EDGE {
            continue;
        }
        let index = index as usize;
        let Some(target) = new.processor.send_ramp(index).map(|r| r.target) else {
            continue;
        };
        let (current, frames) = match old.edge.get(key) {
            Some(&old_index) if old_index != NO_EDGE => {
                match old.processor.send_ramp(old_index as usize) {
                    // The same time left, at the new core's rate.
                    Some(was) if was.target == target => (
                        was.current,
                        (was.remaining as u64 * new.rate as u64 / old.rate.max(1) as u64) as usize,
                    ),
                    Some(was) => (was.current, ramp),
                    None => (0.0, ramp),
                }
            }
            _ => (0.0, ramp),
        };
        if current == target {
            continue;
        }
        let _ = new.processor.set_send_gain(index, current, 0);
        let _ = new.processor.set_send_gain(index, target, frames.max(1));
    }
}

/// The callback side. Owned by the filter's process callback.
pub struct Rt<P> {
    core: Box<Core<P>>,
    next: rtrb::Consumer<Box<Core<P>>>,
    garbage: rtrb::Producer<Box<Core<P>>>,
    cmds: rtrb::Consumer<Cmd>,
    shared: Arc<Shared>,
}

impl<P> Rt<P> {
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    fn adopt_cores(&mut self) {
        while let Ok(next) = self.next.pop() {
            let mut old = std::mem::replace(&mut self.core, next);
            carry_gains(&mut old, &mut self.core);
            if let Err(rtrb::PushError::Full(old)) = self.garbage.push(old) {
                // Never free on the RT thread. Unreachable while the main loop
                // keeps at most CORES_IN_FLIGHT cores outstanding.
                std::mem::forget(old);
                self.shared.leaked_cores.fetch_add(1, Ordering::Relaxed);
            }
            self.shared.swaps.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmds.peek() {
            let generation = cmd.generation;
            if generation > self.core.generation {
                // Published after a core we have not adopted yet; seeing the
                // command means that core is visible now.
                self.adopt_cores();
                if generation > self.core.generation {
                    break;
                }
            }
            let Ok(cmd) = self.cmds.pop() else { break };
            self.shared.taken.fetch_add(1, Ordering::Release);
            if cmd.generation != self.core.generation {
                continue; // Superseded: the newer core was compiled with it.
            }
            let key = cmd.source as usize * MAX_MIXES + cmd.mix as usize;
            if let Some(&index) = self.core.edge.get(key)
                && index != NO_EDGE
            {
                // The core's rate after any adoption above.
                let ramp = ramp_frames(self.core.rate);
                let _ = self
                    .core
                    .processor
                    .set_send_gain(index as usize, cmd.gain as f64, ramp);
                self.shared.commands.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// One graph cycle of `frames` frames at graph rate `rate`.
    pub fn process(&mut self, rate: u32, frames: usize, io: &mut impl PortIo<P>) {
        if self.render_cycle(rate, frames, io) {
            // The core and commands this cycle rendered with. Only this thread
            // writes `taken`, so its own Relaxed load is exact.
            self.shared
                .rendered_generation
                .store(self.core.generation, Ordering::Release);
            self.shared
                .rendered_taken
                .store(self.shared.taken.load(Ordering::Relaxed), Ordering::Release);
            // After those: a reader that sees this time also sees them.
            // `rate` is the core's rate here.
            let ns = (frames as u64 * 1_000_000_000)
                .checked_div(rate as u64)
                .unwrap_or(0);
            self.shared.rendered_ns.fetch_add(ns, Ordering::Release);
        }
    }

    /// Whether the cycle rendered the core (and so advanced its ramps).
    fn render_cycle(&mut self, rate: u32, frames: usize, io: &mut impl PortIo<P>) -> bool {
        self.shared.cycles.fetch_add(1, Ordering::Relaxed);
        self.adopt_cores();
        self.drain_commands();

        let Self { core, shared, .. } = self;
        if rate != core.rate {
            // The main loop recompiles at this rate; silent until then.
            shared.observed_rate.store(rate, Ordering::Relaxed);
            shared.silent_cycles.fetch_add(1, Ordering::Relaxed);
            core.skip(io);
            return false;
        }
        if frames == 0 || frames > MAX_FRAMES {
            if frames > MAX_FRAMES {
                shared.oversized_cycles.fetch_add(1, Ordering::Relaxed);
            }
            shared.silent_cycles.fetch_add(1, Ordering::Relaxed);
            core.skip(io);
            return false;
        }

        let format = AudioFormat {
            channels: CHANNELS as u16,
            sample_rate_hz: core.rate,
        };
        let Core {
            processor,
            sources,
            inputs,
            ..
        } = &mut **core;
        let mut pcm: [Option<Pcm<'_, f32>>; MAX_SOURCES] = [None; MAX_SOURCES];
        let mut fetched = [false; MAX_SOURCES];
        let plan_sources = processor.plan().sources.len();
        for source in sources.iter_mut() {
            let Some(Some(ports)) = inputs.get(source.slot) else {
                continue;
            };
            if let Some(flag) = fetched.get_mut(source.slot) {
                *flag = true;
            }
            let scratch = &mut source.scratch[..frames * CHANNELS];
            let mut present = true;
            let mut finite = true;
            for (channel, port) in ports.iter().enumerate() {
                match io.input(port) {
                    Some(samples) if samples.len() >= frames => {
                        for (frame, &sample) in samples[..frames].iter().enumerate() {
                            // NaN fails this too.
                            finite &= sample.abs() <= MAX_INPUT;
                            scratch[frame * CHANNELS + channel] = sample;
                        }
                    }
                    _ => present = false,
                }
            }
            if !finite {
                // Drop only this source; the others still play. A huge
                // finite sample would overflow the sum and silence them.
                shared.dropped_sources.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if !present && let Some(count) = shared.missing_inputs.get(source.slot) {
                count.fetch_add(1, Ordering::Relaxed);
            }
            if present && let Some(slot) = pcm.get_mut(source.plan) {
                *slot = Some(Pcm {
                    format,
                    samples: scratch,
                });
            }
        }
        // Ports of slots outside the spec (not yet attached, or freed) too.
        discard_inputs(inputs, &fetched, io);
        if processor
            .render(frames, &pcm[..plan_sources.min(MAX_SOURCES)])
            .is_err()
        {
            shared.render_errors.fetch_add(1, Ordering::Relaxed);
            shared.silent_cycles.fetch_add(1, Ordering::Relaxed);
            core.silence(io);
            return false;
        }

        for (slot, ports) in core.outputs.iter().enumerate() {
            let Some(ports) = ports else { continue };
            let mix = core
                .output_mix
                .get(slot)
                .copied()
                .flatten()
                .and_then(|plan| core.processor.mix_samples(plan));
            for (channel, port) in ports.iter().enumerate() {
                let Some(buffer) = io.output(port) else {
                    continue;
                };
                match mix {
                    Some(mix) => {
                        for (frame, out) in buffer.iter_mut().take(frames).enumerate() {
                            *out = mix.get(frame * CHANNELS + channel).copied().unwrap_or(0.0);
                        }
                        if buffer.len() > frames {
                            buffer[frames..].fill(0.0);
                        }
                    }
                    None => buffer.fill(0.0),
                }
            }
            // From the rendered mix, so a mix no target plays still meters.
            if let Some(mix) = mix {
                let peak = mix
                    .iter()
                    .take(frames * CHANNELS)
                    .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
                shared.note_peak(slot, peak);
            }
        }
        true
    }
}

/// A published state of the matrix, see [`Control::mark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    generation: u32,
    pushed: u64,
}

/// The main-loop side: desired state, compilation and publication.
pub struct Control<P> {
    shared: Arc<Shared>,
    rate: u32,
    inputs: Vec<Option<[P; 2]>>,
    outputs: Vec<Option<[P; 2]>>,
    desired: Spec,
    /// Gains the callback has or will have: the newest core plus commands sent.
    sent: BTreeMap<(Slot, Slot), f32>,
    sent_topology: Option<(u32, Topology)>,
    /// Ports changed since the newest core.
    ports_changed: bool,
    generation: u32,
    in_flight: usize,
    /// Gain commands pushed onto the ring.
    pushed: u64,
    next: rtrb::Producer<Box<Core<P>>>,
    garbage: rtrb::Consumer<Box<Core<P>>>,
    cmds: rtrb::Producer<Cmd>,
}

/// A new matrix at `rate` with no sources, mixes or ports.
pub fn new<P: Clone>(rate: u32, shared: Arc<Shared>) -> Result<(Control<P>, Rt<P>), String> {
    let first = Core::compile(0, rate, &Spec::default(), &[], &[])?;
    let (next_tx, next_rx) = rtrb::RingBuffer::new(CORES_IN_FLIGHT);
    let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(CORES_IN_FLIGHT);
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(CMD_CAPACITY);
    let control = Control {
        shared: shared.clone(),
        rate,
        inputs: vec![],
        outputs: vec![],
        desired: Spec::default(),
        sent: BTreeMap::new(),
        sent_topology: Some((rate, Spec::default().topology())),
        ports_changed: false,
        generation: 0,
        in_flight: 0,
        pushed: 0,
        next: next_tx,
        garbage: garbage_rx,
        cmds: cmd_tx,
    };
    let rt = Rt {
        core: first,
        next: next_rx,
        garbage: garbage_tx,
        cmds: cmd_rx,
        shared,
    };
    Ok((control, rt))
}

impl<P: Clone> Control<P> {
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Whether everything desired has gone out to the callback: every port,
    /// the desired topology at the current rate, and every gain. False while a
    /// full ring holds something back for [`Control::tick`].
    pub fn published(&self) -> bool {
        !self.ports_changed
            && self.sent_topology.as_ref() == Some(&(self.rate, self.desired.topology()))
            && self.sent == self.desired.gains()
    }

    /// The point the callback must reach to render what has been published.
    pub fn mark(&self) -> Mark {
        Mark {
            generation: self.generation,
            pushed: self.pushed,
        }
    }

    /// Whether the callback has rendered a cycle with the core and every
    /// command of `mark` (a cycle it skipped or silenced does not count:
    /// adopting a core at the wrong rate plays nothing).
    pub fn reached(&self, mark: Mark) -> bool {
        let rendered = self.shared.rendered_generation.load(Ordering::Acquire);
        rendered.wrapping_sub(mark.generation) < 1 << 31
            && self.shared.rendered_taken.load(Ordering::Acquire) >= mark.pushed
    }

    /// Whether the callback renders exactly the desired matrix: published, and
    /// reached. Links to a slot wait for this (through a [`Mark`]), so a reused
    /// slot never carries its previous owner's sends, and a fade has started.
    pub fn settled(&self) -> bool {
        self.published() && self.reached(self.mark())
    }

    /// The rate the newest core renders at.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Register the port pair of input `slot` (a source).
    pub fn set_input_ports(&mut self, slot: Slot, ports: [P; 2]) {
        set_slot(&mut self.inputs, slot, ports);
        self.ports_changed = true;
    }

    /// Register the port pair of output `slot` (a mix).
    pub fn set_output_ports(&mut self, slot: Slot, ports: [P; 2]) {
        set_slot(&mut self.outputs, slot, ports);
        self.ports_changed = true;
    }

    /// Make `spec` the desired matrix. Gain-only changes become ramped commands;
    /// anything else publishes a newly compiled core. Nothing is lost when a
    /// ring is full: [`Control::tick`] retries.
    /// A spec that validates but does not compile is refused and the previous
    /// one stays desired, so [`Control::tick`] does not retry it forever.
    pub fn apply(&mut self, spec: Spec) -> Result<(), String> {
        spec.validate()?;
        let previous = std::mem::replace(&mut self.desired, spec);
        let result = self.publish();
        if result.is_err() {
            self.desired = previous;
        }
        result
    }

    /// Housekeeping on the main loop: free returned cores, follow a graph rate
    /// change, and retry anything a full ring held back. Call it periodically.
    pub fn tick(&mut self) -> Result<(), String> {
        let observed = self.shared.observed_rate.swap(0, Ordering::Relaxed);
        if observed != 0 && observed != self.rate {
            self.rate = observed;
        }
        self.publish()
    }

    fn reclaim(&mut self) {
        while let Ok(old) = self.garbage.pop() {
            drop(old);
            self.in_flight = self.in_flight.saturating_sub(1);
        }
    }

    fn publish(&mut self) -> Result<(), String> {
        self.reclaim();
        let topology = (self.rate, self.desired.topology());
        if self.ports_changed || self.sent_topology.as_ref() != Some(&topology) {
            if self.in_flight >= CORES_IN_FLIGHT - 1 || self.next.slots() == 0 {
                self.sent_topology = None; // Retry on the next tick.
                return Ok(());
            }
            let generation = self.generation.wrapping_add(1);
            let core = Core::compile(
                generation,
                self.rate,
                &self.desired,
                &self.inputs,
                &self.outputs,
            )?;
            if self.next.push(core).is_err() {
                self.sent_topology = None;
                return Ok(());
            }
            self.generation = generation;
            self.in_flight += 1;
            self.ports_changed = false;
            self.sent_topology = Some(topology);
            self.sent = self.desired.gains();
            return Ok(());
        }
        for (key, gain) in self.desired.gains() {
            if self.sent.get(&key) == Some(&gain) {
                continue;
            }
            let cmd = Cmd {
                generation: self.generation,
                source: key.0,
                mix: key.1,
                gain,
            };
            if self.cmds.push(cmd).is_err() {
                // Full: the rest goes out on the next tick.
                return Ok(());
            }
            self.pushed += 1;
            self.sent.insert(key, gain);
        }
        Ok(())
    }
}

fn set_slot<P>(list: &mut Vec<Option<[P; 2]>>, slot: Slot, ports: [P; 2]) {
    let slot = slot as usize;
    if list.len() <= slot {
        list.resize_with(slot + 1, || None);
    }
    list[slot] = Some(ports);
}

/// Write every page of a fresh zeroed buffer once, on the main loop, so the
/// audio thread's first cycle with a new core takes no page faults.
fn prefaulted(mut buffer: Vec<f32>) -> Vec<f32> {
    mixyard::audio::touch_pages(&mut buffer);
    buffer
}

/// Linear gain of a send level in dB: −90 dB and below is silence.
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -90.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}
