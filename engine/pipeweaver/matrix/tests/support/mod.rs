//! Test port buffers: input pair of source slot `k` is ports `2k, 2k+1`,
//! output pair of mix slot `m` is ports `2m, 2m+1`.
#![allow(dead_code)]

use mixyard_engine_matrix::{Control, PortIo, RAMP_MS, Rt, SendSpec, Shared, Slot, Spec};

pub const RATE: u32 = 48_000;

pub struct Io {
    pub frames: usize,
    /// Per input port: samples, or None for a port without a buffer this cycle.
    pub inputs: Vec<Option<Vec<f32>>>,
    pub outputs: Vec<Vec<f32>>,
    /// How often each input port was read.
    pub reads: Vec<u32>,
}

impl Io {
    pub fn new(sources: usize, mixes: usize, frames: usize) -> Self {
        Self {
            frames,
            inputs: vec![Some(vec![0.0; frames]); sources * 2],
            outputs: vec![vec![f32::NAN; frames]; mixes * 2],
            reads: vec![0; sources * 2],
        }
    }
    pub fn out(&self, mix: Slot, channel: usize) -> &[f32] {
        &self.outputs[mix as usize * 2 + channel]
    }
}

impl PortIo<usize> for Io {
    fn input(&mut self, port: &usize) -> Option<&[f32]> {
        if let Some(count) = self.reads.get_mut(*port) {
            *count += 1;
        }
        self.inputs.get(*port)?.as_deref()
    }
    fn output(&mut self, port: &usize) -> Option<&mut [f32]> {
        self.outputs.get_mut(*port).map(|v| &mut v[..])
    }
}

/// Render with the current inputs until a newly compiled core's sends have
/// faded in (a new core starts every send from where the old one was).
pub fn settle(rt: &mut Rt<usize>, io: &mut Io, rate: u32, frames: usize) {
    let ramp = (rate * RAMP_MS / 1000) as usize;
    for _ in 0..ramp.div_ceil(frames) + 1 {
        rt.process(rate, frames, io);
    }
}

/// A matrix with ports for `sources` input slots and `mixes` output slots.
pub fn matrix(sources: usize, mixes: usize) -> (Control<usize>, Rt<usize>) {
    let (mut control, rt) = mixyard_engine_matrix::new(RATE, Shared::new()).unwrap();
    for k in 0..sources {
        control.set_input_ports(k as Slot, [2 * k, 2 * k + 1]);
    }
    for m in 0..mixes {
        control.set_output_ports(m as Slot, [2 * m, 2 * m + 1]);
    }
    (control, rt)
}

pub fn spec(sources: &[Slot], mixes: &[Slot], sends: &[(Slot, Slot, f32)]) -> Spec {
    Spec {
        sources: sources.to_vec(),
        mixes: mixes.to_vec(),
        sends: sends
            .iter()
            .map(|&(source, mix, gain)| SendSpec { source, mix, gain })
            .collect(),
    }
}

/// Deterministic test signal in [-0.5, 0.5], different per port and cycle.
pub fn fill_noise(io: &mut Io, cycle: u32) {
    for (port, buffer) in io.inputs.iter_mut().enumerate() {
        if let Some(buffer) = buffer {
            let mut x = 0x9E37_79B9u32
                ^ (port as u32 + 1).wrapping_mul(0x85EB_CA6B)
                ^ cycle.wrapping_mul(0xC2B2_AE35);
            for s in buffer.iter_mut() {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *s = (x as f64 / u32::MAX as f64 - 0.5) as f32;
            }
        }
    }
}

/// Independent reference: per sample, per channel, the f64 sum of gain * input.
pub fn reference(io: &Io, sends: &[(Slot, Slot, f32)], mix: Slot, channel: usize) -> Vec<f32> {
    (0..io.frames)
        .map(|j| {
            let mut sum = 0.0f64;
            for &(source, m, gain) in sends {
                if m == mix {
                    let input = io.inputs[source as usize * 2 + channel].as_ref().unwrap();
                    sum += input[j] as f64 * gain as f64;
                }
            }
            sum as f32
        })
        .collect()
}

pub fn db(db: f32) -> f32 {
    mixyard_engine_matrix::db_to_gain(db)
}
