use anyhow::Result;
use pipeweaver_pipewire::FilterHandler;
use pipeweaver_shared::{FilterProperty, FilterValue};
use rt_ring::{Consumer, Producer};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// This should never get filled up, but needs to be larger than our maximum configurable quantum
// (4096 frames), otherwise we cannot populate fast enough for the read rate.
// Mixyard: the playback side holds up to twice a capture and a playback cycle, so that must fit
// for PipeWire's largest quantum (8192 frames) on both sides, with room to spare.
pub const BRIDGE_BUFFER_SIZE: usize = 65536;

// Mixyard: the two sides follow different drivers (the device's and Mixyard's), so their cycles
// can differ in length and drift against each other. The capture side records the length of its
// last cycle here, for the playback side to size its reserve.
pub type BridgeCycle = Arc<AtomicUsize>;

// Capture Side, should be linked to the physical device
pub struct BridgeCaptureFilter {
    producers: Vec<Producer>, // one per channel
    cycle: BridgeCycle,
}

impl BridgeCaptureFilter {
    pub fn new(producers: Vec<Producer>, cycle: BridgeCycle) -> Self {
        Self { producers, cycle }
    }
}

impl FilterHandler for BridgeCaptureFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![]
    }
    fn get_property(&self, _: u32) -> FilterProperty {
        panic!("Attempted to get non-existent property");
    }
    fn set_property(&mut self, _: u32, _: FilterValue) -> Result<String> {
        anyhow::bail!("Attempted to set non-existent property");
    }

    fn process_samples(&mut self, inputs: Vec<&mut [f32]>, _outputs: Vec<&mut [f32]>) {
        // Mixyard: every channel's ring takes the same number of samples each cycle, so the
        // channels stay aligned. A port that is not linked yet hands over an empty buffer; it
        // gets silence of the cycle's length, rather than falling behind for the bridge's life
        // (#165).
        let frames = inputs.iter().map(|input| input.len()).max().unwrap_or(0);
        if frames == 0 {
            return;
        }
        for (producer, input) in self.producers.iter().zip(&inputs) {
            producer.push_slice(input);
            for _ in input.len()..frames {
                producer.push(0.0);
            }
        }
        self.cycle.store(frames, Ordering::Relaxed);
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
    pub fn new(consumers: Vec<Consumer>, cycle: BridgeCycle) -> Self {
        Self {
            consumers,
            cycle,
            discard: vec![0.0; 8192],
            playing: false,
        }
    }
}

impl FilterHandler for BridgePlaybackFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![]
    }
    fn get_property(&self, _: u32) -> FilterProperty {
        panic!("Attempted to get non-existent property");
    }
    fn set_property(&mut self, _: u32, _: FilterValue) -> Result<String> {
        anyhow::bail!("Attempted to set non-existent property");
    }

    fn process_samples(&mut self, _inputs: Vec<&mut [f32]>, mut outputs: Vec<&mut [f32]>) {
        // Mixyard: take the same number of samples from every channel. A port with no buffer
        // drops its share; a short ring plays silence after its samples instead of what the
        // buffer held before.
        let frames = outputs.iter().map(|output| output.len()).max().unwrap_or(0);
        if frames == 0 {
            self.playing = false;
            return;
        }
        let held = self
            .consumers
            .iter()
            .take(outputs.len())
            .map(|consumer| consumer.available())
            .min()
            .unwrap_or(0);

        // The reserve is one capture cycle plus one playback cycle: enough that each cycle here
        // finds its samples however the two sides' cycles fall against each other.
        let capture = match self.cycle.load(Ordering::Relaxed) {
            0 => frames,
            capture => capture,
        };
        let reserve = capture + frames;
        if !self.playing && held < reserve {
            for output in outputs.iter_mut() {
                output.fill(0.0);
            }
            return;
        }
        self.playing = true;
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
        let mut capture = BridgeCaptureFilter::new(producers, BridgeCycle::default());
        let mut left = [1.0, 2.0, 3.0, 4.0];
        let mut right: [f32; 0] = [];
        capture.process_samples(vec![&mut left, &mut right], vec![]);
        let mut left = [5.0, 6.0, 7.0, 8.0];
        let mut right = [5.0, 6.0, 7.0, 8.0];
        capture.process_samples(vec![&mut left, &mut right], vec![]);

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
        let mut playback = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right: [f32; 0] = [];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        assert_eq!(left, [1.0, 2.0, 3.0, 4.0]);

        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        assert_eq!(left, [5.0, 6.0, 7.0, 8.0]);
        assert_eq!(right, [5.0, 6.0, 7.0, 8.0]);
    }

    #[test]
    fn a_backlog_from_before_the_link_is_dropped() {
        let (producers, consumers) = rings();
        let samples: Vec<f32> = (1..=32).map(|i| i as f32).collect();
        for producer in &producers {
            producer.push_slice(&samples);
        }
        let mut playback = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        // Dropped down to the reserve of two cycles: 25..=28 now, 29..=32 next.
        assert_eq!(left, [25.0, 26.0, 27.0, 28.0]);
        assert_eq!(right, [25.0, 26.0, 27.0, 28.0]);
    }

    #[test]
    fn a_short_ring_plays_silence_after_its_samples_on_both_channels() {
        let (producers, consumers) = rings();
        producers[0].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
        producers[1].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        let mut playback = BridgePlaybackFilter::new(consumers, BridgeCycle::default());
        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        assert_eq!(left, [1.0, 2.0, 3.0, 4.0]);

        let mut left = [99.0; 6];
        let mut right = [99.0; 6];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        assert_eq!(left, [5.0, 6.0, 7.0, 8.0, 0.0, 0.0]);
        assert_eq!(right, [5.0, 6.0, 7.0, 8.0, 0.0, 0.0]);
    }

    /// Runs `events` in order: `c` is one capture cycle of `capture` frames, `p` one playback
    /// cycle of `playback` frames. Returns what each channel played.
    fn run(events: &str, capture: usize, playback: usize) -> (Vec<f32>, Vec<f32>) {
        let (producers, consumers) = rings();
        let cycle = BridgeCycle::default();
        let mut capture_side = BridgeCaptureFilter::new(producers, cycle.clone());
        let mut playback_side = BridgePlaybackFilter::new(consumers, cycle);
        let mut next = 0.0;
        let (mut played_left, mut played_right) = (vec![], vec![]);
        for event in events.chars() {
            if event == 'c' {
                let mut left: Vec<f32> = (0..capture)
                    .map(|_| {
                        next += 1.0;
                        next
                    })
                    .collect();
                let mut right = left.clone();
                capture_side.process_samples(vec![&mut left, &mut right], vec![]);
            } else {
                let mut left = vec![0.0; playback];
                let mut right = vec![0.0; playback];
                playback_side.process_samples(vec![], vec![&mut left, &mut right]);
                played_left.extend(left);
                played_right.extend(right);
            }
        }
        (played_left, played_right)
    }

    fn assert_continuous(events: &str, capture: usize, playback: usize) {
        let (left, right) = run(events, capture, playback);
        assert_eq!(left, right, "{events}");
        let start = left.iter().position(|s| *s != 0.0).expect("nothing played");
        let first = left[start];
        for (i, sample) in left[start..].iter().enumerate() {
            assert_eq!(*sample, first + i as f32, "{events}: gap or skip at {i}");
        }
    }

    #[test]
    fn a_change_of_order_neither_drops_nor_repeats_a_sample() {
        // One driver: each cycle runs both sides, capture first (`cp`) or playback first (`pc`).
        for events in [
            "cpcpcpcppcpcpcpccppccppccpcp",
            "pcpcpccpcpcpcppcpcpccpcpcp",
            "ccpcpcpcpccpcpcppcpc",
            "cccccpcpcpcppcpccpcp",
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
}
