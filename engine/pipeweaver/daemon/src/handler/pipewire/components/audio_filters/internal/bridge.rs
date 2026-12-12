use anyhow::Result;
use pipeweaver_pipewire::FilterHandler;
use pipeweaver_shared::{FilterProperty, FilterValue};
use rt_ring::{Consumer, Producer};

// This should never get filled up, but needs to be larger than our maximum configurable quantum
// (4096 frames), otherwise we cannot populate fast enough for the read rate.
// Mixyard: the playback side holds up to three cycles, so three of the largest quantum PipeWire
// allows (8192 frames) must fit with room to spare.
pub const BRIDGE_BUFFER_SIZE: usize = 32768;

// Mixyard: every channel's ring takes and gives the same number of samples each cycle, so the
// channels stay aligned. A port that is not linked yet hands over an empty buffer; without this,
// a channel whose link came up a cycle later stayed that far behind for the bridge's life (#165).
const SILENCE: [f32; 1024] = [0.0; 1024];

// Capture Side, should be linked to the physical device
pub struct BridgeCaptureFilter {
    producers: Vec<Producer>, // one per channel
}

impl BridgeCaptureFilter {
    pub fn new(producers: Vec<Producer>) -> Self {
        Self { producers }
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
        // Mixyard: a channel with no samples this cycle gets silence of the cycle's length.
        let frames = inputs.iter().map(|input| input.len()).max().unwrap_or(0);
        for (producer, input) in self.producers.iter().zip(&inputs) {
            producer.push_slice(input);
            let mut missing = frames - input.len();
            while missing > 0 {
                let chunk = missing.min(SILENCE.len());
                producer.push_slice(&SILENCE[..chunk]);
                missing -= chunk;
            }
        }
    }
}

// Playback side, should be linked to the pipeweaver node tree
pub struct BridgePlaybackFilter {
    consumers: Vec<Consumer>, // one per channel
    // Mixyard: where samples for a port that is not linked yet are popped and dropped.
    discard: Vec<f32>,
    // Mixyard: false until two cycles are held, and again after running short or unlinked.
    playing: bool,
}

impl BridgePlaybackFilter {
    pub fn new(consumers: Vec<Consumer>) -> Self {
        Self {
            consumers,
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
        // Mixyard: take the same number of samples from every channel (what all of them hold, up
        // to the cycle's length). A port with no buffer drops its share; a short ring plays
        // silence after its samples instead of what the buffer held before.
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
        // Start only with two cycles held, so the next cycle has its samples whether PipeWire runs
        // this side before or after the capture side; that order can change while both run.
        if !self.playing && held < 2 * frames {
            for output in outputs.iter_mut() {
                output.fill(0.0);
            }
            return;
        }
        self.playing = true;
        // Hold at most three cycles: the reserve, plus the cycle that arrives early when the
        // order changes. More is what the capture side pushed before these outputs were linked;
        // it is dropped down to two cycles rather than kept as latency.
        let backlog = if held > 3 * frames {
            held - 2 * frames
        } else {
            0
        };
        let ready = (held - backlog).min(frames);
        if ready < frames {
            // Ran short: build the reserve again before playing on.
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
        let mut capture = BridgeCaptureFilter::new(producers);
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
        let mut playback = BridgePlaybackFilter::new(consumers);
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
        let mut playback = BridgePlaybackFilter::new(consumers);
        let mut left = [0.0; 4];
        let mut right = [0.0; 4];
        playback.process_samples(vec![], vec![&mut left, &mut right]);
        // Dropped down to two cycles: 25..=28 now, 29..=32 next.
        assert_eq!(left, [25.0, 26.0, 27.0, 28.0]);
        assert_eq!(right, [25.0, 26.0, 27.0, 28.0]);
    }

    #[test]
    fn a_short_ring_plays_silence_after_its_samples_on_both_channels() {
        let (producers, consumers) = rings();
        producers[0].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
        producers[1].push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        let mut playback = BridgePlaybackFilter::new(consumers);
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

    /// Runs cycles of four frames: `c` runs the capture side first, `p` the playback side first,
    /// `-` the capture side alone (outputs not linked yet). Returns what each channel played.
    fn run(order: &str) -> (Vec<f32>, Vec<f32>) {
        let (producers, consumers) = rings();
        let mut capture = BridgeCaptureFilter::new(producers);
        let mut playback = BridgePlaybackFilter::new(consumers);
        let mut next = 0.0;
        let (mut played_left, mut played_right) = (vec![], vec![]);
        for step in order.chars() {
            let mut left = [0.0; 4];
            for sample in &mut left {
                next += 1.0;
                *sample = next;
            }
            let mut right = left;
            let mut out_left = [0.0; 4];
            let mut out_right = [0.0; 4];
            match step {
                '-' => capture.process_samples(vec![&mut left, &mut right], vec![]),
                'c' => {
                    capture.process_samples(vec![&mut left, &mut right], vec![]);
                    playback.process_samples(vec![], vec![&mut out_left, &mut out_right]);
                }
                _ => {
                    playback.process_samples(vec![], vec![&mut out_left, &mut out_right]);
                    capture.process_samples(vec![&mut left, &mut right], vec![]);
                }
            }
            if step != '-' {
                played_left.extend(out_left);
                played_right.extend(out_right);
            }
        }
        (played_left, played_right)
    }

    #[test]
    fn a_change_of_order_neither_drops_nor_repeats_a_sample() {
        for order in [
            "ccccppppcpcpcc",
            "pppccccpppcpcp",
            "--ppppcccppcc",
            "--cccpppcc",
            "----ppcpcp",
        ] {
            let (left, right) = run(order);
            assert_eq!(left, right, "{order}");
            let start = left.iter().position(|s| *s != 0.0).expect("nothing played");
            let first = left[start];
            for (i, sample) in left[start..].iter().enumerate() {
                assert_eq!(*sample, first + i as f32, "{order}: gap or skip at {i}");
            }
        }
    }
}
