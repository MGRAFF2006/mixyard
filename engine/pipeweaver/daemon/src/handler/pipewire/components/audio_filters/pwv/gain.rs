use crate::{APP_ID, APP_NAME, APP_NAME_ID};
use anyhow::bail;
use log::debug;
use pipeweaver_pipewire::{
    AtomicF32, FilterHandler, FilterProcessor, FilterProperties, MediaClass, ParamSeq,
};
use pipeweaver_shared::{FilterProperty, FilterState, FilterValue};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use ulid::Ulid;

/// The parameters, shared between the control side and the process callback,
/// which reads them as one set (see [`ParamSeq`]).
struct GainShared {
    seq: ParamSeq,
    enabled: AtomicBool,
    /// dB, -36 to +36.
    amount: AtomicF32,
}

/// The control side: the process callback applies a change from its next cycle.
pub struct GainFilter {
    shared: Arc<GainShared>,
}

impl GainFilter {
    pub(crate) fn new(values: HashMap<String, FilterValue>) -> (Self, GainProcessor) {
        let amount = values.get("amount").unwrap_or(&FilterValue::Float32(0.0));
        let amount = match amount {
            FilterValue::Float32(amount) => *amount,
            _ => 0.0,
        }
        .clamp(-36.0, 36.0);

        let enabled = values.get("enabled").unwrap_or(&FilterValue::Bool(true));
        let enabled = match enabled {
            FilterValue::Bool(value) => *value,
            _ => true,
        };

        let shared = Arc::new(GainShared {
            seq: ParamSeq::default(),
            enabled: AtomicBool::new(enabled),
            amount: AtomicF32::new(amount),
        });
        (
            Self {
                shared: shared.clone(),
            },
            GainProcessor {
                shared,
                seen: 0,
                enabled,
                gain: db_to_gain(amount),
            },
        )
    }
}

impl FilterHandler for GainFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![
            self.get_property(GainProperties::Enabled as u32),
            self.get_property(GainProperties::Amount as u32),
        ]
    }

    fn get_property(&self, id: u32) -> FilterProperty {
        let prop = GainProperties::try_from(id).expect("Invalid property ID");
        match prop {
            GainProperties::Enabled => FilterProperty {
                id: GainProperties::Enabled as u32,
                name: "Enabled".to_string(),
                symbol: "enabled".to_string(),
                value: FilterValue::Bool(self.shared.enabled.load(Ordering::Relaxed)),

                min: 0.0,
                max: 1.0,

                is_input: false,
                enum_def: None,
            },

            GainProperties::Amount => FilterProperty {
                id: GainProperties::Amount as u32,
                name: "Amount".to_string(),
                symbol: "amount".to_string(),
                value: FilterValue::Float32(self.shared.amount.load()),

                min: -36.0,
                max: 36.0,

                is_input: false,
                enum_def: None,
            },
        }
    }

    fn set_property(&mut self, id: u32, value: FilterValue) -> anyhow::Result<String> {
        let prop = GainProperties::try_from(id).expect("Invalid property ID");
        let _write = self.shared.seq.write();
        match prop {
            GainProperties::Enabled => {
                if let FilterValue::Bool(value) = value {
                    self.shared.enabled.store(value, Ordering::Relaxed);
                    Ok("enabled".into())
                } else {
                    bail!("Attempted to Set Enabled as non-boolean");
                }
            }
            GainProperties::Amount => {
                if let FilterValue::Float32(value) = value {
                    self.shared.amount.store(value.clamp(-36.0, 36.0));
                    Ok("amount".into())
                } else {
                    bail!("Attempted to Set Volume as non-decibel float");
                }
            }
        }
    }

    fn set_properties(&mut self, values: Vec<(u32, FilterValue)>) -> anyhow::Result<()> {
        // One set for the process callback (see ParamSeq).
        let shared = self.shared.clone();
        let _write = shared.seq.write();
        for (id, value) in values {
            self.set_property(id, value)?;
        }
        Ok(())
    }
}

/// The process callback's side.
pub struct GainProcessor {
    shared: Arc<GainShared>,
    /// The parameter set last read (see [`ParamSeq::read_newer`]).
    seen: u32,
    enabled: bool,
    gain: f32,
}

fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

impl FilterProcessor for GainProcessor {
    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let shared = &self.shared;
        if let Some((enabled, amount)) = shared.seq.read_newer(&mut self.seen, || {
            (shared.enabled.load(Ordering::Relaxed), shared.amount.load())
        }) {
            self.enabled = enabled;
            self.gain = db_to_gain(amount);
        }
        let (enabled, gain) = (self.enabled, self.gain);
        for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
            if enabled {
                for (input_sample, output_sample) in input.iter().zip(output.iter_mut()) {
                    *output_sample = *input_sample * gain;
                }
            } else {
                output.copy_from_slice(input);
            }
        }
    }
}

pub fn filter_gain(
    id: Ulid,
    name: String,
    defaults: HashMap<String, FilterValue>,
) -> Result<(String, FilterProperties), FilterState> {
    let filter_name = "Gain".to_string();
    let filter_desc = name.to_lowercase().replace(" ", "-");
    debug!("Filter Name: {}", filter_name);

    // Some plugins may have specific defaults, merge them with the incoming map
    let (callback, processor) = GainFilter::new(defaults);

    let props = FilterProperties {
        filter_id: id,
        filter_name: filter_name.to_string(),
        filter_nick: filter_name.to_string(),
        filter_description: format!("{}/{}", APP_NAME_ID, filter_desc),

        class: MediaClass::Duplex,
        app_id: APP_ID.to_string(),
        app_name: APP_NAME.to_string(),
        linger: false,

        callback: Box::new(callback),
        processor: Box::new(processor),
        ready_sender: None,
    };

    Ok((filter_name, props))
}

#[derive(Debug, PartialEq)]
#[repr(u32)]
enum GainProperties {
    Enabled = 0,
    Amount = 1,
}

impl FromStr for GainProperties {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Enabled" => Ok(GainProperties::Enabled),
            "Amount" => Ok(GainProperties::Amount),
            _ => Err(format!("Unknown variant: {s}")),
        }
    }
}

impl TryFrom<u32> for GainProperties {
    type Error = String;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(GainProperties::Enabled),
            1 => Ok(GainProperties::Amount),
            _ => Err(format!("Invalid Value: {value}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(processor: &mut GainProcessor) -> f32 {
        let input = [0.25_f32; 4];
        let mut output = [0.0_f32; 4];
        processor.process_samples(&[&input], &mut [&mut output]);
        output[0] / input[0]
    }

    #[test]
    fn a_cycle_inside_a_batch_keeps_the_previous_settings() {
        // Enabled at 0 dB, then the batch (+12 dB, disabled): both ends are unity,
        // but half of it (+12 dB still enabled) is not.
        let (mut filter, mut processor) = GainFilter::new(HashMap::new());
        assert_eq!(run(&mut processor), 1.0);

        let shared = filter.shared.clone();
        let batch = shared.seq.write();
        filter
            .set_property(GainProperties::Amount as u32, FilterValue::Float32(12.0))
            .unwrap();
        assert_eq!(run(&mut processor), 1.0, "a cycle saw half a batch");
        filter
            .set_property(GainProperties::Enabled as u32, FilterValue::Bool(false))
            .unwrap();
        drop(batch);
        assert_eq!(run(&mut processor), 1.0);

        filter
            .set_property(GainProperties::Enabled as u32, FilterValue::Bool(true))
            .unwrap();
        assert!((run(&mut processor) - db_to_gain(12.0)).abs() < 1e-6);
    }
}
