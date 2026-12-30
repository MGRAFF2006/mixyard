//! The live effects rack: one fixed chain of input gain, low cut, gate, EQ,
//! compressor, delay and limiter for a mono or stereo Float32 stream.
//!
//! It is built for turning knobs while audio plays. Every parameter glides to
//! its new value, every stage and the whole rack fade in and out, and stages
//! that are off cost nothing. With the rack off, or on with every stage off and
//! no input gain, the output is a bit-exact copy of the input.
//!
//! [`Rack::new`] allocates; [`Rack::set`] and [`Rack::process`] never do, take
//! no lock and make no system call, so they may run in a real-time callback.
//! The only added latency is the limiter's look-ahead ([`LOOK_AHEAD_MS`]),
//! while the limiter is on, and the delay the user sets.
//!
//! See `docs/effects.md` for what the parameters mean.

use std::f64::consts::PI;

/// Frames between two parameter updates. Values in between are interpolated.
const CHUNK: usize = 16;
const MAX_CHANNELS: usize = 2;
/// The highest rate the delay and the look-ahead have room for; at a higher one
/// they are shorter than set.
const MAX_RATE: f64 = 384_000.0;
/// +120 dBFS. No sound is louder; what is would overflow further on.
const MAX_SAMPLE: f64 = 1e6;
/// Time constant of a parameter's glide to its new value.
const GLIDE_MS: f64 = 12.0;
const CEILING_GLIDE_MS: f64 = 40.0;
/// How long a stage or the rack takes to fade in or out.
const FADE_MS: f64 = 20.0;
/// How long the delay takes to fade from one delay time to the next.
const DELAY_FADE_MS: f64 = 30.0;
/// How far ahead the limiter looks, which delays the sound by as much.
pub const LOOK_AHEAD_MS: f64 = 1.5;
/// The gate closes this far below the level that opens it.
const GATE_HYSTERESIS_DB: f64 = 3.0;
/// Fall time of the gate's level detector, long enough to bridge the zero
/// crossings of a low voice.
const GATE_DETECTOR_MS: f64 = 30.0;
/// What the meters and detectors call silence.
pub const SILENCE_DB: f32 = -120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Switch,
    Decibel,
    Hertz,
    Millisecond,
    Percent,
    /// A plain number: a ratio or a filter's Q.
    Number,
}

impl Kind {
    pub fn unit(self) -> &'static str {
        match self {
            Kind::Switch | Kind::Number => "",
            Kind::Decibel => "dB",
            Kind::Hertz => "Hz",
            Kind::Millisecond => "ms",
            Kind::Percent => "%",
        }
    }
}

/// One parameter. Its position in [`PARAMS`] is its id, its symbol the name in
/// profiles and on the command line; neither may change once released.
#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub symbol: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

macro_rules! params {
    ($($id:ident $symbol:literal $name:literal $kind:ident $min:literal $max:literal $default:literal;)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(usize)]
        enum Index { $($id,)* COUNT }
        /// The parameters' ids.
        pub mod id {
            use super::Index;
            $(pub const $id: usize = Index::$id as usize;)*
        }
        pub const PARAM_COUNT: usize = Index::COUNT as usize;
        pub static PARAMS: [Param; PARAM_COUNT] = [
            $(Param { symbol: $symbol, name: $name, kind: Kind::$kind, min: $min, max: $max, default: $default },)*
        ];
    };
}

params! {
    ENABLED "enabled" "Effects" Switch 0.0 1.0 1.0;
    INPUT_GAIN "input_gain" "Input gain" Decibel -24.0 36.0 0.0;

    LOWCUT_ON "lowcut_on" "Low cut" Switch 0.0 1.0 0.0;
    LOWCUT_FREQ "lowcut_freq" "Low cut frequency" Hertz 20.0 500.0 80.0;

    GATE_ON "gate_on" "Gate" Switch 0.0 1.0 0.0;
    GATE_THRESHOLD "gate_threshold" "Gate threshold" Decibel -80.0 0.0 -50.0;
    GATE_RANGE "gate_range" "Gate reduction, at most" Decibel 0.0 80.0 20.0;
    GATE_RATIO "gate_ratio" "Gate ratio" Number 1.0 20.0 2.0;
    GATE_ATTACK "gate_attack" "Gate opens in" Millisecond 0.1 100.0 3.0;
    GATE_HOLD "gate_hold" "Gate stays open for" Millisecond 0.0 1000.0 150.0;
    GATE_RELEASE "gate_release" "Gate closes in" Millisecond 5.0 2000.0 200.0;

    EQ_ON "eq_on" "Equalizer" Switch 0.0 1.0 0.0;
    EQ_LOW_FREQ "eq_low_freq" "Low shelf frequency" Hertz 20.0 1000.0 120.0;
    EQ_LOW_GAIN "eq_low_gain" "Low shelf gain" Decibel -18.0 18.0 0.0;
    EQ_1_FREQ "eq_1_freq" "Band 1 frequency" Hertz 20.0 20000.0 300.0;
    EQ_1_GAIN "eq_1_gain" "Band 1 gain" Decibel -18.0 18.0 0.0;
    EQ_1_Q "eq_1_q" "Band 1 Q" Number 0.2 10.0 1.0;
    EQ_2_FREQ "eq_2_freq" "Band 2 frequency" Hertz 20.0 20000.0 1000.0;
    EQ_2_GAIN "eq_2_gain" "Band 2 gain" Decibel -18.0 18.0 0.0;
    EQ_2_Q "eq_2_q" "Band 2 Q" Number 0.2 10.0 1.0;
    EQ_3_FREQ "eq_3_freq" "Band 3 frequency" Hertz 20.0 20000.0 3500.0;
    EQ_3_GAIN "eq_3_gain" "Band 3 gain" Decibel -18.0 18.0 0.0;
    EQ_3_Q "eq_3_q" "Band 3 Q" Number 0.2 10.0 1.0;
    EQ_HIGH_FREQ "eq_high_freq" "High shelf frequency" Hertz 1000.0 20000.0 8000.0;
    EQ_HIGH_GAIN "eq_high_gain" "High shelf gain" Decibel -18.0 18.0 0.0;

    COMP_ON "comp_on" "Compressor" Switch 0.0 1.0 0.0;
    COMP_THRESHOLD "comp_threshold" "Compressor threshold" Decibel -60.0 0.0 -20.0;
    COMP_RATIO "comp_ratio" "Compressor ratio" Number 1.0 20.0 3.0;
    COMP_KNEE "comp_knee" "Compressor knee" Decibel 0.0 24.0 6.0;
    COMP_ATTACK "comp_attack" "Compressor attack" Millisecond 0.1 200.0 10.0;
    COMP_RELEASE "comp_release" "Compressor release" Millisecond 5.0 2000.0 150.0;
    COMP_MAKEUP "comp_makeup" "Make-up gain" Decibel 0.0 24.0 0.0;

    DELAY_ON "delay_on" "Delay" Switch 0.0 1.0 0.0;
    DELAY_TIME "delay_time" "Delay time" Millisecond 1.0 1000.0 100.0;
    DELAY_MIX "delay_mix" "Original to delayed" Percent 0.0 100.0 100.0;
    DELAY_FEEDBACK "delay_feedback" "Repeats" Percent 0.0 90.0 0.0;

    LIMITER_ON "limiter_on" "Limiter" Switch 0.0 1.0 0.0;
    LIMITER_CEILING "limiter_ceiling" "Limiter ceiling" Decibel -24.0 0.0 -1.0;
    LIMITER_RELEASE "limiter_release" "Limiter release" Millisecond 10.0 1000.0 100.0;

    // Set with the threshold by whoever measures or chooses it; presets then keep it.
    GATE_OWN "gate_own" "Gate threshold is your own" Switch 0.0 1.0 0.0;
}

/// The id of the parameter with this symbol.
pub fn param_id(symbol: &str) -> Option<usize> {
    PARAMS.iter().position(|param| param.symbol == symbol)
}

/// One value per parameter, always within its range. Switches are 0 or 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Values([f32; PARAM_COUNT]);

impl Default for Values {
    fn default() -> Self {
        Self(std::array::from_fn(|id| PARAMS[id].default))
    }
}

impl Values {
    pub fn get(&self, id: usize) -> f32 {
        self.0[id]
    }

    pub fn is_on(&self, id: usize) -> bool {
        self.0[id] >= 0.5
    }

    /// Stores the value [`fit`] makes of it.
    pub fn set(&mut self, id: usize, value: f32) {
        self.0[id] = fit(id, value);
    }

    fn at(&self, id: usize) -> f64 {
        f64::from(self.0[id])
    }
}

/// `value` as parameter `id` takes it: within its range, a switch 0 or 1, the
/// default for what is not a number.
pub fn fit(id: usize, value: f32) -> f32 {
    let param = &PARAMS[id];
    if value.is_nan() {
        param.default
    } else if param.kind == Kind::Switch {
        f32::from(value >= 0.5)
    } else {
        value.clamp(param.min, param.max)
    }
}

/// A complete setting. Applying it leaves alone what depends on the microphone
/// and the room and not on the sound wanted: the input gain, and the gate's
/// threshold once the user has set it.
#[derive(Clone, Copy, Debug)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Made for a microphone; the others are for what you listen to.
    pub microphone: bool,
    /// What differs from the defaults.
    changes: &'static [(usize, f32)],
}

impl Preset {
    /// The values after applying this to `current`.
    pub fn apply(&self, current: &Values) -> Values {
        let mut values = Values::default();
        for &(id, value) in self.changes {
            values.set(id, value);
        }
        values.set(id::INPUT_GAIN, current.get(id::INPUT_GAIN));
        if current.is_on(id::GATE_OWN) {
            values.set(id::GATE_OWN, 1.0);
            values.set(id::GATE_THRESHOLD, current.get(id::GATE_THRESHOLD));
        }
        values
    }
}

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.id == id)
}

pub static PRESETS: [Preset; 6] = [
    Preset {
        id: "clear-voice",
        name: "Clear voice",
        description: "For calls: easy to understand, even volume, keyboard and fan noise turned down between words.",
        microphone: true,
        changes: &[
            (id::LOWCUT_ON, 1.0),
            (id::LOWCUT_FREQ, 90.0),
            (id::GATE_ON, 1.0),
            (id::GATE_THRESHOLD, -48.0),
            (id::GATE_RANGE, 18.0),
            (id::EQ_ON, 1.0),
            (id::EQ_1_FREQ, 280.0),
            (id::EQ_1_GAIN, -3.0),
            (id::EQ_3_FREQ, 3500.0),
            (id::EQ_3_GAIN, 3.0),
            (id::EQ_3_Q, 0.8),
            (id::EQ_HIGH_GAIN, 1.0),
            (id::COMP_ON, 1.0),
            (id::COMP_THRESHOLD, -21.0),
            (id::COMP_ATTACK, 8.0),
            (id::COMP_RELEASE, 120.0),
            (id::COMP_MAKEUP, 5.0),
            (id::LIMITER_ON, 1.0),
            (id::LIMITER_CEILING, -3.0),
        ],
    },
    Preset {
        id: "quiet-room",
        name: "Quiet room",
        description: "Natural: only rumble removed and loud moments softened. For a good microphone in a quiet room.",
        microphone: true,
        changes: &[
            (id::LOWCUT_ON, 1.0),
            (id::LOWCUT_FREQ, 70.0),
            (id::EQ_ON, 1.0),
            (id::EQ_1_GAIN, -1.5),
            (id::EQ_HIGH_FREQ, 10000.0),
            (id::EQ_HIGH_GAIN, 1.0),
            (id::COMP_ON, 1.0),
            (id::COMP_THRESHOLD, -22.0),
            (id::COMP_RATIO, 2.0),
            (id::COMP_KNEE, 12.0),
            (id::COMP_ATTACK, 15.0),
            (id::COMP_RELEASE, 200.0),
            (id::COMP_MAKEUP, 3.0),
            (id::LIMITER_ON, 1.0),
        ],
    },
    Preset {
        id: "podcast",
        name: "Podcast",
        description: "Full, close and even, like a radio voice. For recordings.",
        microphone: true,
        changes: &[
            (id::LOWCUT_ON, 1.0),
            (id::LOWCUT_FREQ, 75.0),
            (id::GATE_ON, 1.0),
            (id::GATE_THRESHOLD, -52.0),
            (id::GATE_RANGE, 12.0),
            (id::GATE_HOLD, 200.0),
            (id::GATE_RELEASE, 300.0),
            (id::EQ_ON, 1.0),
            (id::EQ_LOW_FREQ, 130.0),
            (id::EQ_LOW_GAIN, 2.0),
            (id::EQ_1_FREQ, 320.0),
            (id::EQ_1_GAIN, -3.0),
            (id::EQ_3_FREQ, 4500.0),
            (id::EQ_3_GAIN, 2.5),
            (id::EQ_3_Q, 0.8),
            (id::EQ_HIGH_FREQ, 10000.0),
            (id::EQ_HIGH_GAIN, 2.0),
            (id::COMP_ON, 1.0),
            (id::COMP_THRESHOLD, -21.0),
            (id::COMP_RATIO, 3.5),
            (id::COMP_KNEE, 8.0),
            (id::COMP_MAKEUP, 6.0),
            (id::LIMITER_ON, 1.0),
        ],
    },
    Preset {
        id: "night",
        name: "Night",
        description: "Quiet parts louder, loud parts and bass softer. For films and games at low volume.",
        microphone: false,
        changes: &[
            (id::EQ_ON, 1.0),
            (id::EQ_LOW_FREQ, 100.0),
            (id::EQ_LOW_GAIN, -4.0),
            (id::COMP_ON, 1.0),
            (id::COMP_THRESHOLD, -36.0),
            (id::COMP_RATIO, 3.0),
            (id::COMP_KNEE, 12.0),
            (id::COMP_ATTACK, 5.0),
            (id::COMP_RELEASE, 300.0),
            (id::COMP_MAKEUP, 10.0),
            (id::LIMITER_ON, 1.0),
            (id::LIMITER_CEILING, -6.0),
        ],
    },
    Preset {
        id: "clear-speech",
        name: "Clear speech",
        description: "Voices stand out from music and effects. For films, streams and calls you listen to.",
        microphone: false,
        changes: &[
            (id::EQ_ON, 1.0),
            (id::EQ_LOW_FREQ, 150.0),
            (id::EQ_LOW_GAIN, -4.0),
            (id::EQ_2_FREQ, 2500.0),
            (id::EQ_2_GAIN, 4.0),
            (id::EQ_2_Q, 0.7),
            (id::COMP_ON, 1.0),
            (id::COMP_THRESHOLD, -24.0),
            (id::COMP_RATIO, 2.0),
            (id::COMP_KNEE, 12.0),
            (id::COMP_RELEASE, 250.0),
            (id::COMP_MAKEUP, 2.0),
            (id::LIMITER_ON, 1.0),
        ],
    },
    Preset {
        id: "loudness-guard",
        name: "Loudness guard",
        description: "Changes nothing until something gets loud, then holds it at -12 dB.",
        microphone: false,
        changes: &[(id::LIMITER_ON, 1.0), (id::LIMITER_CEILING, -12.0)],
    },
];

/// What the meters show: levels in dBFS (sample peaks of the louder channel),
/// reductions in dB, both the largest since the last [`Rack::take_levels`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    /// After the input gain.
    pub input: f32,
    /// What the gate and the compressor compare with their thresholds.
    pub gate: f32,
    pub compressor: f32,
    pub output: f32,
    pub gate_reduction: f32,
    pub compressor_reduction: f32,
    pub limiter_reduction: f32,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            input: SILENCE_DB,
            gate: SILENCE_DB,
            compressor: SILENCE_DB,
            output: SILENCE_DB,
            gate_reduction: 0.0,
            compressor_reduction: 0.0,
            limiter_reduction: 0.0,
        }
    }
}

/// 2^x for the range decibels need. The dynamics call it for every frame, and
/// it takes a fraction of `powf`'s time; the error is below 1e-7.
fn exp2(x: f64) -> f64 {
    let whole = x.clamp(-1000.0, 1000.0).round();
    let y = (x.clamp(-1000.0, 1000.0) - whole) * std::f64::consts::LN_2;
    // The Taylor series of e^y, |y| < 0.35.
    let series = (1..=8)
        .rev()
        .fold(1.0, |sum, n| 1.0 + sum * y / f64::from(n));
    series * f64::from_bits(((1023 + whole as i64) as u64) << 52)
}

/// log2 of a normal positive number, as fast; the error is below 1e-7.
fn log2(x: f64) -> f64 {
    let bits = x.to_bits();
    let mut exponent = (bits >> 52) as i64 - 1023;
    let mut mantissa = f64::from_bits(bits & ((1 << 52) - 1) | 1023 << 52);
    if mantissa > std::f64::consts::SQRT_2 {
        mantissa /= 2.0;
        exponent += 1;
    }
    // ln m = 2 artanh t, |t| < 0.172.
    let t = (mantissa - 1.0) / (mantissa + 1.0);
    let t2 = t * t;
    let series = 1.0 + t2 * (1.0 / 3.0 + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 / 9.0)));
    exponent as f64 + 2.0 * std::f64::consts::LOG2_E * t * series
}

const DB_PER_OCTAVE: f64 = 6.020_599_913_279_624;

fn db_to_linear(db: f64) -> f64 {
    if db == 0.0 {
        1.0
    } else {
        exp2(db / DB_PER_OCTAVE)
    }
}

fn linear_to_db(value: f64) -> f64 {
    if value <= 1e-6 {
        f64::from(SILENCE_DB)
    } else {
        DB_PER_OCTAVE * log2(value)
    }
}

/// Per-step factor of a one-pole that covers 63 % of the way in `ms`.
fn decay(ms: f64, rate: f64) -> f64 {
    (-1000.0 / (ms.max(1e-3) * rate)).exp()
}

/// A value that glides to its target, one step per chunk.
#[derive(Clone, Copy)]
struct Glide {
    from: f64,
    to: f64,
    target: f64,
}

impl Glide {
    fn new(value: f64) -> Self {
        Self {
            from: value,
            to: value,
            target: value,
        }
    }

    /// The next chunk goes from the last one's end `1 - keep` of the way on.
    fn step(&mut self, keep: f64) {
        self.from = self.to;
        if self.to != self.target {
            let next = self.target + (self.to - self.target) * keep;
            // Near enough: end the glide rather than approach it for ever.
            let near = 1e-5 * self.target.abs().max(1.0);
            self.to = if (next - self.target).abs() <= near {
                self.target
            } else {
                next
            };
        }
    }

    fn moves(&self) -> bool {
        self.from != self.to
    }

    /// The value at `frame` of a chunk of `frames`; exact when it stands still.
    fn at(&self, frame: usize, frames: usize) -> f64 {
        if self.moves() {
            self.from + (self.to - self.from) * (frame + 1) as f64 / frames as f64
        } else {
            self.to
        }
    }
}

/// A linear fade between off (0) and on (1).
#[derive(Clone, Copy)]
struct Fade {
    value: f64,
    on: bool,
    step: f64,
}

impl Fade {
    fn new(on: bool, rate: f64) -> Self {
        Self {
            value: f64::from(u8::from(on)),
            on,
            step: 1000.0 / (FADE_MS * rate),
        }
    }

    /// True when this turns on something that was fully off.
    fn set(&mut self, on: bool) -> bool {
        self.on = on;
        on && self.value == 0.0
    }

    fn silent(&self) -> bool {
        !self.on && self.value == 0.0
    }

    fn advance(&mut self) -> f64 {
        // Within half a step of the end counts as there, whatever rounding left.
        let half = self.step / 2.0;
        self.value = if self.on {
            let value = self.value + self.step;
            if value > 1.0 - half {
                1.0
            } else {
                value
            }
        } else {
            let value = self.value - self.step;
            if value < half {
                0.0
            } else {
                value
            }
        };
        self.value
    }

    /// Mixes `wet` over `dry` in place, or leaves `wet` when fully on.
    fn mix(&mut self, dry: &Block, wet: &mut Block, frames: usize, channels: usize) {
        if self.on && self.value == 1.0 {
            return;
        }
        for frame in 0..frames {
            let amount = self.advance();
            for (dry, wet) in dry.iter().zip(wet.iter_mut()).take(channels) {
                wet[frame] = dry[frame] + (wet[frame] - dry[frame]) * amount;
            }
        }
    }
}

type Block = [[f64; CHUNK]; MAX_CHANNELS];

#[derive(Clone, Copy)]
enum Shape {
    LowCut,
    Bell,
    LowShelf,
    HighShelf,
}

/// The trapezoidal state-variable filter (A. Simper, "Linear Trapezoidal
/// Integrated SVF"): the responses of the RBJ cookbook filters, and well
/// behaved while its frequency, gain and Q move.
#[derive(Clone, Copy)]
struct Filter {
    shape: Shape,
    /// g, k, m0, m1, m2 at the last chunk's end.
    last: [f64; 5],
    fresh: bool,
    state: [[f64; 2]; MAX_CHANNELS],
}

impl Filter {
    fn new(shape: Shape) -> Self {
        Self {
            shape,
            last: [0.0; 5],
            fresh: true,
            state: [[0.0; 2]; MAX_CHANNELS],
        }
    }

    fn reset(&mut self) {
        self.state = [[0.0; 2]; MAX_CHANNELS];
        self.fresh = true;
    }

    fn design(&self, frequency: f64, gain_db: f64, q: f64, rate: f64) -> [f64; 5] {
        let g = (PI * (frequency / rate).min(0.49)).tan();
        let a = 10f64.powf(gain_db / 40.0);
        match self.shape {
            Shape::LowCut => [g, 1.0 / q, 1.0, -1.0 / q, -1.0],
            Shape::Bell => {
                let k = 1.0 / (q * a);
                [g, k, 1.0, k * (a * a - 1.0), 0.0]
            }
            Shape::LowShelf => {
                let k = 1.0 / q;
                [g / a.sqrt(), k, 1.0, k * (a - 1.0), a * a - 1.0]
            }
            Shape::HighShelf => {
                let k = 1.0 / q;
                [g * a.sqrt(), k, a * a, k * (1.0 - a) * a, 1.0 - a * a]
            }
        }
    }

    /// `moves`: a parameter glides in this chunk, so `next` differs from the last.
    fn process(&mut self, block: &mut Block, frames: usize, channels: usize, next: [f64; 5]) {
        let from = if self.fresh { next } else { self.last };
        self.fresh = false;
        self.last = next;
        let moves = from != next;
        let solve = |g: f64, k: f64| {
            let a1 = 1.0 / (1.0 + g * (g + k));
            (a1, g * a1, g * g * a1)
        };
        let still = solve(next[0], next[1]);
        for (state, samples) in self.state.iter_mut().zip(block.iter_mut()).take(channels) {
            let [mut s1, mut s2] = *state;
            for (frame, sample) in samples[..frames].iter_mut().enumerate() {
                let (c, (a1, a2, a3)) = if moves {
                    let t = (frame + 1) as f64 / frames as f64;
                    let c: [f64; 5] = std::array::from_fn(|i| from[i] + (next[i] - from[i]) * t);
                    (c, solve(c[0], c[1]))
                } else {
                    (next, still)
                };
                let v0 = *sample;
                let v3 = v0 - s2;
                let v1 = a1 * s1 + a2 * v3;
                let v2 = s2 + a2 * s1 + a3 * v3;
                s1 = 2.0 * v1 - s1;
                s2 = 2.0 * v2 - s2;
                *sample = c[2] * v0 + c[3] * v1 + c[4] * v2;
            }
            // Silence must not end in denormal numbers, which are slow.
            *state = [s1, s2].map(|s| if s.abs() < 1e-25 { 0.0 } else { s });
        }
    }
}

/// The louder channel's magnitude.
fn peak(block: &Block, frame: usize, channels: usize) -> f64 {
    block
        .iter()
        .take(channels)
        .fold(0.0, |peak, channel| peak.max(channel[frame].abs()))
}

struct Gate {
    detector: f64,
    open: bool,
    held: f64,
    reduction: f64,
}

impl Gate {
    fn new() -> Self {
        // Starts open: the fade-in must not cut off a word.
        Self {
            detector: 0.0,
            open: true,
            held: 0.0,
            reduction: 0.0,
        }
    }
}

struct Compressor {
    /// The reduction with instant attack, and that smoothed by the attack.
    held: f64,
    reduction: f64,
}

struct Limiter {
    /// The frames in use of each of the rings below, one more than the look-ahead.
    size: usize,
    /// The sound, delayed by the look-ahead.
    line: Box<[[f64; MAX_CHANNELS]]>,
    /// The ceiling as it was when each of those frames came in.
    ceilings: Box<[f64]>,
    /// (frame, gain) candidates for the lowest gain in the window, rising.
    window: Box<[(u64, f64)]>,
    first: usize,
    len: usize,
    /// The last gains, whose average is applied.
    gains: Box<[f64]>,
    sum: f64,
    /// How many of the last gains are exactly 1.
    ones: usize,
    released: f64,
    frame: u64,
}

impl Limiter {
    fn new(rate: f64) -> Self {
        let frames = Self::frames(rate.max(MAX_RATE));
        let mut limiter = Self {
            size: Self::frames(rate),
            line: vec![[0.0; MAX_CHANNELS]; frames].into(),
            ceilings: vec![1.0; frames].into(),
            window: vec![(0, 1.0); frames].into(),
            first: 0,
            len: 0,
            gains: vec![1.0; frames].into(),
            sum: 0.0,
            ones: 0,
            released: 1.0,
            frame: 0,
        };
        limiter.reset();
        limiter
    }

    fn frames(rate: f64) -> usize {
        ((LOOK_AHEAD_MS * rate / 1000.0).round() as usize).max(1) + 1
    }

    fn set_rate(&mut self, rate: f64) {
        self.size = Self::frames(rate).min(self.line.len());
        self.reset();
    }

    fn latency(&self) -> usize {
        self.size - 1
    }

    /// Whether the look-ahead holds sound since the last reset.
    fn ready(&self) -> bool {
        self.frame >= self.latency() as u64
    }

    fn reset(&mut self) {
        self.line.fill([0.0; MAX_CHANNELS]);
        self.gains.fill(1.0);
        self.sum = self.size as f64;
        self.ones = self.size;
        self.first = 0;
        self.len = 0;
        self.released = 1.0;
        self.frame = 0;
    }

    /// The gain for the sound that leaves the look-ahead now. `wanted` is the
    /// gain the newest frame needs. Every gain in the average is at most what
    /// the leaving frame needs, so the average is too.
    fn gain(&mut self, wanted: f64, keep: f64) -> f64 {
        let size = self.size;
        while self.len > 0 && self.window[(self.first + self.len - 1) % size].1 >= wanted {
            self.len -= 1;
        }
        if self.len > 0 && self.window[self.first].0 + size as u64 <= self.frame {
            self.first = (self.first + 1) % size;
            self.len -= 1;
        }
        self.window[(self.first + self.len) % size] = (self.frame, wanted);
        self.len += 1;
        let lowest = self.window[self.first].1;

        let released = 1.0 - (1.0 - self.released) * keep;
        let released = if released > 1.0 - 1e-6 { 1.0 } else { released };
        self.released = released.min(lowest);

        let slot = (self.frame % size as u64) as usize;
        self.sum += self.released - self.gains[slot];
        self.gains[slot] = self.released;
        self.ones = if self.released == 1.0 {
            (self.ones + 1).min(size)
        } else {
            0
        };
        if self.ones == size {
            // Also drops what rounding has added to the running sum.
            self.sum = size as f64;
            1.0
        } else {
            self.sum / size as f64
        }
    }
}

struct Delay {
    line: Box<[[f32; MAX_CHANNELS]]>,
    /// The frames in use of the line, more than the longest delay.
    size: usize,
    at: usize,
    /// Frames written since the delay was turned on; older ones are silence.
    filled: usize,
    /// Fades in what is written after the delay was turned on, as its first
    /// frames come out alone later.
    rise: f64,
    current: usize,
    next: usize,
    /// Progress from `current` to `next`.
    fade: f64,
}

impl Delay {
    fn new(rate: f64) -> Self {
        // Memory for every rate. The system provides what is touched, and what
        // this rate uses is touched here and not first in the callback.
        let mut line = vec![[0.0; MAX_CHANNELS]; Self::frames(rate.max(MAX_RATE))];
        let size = Self::frames(rate);
        line[..size].fill(std::hint::black_box([0.0; MAX_CHANNELS]));
        Self {
            line: line.into(),
            size,
            at: 0,
            filled: 0,
            rise: 1.0,
            current: 1,
            next: 1,
            fade: 1.0,
        }
    }

    fn frames(rate: f64) -> usize {
        (f64::from(PARAMS[id::DELAY_TIME].max) * rate / 1000.0).ceil() as usize + 1
    }

    /// Forgets the sound it holds.
    fn clear(&mut self) {
        self.at = 0;
        self.filled = 0;
        self.rise = 0.0;
        self.fade = 1.0;
        self.current = self.next;
    }

    fn set_rate(&mut self, rate: f64) {
        self.size = Self::frames(rate).min(self.line.len());
        self.clear();
    }

    fn tap(&self, frames: usize, channel: usize) -> f64 {
        if frames > self.filled {
            return 0.0;
        }
        let size = self.size;
        f64::from(self.line[(self.at + size - frames) % size][channel])
    }
}

/// See the module's documentation.
pub struct Rack {
    rate: f64,
    values: Values,
    keep: f64,

    rack: Fade,
    input_gain: Glide,

    low_cut_fade: Fade,
    low_cut_freq: Glide,
    low_cut: [Filter; 2],

    gate_fade: Fade,
    gate: Gate,
    gate_params: [Glide; 3],
    /// The logarithms of the gate's attack and release and the compressor's: a
    /// jump would jerk an envelope that is on its way.
    times: [Glide; 4],

    eq_fade: Fade,
    eq: [Filter; 5],
    /// Frequency as its logarithm, gain in dB, Q as its logarithm.
    eq_params: [[Glide; 3]; 5],

    comp_fade: Fade,
    comp: Compressor,
    comp_params: [Glide; 4],

    delay_fade: Fade,
    delay: Delay,
    delay_mix: Glide,
    delay_feedback: Glide,

    limiter_fade: Fade,
    limiter: Limiter,
    /// In dB. Slower than the rest: a loud sound follows it all the way.
    ceiling: Glide,

    levels: LinearLevels,
}

/// [`Levels`] before the conversion to dB.
#[derive(Clone, Copy, Default)]
struct LinearLevels {
    input: f64,
    gate: f64,
    compressor: f64,
    output: f64,
    gate_reduction: f64,
    compressor_reduction: f64,
    limiter_gain_loss: f64,
}

/// Q of the shelves: no overshoot, no dip.
const SHELF_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
/// Qs of the two filters that make a 24 dB per octave Butterworth low cut.
const LOW_CUT_Q: [f64; 2] = [0.541_196_100_146_197, 1.306_562_964_876_377];

fn eq_targets(values: &Values) -> [[f64; 3]; 5] {
    let band = |freq, gain, q: Option<usize>| {
        [
            values.at(freq).ln(),
            values.at(gain),
            q.map_or(SHELF_Q, |q| values.at(q)).ln(),
        ]
    };
    [
        band(id::EQ_LOW_FREQ, id::EQ_LOW_GAIN, None),
        band(id::EQ_1_FREQ, id::EQ_1_GAIN, Some(id::EQ_1_Q)),
        band(id::EQ_2_FREQ, id::EQ_2_GAIN, Some(id::EQ_2_Q)),
        band(id::EQ_3_FREQ, id::EQ_3_GAIN, Some(id::EQ_3_Q)),
        band(id::EQ_HIGH_FREQ, id::EQ_HIGH_GAIN, None),
    ]
}

fn gate_targets(values: &Values) -> [f64; 3] {
    [
        values.at(id::GATE_THRESHOLD),
        values.at(id::GATE_RATIO) - 1.0,
        values.at(id::GATE_RANGE),
    ]
}

fn time_targets(values: &Values) -> [f64; 4] {
    [
        id::GATE_ATTACK,
        id::GATE_RELEASE,
        id::COMP_ATTACK,
        id::COMP_RELEASE,
    ]
    .map(|id| values.at(id).ln())
}

fn comp_targets(values: &Values) -> [f64; 4] {
    [
        values.at(id::COMP_THRESHOLD),
        1.0 - 1.0 / values.at(id::COMP_RATIO),
        values.at(id::COMP_KNEE),
        values.at(id::COMP_MAKEUP),
    ]
}

/// The compressor's reduction in dB for a level; `slope` is 1 - 1/ratio.
fn compression(level: f64, threshold: f64, slope: f64, knee: f64) -> f64 {
    let over = level - threshold;
    if 2.0 * over <= -knee {
        0.0
    } else if 2.0 * over < knee {
        slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
    } else {
        slope * over
    }
}

impl Rack {
    /// Starts at `values`, without glides or fades. Allocates about a second
    /// of audio for the delay.
    pub fn new(sample_rate: u32, values: Values) -> Self {
        let rate = f64::from(sample_rate.max(8000));
        let fade = |id| Fade::new(values.is_on(id), rate);
        let mut delay = Delay::new(rate);
        delay.current = delay_frames(&values, rate);
        delay.next = delay.current;
        Self {
            rate,
            values,
            keep: decay(GLIDE_MS, rate / CHUNK as f64),
            rack: fade(id::ENABLED),
            input_gain: Glide::new(db_to_linear(values.at(id::INPUT_GAIN))),
            low_cut_fade: fade(id::LOWCUT_ON),
            low_cut_freq: Glide::new(values.at(id::LOWCUT_FREQ).ln()),
            low_cut: [Filter::new(Shape::LowCut); 2],
            gate_fade: fade(id::GATE_ON),
            gate: Gate::new(),
            gate_params: gate_targets(&values).map(Glide::new),
            times: time_targets(&values).map(Glide::new),
            eq_fade: fade(id::EQ_ON),
            eq: [
                Shape::LowShelf,
                Shape::Bell,
                Shape::Bell,
                Shape::Bell,
                Shape::HighShelf,
            ]
            .map(Filter::new),
            eq_params: eq_targets(&values).map(|band| band.map(Glide::new)),
            comp_fade: fade(id::COMP_ON),
            comp: Compressor {
                held: 0.0,
                reduction: 0.0,
            },
            comp_params: comp_targets(&values).map(Glide::new),
            delay_fade: fade(id::DELAY_ON),
            delay,
            delay_mix: Glide::new(values.at(id::DELAY_MIX) / 100.0),
            delay_feedback: Glide::new(values.at(id::DELAY_FEEDBACK) / 100.0),
            limiter_fade: fade(id::LIMITER_ON),
            limiter: Limiter::new(rate),
            ceiling: Glide::new(values.at(id::LIMITER_CEILING)),
            levels: LinearLevels::default(),
        }
    }

    pub fn values(&self) -> &Values {
        &self.values
    }

    /// The frames the limiter's look-ahead adds while it is on. The delay the
    /// user sets is not in it.
    pub fn latency_frames(&self) -> usize {
        if self.rack.silent() || self.limiter_fade.silent() {
            0
        } else {
            self.limiter.latency()
        }
    }

    /// Forgets all sound: what the delay and the look-ahead hold, and what still
    /// rings in the filters. For when what comes next must not be mixed with what
    /// came before.
    pub fn flush(&mut self) {
        for filter in self.low_cut.iter_mut().chain(&mut self.eq) {
            filter.reset();
        }
        self.gate = Gate::new();
        self.comp.held = 0.0;
        self.comp.reduction = 0.0;
        self.delay.clear();
        self.limiter.reset();
    }

    /// Follows the stream to another sample rate, whose sound has nothing to do
    /// with what the delay and the look-ahead hold.
    pub fn set_rate(&mut self, sample_rate: u32) {
        let rate = f64::from(sample_rate.max(8000));
        if rate == self.rate {
            return;
        }
        self.rate = rate;
        self.keep = decay(GLIDE_MS, rate / CHUNK as f64);
        for fade in [
            &mut self.rack,
            &mut self.low_cut_fade,
            &mut self.gate_fade,
            &mut self.eq_fade,
            &mut self.comp_fade,
            &mut self.delay_fade,
            &mut self.limiter_fade,
        ] {
            fade.step = 1000.0 / (FADE_MS * rate);
        }
        for filter in self.low_cut.iter_mut().chain(&mut self.eq) {
            filter.fresh = true;
        }
        self.limiter.set_rate(rate);
        self.delay.set_rate(rate);
        self.delay.next = delay_frames(&self.values, rate).min(self.delay.size - 1);
        self.delay.current = self.delay.next;
    }

    fn glides(&mut self) -> impl Iterator<Item = &mut Glide> {
        [
            &mut self.input_gain,
            &mut self.low_cut_freq,
            &mut self.delay_mix,
            &mut self.delay_feedback,
            &mut self.ceiling,
        ]
        .into_iter()
        .chain(&mut self.gate_params)
        .chain(self.eq_params.iter_mut().flatten())
        .chain(&mut self.comp_params)
        .chain(&mut self.times)
    }

    /// Glides and fades to new values from the next frame.
    pub fn set(&mut self, values: Values) {
        // Nothing runs while the rack is off: the stages start afresh, and at
        // their new values.
        let starts = self.rack.set(values.is_on(id::ENABLED));
        self.values = values;
        self.input_gain.target = db_to_linear(values.at(id::INPUT_GAIN));
        self.low_cut_freq.target = values.at(id::LOWCUT_FREQ).ln();
        self.delay_mix.target = values.at(id::DELAY_MIX) / 100.0;
        self.delay_feedback.target = values.at(id::DELAY_FEEDBACK) / 100.0;
        self.ceiling.target = values.at(id::LIMITER_CEILING);
        let curves = (gate_targets(&values).into_iter())
            .chain(eq_targets(&values).into_iter().flatten())
            .chain(comp_targets(&values))
            .chain(time_targets(&values));
        for (glide, target) in self.glides().skip(5).zip(curves) {
            glide.target = target;
        }
        if starts {
            for glide in self.glides() {
                *glide = Glide::new(glide.target);
            }
        }

        let start = |fade: &mut Fade, id: usize| {
            if starts {
                fade.value = 0.0;
            }
            let fresh = fade.set(values.is_on(id));
            if starts && fresh {
                // The rack's own fade is enough.
                fade.value = 1.0;
            }
            fresh
        };
        if start(&mut self.low_cut_fade, id::LOWCUT_ON) {
            self.low_cut.iter_mut().for_each(Filter::reset);
        }
        if start(&mut self.gate_fade, id::GATE_ON) {
            self.gate = Gate::new();
        }
        if start(&mut self.eq_fade, id::EQ_ON) {
            self.eq.iter_mut().for_each(Filter::reset);
        }
        if start(&mut self.comp_fade, id::COMP_ON) {
            self.comp.held = 0.0;
            self.comp.reduction = 0.0;
        }
        if start(&mut self.delay_fade, id::DELAY_ON) {
            self.delay.next = delay_frames(&values, self.rate).min(self.delay.size - 1);
            self.delay.clear();
        }
        if start(&mut self.limiter_fade, id::LIMITER_ON) {
            self.limiter.reset();
        }
    }

    /// The largest levels and reductions since the last call.
    pub fn take_levels(&mut self) -> Levels {
        let l = std::mem::take(&mut self.levels);
        Levels {
            input: linear_to_db(l.input) as f32,
            gate: linear_to_db(l.gate) as f32,
            compressor: linear_to_db(l.compressor) as f32,
            output: linear_to_db(l.output) as f32,
            gate_reduction: l.gate_reduction as f32,
            compressor_reduction: l.compressor_reduction as f32,
            limiter_reduction: -linear_to_db(1.0 - l.limiter_gain_loss) as f32,
        }
    }

    /// Every slice holds the same number of frames. One or two channels are
    /// processed; an output beyond the inputs is silent.
    pub fn process(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let channels = inputs.len().min(outputs.len()).min(MAX_CHANNELS);
        for output in outputs.iter_mut().skip(channels) {
            output.fill(0.0);
        }
        let frames = (inputs.iter().map(|i| i.len()))
            .chain(outputs.iter().map(|o| o.len()))
            .min()
            .unwrap_or(0);
        if channels == 0 {
            return;
        }
        let mut done = 0;
        while done < frames {
            let count = (frames - done).min(CHUNK);
            let range = done..done + count;
            if self.rack.silent() {
                // Nothing to do until `set` turns the rack on.
                for (input, output) in inputs.iter().zip(outputs.iter_mut()).take(channels) {
                    output[done..frames].copy_from_slice(&input[done..frames]);
                    let peak = input[done..frames]
                        .iter()
                        .fold(0f32, |peak, sample| peak.max(sample.abs()));
                    self.levels.input = self.levels.input.max(f64::from(peak));
                    self.levels.output = self.levels.output.max(f64::from(peak));
                }
                return;
            }
            let mut dry: Block = [[0.0; CHUNK]; MAX_CHANNELS];
            for (block, input) in dry.iter_mut().zip(inputs).take(channels) {
                for (sample, &input) in block.iter_mut().zip(&input[range.clone()]) {
                    // One infinity or NaN would stay in the filters for ever.
                    *sample = if input.is_finite() {
                        f64::from(input).clamp(-MAX_SAMPLE, MAX_SAMPLE)
                    } else {
                        0.0
                    };
                }
            }
            let mut block = dry;
            // A rack that comes back waits until its limiter holds sound.
            let waits =
                self.rack.value == 0.0 && !self.limiter_fade.silent() && !self.limiter.ready();
            self.chunk(&mut block, count, channels);
            if waits {
                block = dry;
            } else {
                self.rack.mix(&dry, &mut block, count, channels);
            }
            for (block, output) in block.iter().zip(outputs.iter_mut()).take(channels) {
                for (sample, output) in block.iter().zip(&mut output[range.clone()]) {
                    *output = *sample as f32;
                    self.levels.output = self.levels.output.max(sample.abs());
                }
            }
            done += count;
        }
    }

    fn chunk(&mut self, block: &mut Block, frames: usize, channels: usize) {
        // Glides run on while their stage is off, so it starts where it should.
        let keep = if frames == CHUNK {
            self.keep
        } else {
            self.keep.powf(frames as f64 / CHUNK as f64)
        };
        let ceiling = self.ceiling;
        for glide in self.glides() {
            glide.step(keep);
        }
        self.ceiling = ceiling;
        self.ceiling.step(keep.powf(GLIDE_MS / CEILING_GLIDE_MS));
        for frame in 0..frames {
            let gain = self.input_gain.at(frame, frames);
            for channel in block.iter_mut().take(channels) {
                channel[frame] *= gain;
            }
            self.levels.input = self.levels.input.max(peak(block, frame, channels));
        }

        if !self.low_cut_fade.silent() {
            let dry = *block;
            for (filter, q) in self.low_cut.iter_mut().zip(LOW_CUT_Q) {
                let next = if filter.fresh || self.low_cut_freq.moves() {
                    filter.design(self.low_cut_freq.to.exp(), 0.0, q, self.rate)
                } else {
                    filter.last
                };
                filter.process(block, frames, channels, next);
            }
            self.low_cut_fade.mix(&dry, block, frames, channels);
        }
        if !self.gate_fade.silent() {
            let dry = *block;
            self.run_gate(block, frames, channels);
            self.gate_fade.mix(&dry, block, frames, channels);
        }
        if !self.eq_fade.silent() {
            let dry = *block;
            for (filter, params) in self.eq.iter_mut().zip(&self.eq_params) {
                // A band at 0 dB is no filter at all.
                if params[1].to == 0.0 && !params[1].moves() {
                    filter.reset();
                    continue;
                }
                let [freq, gain, q] = params.map(|glide| glide.to);
                let next = if filter.fresh || params.iter().any(Glide::moves) {
                    filter.design(freq.exp(), gain, q.exp(), self.rate)
                } else {
                    filter.last
                };
                if filter.fresh {
                    // It starts at 0 dB, where it does nothing.
                    filter.last = filter.design(
                        params[0].from.exp(),
                        params[1].from,
                        params[2].from.exp(),
                        self.rate,
                    );
                    filter.fresh = false;
                }
                filter.process(block, frames, channels, next);
            }
            self.eq_fade.mix(&dry, block, frames, channels);
        }
        if !self.comp_fade.silent() {
            let dry = *block;
            self.run_compressor(block, frames, channels);
            self.comp_fade.mix(&dry, block, frames, channels);
        }
        if !self.delay_fade.silent() {
            let dry = *block;
            self.run_delay(block, frames, channels);
            self.delay_fade.mix(&dry, block, frames, channels);
        }
        if !self.limiter_fade.silent() {
            let dry = *block;
            // Its look-ahead must hold sound before it can fade in.
            let ready = self.limiter.ready();
            self.run_limiter(block, frames, channels);
            if ready || self.limiter_fade.value == 1.0 {
                self.limiter_fade.mix(&dry, block, frames, channels);
            } else {
                *block = dry;
            }
        }
    }

    fn run_gate(&mut self, block: &mut Block, frames: usize, channels: usize) {
        let hold = self.values.at(id::GATE_HOLD) * self.rate / 1000.0;
        let fall = decay(GATE_DETECTOR_MS, self.rate);
        let opening = decay(self.times[0].to.exp(), self.rate);
        let closing = decay(self.times[1].to.exp(), self.rate);
        let gate = &mut self.gate;
        for frame in 0..frames {
            gate.detector = peak(block, frame, channels).max(gate.detector * fall);
            self.levels.gate = self.levels.gate.max(gate.detector);
            let level = linear_to_db(gate.detector);
            let [threshold, steepness, range] =
                [0, 1, 2].map(|i| self.gate_params[i].at(frame, frames));
            if level >= threshold {
                gate.open = true;
                gate.held = hold;
            } else if gate.open && level < threshold - GATE_HYSTERESIS_DB {
                gate.held -= 1.0;
                gate.open = gate.held > 0.0;
            }
            let wanted = if gate.open {
                0.0
            } else {
                ((threshold - level) * steepness).clamp(0.0, range)
            };
            let keep = if wanted < gate.reduction {
                opening
            } else {
                closing
            };
            gate.reduction = wanted + (gate.reduction - wanted) * keep;
            if gate.reduction < 1e-6 {
                gate.reduction = 0.0;
                continue;
            }
            let gain = db_to_linear(-gate.reduction);
            for channel in block.iter_mut().take(channels) {
                channel[frame] *= gain;
            }
            self.levels.gate_reduction = self.levels.gate_reduction.max(gate.reduction);
        }
        if gate.detector < 1e-15 {
            gate.detector = 0.0;
        }
    }

    fn run_compressor(&mut self, block: &mut Block, frames: usize, channels: usize) {
        let attack = decay(self.times[2].to.exp(), self.rate);
        let release = decay(self.times[3].to.exp(), self.rate);
        let comp = &mut self.comp;
        for frame in 0..frames {
            let peak = peak(block, frame, channels);
            self.levels.compressor = self.levels.compressor.max(peak);
            let [threshold, slope, knee, makeup] =
                [0, 1, 2, 3].map(|i| self.comp_params[i].at(frame, frames));
            let wanted = compression(linear_to_db(peak), threshold, slope, knee);
            comp.held = wanted.max(wanted + (comp.held - wanted) * release);
            comp.reduction = comp.held + (comp.reduction - comp.held) * attack;
            if comp.held < 1e-9 && comp.reduction < 1e-9 {
                comp.held = 0.0;
                comp.reduction = 0.0;
            }
            self.levels.compressor_reduction = self.levels.compressor_reduction.max(comp.reduction);
            let change = makeup - comp.reduction;
            if change != 0.0 {
                let gain = db_to_linear(change);
                for channel in block.iter_mut().take(channels) {
                    channel[frame] *= gain;
                }
            }
        }
    }

    fn run_delay(&mut self, block: &mut Block, frames: usize, channels: usize) {
        let delay = &mut self.delay;
        let step = 1000.0 / (DELAY_FADE_MS * self.rate);
        let size = delay.size;
        let wanted = delay_frames(&self.values, self.rate).min(size - 1);
        for frame in 0..frames {
            if delay.fade >= 1.0 {
                delay.current = delay.next;
                if delay.next != wanted {
                    delay.next = wanted;
                    delay.fade = 0.0;
                }
            }
            if delay.fade < 1.0 {
                delay.fade = (delay.fade + step).min(1.0);
            }
            delay.rise = (delay.rise + 1000.0 / (FADE_MS * self.rate)).min(1.0);
            // Both at full level in the middle, one alone at either end.
            let mix = self.delay_mix.at(frame, frames);
            let dry = (2.0 * (1.0 - mix)).min(1.0);
            let wet = (2.0 * mix).min(1.0);
            let feedback = self.delay_feedback.at(frame, frames);
            let mut written = [0.0; MAX_CHANNELS];
            for (index, channel) in block.iter_mut().enumerate().take(channels) {
                let mut delayed = delay.tap(delay.next, index);
                if delay.fade < 1.0 {
                    let old = delay.tap(delay.current, index);
                    delayed = old + (delayed - old) * delay.fade;
                }
                let input = channel[frame];
                let repeat = input * delay.rise + feedback * delayed;
                written[index] = if repeat.abs() < 1e-15 {
                    0.0
                } else {
                    repeat as f32
                };
                channel[frame] = dry * input + wet * delayed;
            }
            delay.line[delay.at] = written;
            delay.at = (delay.at + 1) % size;
            delay.filled = (delay.filled + 1).min(size);
        }
    }

    fn run_limiter(&mut self, block: &mut Block, frames: usize, channels: usize) {
        let keep = decay(self.values.at(id::LIMITER_RELEASE), self.rate);
        let limiter = &mut self.limiter;
        let size = limiter.size;
        let mut ceiling = db_to_linear(self.ceiling.to);
        for frame in 0..frames {
            if self.ceiling.moves() {
                ceiling = db_to_linear(self.ceiling.at(frame, frames));
            }
            let peak = peak(block, frame, channels);
            let wanted = if peak > ceiling { ceiling / peak } else { 1.0 };
            let slot = (limiter.frame % size as u64) as usize;
            for (index, channel) in block.iter().enumerate().take(channels) {
                limiter.line[slot][index] = channel[frame];
            }
            limiter.ceilings[slot] = ceiling;
            let gain = limiter.gain(wanted, keep);
            let oldest = (slot + 1) % size;
            limiter.frame += 1;
            // The gain fits the ceiling as it was when this frame came in. By
            // what the ceiling has come down since, the whole sound comes down:
            // that holds it, and unlike cutting off peaks it makes no edge.
            let gain = gain * (ceiling / limiter.ceilings[oldest]).min(1.0);
            // What leaves right after a reset is no sound yet.
            if limiter.frame > limiter.latency() as u64 {
                self.levels.limiter_gain_loss = self.levels.limiter_gain_loss.max(1.0 - gain);
            }
            for (index, channel) in block.iter_mut().enumerate().take(channels) {
                channel[frame] = limiter.line[oldest][index] * gain;
            }
        }
    }
}

fn delay_frames(values: &Values, rate: f64) -> usize {
    ((values.at(id::DELAY_TIME) * rate / 1000.0).round() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibels_convert_as_the_standard_library_does() {
        for step in -1200..=600 {
            let db = f64::from(step) / 10.0 + 0.037;
            let linear = 10f64.powf(db / 20.0);
            assert!((db_to_linear(db) / linear - 1.0).abs() < 1e-7, "{db}");
            if db > -119.0 {
                assert!((linear_to_db(linear) - db).abs() < 1e-6, "{db}");
            }
        }
    }
}
