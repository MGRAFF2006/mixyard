//! The callback never allocates or frees: not while draining commands, not
//! while swapping in a new core, not while rendering.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use support::*;

struct Counting;
thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
}
static EVENTS: AtomicU64 = AtomicU64::new(0);
fn note() {
    if ARMED.try_with(Cell::get).unwrap_or(false) {
        EVENTS.fetch_add(1, Ordering::Relaxed);
    }
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note();
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

fn armed<T>(f: impl FnOnce() -> T) -> T {
    ARMED.with(|a| a.set(true));
    let result = f();
    ARMED.with(|a| a.set(false));
    result
}

#[test]
fn command_drain_core_swap_and_render_allocate_nothing() {
    let (mut control, mut rt) = matrix(3, 2);
    let mut sends = vec![(0, 0, 1.0), (1, 0, 0.5), (1, 1, 2.0)];
    control.apply(spec(&[0, 1], &[0, 1], &sends)).unwrap();
    let mut io = Io::new(3, 2, 512);
    fill_noise(&mut io, 0);

    // Negative control: the instrument sees an allocation on this thread.
    let probe = armed(|| {
        drop(std::hint::black_box(vec![1u8; 16]));
        EVENTS.swap(0, Ordering::Relaxed)
    });
    assert!(probe >= 2, "allocation counter is blind ({probe})");

    let mut events = 0;
    // Core swap (first core) and render.
    events += armed(|| {
        rt.process(RATE, 512, &mut io);
        EVENTS.swap(0, Ordering::Relaxed)
    });
    // Gain commands: drained and ramped.
    for gain in [0.0, 0.25, 4.0] {
        sends[1].2 = gain;
        control.apply(spec(&[0, 1], &[0, 1], &sends)).unwrap();
        events += armed(|| {
            rt.process(RATE, 512, &mut io);
            rt.process(RATE, 512, &mut io);
            EVENTS.swap(0, Ordering::Relaxed)
        });
    }
    // Topology change: a new source and send, swapped in while commands wait.
    sends.push((2, 1, 1.0));
    control.apply(spec(&[0, 1, 2], &[0, 1], &sends)).unwrap();
    sends[0].2 = 0.5;
    control.apply(spec(&[0, 1, 2], &[0, 1], &sends)).unwrap();
    // A non-finite source and a rate change take the error paths.
    io.inputs[0].as_mut().unwrap()[3] = f32::NAN;
    events += armed(|| {
        rt.process(RATE, 512, &mut io);
        rt.process(44_100, 512, &mut io);
        EVENTS.swap(0, Ordering::Relaxed)
    });
    assert_eq!(events, 0, "the callback allocated or freed");

    // The old cores came back to the main loop, which frees them.
    control.tick().unwrap();
    let shared = control.shared();
    assert_eq!(shared.swaps.load(Ordering::Relaxed), 2);
    assert_eq!(shared.leaked_cores.load(Ordering::Relaxed), 0);
    assert!(shared.commands.load(Ordering::Relaxed) >= 4);
    assert_eq!(shared.dropped_sources.load(Ordering::Relaxed), 1);
}
