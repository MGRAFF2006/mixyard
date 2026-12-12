use anyhow::{Result, bail};
use pipeweaver_pipewire::{AtomicF32, FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const POWER_FACTOR: f32 = 3.8;

// This buffer exists to optimise the 0% behaviour, .copy_from_slice is much faster than .fill
const ZERO_BUFFER_SIZE: usize = 4096;
static ZERO_BUFFER: [f32; ZERO_BUFFER_SIZE] = [0.0; ZERO_BUFFER_SIZE];

const PROP_VOLUME: u32 = 0;

/// The volume, shared between the control side and the process callback.
struct VolumeShared {
    volume: AtomicU8,
    /// The linear gain for `volume`.
    gain: AtomicF32,
}

/// The control side: sets the volume the process callback applies from its
/// next cycle.
pub struct VolumeFilter {
    shared: Arc<VolumeShared>,
}

impl VolumeFilter {
    pub(crate) fn new(volume: u8) -> (Self, VolumeProcessor) {
        let (volume, gain) = Self::calculate_volume(volume);
        let shared = Arc::new(VolumeShared {
            volume: AtomicU8::new(volume),
            gain: AtomicF32::new(gain),
        });
        (
            Self {
                shared: shared.clone(),
            },
            VolumeProcessor { shared },
        )
    }

    #[inline]
    fn calculate_volume(volume: u8) -> (u8, f32) {
        if volume >= 100 {
            (100, 1.0)
        } else if volume == 0 {
            (0, 0.0)
        } else {
            let change = 20.0 * (volume as f32 / 100.0).powf(POWER_FACTOR).log10();
            let scale = 10.0_f32.powf(change / 20.0);
            (volume, scale)
        }
    }

}

impl FilterHandler for VolumeFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![self.get_property(PROP_VOLUME)]
    }

    fn get_property(&self, id: u32) -> FilterProperty {
        match id {
            PROP_VOLUME => FilterProperty {
                id: PROP_VOLUME,
                name: "Volume".into(),
                symbol: "volume".into(),
                value: FilterValue::UInt8(self.shared.volume.load(Ordering::Relaxed)),

                min: 0.0,
                max: 100.0,

                is_input: true,

                enum_def: None,
            },
            _ => panic!("Attempted to lookup non-existent property!"),
        }
    }

    fn set_property(&mut self, id: u32, value: FilterValue) -> Result<String> {
        match id {
            0 => {
                if let FilterValue::UInt8(value) = value {
                    // Clamp the Max value to 100
                    let (volume, gain) = Self::calculate_volume(value);
                    self.shared.volume.store(volume, Ordering::Relaxed);
                    self.shared.gain.store(gain);
                    Ok("volume".into())
                } else {
                    bail!("Attempted to Set Volume as non-percentage");
                }
            }
            _ => bail!("Attempted to set non-existent property!"),
        }
    }
}

/// The process callback's side.
pub struct VolumeProcessor {
    shared: Arc<VolumeShared>,
}

impl VolumeProcessor {
    #[inline]
    fn zero_output(output: &mut [f32]) {
        let len = output.len();

        // Use larger chunks for better performance
        if len <= ZERO_BUFFER.len() {
            output.copy_from_slice(&ZERO_BUFFER[..len]);
        } else {
            // For very large buffers, use chunked copying
            let mut remaining = output;
            while remaining.len() > ZERO_BUFFER.len() {
                let (chunk, rest) = remaining.split_at_mut(ZERO_BUFFER.len());
                chunk.copy_from_slice(&ZERO_BUFFER);
                remaining = rest;
            }
            if !remaining.is_empty() {
                remaining.copy_from_slice(&ZERO_BUFFER[..remaining.len()]);
            }
        }
    }

    // Been doing benchmarking (including SIMD), this seems the most optimal
    #[inline]
    fn apply_volume_scalar(volume: f32, input: &[f32], output: &mut [f32]) {
        for (out, &inp) in output.iter_mut().zip(input.iter()) {
            *out = inp * volume;
        }
    }
}

impl FilterProcessor for VolumeProcessor {
    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        match self.shared.gain.load() {
            1.0 => {
                for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
                    output.copy_from_slice(input);
                }
            }
            0.0 => {
                for output in outputs.iter_mut() {
                    Self::zero_output(output);
                }
            }
            gain => {
                for (input, output) in inputs.iter().zip(outputs.iter_mut()) {
                    Self::apply_volume_scalar(gain, input, output);
                }
            }
        }
    }
}
