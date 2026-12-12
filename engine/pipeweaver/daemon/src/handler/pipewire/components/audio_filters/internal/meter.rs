use anyhow::{Result, bail};
use log::debug;
use pipeweaver_pipewire::{FilterHandler, FilterProcessor};
use pipeweaver_shared::{FilterProperty, FilterValue};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use ulid::Ulid;

// Power Factor is inherited from audio_filters/volume.rs
const POWER_FACTOR: f32 = 3.8;
const INV_POWER_FACTOR: f32 = 1.0 / POWER_FACTOR; // Precompute inverse

// The frequency we should send events upstream
const MILLISECONDS: u64 = 100;

const PROP_ENABLED: u32 = 0;

/// What the process callback measured since the publisher last looked.
struct MeterShared {
    enabled: AtomicBool,
    /// The largest sample magnitude since the last publish, as its bits plus
    /// one (non-negative `f32` bits order like the values); 0 when no cycle
    /// was measured. One atomic, so the publisher takes the peak and its
    /// freshness together.
    measured: AtomicU32,
}

/// A measured peak as [`MeterShared::measured`] holds it.
fn encode_peak(peak: f32) -> u32 {
    peak.max(0.0).to_bits() + 1
}

/// The peak in [`MeterShared::measured`], None if nothing was measured.
fn decode_peak(measured: u32) -> Option<f32> {
    measured.checked_sub(1).map(f32::from_bits)
}

/// The control side. The process callback only stores the peak in atomics;
/// a Tokio task (see [`publish`]) reads it every 100 ms and sends the meter
/// value, so nothing on the real-time thread sends on a channel or wakes a task.
pub struct MeterFilter {
    shared: Arc<MeterShared>,
}

impl MeterFilter {
    /// Must be called inside the Tokio runtime: it spawns the publisher,
    /// which ends once the filter (both sides) is gone or the receiver is.
    pub(crate) fn new(
        node_id: Ulid,
        callback: mpsc::Sender<(Ulid, u8)>,
        enabled: bool,
    ) -> (Self, MeterProcessor) {
        let shared = Arc::new(MeterShared {
            enabled: AtomicBool::new(enabled),
            measured: AtomicU32::new(0),
        });
        tokio::spawn(publish(Arc::downgrade(&shared), node_id, callback));
        (
            Self {
                shared: shared.clone(),
            },
            MeterProcessor { shared },
        )
    }
}

/// Every 100 ms, send the peak the callback measured since the last time, if
/// it ran and the meter is enabled.
async fn publish(shared: Weak<MeterShared>, node_id: Ulid, callback: mpsc::Sender<(Ulid, u8)>) {
    let mut tick = tokio::time::interval(Duration::from_millis(MILLISECONDS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Some(shared) = shared.upgrade() else {
            break;
        };
        let Some(peak) = decode_peak(shared.measured.swap(0, Ordering::Relaxed)) else {
            continue;
        };
        if !shared.enabled.load(Ordering::Relaxed) {
            continue;
        }
        // Meter values are lossy: drop one rather than wait for a full channel.
        if let Err(TrySendError::Closed(_)) = callback.try_send((node_id, calculate_meter(peak))) {
            break;
        }
    }
    debug!("[{node_id}] Meter publisher stopped");
}

#[inline]
fn calculate_meter(peak: f32) -> u8 {
    if peak <= 1e-9 {
        return 0;
    }

    // Use the precomputed inverse power factor
    let meter = 100.0 * peak.powf(INV_POWER_FACTOR);

    // Clamp is often optimized by the compiler, but we can be explicit
    if meter >= 100.0 {
        100
    } else if meter <= 0.0 {
        0
    } else {
        meter as u8
    }
}

impl FilterHandler for MeterFilter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        vec![self.get_property(0)]
    }

    fn get_property(&self, id: u32) -> FilterProperty {
        match id {
            PROP_ENABLED => FilterProperty {
                id: PROP_ENABLED,
                name: "Enabled".into(),
                symbol: "enabled".into(),
                value: FilterValue::Bool(self.shared.enabled.load(Ordering::Relaxed)),

                min: 0.0,
                max: 1.0,

                is_input: true,

                enum_def: None,
            },
            _ => panic!("Attempted to lookup non-existent property!"),
        }
    }

    fn set_property(&mut self, id: u32, value: FilterValue) -> Result<String> {
        match id {
            PROP_ENABLED => {
                if let FilterValue::Bool(value) = value {
                    self.shared.enabled.store(value, Ordering::Relaxed);
                    Ok("enabled".into())
                } else {
                    bail!("Attempted to Toggle Meter without Bool type");
                }
            }
            _ => bail!("Attempted to set non-existent property!"),
        }
    }
}

/// The process callback's side: measures, never sends.
pub struct MeterProcessor {
    shared: Arc<MeterShared>,
}

impl FilterProcessor for MeterProcessor {
    fn process_samples(&mut self, inputs: &[&[f32]], _outputs: &mut [&mut [f32]]) {
        if !self.shared.enabled.load(Ordering::Relaxed) || inputs.is_empty() {
            return;
        }
        self.shared
            .measured
            .fetch_max(encode_peak(peak_amplitude(inputs)), Ordering::Relaxed);
    }
}

fn peak_amplitude(inputs: &[&[f32]]) -> f32 {
    let mut global_peak = 0.0_f32;

    for channel in inputs {
        let mut channel_peak = 0.0_f32;
        for &sample in channel.iter().step_by(16) {
            channel_peak = channel_peak.max(sample.abs());
        }

        global_peak = global_peak.max(channel_peak);
    }

    global_peak
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_cycle_still_counts_as_measured() {
        assert_eq!(decode_peak(0), None);
        assert_eq!(decode_peak(encode_peak(0.0)), Some(0.0));
        assert_eq!(decode_peak(encode_peak(0.5)), Some(0.5));
    }

    #[test]
    fn the_largest_peak_wins() {
        let measured = AtomicU32::new(0);
        for peak in [0.25, 0.75, 0.5, 0.0] {
            measured.fetch_max(encode_peak(peak), Ordering::Relaxed);
        }
        assert_eq!(decode_peak(measured.swap(0, Ordering::Relaxed)), Some(0.75));
        assert_eq!(decode_peak(measured.load(Ordering::Relaxed)), None);
    }
}
