use anyhow::Result;
use pipeweaver_pipewire::{FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};
use rt_ring::{Consumer, Producer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

// This should never get filled up, but needs to be larger than our maximum configurable quantum
// (4096 frames), otherwise we cannot populate fast enough for the read rate.
// Mixyard: the playback side holds up to twice a capture and a playback cycle, so that must fit
// for PipeWire's largest quantum (8192 frames) on both sides, with room to spare.
pub const BRIDGE_BUFFER_SIZE: usize = 65536;

// PipeWire's largest quantum: the filter callback never passes a longer cycle.
const MAX_FRAMES: usize = 8192;

// Mixyard: state the two sides share. They follow different drivers (the device's and
// Mixyard's), so their cycles can differ in length, drift against each other and run on
// different threads.
#[derive(Default)]
pub struct BridgeState {
    // The length of the capture side's last cycle, for the playback side to size its reserve.
    // Stored before that cycle's samples are pushed.
    cycle: AtomicUsize,
    // Set when the capture side skipped a cycle because a ring had no room: what the rings hold
    // is then older than the skipped audio.
    stale: AtomicBool,
    // The driver of the capture side's last cycle.
    driver: AtomicU32,
}

pub type BridgeCycle = Arc<BridgeState>;

/// A bridge has no parameters: this is the control side of both halves. The halves below run
/// in their filters' process callbacks, on PipeWire's real-time data thread.
pub struct BridgeControl;

impl FilterHandler for BridgeControl {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![]
    }
    fn get_property(&self, _: u32) -> FilterProperty {
        panic!("Attempted to get non-existent property");
    }
    fn set_property(&mut self, _: u32, _: FilterValue) -> Result<String> {
        anyhow::bail!("Attempted to set non-existent property");
    }
}

// Capture Side, should be linked to the physical device
pub struct BridgeCaptureFilter {
    producers: Vec<Producer>, // one per channel
    cycle: BridgeCycle,
}

impl BridgeCaptureFilter {
    pub fn new(producers: Vec<Producer>, cycle: BridgeCycle) -> (BridgeControl, Self) {
        (BridgeControl, Self { producers, cycle })
    }
}

impl FilterProcessor for BridgeCaptureFilter {
    fn set_driver(&mut self, driver: u32) {
        self.cycle.driver.store(driver, Ordering::Relaxed);
    }

    fn process_samples(&mut self, inputs: &[&[f32]], _outputs: &mut [&mut [f32]]) {
        // Mixyard: every channel's ring takes the same number of samples each cycle, so the
        // channels stay aligned. A port that is not linked yet gets silence of the cycle's
        // length, rather than falling behind for the bridge's life (#165): the filter callback
        // pads a missing or short input with silence, and so does the loop below.
        let frames = inputs.iter().map(|input| input.len()).max().unwrap_or(0);
        if frames == 0 {
            return;
        }
        // A full ring would overwrite its oldest samples. Never let it: the playback side may be
        // reading another channel's ring at that moment, and the channels would end up skewed.
        // Skip the cycle on every channel instead (nothing is reading in time anyway).
        if self
            .producers
            .iter()
            .any(|producer| producer.capacity() - producer.available() <= frames)
        {
            self.cycle.stale.store(true, Ordering::Relaxed);
            return;
        }
        self.cycle.cycle.store(frames, Ordering::Release);
        for (producer, input) in self.producers.iter().zip(inputs) {
            producer.push_slice(input);
            for _ in input.len()..frames {
                producer.push(0.0);
            }
        }
    }
}

// Mixyard: drift correction (#170). Two devices' clocks never run at quite the same rate, so on
// different drivers the reserve slowly grows or shrinks. While it is outside its band, the playback
// side reads the signal one part in PHASES (0.1 %, under two cents of pitch) faster or slower,
// interpolating between samples; otherwise it copies samples unchanged.
const PHASES: usize = 1024;
// The interpolation filter's length: flat to about 20 kHz at 48 kHz.
const TAPS: usize = 32;
// The samples the filter needs ahead of the one it plays: the bridge's added latency.
const LOOKAHEAD: usize = TAPS / 2 + 1;
// How long the reserve is watched before each decision, in frames: about a second.
const WINDOW: usize = 48000;
// Samples kept besides, for a cycle that comes late (2.7 ms) and because a decision is only made
// once in a window, in which correction and drift move the reserve by 60 samples.
const SLACK: usize = 128;

/// What must be left after a cycle beyond the difference in how the cycles fall: a quarter of a
/// capture cycle much longer than the playback cycle, for when it comes late.
fn lateness(capture: usize, playback: usize) -> usize {
    SLACK.max((capture / 4).saturating_sub(playback))
}

/// For each step of 1/[`PHASES`] between two samples, the filter's weights: a sinc under a Kaiser
/// window.
static KERNEL: LazyLock<Vec<[f32; TAPS]>> = LazyLock::new(|| {
    let bessel = |x: f64| {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1..32 {
            term *= (x / 2.0 / f64::from(k)).powi(2);
            sum += term;
        }
        sum
    };
    let half = (TAPS / 2) as f64;
    (0..PHASES)
        .map(|phase| {
            let at = half - 1.0 + phase as f64 / PHASES as f64;
            let weights: [f64; TAPS] = std::array::from_fn(|tap| {
                let x = tap as f64 - at;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                sinc * bessel(8.0 * (1.0 - (x / half).powi(2)).max(0.0).sqrt())
            });
            let sum: f64 = weights.iter().sum();
            weights.map(|weight| (weight / sum) as f32)
        })
        .collect()
});

/// The lowest reserve left after a cycle, over [`WINDOW`] frames of unchanged cycle lengths.
struct Margin {
    cycles: (usize, usize), // capture, playback
    frames: usize,
    lowest: usize,
}

impl Margin {
    fn restart(&mut self, cycles: (usize, usize)) {
        *self = Self {
            cycles,
            frames: 0,
            lowest: usize::MAX,
        };
    }

    /// Which way to correct from here on, once the window is over: 1 reads faster, -1 slower.
    fn record(&mut self, left: usize) -> Option<isize> {
        let (capture, playback) = self.cycles;
        self.lowest = self.lowest.min(left);
        self.frames += playback;
        if self.frames < WINDOW {
            return None;
        }
        // As the cycles fall ever differently against each other, the reserve moves in steps of
        // the shorter one: with cycles of one length it stays the same for minutes, then changes
        // by a whole cycle at once. So one step more must always be left.
        let shorter = capture.min(playback);
        let low = shorter + lateness(capture, playback);
        let high = low + shorter.max(SLACK);
        let step = if self.lowest < low {
            -1
        } else if self.lowest >= high {
            1
        } else {
            0
        };
        self.restart(self.cycles);
        Some(step)
    }
}

// Playback side, should be linked to the pipeweaver node tree
pub struct BridgePlaybackFilter {
    consumers: Vec<Consumer>, // one per channel
    cycle: BridgeCycle,
    // Mixyard: where samples for a port that is not linked yet are popped and dropped.
    discard: Vec<f32>,
    // Mixyard: false until the reserve is held, and again after running short or unlinked.
    playing: bool,
    driver: u32,
    margin: Margin,
    // The correction: 1 reads faster, -1 slower.
    step: isize,
    // How far between two samples the next output frame lies, in 1/PHASES. While correcting it
    // moves by `step` each frame, and afterwards on until it is back at 0.
    phase: usize,
    // The direction `phase` moves in.
    direction: isize,
    // Per channel: the last TAPS samples read, then room for a cycle's new ones.
    lines: Vec<Vec<f32>>,
    kernel: &'static [[f32; TAPS]],
}

impl BridgePlaybackFilter {
    pub fn new(consumers: Vec<Consumer>, cycle: BridgeCycle) -> (BridgeControl, Self) {
        let line = vec![0.0; TAPS + MAX_FRAMES + MAX_FRAMES / PHASES + 1];
        let mut margin = Margin {
            cycles: (0, 0),
            frames: 0,
            lowest: 0,
        };
        margin.restart((0, 0));
        let playback = Self {
            lines: vec![line; consumers.len()],
            consumers,
            cycle,
            discard: vec![0.0; MAX_FRAMES],
            playing: false,
            driver: 0,
            margin,
            step: 0,
            phase: 0,
            direction: 1,
            kernel: &KERNEL,
        };
        (BridgeControl, playback)
    }

    /// Forget the samples before a gap, which the interpolation would still play.
    fn forget(&mut self) {
        for line in &mut self.lines {
            line[..TAPS].fill(0.0);
        }
    }

    /// How many samples to read this cycle: what the rings must have, and what stays in them.
    /// Returns (samples to drop first, samples to play).
    /// `apart`: the two sides follow different drivers.
    fn take(
        &mut self,
        channels: usize,
        frames: usize,
        wanted: usize,
        apart: bool,
    ) -> (usize, usize) {
        let held = |consumers: &[Consumer]| {
            consumers
                .iter()
                .take(channels)
                .map(|consumer| consumer.available())
                .min()
                .unwrap_or(0)
        };
        let mut available = held(&self.consumers);

        // The reserve is one capture cycle plus one playback cycle: enough that each cycle here
        // finds its samples however the two sides' cycles fall against each other. A capture
        // cycle much longer than the playback cycle leaves a quarter of itself instead, for when
        // it comes late. On different drivers it starts where the correction keeps it, so that
        // nothing runs dry before the first decision.
        // Read after `available`: a cycle's length is stored before its samples are pushed.
        let capture = match self.cycle.cycle.load(Ordering::Acquire) {
            0 => frames,
            capture => capture,
        };
        let reserve = if apart {
            capture + frames + capture.min(frames) + lateness(capture, frames)
        } else {
            capture + frames.max(capture / 4)
        };
        // The capture side skipped cycles while this side stalled: start again from live audio.
        if self.cycle.stale.load(Ordering::Relaxed) {
            self.playing = false;
        }
        if !self.playing {
            // Start from the reserve itself, so that both orders of the two sides stay within
            // the bounds below.
            let excess = available.saturating_sub(reserve);
            for consumer in self.consumers.iter().take(channels) {
                discard(consumer, &mut self.discard, excess);
            }
            available -= excess;
            // Looked at after the drop made room, so that no cycle is skipped from here on.
            if self.cycle.stale.swap(false, Ordering::Relaxed) {
                // The rings hold audio from before a gap: drop it and wait for live samples.
                self.forget();
                return (available, 0);
            }
            if available < reserve {
                return (0, 0);
            }
            self.forget();
            self.playing = true;
            self.step = 0;
            self.margin.restart((capture, frames));
        }
        // Twice the reserve is more than the two sides' cycles leave by themselves. More is what
        // the capture side pushed before these outputs were linked, or what a much shorter cycle
        // leaves over; it is dropped down to the reserve rather than kept as latency.
        let slack = if apart { SLACK } else { 0 };
        let backlog = if available > 2 * (reserve + slack) {
            available - reserve
        } else {
            0
        };
        let ready = (available - backlog).min(wanted);
        if ready < wanted {
            // Ran short (a stalled device): build the reserve again before playing on.
            self.playing = false;
        }

        if !apart || self.margin.cycles != (capture, frames) || backlog > 0 {
            self.step = 0;
            self.margin.restart((capture, frames));
        } else if let Some(step) = self.margin.record(available - ready) {
            self.step = step;
        }
        (backlog, ready)
    }
}

impl FilterProcessor for BridgePlaybackFilter {
    // Mixyard: an unlinked output is an empty slice, so that with every output unlinked the
    // rings are left alone and the reserve is built again on relink (below).
    fn unlinked_outputs_empty(&self) -> bool {
        true
    }

    fn set_driver(&mut self, driver: u32) {
        self.driver = driver;
    }

    fn process_samples(&mut self, _inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        // Mixyard: take the same number of samples from every channel. A port with no buffer
        // (an empty output) drops its share; a short ring plays silence after its samples
        // instead of what the buffer held before.
        let frames = outputs.iter().map(|output| output.len()).max().unwrap_or(0);
        if frames == 0 || frames > MAX_FRAMES {
            self.playing = false;
            self.phase = 0;
            self.forget();
            silence(outputs);
            return;
        }

        // On one driver the two sides cannot drift: the copy is exact, once a correction from
        // before has moved on to a whole sample.
        let apart = self.driver != self.cycle.driver.load(Ordering::Relaxed);
        if !apart {
            self.step = 0;
        }
        // Where each output frame lies: `moving` frames move on by a phase each.
        if self.step != 0 {
            self.direction = self.step;
        }
        let moving = match (self.step, self.phase) {
            (0, 0) => 0,
            (0, phase) if self.direction > 0 => frames.min(PHASES - phase),
            (0, phase) => frames.min(phase),
            _ => frames,
        };
        let (phase, direction) = (self.phase as isize, self.direction);
        let position = |frame: usize| {
            let moved = phase + direction * frame.min(moving) as isize;
            let whole = frame.wrapping_add_signed(moved.div_euclid(PHASES as isize));
            (whole, moved.rem_euclid(PHASES as isize) as usize)
        };
        let (wanted, next) = position(frames);
        self.phase = next;

        let (backlog, ready) = self.take(outputs.len(), frames, wanted, apart);
        for ((consumer, line), output) in self
            .consumers
            .iter()
            .zip(&mut self.lines)
            .zip(outputs.iter_mut())
        {
            discard(consumer, &mut self.discard, backlog);
            let read = consumer.pop_slice(&mut line[TAPS..TAPS + ready]);
            line[TAPS + read..TAPS + wanted].fill(0.0);
            if moving == 0 {
                let start = TAPS - LOOKAHEAD;
                output.copy_from_slice(&line[start..start + output.len()]);
            } else {
                for (frame, sample) in output.iter_mut().enumerate() {
                    let (whole, phase) = position(frame);
                    *sample = if phase == 0 {
                        line[whole + TAPS - LOOKAHEAD]
                    } else {
                        line[whole..whole + TAPS]
                            .iter()
                            .zip(&self.kernel[phase])
                            .map(|(sample, weight)| sample * weight)
                            .sum()
                    };
                }
            }
            line.copy_within(wanted..wanted + TAPS, 0);
        }
    }
}

fn silence(outputs: &mut [&mut [f32]]) {
    for output in outputs.iter_mut() {
        output.fill(0.0);
    }
}

fn discard(consumer: &Consumer, scratch: &mut [f32], mut count: usize) {
    while count > 0 {
        let chunk = count.min(scratch.len());
        let popped = consumer.pop_slice(&mut scratch[..chunk]);
        if popped == 0 {
            break;
        }
        count -= popped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rings() -> (Vec<Producer>, Vec<Consumer>) {
        (0..2).map(|_| rt_ring::new(64)).unzip()
    }

    fn drain(consumer: &Consumer) -> Vec<f32> {
        std::iter::from_fn(|| consumer.pop()).collect()
    }

    /// Both sides of a bridge, and what each output has played.
    struct Bench {
        capture: BridgeCaptureFilter,
        playback: BridgePlaybackFilter,
        next: f32,
        played: [Vec<f32>; 2],
    }

    impl Bench {
        fn new(ring: usize) -> Self {
            let (producers, consumers) = (0..2).map(|_| rt_ring::new(ring)).unzip();
            let cycle = BridgeCycle::default();
            Self {
                capture: BridgeCaptureFilter::new(producers, cycle.clone()).1,
                playback: BridgePlaybackFilter::new(consumers, cycle).1,
                next: 0.0,
                played: Default::default(),
            }
        }

        /// A capture cycle of 1.0, 2.0, 3.0 and so on.
        fn push(&mut self, frames: usize) {
            let block: Vec<f32> = (1..=frames).map(|i| self.next + i as f32).collect();
            self.next += frames as f32;
            self.capture.process_samples(&[&block, &block], &mut []);
        }

        fn play(&mut self, left: usize, right: usize) {
            let (mut left, mut right) = (vec![99.0; left], vec![99.0; right]);
            self.playback
                .process_samples(&[], &mut [&mut left, &mut right]);
            self.played[0].extend(left);
            self.played[1].extend(right);
        }
    }

    /// The interpolation filter's silence, then the samples from `first` on.
    fn delayed_from(first: usize, frames: usize) -> Vec<f32> {
        let samples = (first..).map(|i| i as f32);
        std::iter::repeat_n(0.0, LOOKAHEAD)
            .chain(samples)
            .take(frames)
            .collect()
    }

    #[test]
    fn a_channel_linked_a_cycle_later_stays_aligned() {
        let (producers, consumers) = rings();
        let (_, mut capture) = BridgeCaptureFilter::new(producers, BridgeCycle::default());
        let left = [1.0, 2.0, 3.0, 4.0];
        let right: [f32; 0] = [];
        capture.process_samples(&[&left, &right], &mut []);
        let left = [5.0, 6.0, 7.0, 8.0];
        let right = [5.0, 6.0, 7.0, 8.0];
        capture.process_samples(&[&left, &right], &mut []);

        assert_eq!(
            drain(&consumers[0]),
            [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]
        );
        assert_eq!(
            drain(&consumers[1]),
            [0.0, 0.0, 0.0, 0.0, 5.0, 6.0, 7.0, 8.0]
        );
    }

    #[test]
    fn an_output_linked_a_cycle_later_stays_aligned() {
        let mut bench = Bench::new(64);
        bench.push(4);
        bench.push(4);
        bench.play(4, 0);
        for _ in 0..10 {
            bench.push(4);
            bench.play(4, 4);
        }
        assert_eq!(bench.played[0], delayed_from(1, 44));
        assert_eq!(bench.played[1], bench.played[0][4..]);
    }

    #[test]
    fn playback_gets_unlinked_outputs_as_empty_slices() {
        // The filter callback passes an unlinked output as an empty slice only when asked;
        // the restart below depends on it. (Capture has no outputs.)
        let (_, consumers) = rings();
        let (_, playback) = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        assert!(playback.unlinked_outputs_empty());
    }

    #[test]
    fn relinking_after_an_unlink_restarts_from_the_reserve() {
        let mut bench = Bench::new(64);
        // The reserve is a capture and a playback cycle: 8 samples.
        bench.push(4);
        bench.push(4);
        bench.play(4, 4);
        // Both outputs unlinked (empty, as the filter callback passes them): the rings are
        // left alone while the capture side goes on.
        for _ in 0..3 {
            bench.push(4);
            bench.play(0, 0);
        }
        bench.played = Default::default();
        // Relinked: the backlog is dropped down to the reserve, on both channels alike.
        for _ in 0..10 {
            bench.play(4, 4);
            bench.push(4);
        }
        assert_eq!(bench.played[0], delayed_from(13, 40));
        assert_eq!(bench.played[1], bench.played[0]);
    }

    #[test]
    fn a_backlog_from_before_the_link_is_dropped() {
        let mut bench = Bench::new(64);
        for _ in 0..8 {
            bench.push(4);
        }
        // Dropped down to the reserve of two cycles, the last 8 of 32 samples.
        for _ in 0..10 {
            bench.play(4, 4);
            bench.push(4);
        }
        assert_eq!(bench.played[0], delayed_from(25, 40));
        assert_eq!(bench.played[1], bench.played[0]);
    }

    #[test]
    fn a_short_ring_plays_silence_after_its_samples_on_both_channels() {
        let (producers, consumers) = rings();
        producers[0].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
        producers[1].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        let (_, mut playback) = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let (mut left, mut right) = (vec![], vec![]);
        for frames in [4, 6, 6, 6, 6, 6] {
            let (mut l, mut r) = (vec![99.0; frames], vec![99.0; frames]);
            playback.process_samples(&[], &mut [&mut l, &mut r]);
            left.extend(l);
            right.extend(r);
        }
        let mut expected = delayed_from(1, LOOKAHEAD + 8);
        expected.resize(34, 0.0);
        assert_eq!(left, expected);
        assert_eq!(right, expected);
    }

    /// Runs `events` in order: `c` is one capture cycle of `capture` frames, `p` one playback
    /// cycle of `playback` frames. Returns what each channel played.
    fn run(events: &str, capture: usize, playback: usize) -> (Vec<f32>, Vec<f32>) {
        let mut bench = Bench::new(64);
        for event in events.chars() {
            if event == 'c' {
                bench.push(capture);
            } else {
                bench.play(playback, playback);
            }
        }
        let [left, right] = bench.played;
        (left, right)
    }

    /// Asserts that, once playback starts, both channels play every sample once, and returns the
    /// first sample played.
    fn assert_continuous(events: &str, capture: usize, playback: usize) -> f32 {
        let (left, right) = run(events, capture, playback);
        assert_eq!(left, right, "{events}");
        let start = left.iter().position(|s| *s != 0.0).expect("nothing played");
        let first = left[start];
        for (i, sample) in left[start..].iter().enumerate() {
            assert_eq!(*sample, first + i as f32, "{events}: gap or skip at {i}");
        }
        first
    }

    #[test]
    fn a_change_of_order_neither_drops_nor_repeats_a_sample() {
        // One driver: each cycle runs both sides, capture first (`cp`) or playback first (`pc`).
        for events in [
            "cpcpcpcppcpcpcpccppccppccpcp",
            "pcpcpccpcpcpcppcpcpccpcpcp",
            "ccpcpcpcpccpcpcppcpc",
            "cccccpcpcpcppcpccpcp",
            // A backlog at the start, then playback-first cycles, then capture-first ones.
            "ccccpcpcpccpcpcp",
        ] {
            assert_continuous(events, 4, 4);
        }
    }

    #[test]
    fn cycles_of_different_lengths_neither_drop_nor_repeat_a_sample() {
        // Two drivers: capture cycles of 8 frames against playback cycles of 2, and the reverse,
        // with the cycles falling differently against each other.
        assert_continuous("cppppcppppcpppcpppppcppppcpppp", 8, 2);
        assert_continuous("ccccpccccpcccpcccccpccccpccccp", 2, 8);
    }

    #[test]
    fn a_full_ring_skips_cycles_and_plays_only_what_came_after() {
        // The rings (64 samples) fill while no output is linked: the eighth cycle of 8 frames
        // (57..=64) finds no room and is skipped rather than overwriting the oldest samples.
        let first = assert_continuous("ccccccccpcpcpcpcpcp", 8, 8);
        assert_eq!(
            first, 65.0,
            "audio from before the skipped cycle was played"
        );

        let (producers, consumers) = rings();
        let (_, mut capture) = BridgeCaptureFilter::new(producers, BridgeCycle::default());
        for _ in 0..10 {
            let left = [1.0; 8];
            let right = [1.0; 8];
            capture.process_samples(&[&left, &right], &mut []);
        }
        for consumer in &consumers {
            assert_eq!(consumer.overwrite_count(), 0);
        }
    }

    #[test]
    fn audio_from_before_a_stall_is_not_played() {
        // Playback stalls while playing: the rings fill, and the capture side skips cycles.
        let mut bench = Bench::new(64);
        for event in "ccpcpcpcccccccccc".chars() {
            if event == 'c' {
                bench.push(8)
            } else {
                bench.play(8, 8)
            }
        }
        bench.played = Default::default();
        for _ in 0..10 {
            bench.play(8, 8);
            bench.push(8);
        }
        let live = 8.0 * 14.0; // the cycles before
        let [left, right] = bench.played;
        assert_eq!(left, right);
        assert!(left.iter().all(|s| *s == 0.0 || *s > live), "{left:?}");
        assert!(left.iter().any(|s| *s > live), "nothing played");
    }

    #[test]
    fn a_correction_ends_when_the_drivers_become_one() {
        let mut bench = Bench::new(4096);
        bench.capture.set_driver(1);
        bench.playback.set_driver(2);
        for _ in 0..8 {
            bench.push(64);
        }
        bench.play(64, 64);
        bench.playback.step = 1;
        bench.push(64);
        bench.play(64, 64);
        assert_eq!(bench.playback.phase, 64);
        bench.capture.set_driver(2);
        for _ in 0..PHASES / 64 {
            bench.push(64);
            bench.play(64, 64);
        }
        assert_eq!((bench.playback.phase, bench.playback.step), (0, 0));
        bench.played = Default::default();
        bench.push(64);
        bench.play(64, 64);
        let played = &bench.played[0];
        assert!(
            played.windows(2).all(|pair| pair[1] == pair[0] + 1.0),
            "not an exact copy: {played:?}"
        );
    }

    /// Plays a tone through a bridge for `seconds`, the capture side's clock `ppm` faster than the
    /// playback side's and one cycle in 400 `late` frames late, and asserts that it goes
    /// on without a gap, a skip or a growing delay.
    fn assert_steady(capture: usize, playback: usize, ppm: f64, late: usize, seconds: f64) {
        const RATE: f64 = 48000.0;
        let case = format!("{capture} into {playback} at {ppm} ppm, {late} late");
        let bound = 2 * (capture + playback + capture.min(playback) + SLACK)
            + 2 * lateness(capture, playback);
        let mut bench = Bench::new(BRIDGE_BUFFER_SIZE);
        bench.capture.set_driver(1);
        bench.playback.set_driver(2);
        let turn = 0.13_f64; // about 1 kHz
        let (mut captured, mut played) = (0, 0);
        let (mut before, mut last, mut quiet) = (0.0, 0.0, 0);
        while (played as f64) < seconds * RATE {
            // Whichever cycle is due first; the playback side's fall a third of a cycle later.
            let delayed = if captured / capture % 400 == 399 {
                late
            } else {
                0
            };
            let capture_due = (captured + capture) as f64 / (1.0 + ppm / 1e6) + delayed as f64;
            let playback_due = (played + playback) as f64 + playback as f64 / 3.0;
            if capture_due <= playback_due {
                let block: Vec<f32> = (captured..captured + capture)
                    .map(|i| (i as f64 * turn).sin() as f32)
                    .collect();
                captured += capture;
                bench.capture.process_samples(&[&block, &block], &mut []);
                continue;
            }
            bench.play(playback, playback);
            played += playback;
            let [left, right] = std::mem::take(&mut bench.played);
            assert_eq!(left, right, "{case}");
            let started = played > 2 * bound;
            for sample in left.into_iter().map(f64::from) {
                // A sine's next sample follows from the last two.
                let bend = sample + before - 2.0 * turn.cos() * last;
                if started {
                    assert!(bend.abs() < 1e-3, "{case}: a jump at {played}: {bend}");
                    quiet = if sample == 0.0 { quiet + 1 } else { 0 };
                    assert!(quiet < 3, "{case}: a gap at {played}");
                }
                (before, last) = (last, sample);
            }
            let held = bench.playback.consumers[0].available();
            assert!(held <= bound, "{case}: {held} held");
        }
    }

    #[test]
    fn a_faster_or_slower_capture_clock_neither_drops_nor_repeats_audio() {
        // Long enough for cycles of 256 frames to slip against each other twice.
        for ppm in [-300.0, 300.0] {
            for (capture, playback) in [(256, 256), (64, 256), (256, 64), (120, 128), (1024, 64)] {
                assert_steady(capture, playback, ppm, 0, 40.0);
            }
        }
    }

    #[test]
    fn the_shortest_cycles_do_not_run_dry_before_the_first_correction() {
        for ppm in [-400.0, 400.0] {
            assert_steady(16, 16, ppm, 0, 20.0);
        }
    }

    #[test]
    fn a_long_capture_cycle_may_come_late_however_long_the_correction_runs() {
        for ppm in [-300.0, 300.0] {
            // The late cycle comes after 68 s, when the correction has long settled.
            assert_steady(8192, 64, ppm, 1500, 80.0);
        }
    }

    #[test]
    fn interpolation_keeps_the_treble() {
        let turn = 2.0 * std::f64::consts::PI * 18_000.0 / 48_000.0;
        for phase in [1, PHASES / 4, PHASES / 2, PHASES - 1] {
            let at = (TAPS - LOOKAHEAD) as f64 + phase as f64 / PHASES as f64;
            for start in 0..8 {
                let value: f64 = KERNEL[phase]
                    .iter()
                    .enumerate()
                    .map(|(tap, weight)| f64::from(*weight) * ((start + tap) as f64 * turn).sin())
                    .sum();
                let expected = ((start as f64 + at) * turn).sin();
                assert!((value - expected).abs() < 0.01, "{value} for {expected}");
            }
        }
    }
}
