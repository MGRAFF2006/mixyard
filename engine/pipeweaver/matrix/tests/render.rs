mod support;

use mixyard_engine_matrix::{MAX_MIXES, MAX_SOURCES, RAMP_MS, Spec};
use std::sync::atomic::Ordering;
use support::*;

const FRAMES: usize = 256;

fn assert_close(actual: &[f32], expected: &[f32], what: &str) {
    assert_eq!(actual.len(), expected.len(), "{what}: length");
    for (j, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!((a - e).abs() <= 1e-6, "{what}: frame {j}: {a} != {e}");
    }
}

/// Three mixes, four sources: boost, cut, a muted send (gain 0) and absent
/// sends (mix-minus), checked per sample against an independent sum.
#[test]
fn three_mixes_match_a_per_sample_reference() {
    let sends = [
        // Mix 0: boost, cut and a muted send; source 3 is absent (mix-minus).
        (0, 0, db(6.0)),
        (1, 0, db(-6.0)),
        (2, 0, 0.0),
        // Mix 1: +12 dB, unity and -20 dB; source 0 is absent.
        (1, 1, db(0.0)),
        (2, 1, db(12.0)),
        (3, 1, db(-20.0)),
        // Mix 2: two sources only.
        (0, 2, db(-3.0)),
        (3, 2, db(0.0)),
    ];
    let (mut control, mut rt) = matrix(4, 3);
    control
        .apply(spec(&[0, 1, 2, 3], &[0, 1, 2], &sends))
        .unwrap();
    let mut io = Io::new(4, 3, FRAMES);
    settle(&mut rt, &mut io, RATE, FRAMES);
    for cycle in 0..4 {
        fill_noise(&mut io, cycle);
        rt.process(RATE, FRAMES, &mut io);
        for mix in 0..3 {
            for channel in 0..2 {
                let what = format!("cycle {cycle} mix {mix} channel {channel}");
                assert_close(
                    io.out(mix, channel),
                    &reference(&io, &sends, mix, channel),
                    &what,
                );
            }
        }
    }
    // The boost really exceeds what any input reaches, and full scale:
    // nothing is clamped or limited (the comparison above fails on a clamp).
    let loud = (0..FRAMES).any(|j| io.out(1, 0)[j].abs() > 1.0);
    assert!(loud, "+12 dB send output never exceeded full scale");
    let shared = control.shared();
    assert_eq!(shared.render_errors.load(Ordering::Relaxed), 0);
    assert_eq!(shared.silent_cycles.load(Ordering::Relaxed), 0);
    assert!(shared.take_peak(1) > 0.5);
    assert_eq!(shared.take_peak(1), 0.0, "a peak read resets it");
}

/// A gain change ramps linearly over RAMP_MS, never overshoots, and ends on
/// exactly the target: exact zeros for a mute, the exact level on unmute.
#[test]
fn ramps_are_monotonic_bounded_and_end_exactly() {
    let ramp = (RATE * RAMP_MS / 1000) as usize;
    let (mut control, mut rt) = matrix(1, 1);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    // Blocks of 128 frames: the ramp spans several cycles.
    let mut io = Io::new(1, 1, 128);
    for buffer in io.inputs.iter_mut().flatten() {
        buffer.fill(0.5);
    }
    settle(&mut rt, &mut io, RATE, 128);
    assert!(io.out(0, 0).iter().all(|&s| s == 0.5));

    for (target, expected_end) in [(0.0f32, 0.0f32), (1.0, 0.5)] {
        control.apply(spec(&[0], &[0], &[(0, 0, target)])).unwrap();
        let mut seen = vec![];
        for _ in 0..(ramp / 128 + 3) {
            rt.process(RATE, 128, &mut io);
            assert_eq!(io.out(0, 0), io.out(0, 1));
            seen.extend_from_slice(io.out(0, 0));
        }
        let start = seen[0];
        let bound = 0.5 / ramp as f32 * 1.0001;
        for pair in seen.windows(2) {
            let step = pair[1] - pair[0];
            assert!(step.abs() <= bound, "step {step} exceeds {bound}");
            if target == 0.0 {
                assert!(step <= 0.0, "fade-out not monotonic");
            } else {
                assert!(step >= 0.0, "fade-in not monotonic");
            }
        }
        assert!(
            start != expected_end,
            "first frame already at the target: no ramp"
        );
        // The ramp ends on frame `ramp` (1-based) and holds the exact value.
        for (j, &s) in seen.iter().enumerate().skip(ramp - 1) {
            assert_eq!(
                s.to_bits(),
                expected_end.to_bits(),
                "frame {j} after the ramp"
            );
        }
        assert_ne!(seen[ramp - 2], expected_end, "ramp ended early");
    }
}

/// Changing one send moves only that source in that mix.
#[test]
fn one_send_change_leaves_every_other_output_bit_identical() {
    let mut sends = vec![(0, 0, 1.0), (1, 0, 0.5), (0, 1, 0.25), (1, 1, 1.0)];
    let (mut control, mut rt) = matrix(2, 2);
    control.apply(spec(&[0, 1], &[0, 1], &sends)).unwrap();
    let mut io = Io::new(2, 2, FRAMES);
    fill_noise(&mut io, 7);
    settle(&mut rt, &mut io, RATE, FRAMES);
    let before_mix1: Vec<Vec<f32>> = (0..2).map(|c| io.out(1, c).to_vec()).collect();
    sends[1].2 = 2.0;
    control.apply(spec(&[0, 1], &[0, 1], &sends)).unwrap();
    for _ in 0..4 {
        rt.process(RATE, FRAMES, &mut io); // Same input, ramp completes.
    }
    for (channel, before) in before_mix1.iter().enumerate() {
        assert_eq!(io.out(1, channel), &before[..], "mix 1 moved");
        assert_close(
            io.out(0, channel),
            &reference(&io, &sends, 0, channel),
            "mix 0",
        );
    }
}

/// A topology change in the middle of a fade continues the fade from where it
/// is, and a send the new core adds fades in: the output never jumps.
#[test]
fn a_topology_swap_continues_a_running_fade() {
    let ramp = (RATE * RAMP_MS / 1000) as usize;
    let (mut control, mut rt) = matrix(2, 1);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mut io = Io::new(2, 1, 64);
    for (port, buffer) in io.inputs.iter_mut().enumerate() {
        buffer
            .as_mut()
            .unwrap()
            .fill(if port < 2 { 0.5 } else { 0.25 });
    }
    settle(&mut rt, &mut io, RATE, 64);
    let mut seen = io.out(0, 0).to_vec();
    // A fade-out (a command), part of it rendered, then source 1 joins.
    control.apply(spec(&[0], &[0], &[(0, 0, 0.0)])).unwrap();
    rt.process(RATE, 64, &mut io);
    seen.extend_from_slice(io.out(0, 0));
    control
        .apply(spec(&[0, 1], &[0], &[(0, 0, 0.0), (1, 0, 1.0)]))
        .unwrap();
    for _ in 0..(ramp / 64 + 2) {
        rt.process(RATE, 64, &mut io);
        assert_eq!(io.out(0, 0), io.out(0, 1));
        seen.extend_from_slice(io.out(0, 0));
    }
    // Each gain moves at most its full range per ramp, per frame.
    let bound = (0.5 + 0.25) / ramp as f32 * 1.0001;
    for (j, pair) in seen.windows(2).enumerate() {
        let step = (pair[1] - pair[0]).abs();
        assert!(step <= bound, "frame {j}: step {step} exceeds {bound}");
    }
    assert_eq!(*seen.last().unwrap(), 0.25, "ends on source 1 alone");
}

/// A core swapped in mid-fade keeps the fade's timing: it still ends one ramp
/// after the command, not one ramp after the swap.
#[test]
fn a_swap_keeps_a_running_fade_on_time() {
    let ramp = (RATE * RAMP_MS / 1000) as usize;
    let (mut control, mut rt) = matrix(1, 2);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mut io = Io::new(1, 2, 32);
    for buffer in io.inputs.iter_mut() {
        buffer.as_mut().unwrap().fill(0.5);
    }
    settle(&mut rt, &mut io, RATE, 32);
    control.apply(spec(&[0], &[0], &[(0, 0, 0.0)])).unwrap();
    let mut seen = vec![];
    rt.process(RATE, 32, &mut io);
    seen.extend_from_slice(io.out(0, 0));
    // An unrelated mix joins: a new core while the fade runs.
    control.apply(spec(&[0], &[0, 1], &[(0, 0, 0.0)])).unwrap();
    for _ in 0..ramp / 32 + 2 {
        rt.process(RATE, 32, &mut io);
        seen.extend_from_slice(io.out(0, 0));
    }
    assert!(seen[ramp - 2] > 0.0, "still fading just before the end");
    assert!(
        seen[ramp - 1..].iter().all(|&v| v == 0.0),
        "silent from one ramp after the command on"
    );
    for (j, pair) in seen.windows(2).enumerate() {
        let step = pair[0] - pair[1];
        assert!(
            (step - 0.5 / ramp as f32).abs() < 1e-6 || (pair[0] == 0.0 && pair[1] == 0.0),
            "frame {j}: step {step} is not one linear fade"
        );
    }
}

/// `settled` holds only once the callback renders every port, the desired
/// topology and every gain command.
#[test]
fn settled_waits_for_topology_and_commands() {
    let (mut control, mut rt) = matrix(1, 1);
    let mut io = Io::new(1, 1, FRAMES);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    assert!(!control.settled(), "published, not adopted");
    rt.process(RATE, FRAMES, &mut io);
    assert!(control.settled());
    control.apply(spec(&[0], &[0], &[(0, 0, 0.5)])).unwrap();
    assert!(!control.settled(), "command not taken");
    rt.process(RATE, FRAMES, &mut io);
    assert!(control.settled());
    let before = rt_rendered(&rt);
    rt.process(RATE, FRAMES, &mut io);
    assert_eq!(
        rt_rendered(&rt),
        before + FRAMES as u64 * 1_000_000_000 / RATE as u64
    );
}

fn rt_rendered<P>(rt: &mixyard_engine_matrix::Rt<P>) -> u64 {
    rt.shared().rendered_ns.load(Ordering::Relaxed)
}

/// A cycle the callback skips (here: the graph rate changed before the main
/// loop recompiled) renders nothing, so it adds no rendered time: a fade
/// waiter counting it would mute a device before the ramp has run.
#[test]
fn a_skipped_cycle_adds_no_rendered_time() {
    let (mut control, mut rt) = matrix(1, 1);
    let mut io = Io::new(1, 1, FRAMES);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    rt.process(RATE, FRAMES, &mut io);
    let before = rt_rendered(&rt);
    control.apply(spec(&[0], &[0], &[(0, 0, 0.0)])).unwrap();
    rt.process(RATE / 2, FRAMES, &mut io);
    assert!(!control.settled(), "taken by a skipped cycle, not rendered");
    assert_eq!(rt_rendered(&rt), before, "a skipped cycle renders no time");
    rt.process(RATE, FRAMES, &mut io);
    assert!(rt_rendered(&rt) > before);
    assert!(control.settled());
}

/// A newly published core counts as reached only once a cycle renders it: an
/// oversized or empty cycle right after publication adopts it but plays
/// nothing, so no sync may be acknowledged yet.
#[test]
fn only_a_rendered_cycle_reaches_a_mark() {
    let (mut control, mut rt) = matrix(1, 1);
    let mut io = Io::new(1, 1, FRAMES);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mark = control.mark();
    rt.process(RATE, mixyard_engine_matrix::MAX_FRAMES + 1, &mut io);
    rt.process(RATE, 0, &mut io);
    assert!(!control.reached(mark), "adopted by skipped cycles only");
    rt.process(RATE, FRAMES, &mut io);
    assert!(control.reached(mark));
}

/// A NaN, infinite or huge sample drops only that source's block.
#[test]
fn a_non_finite_source_is_dropped_alone() {
    let sends = [
        (0, 0, 1.0),
        (1, 0, 1.0),
        (2, 0, 0.5),
        (1, 1, 1.0),
        (2, 1, 1.0),
    ];
    let (mut control, mut rt) = matrix(3, 2);
    control.apply(spec(&[0, 1, 2], &[0, 1], &sends)).unwrap();
    let mut io = Io::new(3, 2, FRAMES);
    settle(&mut rt, &mut io, RATE, FRAMES);
    for (bad, value) in [
        (1usize, f32::NAN),
        (1, f32::INFINITY),
        (0, f32::NEG_INFINITY),
        (2, f32::MAX),
    ] {
        fill_noise(&mut io, 3);
        io.inputs[bad * 2 + 1].as_mut().unwrap()[FRAMES - 1] = value;
        rt.process(RATE, FRAMES, &mut io);
        let without: Vec<_> = sends
            .iter()
            .copied()
            .filter(|s| s.0 as usize != bad)
            .collect();
        for mix in 0..2 {
            for channel in 0..2 {
                assert_close(
                    io.out(mix, channel),
                    &reference(&io, &without, mix, channel),
                    "others still play",
                );
            }
        }
    }
    let shared = control.shared();
    assert_eq!(shared.dropped_sources.load(Ordering::Relaxed), 4);
    assert_eq!(shared.render_errors.load(Ordering::Relaxed), 0);
    // The next clean block plays everything again.
    fill_noise(&mut io, 4);
    rt.process(RATE, FRAMES, &mut io);
    assert_close(io.out(0, 0), &reference(&io, &sends, 0, 0), "recovered");
}

/// A source without a buffer this cycle is silence, not stale samples.
#[test]
fn a_missing_input_buffer_is_silence() {
    let sends = [(0, 0, 1.0), (1, 0, 1.0)];
    let (mut control, mut rt) = matrix(2, 1);
    control.apply(spec(&[0, 1], &[0], &sends)).unwrap();
    let mut io = Io::new(2, 1, FRAMES);
    fill_noise(&mut io, 1);
    settle(&mut rt, &mut io, RATE, FRAMES);
    io.inputs[2] = None; // Source 1 left channel has no buffer.
    fill_noise(&mut io, 2);
    rt.process(RATE, FRAMES, &mut io);
    let only_zero = [(0, 0, 1.0)];
    assert_close(
        io.out(0, 1),
        &reference(&io, &only_zero, 0, 1),
        "source 1 absent on both channels",
    );
}

/// PipeWire hands an input buffer back to the port's mixer only after the
/// callback took it, so every registered input port is read exactly once per
/// cycle: ports of sources outside the spec and ports on silent cycles too.
#[test]
fn every_input_port_is_read_once_per_cycle() {
    let (mut control, mut rt) = matrix(3, 1);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mut io = Io::new(3, 1, FRAMES);
    fill_noise(&mut io, 0);
    rt.process(RATE, FRAMES, &mut io);
    assert_eq!(io.reads, [1; 6], "rendered cycle");
    rt.process(RATE, 0, &mut io);
    assert_eq!(io.reads, [2; 6], "oversized-block cycle");
    rt.process(44_100, FRAMES, &mut io);
    assert_eq!(io.reads, [3; 6], "wrong-rate cycle");
}

/// Links may reach new ports only once the callback renders with them.
#[test]
fn new_ports_settle_once_the_callback_adopts_them() {
    let (mut control, mut rt) = matrix(1, 1);
    let mut io = Io::new(2, 1, FRAMES);
    control.tick().unwrap();
    assert!(!control.settled(), "published, not yet adopted");
    rt.process(RATE, FRAMES, &mut io);
    assert!(control.settled());
    control.set_input_ports(1, [2, 3]);
    assert!(!control.settled(), "registered, not yet published");
    control.tick().unwrap();
    assert!(!control.settled(), "published, not yet adopted");
    rt.process(RATE, FRAMES, &mut io);
    assert!(control.settled());
    assert_eq!(io.reads, [2, 2, 1, 1]);
}

/// A graph rate change silences the matrix until the main loop recompiles at
/// the new rate; then it is exact again and ramps use the new rate.
#[test]
fn follows_a_graph_rate_change() {
    let sends = [(0, 0, 0.5)];
    let (mut control, mut rt) = matrix(1, 1);
    control.apply(spec(&[0], &[0], &sends)).unwrap();
    let mut io = Io::new(1, 1, 441);
    fill_noise(&mut io, 0);
    rt.process(44_100, 441, &mut io);
    assert!(
        io.out(0, 0).iter().all(|&s| s == 0.0),
        "wrong-rate block not silent"
    );
    control.tick().unwrap();
    assert_eq!(control.rate(), 44_100);
    // The matrix was silent, so the recompiled core fades in again.
    settle(&mut rt, &mut io, 44_100, 441);
    assert_close(
        io.out(0, 0),
        &reference(&io, &sends, 0, 0),
        "after recompile",
    );
    // A 10 ms ramp at 44.1 kHz is 441 frames: one block exactly.
    for buffer in io.inputs.iter_mut().flatten() {
        buffer.fill(1.0);
    }
    control.apply(spec(&[0], &[0], &[(0, 0, 0.0)])).unwrap();
    rt.process(44_100, 441, &mut io);
    assert!(io.out(0, 0)[439] > 0.0);
    assert_eq!(io.out(0, 0)[440], 0.0);
}

/// Adding a source and a mix while running swaps in a new core at a cycle
/// boundary: the existing mix never drops out and the newcomers fade in.
#[test]
fn live_add_of_a_source_and_a_mix_keeps_existing_mixes_playing() {
    let mut sends = vec![(0, 0, 1.0)];
    let (mut control, mut rt) = matrix(1, 1);
    control.apply(spec(&[0], &[0], &sends)).unwrap();
    let mut io = Io::new(2, 2, FRAMES);
    settle(&mut rt, &mut io, RATE, FRAMES);
    for cycle in 0..3 {
        fill_noise(&mut io, cycle);
        rt.process(RATE, FRAMES, &mut io);
        assert_close(io.out(0, 0), &reference(&io, &sends, 0, 0), "before");
    }
    control.set_input_ports(1, [2, 3]);
    control.set_output_ports(1, [2, 3]);
    sends.extend([(1, 0, 0.5), (1, 1, 1.0), (0, 1, 0.25)]);
    control.apply(spec(&[0, 1], &[0, 1], &sends)).unwrap();
    let ramp = (RATE * RAMP_MS / 1000) as usize;
    for cycle in 3..8 {
        fill_noise(&mut io, cycle);
        rt.process(RATE, FRAMES, &mut io);
        if cycle == 3 {
            // Source 0 keeps its gain in mix 0; source 1 fades in on top.
            let kept = reference(&io, &[(0, 0, 1.0)], 0, 0);
            let newcomer = io.inputs[2].as_ref().unwrap();
            for j in 0..FRAMES {
                let extra = io.out(0, 0)[j] - kept[j];
                let most = newcomer[j].abs() * 0.5 * (j + 1) as f32 / ramp as f32;
                assert!(extra.abs() <= most + 1e-6, "frame {j}: {extra}");
            }
        }
        if (cycle - 3) as usize * FRAMES >= ramp {
            for mix in 0..2 {
                assert_close(io.out(mix, 0), &reference(&io, &sends, mix, 0), "after");
            }
        }
    }
    control.tick().unwrap();
    let shared = control.shared();
    // The first core and the one with the newcomers.
    assert_eq!(shared.swaps.load(Ordering::Relaxed), 2);
    assert_eq!(shared.leaked_cores.load(Ordering::Relaxed), 0);
    assert_eq!(shared.silent_cycles.load(Ordering::Relaxed), 0);
}

/// Commands published before a topology change never undo the newer core's
/// gains, even when the callback sees both in the same cycle.
#[test]
fn a_stale_command_never_overrides_a_newer_core() {
    let (mut control, mut rt) = matrix(2, 1);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mut io = Io::new(2, 1, FRAMES);
    for buffer in io.inputs.iter_mut().flatten() {
        buffer.fill(0.5);
    }
    rt.process(RATE, FRAMES, &mut io);
    // Gain-only change (a command), then a topology change carrying a later gain.
    control.apply(spec(&[0], &[0], &[(0, 0, 0.0)])).unwrap();
    control
        .apply(spec(&[0, 1], &[0], &[(0, 0, 0.25), (1, 0, 0.0)]))
        .unwrap();
    for _ in 0..4 {
        rt.process(RATE, FRAMES, &mut io);
    }
    assert!(
        io.out(0, 0).iter().all(|&s| s == 0.125),
        "{:?}",
        &io.out(0, 0)[..4]
    );
}

/// Unrouted output slots and every port of a wrong-size block are silent.
#[test]
fn unused_outputs_and_oversized_blocks_are_silent() {
    let (mut control, mut rt) = matrix(1, 2);
    control.apply(spec(&[0], &[0], &[(0, 0, 1.0)])).unwrap();
    let mut io = Io::new(1, 2, FRAMES);
    fill_noise(&mut io, 0);
    rt.process(RATE, FRAMES, &mut io);
    assert!(
        io.out(1, 0).iter().all(|&s| s == 0.0),
        "output slot without a mix not silent"
    );
    rt.process(RATE, 0, &mut io);
    assert!(io.out(0, 0).iter().all(|&s| s == 0.0));
    assert_eq!(control.shared().silent_cycles.load(Ordering::Relaxed), 1);
}

#[test]
fn invalid_specs_are_rejected_and_change_nothing() {
    let (mut control, mut rt) = matrix(2, 1);
    let good = spec(&[0], &[0], &[(0, 0, 1.0)]);
    control.apply(good).unwrap();
    for bad in [
        spec(&[0, 0], &[0], &[]),
        spec(&[MAX_SOURCES as u16], &[0], &[]),
        spec(&[0], &[MAX_MIXES as u16], &[]),
        spec(&[0], &[0], &[(1, 0, 1.0)]),
        spec(&[0], &[0], &[(0, 0, 1.0), (0, 0, 0.5)]),
        spec(&[0], &[0], &[(0, 0, f32::NAN)]),
        spec(&[0], &[0], &[(0, 0, -1.0)]),
    ] {
        assert!(control.apply(bad).is_err());
    }
    assert!(Spec::default().validate().is_ok());
    let mut io = Io::new(2, 1, FRAMES);
    fill_noise(&mut io, 0);
    settle(&mut rt, &mut io, RATE, FRAMES);
    assert_close(
        io.out(0, 0),
        &reference(&io, &[(0, 0, 1.0)], 0, 0),
        "unchanged",
    );
}

#[test]
fn db_scale_ends_in_silence_at_minus_90() {
    assert_eq!(db(0.0), 1.0);
    assert_eq!(db(-90.0), 0.0);
    assert!((db(12.0) - 3.981_071_7).abs() < 1e-6);
    assert!((db(-6.0) - 0.501_187_2).abs() < 1e-6);
}

/// A mix no target plays (no output buffer) still reports its peak, so an
/// over can be shown before a target is assigned.
#[test]
fn a_mix_without_an_output_buffer_still_meters() {
    let (mut control, mut rt) = matrix(1, 1);
    let mut io = Io::new(1, 1, FRAMES);
    io.outputs.clear();
    io.inputs[0] = Some(vec![0.5; FRAMES]);
    io.inputs[1] = Some(vec![0.5; FRAMES]);
    control.apply(spec(&[0], &[0], &[(0, 0, 3.0)])).unwrap();
    settle(&mut rt, &mut io, RATE, FRAMES);
    rt.process(RATE, FRAMES, &mut io);
    assert!(
        control.shared().take_peak(0) > 1.0,
        "an over without a target"
    );
}
