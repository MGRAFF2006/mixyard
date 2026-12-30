//! The live effects rack, measured on its output: levels and curves against
//! the textbook formulas, silence of clicks while values change, no heap use.

use mixyard::dsp::rack::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f64::consts::PI;

const RATE: u32 = 48_000;
/// A quantum PipeWire uses, and not a multiple of the rack's own step.
const BLOCK: usize = 250;

struct Counted;
thread_local! { static HEAP: Cell<Option<usize>> = const { Cell::new(None) }; }
fn count() {
    let _ = HEAP.try_with(|n| n.set(n.get().map(|n| n + 1)));
}
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        System.dealloc(ptr, layout)
    }
}
#[global_allocator]
static ALLOCATOR: Counted = Counted;

fn values(changes: &[(usize, f32)]) -> Values {
    let mut values = Values::default();
    for &(id, value) in changes {
        values.set(id, value);
    }
    values
}

fn sine(frequency: f64, amplitude: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|n| (amplitude * (2.0 * PI * frequency * n as f64 / f64::from(RATE)).sin()) as f32)
        .collect()
}

/// Runs a stereo signal (the right channel at half the level) through the rack.
fn run(rack: &mut Rack, input: &[f32]) -> [Vec<f32>; 2] {
    let right: Vec<f32> = input.iter().map(|s| s / 2.0).collect();
    let mut out = [vec![0.0; input.len()], vec![0.0; input.len()]];
    let mut at = 0;
    while at < input.len() {
        let end = (at + BLOCK).min(input.len());
        let [l, r] = &mut out;
        rack.process(
            &[&input[at..end], &right[at..end]],
            &mut [&mut l[at..end], &mut r[at..end]],
        );
        at = end;
    }
    out
}

fn db(value: f64) -> f64 {
    20.0 * value.log10()
}

/// Amplitude of `frequency` in the signal, by correlation over whole periods.
fn amplitude(signal: &[f32], frequency: f64) -> f64 {
    let period = f64::from(RATE) / frequency;
    let frames = ((signal.len() as f64 / period).floor() * period).round() as usize;
    let (mut a, mut b) = (0.0, 0.0);
    for (n, s) in signal[..frames].iter().enumerate() {
        let phase = 2.0 * PI * frequency * n as f64 / f64::from(RATE);
        a += f64::from(*s) * phase.sin();
        b += f64::from(*s) * phase.cos();
    }
    2.0 * a.hypot(b) / frames as f64
}

fn peak(signal: &[f32]) -> f64 {
    signal.iter().fold(0.0, |m, s| f64::from(s.abs()).max(m))
}

/// Steady output level of a sine over its input level, in dB.
fn gain_at(changes: &[(usize, f32)], frequency: f64, amplitude_in: f64) -> f64 {
    let mut rack = Rack::new(RATE, values(changes));
    let input = sine(frequency, amplitude_in, RATE as usize * 2);
    let [left, right] = run(&mut rack, &input);
    let tail = RATE as usize;
    let gain = db(amplitude(&left[tail..], frequency) / amplitude_in);
    let right = db(amplitude(&right[tail..], frequency) / amplitude_in * 2.0);
    assert!(
        (gain - right).abs() < 0.01,
        "the channels differ: {gain} {right}"
    );
    gain
}

/// The magnitude of an RBJ cookbook filter, straight from its transfer function.
fn cookbook(shape: &str, f0: f64, gain_db: f64, q: f64, f: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * f0 / f64::from(RATE);
    let (c, alpha) = (w0.cos(), w0.sin() / (2.0 * q));
    let s = 2.0 * a.sqrt() * alpha;
    let (b, d) = match shape {
        "bell" => (
            [1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a],
        ),
        "low" => (
            [
                a * ((a + 1.0) - (a - 1.0) * c + s),
                2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                a * ((a + 1.0) - (a - 1.0) * c - s),
            ],
            [
                (a + 1.0) + (a - 1.0) * c + s,
                -2.0 * ((a - 1.0) + (a + 1.0) * c),
                (a + 1.0) + (a - 1.0) * c - s,
            ],
        ),
        "high" => (
            [
                a * ((a + 1.0) + (a - 1.0) * c + s),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                a * ((a + 1.0) + (a - 1.0) * c - s),
            ],
            [
                (a + 1.0) - (a - 1.0) * c + s,
                2.0 * ((a - 1.0) - (a + 1.0) * c),
                (a + 1.0) - (a - 1.0) * c - s,
            ],
        ),
        _ => (
            [(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0],
            [1.0 + alpha, -2.0 * c, 1.0 - alpha],
        ),
    };
    let w = 2.0 * PI * f / f64::from(RATE);
    let magnitude = |p: [f64; 3]| {
        let re = p[0] + p[1] * w.cos() + p[2] * (2.0 * w).cos();
        let im = p[1] * w.sin() + p[2] * (2.0 * w).sin();
        re.hypot(im)
    };
    db(magnitude(b) / magnitude(d))
}

#[test]
fn off_or_empty_is_a_bit_exact_copy() {
    let input = sine(997.0, 0.7, 4000);
    for changes in [
        vec![],
        vec![
            (id::ENABLED, 0.0),
            (id::COMP_ON, 1.0),
            (id::INPUT_GAIN, 6.0),
        ],
    ] {
        let mut rack = Rack::new(RATE, values(&changes));
        assert_eq!(rack.latency_frames(), 0);
        assert_eq!(run(&mut rack, &input)[0], input);
    }
    // And again after everything was on for a while.
    let all = [
        id::LOWCUT_ON,
        id::GATE_ON,
        id::EQ_ON,
        id::COMP_ON,
        id::DELAY_ON,
        id::LIMITER_ON,
    ];
    let mut rack = Rack::new(RATE, values(&all.map(|id| (id, 1.0))));
    run(&mut rack, &input);
    assert_ne!(run(&mut rack, &input)[0], input);
    rack.set(Values::default());
    run(&mut rack, &input);
    assert_eq!(run(&mut rack, &input)[0], input);
}

#[test]
fn the_equalizer_has_the_cookbook_curves() {
    let bands = [
        (
            "low",
            vec![(id::EQ_LOW_FREQ, 150.0), (id::EQ_LOW_GAIN, 6.0)],
            150.0,
            6.0,
            0.5f64.sqrt(),
        ),
        (
            "bell",
            vec![
                (id::EQ_1_FREQ, 300.0),
                (id::EQ_1_GAIN, -9.0),
                (id::EQ_1_Q, 2.0),
            ],
            300.0,
            -9.0,
            2.0,
        ),
        (
            "bell",
            vec![
                (id::EQ_2_FREQ, 1000.0),
                (id::EQ_2_GAIN, 12.0),
                (id::EQ_2_Q, 0.7),
            ],
            1000.0,
            12.0,
            0.7f32.into(),
        ),
        (
            "bell",
            vec![
                (id::EQ_3_FREQ, 5000.0),
                (id::EQ_3_GAIN, 4.0),
                (id::EQ_3_Q, 1.0),
            ],
            5000.0,
            4.0,
            1.0,
        ),
        (
            "high",
            vec![(id::EQ_HIGH_FREQ, 8000.0), (id::EQ_HIGH_GAIN, -6.0)],
            8000.0,
            -6.0,
            0.5f64.sqrt(),
        ),
    ];
    for (shape, mut changes, f0, gain, q) in bands {
        changes.push((id::EQ_ON, 1.0));
        for f in [
            40.0, 100.0, 150.0, 300.0, 600.0, 1000.0, 3000.0, 5000.0, 8000.0, 16000.0,
        ] {
            let (measured, want) = (gain_at(&changes, f, 0.1), cookbook(shape, f0, gain, q, f));
            assert!(
                (measured - want).abs() < 0.02,
                "{shape} {f0} Hz at {f} Hz: {measured} dB, not {want}"
            );
        }
    }
}

#[test]
fn the_low_cut_falls_by_24_db_per_octave() {
    let changes = [(id::LOWCUT_ON, 1.0), (id::LOWCUT_FREQ, 100.0)];
    for f in [25.0, 50.0, 100.0, 200.0, 1000.0] {
        let want =
            cookbook("cut", 100.0, 0.0, 0.541196, f) + cookbook("cut", 100.0, 0.0, 1.306563, f);
        let measured = gain_at(&changes, f, 0.5);
        assert!(
            (measured - want).abs() < 0.05,
            "{f} Hz: {measured} dB, not {want}"
        );
    }
    assert!(gain_at(&changes, 25.0, 0.5) < -47.0);
}

#[test]
fn the_compressor_follows_its_curve() {
    let changes = [
        (id::COMP_ON, 1.0),
        (id::COMP_THRESHOLD, -30.0),
        (id::COMP_RATIO, 4.0),
        (id::COMP_KNEE, 0.0),
        (id::COMP_MAKEUP, 6.0),
        (id::COMP_RELEASE, 500.0),
    ];
    for (level, want) in [(-50.0, 6.0), (-31.0, 6.0), (-26.0, 3.0), (-10.0, -9.0)] {
        let measured = gain_at(&changes, 1000.0, 10f64.powf(level / 20.0));
        assert!(
            (measured - want).abs() < 0.15,
            "{level} dB: {measured} dB, not {want}"
        );
    }
}

#[test]
fn the_gate_turns_down_what_is_below_its_threshold() {
    let changes = |ratio: f32| {
        [
            (id::GATE_ON, 1.0),
            (id::GATE_THRESHOLD, -40.0),
            (id::GATE_RATIO, ratio),
            (id::GATE_RANGE, 30.0),
        ]
    };
    for (ratio, level, want) in [
        (2.0, -20.0, 0.0),
        (2.0, -38.0, 0.0),
        (2.0, -50.0, -10.0),
        (10.0, -50.0, -30.0),
    ] {
        let measured = gain_at(&changes(ratio), 1000.0, 10f64.powf(level / 20.0));
        assert!(
            (measured - want).abs() < 0.3,
            "{ratio}:1 at {level} dB: {measured} dB, not {want}"
        );
    }
    // A low voice does not make it flutter: the reduction stays put.
    let mut rack = Rack::new(RATE, values(&changes(10.0)));
    run(&mut rack, &sine(80.0, 0.02, RATE as usize));
    rack.take_levels();
    run(&mut rack, &sine(80.0, 0.02, RATE as usize));
    assert_eq!(rack.take_levels().gate_reduction, 0.0);
}

#[test]
fn nothing_passes_the_limiters_ceiling() {
    let mut rack = Rack::new(
        RATE,
        values(&[(id::LIMITER_ON, 1.0), (id::LIMITER_CEILING, -6.0)]),
    );
    // Bursts, single-frame peaks and noise far above the ceiling.
    let mut seed = 1u32;
    let input: Vec<f32> = (0..RATE as usize * 4)
        .map(|n| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
            match n / 3000 % 4 {
                0 => noise * 0.01 + if n % 997 == 0 { 4.0 } else { 0.0 },
                1 => noise * 3.0,
                2 => (n as f32 * 0.05).sin() * 2.0,
                _ => noise * 0.1,
            }
        })
        .collect();
    let ceiling = 10f64.powf(-6.0 / 20.0);
    let [left, _] = run(&mut rack, &input);
    assert!(peak(&left) <= ceiling + 1e-6, "{}", peak(&left));
    assert!(peak(&left) > ceiling * 0.99);
    // Below the ceiling it is a pure delay by its look-ahead.
    let mut rack = Rack::new(RATE, values(&[(id::LIMITER_ON, 1.0)]));
    let latency = rack.latency_frames();
    assert_eq!(latency, 72);
    let quiet = sine(440.0, 0.5, 4000);
    let [left, _] = run(&mut rack, &quiet);
    assert_eq!(left[latency..], quiet[..4000 - latency]);
}

#[test]
fn the_delay_is_exact_and_repeats() {
    let mut input = vec![0.0; 30_000];
    input[0] = 1.0;
    let only = [(id::DELAY_ON, 1.0), (id::DELAY_TIME, 100.0)];
    let [left, _] = run(&mut Rack::new(RATE, values(&only)), &input);
    assert_eq!(left.iter().position(|s| *s != 0.0), Some(4800));
    assert_eq!(left[4800], 1.0);

    let echo = [
        (id::DELAY_ON, 1.0),
        (id::DELAY_TIME, 100.0),
        (id::DELAY_MIX, 50.0),
        (id::DELAY_FEEDBACK, 50.0),
    ];
    let [left, _] = run(&mut Rack::new(RATE, values(&echo)), &input);
    let hits: Vec<(usize, f32)> = (left.iter().copied().enumerate())
        .filter(|(_, s)| *s != 0.0)
        .collect();
    assert_eq!(
        hits[..4],
        [(0, 1.0), (4800, 1.0), (9600, 0.5), (14400, 0.25)]
    );
}

#[test]
fn a_delay_turned_on_again_does_not_replay_old_sound() {
    let on = values(&[(id::DELAY_ON, 1.0), (id::DELAY_TIME, 1000.0)]);
    let mut rack = Rack::new(RATE, on);
    run(&mut rack, &sine(500.0, 0.5, RATE as usize));
    rack.set(Values::default());
    run(&mut rack, &vec![0.0; 4800]);
    rack.set(on);
    assert_eq!(peak(&run(&mut rack, &vec![0.0; RATE as usize * 2])[0]), 0.0);
}

/// The largest second difference over what a pure tone of this level has: a
/// step of 1 % of the level reads about 60 at 60 Hz.
fn roughness(signal: &[f32], frequency: f64) -> f64 {
    let w = 2.0 * PI * frequency / f64::from(RATE);
    let bend = signal
        .windows(3)
        .map(|s| (f64::from(s[0]) - 2.0 * f64::from(s[1]) + f64::from(s[2])).abs())
        .fold(0.0, f64::max);
    bend / (peak(signal) * w * w)
}

#[test]
fn no_change_of_any_value_clicks() {
    let f = 200.0;
    // The measure itself: a 5 % jump must be far above the bound.
    let mut jump = sine(f, 0.2, 4800);
    jump[2460..].iter_mut().for_each(|s| *s *= 1.05);
    const BOUND: f64 = 12.0;
    assert!(roughness(&jump, f) > 4.0 * BOUND, "{}", roughness(&jump, f));

    let everything = values(&[
        (id::LOWCUT_ON, 1.0),
        (id::GATE_ON, 1.0),
        (id::EQ_ON, 1.0),
        (id::COMP_ON, 1.0),
        (id::DELAY_ON, 1.0),
        (id::LIMITER_ON, 1.0),
        (id::EQ_LOW_GAIN, 6.0),
        (id::EQ_1_GAIN, 9.0),
        (id::EQ_2_GAIN, -6.0),
        (id::EQ_3_GAIN, 6.0),
        (id::EQ_HIGH_GAIN, 6.0),
        (id::DELAY_MIX, 50.0),
        (id::DELAY_FEEDBACK, 30.0),
        (id::LIMITER_CEILING, 0.0),
    ]);
    let measure = &|id: usize| {
        let param = &PARAMS[id];
        let mut rack = Rack::new(RATE, everything);
        let mut out = vec![];
        // The tone fades in, or the delay would repeat its hard start.
        let mut input = sine(f, 0.05, 2400 * 30);
        for (n, sample) in input[..2400].iter_mut().enumerate() {
            *sample *= n as f32 / 2400.0;
        }
        // From one end of its range to the other, faster than any hand.
        for (step, part) in input.chunks(2400).enumerate() {
            let mut next = everything;
            if step >= 12 {
                next.set(id, if step % 2 == 0 { param.min } else { param.max });
            }
            rack.set(next);
            out.extend_from_slice(&run(&mut rack, part)[0]);
        }
        roughness(&out[12 * 2400..], f)
    };
    let mut worst = (0.0, "");
    let ids: Vec<usize> = (0..PARAM_COUNT).collect();
    for ids in ids.chunks(4) {
        let results: Vec<f64> = std::thread::scope(|scope| {
            let runs: Vec<_> = ids
                .iter()
                .map(|&id| scope.spawn(move || measure(id)))
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        for (&id, rough) in ids.iter().zip(results) {
            println!("{:>18}: {rough:.1}", PARAMS[id].symbol);
            if rough > worst.0 {
                worst = (rough, PARAMS[id].symbol);
            }
        }
    }
    assert!(worst.0 < BOUND, "{} clicks: {}", worst.1, worst.0);
}

#[test]
fn bad_samples_leave_no_trace_and_silence_ends_in_zeros() {
    let mut rack = Rack::new(RATE, preset("podcast").unwrap().apply(&Values::default()));
    let mut input = sine(300.0, 0.3, 4800);
    input[100] = f32::NAN;
    input[200] = f32::INFINITY;
    input[300] = f32::MAX;
    assert!(run(&mut rack, &input)[0].iter().all(|s| s.is_finite()));
    let quiet = run(&mut rack, &vec![0.0; RATE as usize * 2]);
    assert_eq!(peak(&quiet[0][RATE as usize..]), 0.0);
}

#[test]
fn presets_keep_the_input_gain_and_tame_a_voice() {
    let current = values(&[(id::INPUT_GAIN, 9.0), (id::DELAY_ON, 1.0)]);
    for preset in &PRESETS {
        let applied = preset.apply(&current);
        assert_eq!(applied.get(id::INPUT_GAIN), 9.0, "{}", preset.id);
        assert!(applied.is_on(id::ENABLED) && !applied.is_on(id::DELAY_ON));
        // Quiet and loud speech come closer together, and nothing clips.
        let level = |amplitude: f64| {
            let mut rack = Rack::new(RATE, preset.apply(&Values::default()));
            let mut input = sine(220.0, amplitude, RATE as usize);
            for (s, h) in input
                .iter_mut()
                .zip(sine(1100.0, amplitude / 2.0, RATE as usize))
            {
                *s += h;
            }
            peak(&run(&mut rack, &input)[0][RATE as usize / 2..])
        };
        let (soft, loud) = (level(0.05), level(0.6));
        assert!(loud < 0.9, "{}: {loud}", preset.id);
        assert!(loud / soft < 0.75 * 12.0, "{}: {soft} {loud}", preset.id);
    }
}

#[test]
fn the_voice_presets_do_what_the_panel_calls_natural() {
    // A voice at the level "Set gain from my voice" aims at, -10 dB.
    for preset in PRESETS.iter().filter(|preset| preset.microphone) {
        let mut rack = Rack::new(RATE, preset.apply(&Values::default()));
        let voice = sine(1000.0, 10f64.powf(-0.5), RATE as usize);
        run(&mut rack, &voice);
        rack.take_levels(); // without the attack's first milliseconds
        run(&mut rack, &voice);
        let levels = rack.take_levels();
        let down = levels.compressor_reduction;
        assert!((3.0..=9.0).contains(&down), "{}: {down} dB", preset.id);
        assert!(
            (-14.0..=-6.0).contains(&levels.output),
            "{}: {}",
            preset.id,
            levels.output
        );
    }
}

#[test]
fn a_preset_keeps_the_users_gate_even_at_a_stock_value() {
    let podcast = preset("podcast").unwrap();
    let own = values(&[(id::GATE_THRESHOLD, -48.0), (id::GATE_OWN, 1.0)]);
    let applied = podcast.apply(&own);
    assert_eq!(applied.get(id::GATE_THRESHOLD), -48.0);
    assert!(applied.is_on(id::GATE_OWN));
    let from_calls = preset("clear-voice").unwrap().apply(&Values::default());
    let stock = podcast.apply(&Values::default()).get(id::GATE_THRESHOLD);
    assert_eq!(podcast.apply(&from_calls).get(id::GATE_THRESHOLD), stock);
}

#[test]
fn coming_back_on_never_passes_the_ceiling() {
    let on = values(&[
        (id::INPUT_GAIN, 36.0),
        (id::LIMITER_ON, 1.0),
        (id::LIMITER_CEILING, -12.0),
    ]);
    let mut off = on;
    off.set(id::ENABLED, 0.0);
    let mut rack = Rack::new(RATE, off);
    let input = sine(200.0, 0.1, 9600);
    run(&mut rack, &input);
    rack.set(on);
    let ceiling = 10f64.powf(-12.0 / 20.0);
    let [left, _] = run(&mut rack, &input);
    assert!(peak(&left) <= ceiling + 1e-6, "{}", peak(&left));
    assert!(peak(&left[4800..]) > 0.99 * ceiling);
}

#[test]
fn a_limiter_that_just_started_reports_no_limiting() {
    let v = values(&[(id::LIMITER_ON, 1.0), (id::LIMITER_CEILING, -12.0)]);
    let mut rack = Rack::new(RATE, v);
    run(&mut rack, &sine(440.0, 0.001, 1024));
    assert_eq!(rack.take_levels().limiter_reduction, 0.0);
}

#[test]
fn a_falling_ceiling_holds_for_every_frame() {
    let mut rack = Rack::new(
        RATE,
        values(&[(id::LIMITER_ON, 1.0), (id::LIMITER_CEILING, 0.0)]),
    );
    let one = [1.0f32];
    let (mut l, mut r) = ([0.0f32], [0.0f32]);
    for _ in 0..500 {
        rack.process(&[&one, &one], &mut [&mut l, &mut r]);
    }
    assert_eq!(l[0], 1.0);
    rack.set(values(&[
        (id::LIMITER_ON, 1.0),
        (id::LIMITER_CEILING, -24.0),
    ]));
    // The ceiling covers 1 - 1/e of its way, in dB, in 40 ms.
    let bound = |ms: f64| 10f64.powf(-24.0 * (1.0 - (-ms / 40.0).exp()) / 20.0);
    for frame in 1..14_400 {
        rack.process(&[&one, &one], &mut [&mut l, &mut r]);
        let ms = f64::from(frame) * 1000.0 / f64::from(RATE);
        assert!(
            f64::from(l[0]) <= bound(ms) + 1e-4,
            "{ms} ms: {} over {}",
            l[0],
            bound(ms)
        );
    }
}

#[test]
fn a_gain_change_takes_the_same_time_in_blocks_of_any_size() {
    let after = |block: usize| {
        let mut rack = Rack::new(RATE, Values::default());
        rack.set(values(&[(id::INPUT_GAIN, 12.0)]));
        let input = vec![0.2f32; block];
        let (mut l, mut r) = (vec![0.0f32; block], vec![0.0f32; block]);
        for _ in 0..576 / block {
            rack.process(&[&input, &input], &mut [&mut l, &mut r]);
        }
        f64::from(l[block - 1])
    };
    for block in [1, 3, 8, 24, 64] {
        assert!(
            (after(block) - after(16)).abs() < 1e-3,
            "{block}: {} {}",
            after(block),
            after(16)
        );
    }
}

#[test]
fn times_stay_right_at_another_rate_and_old_sound_goes() {
    let v = values(&[
        (id::DELAY_ON, 1.0),
        (id::DELAY_TIME, 1000.0),
        (id::LIMITER_ON, 1.0),
    ]);
    for rate in [8_000u32, 44_100, 96_000, 384_000] {
        let mut rack = Rack::new(RATE, v);
        run(&mut rack, &sine(300.0, 0.5, RATE as usize));
        rack.set_rate(rate);
        assert_eq!(
            rack.latency_frames(),
            (0.0015 * f64::from(rate)).round() as usize,
            "{rate}"
        );
        // Past the delay's own rise after a restart, or the pulse would be faded.
        let start = rate as usize / 20;
        let mut input = vec![0.0f32; rate as usize * 5 / 4];
        input[start] = 0.5;
        let [left, _] = run(&mut rack, &input);
        let hits: Vec<usize> = (0..left.len()).filter(|&n| left[n].abs() > 1e-6).collect();
        assert_eq!(
            hits,
            [start + rate as usize + rack.latency_frames()],
            "{rate}"
        );
    }
}

#[test]
fn a_flush_leaves_nothing_ringing() {
    let mut rack = Rack::new(
        RATE,
        values(&[
            (id::LOWCUT_ON, 1.0),
            (id::EQ_ON, 1.0),
            (id::EQ_1_FREQ, 100.0),
            (id::EQ_1_GAIN, 18.0),
            (id::EQ_1_Q, 10.0),
            (id::DELAY_ON, 1.0),
            (id::DELAY_TIME, 700.0),
        ]),
    );
    run(&mut rack, &sine(100.0, 0.05, RATE as usize));
    rack.flush();
    assert_eq!(peak(&run(&mut rack, &vec![0.0; RATE as usize * 2])[0]), 0.0);
}

#[test]
fn a_flush_forgets_the_repeats() {
    let mut rack = Rack::new(
        RATE,
        values(&[
            (id::DELAY_ON, 1.0),
            (id::DELAY_TIME, 300.0),
            (id::DELAY_FEEDBACK, 90.0),
            (id::LIMITER_ON, 1.0),
        ]),
    );
    run(&mut rack, &sine(300.0, 0.5, RATE as usize));
    rack.flush();
    assert_eq!(peak(&run(&mut rack, &vec![0.0; RATE as usize * 2])[0]), 0.0);
}

#[test]
fn off_for_exactly_the_fade_is_off() {
    for rate in [44_100u32, 48_000, 96_000, 192_000] {
        let on = values(&[(id::DELAY_ON, 1.0), (id::DELAY_TIME, 100.0)]);
        let mut off = on;
        off.set(id::ENABLED, 0.0);
        let mut rack = Rack::new(rate, on);
        run(&mut rack, &sine(300.0, 0.4, rate as usize));
        rack.set(off);
        run(&mut rack, &vec![0.0; rate as usize / 50]);
        rack.set(on);
        assert_eq!(
            peak(&run(&mut rack, &vec![0.0; rate as usize])[0]),
            0.0,
            "{rate}"
        );
    }
}

#[test]
fn a_ceiling_that_moves_down_and_up_makes_no_click() {
    let f = 200.0;
    let mut worst: f64 = 0.0;
    // Turned back while still on its way down, at any point of the wave.
    for turn in (0..60).map(|n| 900 + n * 37) {
        let ceiling = |db| values(&[(id::LIMITER_ON, 1.0), (id::LIMITER_CEILING, db)]);
        let mut rack = Rack::new(RATE, ceiling(-1.0));
        let input = sine(f, 0.12, 14_400);
        let mut out = run(&mut rack, &input[..4800])[0].clone();
        rack.set(ceiling(-24.0));
        out.extend_from_slice(&run(&mut rack, &input[4800..4800 + turn])[0]);
        rack.set(ceiling(0.0));
        out.extend_from_slice(&run(&mut rack, &input[4800 + turn..])[0]);
        worst = worst.max(roughness(&out[2400..], f));
    }
    assert!(worst < 5.0, "{worst}");
}

#[test]
fn an_attack_that_changes_while_it_works_makes_no_click() {
    let slow = values(&[
        (id::COMP_ON, 1.0),
        (id::COMP_THRESHOLD, -40.0),
        (id::COMP_RATIO, 10.0),
        (id::COMP_ATTACK, 200.0),
    ]);
    let mut fast = slow;
    fast.set(id::COMP_ATTACK, 0.1);
    let mut rack = Rack::new(RATE, slow);
    let input = sine(200.0, 0.5, 9600);
    let mut out = run(&mut rack, &input[..2460])[0].clone();
    rack.set(fast);
    out.extend_from_slice(&run(&mut rack, &input[2460..])[0]);
    let step = |s: &[f32]| {
        s.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    };
    // No step larger than the tone itself makes.
    assert!(
        step(&out[2400..]) <= step(&input) * 1.05,
        "{} {}",
        step(&out[2400..]),
        step(&input)
    );
}

#[test]
fn neither_processing_nor_a_change_touches_the_heap() {
    let mut rack = Rack::new(RATE, Values::default());
    let input = sine(500.0, 0.9, 1024);
    let (mut l, mut r) = (vec![0.0; 1024], vec![0.0; 1024]);
    HEAP.with(|n| n.set(Some(0)));
    for preset in &PRESETS {
        let mut next = preset.apply(rack.values());
        next.set(id::DELAY_ON, 1.0);
        rack.set(next);
        for _ in 0..20 {
            rack.process(&[&input, &input], &mut [&mut l, &mut r]);
        }
        rack.take_levels();
    }
    assert_eq!(HEAP.with(|n| n.take()), Some(0));
}

#[test]
fn symbols_are_unique_and_defaults_in_range() {
    for (id, param) in PARAMS.iter().enumerate() {
        assert_eq!(param_id(param.symbol), Some(id));
        assert_eq!(fit(id, param.default), param.default);
    }
    assert_eq!(fit(id::EQ_1_Q, f32::NAN), 1.0);
}

#[test]
fn the_equalizer_stays_in_tune_at_another_rate() {
    let changes = [(id::EQ_ON, 1.0), (id::EQ_2_GAIN, 12.0), (id::EQ_2_Q, 5.0)];
    let mut rack = Rack::new(RATE * 2, values(&changes));
    let input = sine(1000.0, 0.1, RATE as usize);
    rack.set_rate(RATE);
    let [left, _] = run(&mut rack, &input);
    let gain = db(amplitude(&left[RATE as usize / 2..], 1000.0) / 0.1);
    assert!((gain - 12.0).abs() < 0.02, "{gain}");
}
