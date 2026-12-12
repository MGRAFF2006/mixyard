use anyhow::Result;
use pipeweaver_pipewire::{FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};
use rt_ring::{Consumer, Producer};

// This should never get filled up, but needs to be larger than our maximum configurable quantum
// (4096 frames), otherwise we cannot populate fast enough for the read rate.
pub const BRIDGE_BUFFER_SIZE: usize = 8192;

/// A bridge has no parameters: this is the control side of both halves.
pub struct BridgeControl;

// Capture Side, should be linked to the physical device
pub struct BridgeCaptureFilter {
    producers: Vec<Producer>, // one per channel
}

impl BridgeCaptureFilter {
    pub fn new(producers: Vec<Producer>) -> (BridgeControl, Self) {
        (BridgeControl, Self { producers })
    }
}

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

impl FilterProcessor for BridgeCaptureFilter {
    fn process_samples(&mut self, inputs: &[&[f32]], _outputs: &mut [&mut [f32]]) {
        // rt_ring is lock-free and never allocates; a full ring overwrites
        // its oldest samples.
        for (producer, input) in self.producers.iter().zip(inputs) {
            producer.push_slice(input);
        }
    }
}

// Playback side, should be linked to the pipeweaver node tree
pub struct BridgePlaybackFilter {
    consumers: Vec<Consumer>, // one per channel
}

impl BridgePlaybackFilter {
    pub fn new(consumers: Vec<Consumer>) -> (BridgeControl, Self) {
        (BridgeControl, Self { consumers })
    }
}

impl FilterProcessor for BridgePlaybackFilter {
    fn process_samples(&mut self, _inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        for (consumer, output) in self.consumers.iter().zip(outputs.iter_mut()) {
            // Mixyard: on an underrun (the capture side delivered less than
            // a cycle, or nothing) the rest of the cycle is silence, not
            // whatever the buffer held from an earlier cycle.
            let popped = consumer.pop_slice(output);
            output[popped..].fill(0.0);
        }
    }
}
