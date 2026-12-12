use anyhow::{Result, bail};
use pipeweaver_pipewire::{FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};

/// A filter without parameters that copies its inputs to its outputs.
pub struct PassThroughFilter {}

impl PassThroughFilter {
    pub(crate) fn new() -> (Self, PassThroughProcessor) {
        (Self {}, PassThroughProcessor)
    }
}

impl FilterHandler for PassThroughFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![]
    }

    fn get_property(&self, _: u32) -> FilterProperty {
        panic!("Attempted to get non-existent property");
    }

    fn set_property(&mut self, _: u32, _: FilterValue) -> Result<String> {
        bail!("Attempted to set non-existent property");
    }
}

pub struct PassThroughProcessor;

impl FilterProcessor for PassThroughProcessor {
    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
            output.copy_from_slice(input);
        }
    }
}
