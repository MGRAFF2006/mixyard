use anyhow::Result;
use pipeweaver_pipewire::{FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};
use rt_ring::{Consumer, Producer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// This should never get filled up, but needs to be larger than our maximum configurable quantum
// (4096 frames), otherwise we cannot populate fast enough for the read rate.
// Mixyard: the playback side holds up to twice a capture and a playback cycle, so that must fit
// for PipeWire's largest quantum (8192 frames) on both sides, with room to spare.
pub const BRIDGE_BUFFER_SIZE: usize = 65536;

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

// Playback side, should be linked to the pipeweaver node tree
pub struct BridgePlaybackFilter {
    consumers: Vec<Consumer>, // one per channel
    cycle: BridgeCycle,
    // Mixyard: where samples for a port that is not linked yet are popped and dropped.
    discard: Vec<f32>,
    // Mixyard: false until the reserve is held, and again after running short or unlinked.
    playing: bool,
}

impl BridgePlaybackFilter {
    pub fn new(consumers: Vec<Consumer>, cycle: BridgeCycle) -> (BridgeControl, Self) {
        let playback = Self {
            consumers,
            cycle,
            discard: vec![0.0; 8192],
            playing: false,
        };
        (BridgeControl, playback)
    }
}

impl FilterProcessor for BridgePlaybackFilter {
    // Mixyard: an unlinked output is an empty slice, so that with every output unlinked the
    // rings are left alone and the reserve is built again on relink (below).
    fn unlinked_outputs_empty(&self) -> bool {
        true
    }

    fn process_samples(&mut self, _inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        // Mixyard: take the same number of samples from every channel. A port with no buffer
        // (an empty output) drops its share; a short ring plays silence after its samples
        // instead of what the buffer held before.
        let frames = outputs.iter().map(|output| output.len()).max().unwrap_or(0);
        if frames == 0 {
            self.playing = false;
            return;
        }
        let mut held = self
            .consumers
            .iter()
            .take(outputs.len())
            .map(|consumer| consumer.available())
            .min()
            .unwrap_or(0);

        // The reserve is one capture cycle plus one playback cycle: enough that each cycle here
        // finds its samples however the two sides' cycles fall against each other.
        // Read after `held`: a cycle's length is stored before its samples are pushed.
        let capture = match self.cycle.cycle.load(Ordering::Acquire) {
            0 => frames,
            capture => capture,
        };
        let reserve = capture + frames;
        if !self.playing {
            if self.cycle.stale.swap(false, Ordering::Relaxed) {
                // The rings hold audio from before a gap: drop it and wait for live samples.
                for consumer in self.consumers.iter().take(outputs.len()) {
                    discard(consumer, &mut self.discard, held);
                }
                silence(outputs);
                return;
            }
            if held < reserve {
                silence(outputs);
                return;
            }
            // Start from the reserve itself, so that both orders of the two sides stay within
            // the bounds below.
            for consumer in self.consumers.iter().take(outputs.len()) {
                discard(consumer, &mut self.discard, held - reserve);
            }
            held = reserve;
            self.playing = true;
        }
        // Twice the reserve is more than the two sides' cycles leave by themselves. More is what
        // the capture side pushed before these outputs were linked, or what a faster capture
        // clock piled up; it is dropped down to the reserve rather than kept as latency.
        let backlog = if held > 2 * reserve {
            held - reserve
        } else {
            0
        };
        let ready = (held - backlog).min(frames);
        if ready < frames {
            // Ran short (a slower capture clock, or a stalled device): build the reserve again
            // before playing on.
            self.playing = false;
        }
        for (consumer, output) in self.consumers.iter().zip(outputs.iter_mut()) {
            discard(consumer, &mut self.discard, backlog);
            let fits = ready.min(output.len());
            let played = consumer.pop_slice(&mut output[..fits]);
            output[played..].fill(0.0);
            discard(consumer, &mut self.discard, ready - fits);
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
        let (producers, consumers) = rings();
        for producer in &producers {
            producer.push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        }
        let (_, mut playback) = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right: [f32; 0] = [];
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [1.0, 2.0, 3.0, 4.0]);

        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [5.0, 6.0, 7.0, 8.0]);
        assert_eq!(right, [5.0, 6.0, 7.0, 8.0]);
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
        let (producers, consumers) = rings();
        let cycle = BridgeCycle::default();
        let (_, mut capture) = BridgeCaptureFilter::new(producers, cycle.clone());
        let (_, mut playback) = BridgePlaybackFilter::new(consumers, cycle);
        let mut next = 0.0;
        let mut push = |capture: &mut BridgeCaptureFilter| {
            let block: [f32; 4] = std::array::from_fn(|_| {
                next += 1.0;
                next
            });
            capture.process_samples(&[&block, &block], &mut []);
        };
        // The reserve is a capture and a playback cycle: 8 samples.
        push(&mut capture);
        push(&mut capture);
        let (mut left, mut right) = ([0.0; 4], [0.0; 4]);
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [1.0, 2.0, 3.0, 4.0]);

        // Both outputs unlinked (empty, as the filter callback passes them): the rings are
        // left alone while the capture side goes on.
        for _ in 0..3 {
            push(&mut capture);
            playback.process_samples(&[], &mut [&mut [], &mut []]);
        }

        // Relinked: the backlog is dropped down to the reserve, on both channels alike.
        let (mut left, mut right) = ([0.0; 4], [0.0; 4]);
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [13.0, 14.0, 15.0, 16.0]);
        assert_eq!(right, left);
    }

    #[test]
    fn a_backlog_from_before_the_link_is_dropped() {
        let (producers, consumers) = rings();
        let samples: Vec<f32> = (1..=32).map(|i| i as f32).collect();
        for producer in &producers {
            producer.push_slice(&samples);
        }
        let (_, mut playback) = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        // Dropped down to the reserve of two cycles: 25..=28 now, 29..=32 next.
        assert_eq!(left, [25.0, 26.0, 27.0, 28.0]);
        assert_eq!(right, [25.0, 26.0, 27.0, 28.0]);
    }

    #[test]
    fn a_short_ring_plays_silence_after_its_samples_on_both_channels() {
        let (producers, consumers) = rings();
        producers[0].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
        producers[1].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        let (_, mut playback) = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [1.0, 2.0, 3.0, 4.0]);

        let mut left = [99.0; 6];
        let mut right = [99.0; 6];
        playback.process_samples(&[], &mut [&mut left, &mut right]);
        assert_eq!(left, [5.0, 6.0, 7.0, 8.0, 0.0, 0.0]);
        assert_eq!(right, [5.0, 6.0, 7.0, 8.0, 0.0, 0.0]);
    }

    /// Runs `events` in order: `c` is one capture cycle of `capture` frames, `p` one playback
    /// cycle of `playback` frames. Returns what each channel played.
    fn run(events: &str, capture: usize, playback: usize) -> (Vec<f32>, Vec<f32>) {
        let (producers, consumers) = rings();
        let cycle = BridgeCycle::default();
        let (_, mut capture_side) = BridgeCaptureFilter::new(producers, cycle.clone());
        let (_, mut playback_side) = BridgePlaybackFilter::new(consumers, cycle);
        let mut next = 0.0;
        let (mut played_left, mut played_right) = (vec![], vec![]);
        for event in events.chars() {
            if event == 'c' {
                let left: Vec<f32> = (0..capture)
                    .map(|_| {
                        next += 1.0;
                        next
                    })
                    .collect();
                let right = left.clone();
                capture_side.process_samples(&[&left, &right], &mut []);
            } else {
                let mut left = vec![0.0; playback];
                let mut right = vec![0.0; playback];
                playback_side.process_samples(&[], &mut [&mut left, &mut right]);
                played_left.extend(left);
                played_right.extend(right);
            }
        }
        (played_left, played_right)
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
}
