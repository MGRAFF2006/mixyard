//! Design spike: N-mix matrix inside PipeWire (option A) versus one gain
//! filter per send with PipeWire fan-in summing (option B).
//!
//!   pw-matrix-spike gen     --sources S [--first K] [--signal sine|noise] [--amp A]
//!   pw-matrix-spike matrix  --sources S --mixes M --gains FILE [--rate R] [--max-frames F]
//!   pw-matrix-spike sends   --gains FILE
//!
//! gains FILE lines: `source mix linear_gain muted(0|1)`. Absent pairs are
//! mix-minus (no send). stdin commands while running:
//!   g <source> <mix> <linear_gain> <ramp_frames>
//! Stats go to stderr every 2 s. Not product code.

use mixyard::audio::{Limits, Pcm, Processor};
use mixyard::{
    AudioFormat, BackendLimits, Config, Evidence, Gain, Inventory, Mix, Observation, Origin,
    Platform, Selector, Send as MxSend, Source,
};
use pipewire as pw;
use pw::filter::{FilterFlags, FilterPort, FilterRc, PortFlags};
use pw::properties::properties;
use pw::spa::utils::Direction;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::BufRead;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- RT accounting

struct Counting;
thread_local! {
    static IN_RT: Cell<bool> = const { Cell::new(false) };
}
static RT_ALLOCS: AtomicU64 = AtomicU64::new(0);
fn note_alloc() {
    if IN_RT.try_with(|c| c.get()).unwrap_or(false) {
        RT_ALLOCS.fetch_add(1, Relaxed);
    }
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note_alloc();
        System.alloc(l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        note_alloc();
        System.alloc_zeroed(l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        note_alloc();
        System.realloc(p, l, n)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        note_alloc();
        System.dealloc(p, l)
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

static CALLBACKS: AtomicU64 = AtomicU64::new(0);
static BUSY_NS: AtomicU64 = AtomicU64::new(0);
static BUSY_MAX_NS: AtomicU64 = AtomicU64::new(0);
static RENDER_ERR: AtomicU64 = AtomicU64::new(0);
static MISSING_IN: AtomicU64 = AtomicU64::new(0);
static RATE_MISMATCH: AtomicU64 = AtomicU64::new(0);
static CMDS: AtomicU64 = AtomicU64::new(0);

struct Rt(Instant);
impl Rt {
    fn enter() -> Self {
        IN_RT.with(|c| c.set(true));
        Rt(Instant::now())
    }
}
impl Drop for Rt {
    fn drop(&mut self) {
        let ns = self.0.elapsed().as_nanos() as u64;
        CALLBACKS.fetch_add(1, Relaxed);
        BUSY_NS.fetch_add(ns, Relaxed);
        BUSY_MAX_NS.fetch_max(ns, Relaxed);
        IN_RT.with(|c| c.set(false));
    }
}

fn stats_thread(label: String, filters: usize) {
    std::thread::spawn(move || {
        let (mut c0, mut b0) = (0u64, 0u64);
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let c = CALLBACKS.load(Relaxed);
            let b = BUSY_NS.load(Relaxed);
            let max = BUSY_MAX_NS.swap(0, Relaxed);
            let dc = c - c0;
            let cycles = dc as f64 / filters.max(1) as f64;
            let busy_per_cycle = if cycles > 0.0 { (b - b0) as f64 / cycles / 1000.0 } else { 0.0 };
            eprintln!(
                "stats {label} filters={filters} callbacks={c} graph_cycles_2s={cycles:.0} busy_us_per_graph_cycle={busy_per_cycle:.2} max_single_callback_us={:.2} rt_allocs={} render_err={} missing_in={} rate_mismatch={} cmds={}",
                max as f64 / 1000.0,
                RT_ALLOCS.load(Relaxed),
                RENDER_ERR.load(Relaxed),
                MISSING_IN.load(Relaxed),
                RATE_MISMATCH.load(Relaxed),
                CMDS.load(Relaxed),
            );
            c0 = c;
            b0 = b;
        }
    });
}

// ---------------------------------------------------------------- args

struct Args(HashMap<String, String>);
impl Args {
    fn parse(items: &[String]) -> Self {
        let mut map = HashMap::new();
        let mut it = items.iter();
        while let Some(k) = it.next() {
            let k = k.trim_start_matches("--").to_string();
            map.insert(k, it.next().cloned().unwrap_or_default());
        }
        Self(map)
    }
    fn get<T: std::str::FromStr>(&self, k: &str, d: T) -> T {
        self.0.get(k).and_then(|v| v.parse().ok()).unwrap_or(d)
    }
    fn s(&self, k: &str, d: &str) -> String {
        self.0.get(k).cloned().unwrap_or_else(|| d.to_string())
    }
}

struct GainLine {
    source: usize,
    mix: usize,
    lin: f64,
    muted: bool,
}
fn read_gains(path: &str) -> Vec<GainLine> {
    std::fs::read_to_string(path)
        .expect("gains file")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            GainLine {
                source: f[0].parse().unwrap(),
                mix: f[1].parse().unwrap(),
                lin: f[2].parse().unwrap(),
                muted: f.get(3).map(|v| *v == "1").unwrap_or(false),
            }
        })
        .collect()
}

fn pw_core() -> (pw::main_loop::MainLoopRc, pw::context::ContextRc, pw::core::CoreRc) {
    pw::init();
    let ml = pw::main_loop::MainLoopRc::new(None).expect("mainloop");
    let ctx = pw::context::ContextRc::new(&ml, None).expect("context");
    let core = ctx.connect_rc(None).expect("connect");
    (ml, ctx, core)
}

fn new_filter(core: &pw::core::CoreRc, name: &str) -> FilterRc {
    FilterRc::new(
        core.clone(),
        name,
        properties! {
            *pw::keys::NODE_NAME => name,
            *pw::keys::NODE_DESCRIPTION => name,
            *pw::keys::NODE_ALWAYS_PROCESS => "true",
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Filter",
            *pw::keys::MEDIA_ROLE => "DSP",
        },
    )
    .expect("filter")
}

fn port(f: &FilterRc, dir: Direction, name: &str) -> FilterPort {
    f.add_port(
        dir,
        PortFlags::MAP_BUFFERS,
        properties! {
            *pw::keys::FORMAT_DSP => "32 bit float mono audio",
            *pw::keys::PORT_NAME => name,
        },
        &mut [],
    )
    .expect("port")
}

// ---------------------------------------------------------------- gen

struct GenRt {
    phase: Vec<f64>,
    freq: Vec<f64>,
    rng: Vec<u32>,
    noise: bool,
    amp: f64,
}

fn run_gen(a: &Args) {
    let sources: usize = a.get("sources", 1);
    let first: usize = a.get("first", 0);
    let base: f64 = a.get("base", 300.0);
    let step: f64 = a.get("step", 100.0);
    let amp: f64 = a.get("amp", 0.05);
    let noise = a.s("signal", "sine") == "noise";
    let name = a.s("name", "mxgen");
    let (ml, _ctx, core) = pw_core();
    let f = new_filter(&core, &name);
    let mut ports = Vec::new();
    let mut freq = Vec::new();
    for k in first..first + sources {
        for (ch, off) in [("FL", 0.0), ("FR", step / 2.0)] {
            ports.push(port(&f, Direction::Output, &format!("src{k}_{ch}")));
            freq.push(base + step * k as f64 + off);
        }
    }
    let n = ports.len();
    let rt = GenRt {
        phase: vec![0.0; n],
        freq,
        rng: (0..n as u32).map(|i| 0x9E37_79B9 ^ (i + 1).wrapping_mul(0x85EB_CA6B)).collect(),
        noise,
        amp,
    };
    let _l = f
        .add_local_listener_with_user_data(rt)
        .process(move |filter, rt, pos| {
            let _g = Rt::enter();
            let frames = pos.clock.duration as u32;
            let rate = pos.clock.rate.denom as f64;
            for (i, p) in ports.iter().enumerate() {
                let buf = filter.get_dsp_buffer::<f32>(p, frames).unwrap_or(&mut []);
                let inc = std::f64::consts::TAU * rt.freq[i] / rate;
                for j in 0..frames as usize {
                    let v = if rt.noise {
                        let mut x = rt.rng[i];
                        x ^= x << 13;
                        x ^= x >> 17;
                        x ^= x << 5;
                        rt.rng[i] = x;
                        (x as f64 / u32::MAX as f64 * 2.0 - 1.0) * rt.amp
                    } else {
                        rt.phase[i].sin() * rt.amp
                    };
                    rt.phase[i] = (rt.phase[i] + inc) % std::f64::consts::TAU;
                    if let Some(s) = buf.get_mut(j) {
                        *s = v as f32;
                    }
                }
            }
        })
        .register()
        .expect("listener");
    f.connect(FilterFlags::RT_PROCESS, &mut []).expect("connect");
    stats_thread(name, 1);
    ml.run();
}

// ---------------------------------------------------------------- matrix (A)
//
// Control lives on the PipeWire main loop (as Pipeweaver's manager does). It
// owns the desired state, compiles a complete `Core` off the RT thread and
// hands it over through a wait-free SPSC ring; the RT callback swaps it in at
// a cycle boundary and returns the old Core through a second ring, so every
// allocation and free happens on the main loop. Gain changes travel through a
// third ring as (source, mix) commands resolved by a dense table in the Core.

const MAX_SOURCES: usize = 32;
const MAX_MIXES: usize = 16;
const NO_EDGE: u32 = u32::MAX;

struct Cmd {
    source: u16,
    mix: u16,
    gain: f64,
    ramp: u32,
}

struct Core {
    p: Processor,
    scratch: Vec<Vec<f32>>, // per source, interleaved stereo, max_frames * 2
    src_plan: Vec<usize>,   // source k -> plan index
    mix_plan: Vec<usize>,   // mix m -> plan index
    edge: Vec<u32>,         // [k * MAX_MIXES + m] -> send index
    inputs: Vec<FilterPort>,
    outputs: Vec<FilterPort>,
    format: AudioFormat,
    max_frames: usize,
}

struct Holder {
    core: Box<Core>,
    next: rtrb::Consumer<Box<Core>>,
    garbage: rtrb::Producer<Box<Core>>,
    cmds: rtrb::Consumer<Cmd>,
}

fn compile_core(
    sources: usize,
    mixes: usize,
    rate: u32,
    max_frames: usize,
    gains: &[GainLine],
    inputs: Vec<FilterPort>,
    outputs: Vec<FilterPort>,
) -> Box<Core> {
    assert!(sources <= MAX_SOURCES && mixes <= MAX_MIXES);
    let format = AudioFormat { channels: 2, sample_rate_hz: rate };
    let sel = |k: usize| Selector::App { application_id: format!("app{k}") };
    let config = Config {
        schema_version: 2,
        revision: 1,
        sources: (0..sources).map(|k| Source { id: format!("s{k}"), selector: sel(k) }).collect(),
        mixes: (0..mixes)
            .map(|m| Mix {
                id: format!("m{m}"),
                name: format!("Mix {m}"),
                channels: 2,
                sample_rate_hz: rate,
                master: Gain::default(),
                exclude_groups: vec![],
            })
            .collect(),
        // Compile at gain 0 (the planner caps linear gain at 1 and the summed
        // peak at 1); real gains, including boost, are applied below with
        // set_send_gain, which accepts any finite gain >= 0.
        sends: gains
            .iter()
            .map(|g| MxSend { source: format!("s{}", g.source), mix: format!("m{}", g.mix), gain: 0.0, mute: false })
            .collect(),
        outputs: vec![],
        media_controls: vec![],
    };
    let inventory = Inventory {
        schema_version: 2,
        revision: 1,
        platform: Platform::Linux,
        evidence: Evidence::NativeDiscovery,
        sources: (0..sources)
            .map(|k| Observation { observed_id: format!("pw:{k}"), selector: sel(k), origin: Origin::External, format: Some(format) })
            .collect(),
        outputs: vec![],
        media_sessions: vec![],
        limits: BackendLimits::default(),
    };
    let limits = Limits {
        max_frames,
        max_sources: sources,
        max_mixes: mixes,
        max_sends: sources * mixes,
        max_outputs: 0,
        max_buffer_samples: max_frames * 2 * 2 * mixes,
    };
    let mut p = Processor::compile(&config, &inventory, rate, limits).expect("compile");
    let src_plan: Vec<usize> = (0..sources)
        .map(|k| p.plan().sources.iter().position(|s| s.source == format!("s{k}")).unwrap())
        .collect();
    let mix_plan: Vec<usize> = (0..mixes)
        .map(|m| p.plan().mixes.iter().position(|x| x.id == format!("m{m}")).unwrap())
        .collect();
    let mut edge = vec![NO_EDGE; MAX_SOURCES * MAX_MIXES];
    let edges: Vec<(usize, usize)> = p.send_edges().collect();
    for (i, (s, m)) in edges.into_iter().enumerate() {
        let k = src_plan.iter().position(|&x| x == s).unwrap();
        let mm = mix_plan.iter().position(|&x| x == m).unwrap();
        edge[k * MAX_MIXES + mm] = i as u32;
    }
    for g in gains {
        let lin = if g.muted { 0.0 } else { g.lin };
        p.set_send_gain(edge[g.source * MAX_MIXES + g.mix] as usize, lin, 0).unwrap();
    }
    Box::new(Core {
        p,
        scratch: (0..sources).map(|_| vec![0.0f32; max_frames * 2]).collect(),
        src_plan,
        mix_plan,
        edge,
        inputs,
        outputs,
        format,
        max_frames,
    })
}

fn process_matrix(filter: &pw::filter::Filter, h: &mut Holder, pos: pw::spa::sys::spa_io_position) {
    let _g = Rt::enter();
    if let Ok(next) = h.next.pop() {
        let old = std::mem::replace(&mut h.core, next);
        // Capacity is ample; if it were full the drop would free on RT, so count it.
        if h.garbage.push(old).is_err() {
            RENDER_ERR.fetch_add(1_000_000, Relaxed);
        }
    }
    let rt = &mut *h.core;
    while let Ok(c) = h.cmds.pop() {
        let i = rt.edge[c.source as usize * MAX_MIXES + c.mix as usize];
        if i != NO_EDGE {
            let _ = rt.p.set_send_gain(i as usize, c.gain, c.ramp as usize);
            CMDS.fetch_add(1, Relaxed);
        }
    }
    let frames = pos.clock.duration as usize;
    if pos.clock.rate.denom != rt.format.sample_rate_hz || frames == 0 || frames > rt.max_frames {
        RATE_MISMATCH.fetch_add(1, Relaxed);
        for o in &rt.outputs {
            filter.get_dsp_buffer::<f32>(o, frames as u32).unwrap_or(&mut []).fill(0.0);
        }
        return;
    }
    // Planar PipeWire ports -> interleaved engine input.
    let mut present = [false; MAX_SOURCES];
    for (k, scratch) in rt.scratch.iter_mut().enumerate() {
        let l = filter.get_dsp_buffer::<f32>(&rt.inputs[2 * k], frames as u32).unwrap_or(&mut []);
        let r = filter.get_dsp_buffer::<f32>(&rt.inputs[2 * k + 1], frames as u32).unwrap_or(&mut []);
        if l.len() != frames || r.len() != frames {
            MISSING_IN.fetch_add(1, Relaxed);
            continue;
        }
        for j in 0..frames {
            scratch[2 * j] = l[j];
            scratch[2 * j + 1] = r[j];
        }
        present[k] = true;
    }
    let mut pcm: [Option<Pcm<'_, f32>>; MAX_SOURCES] = [None; MAX_SOURCES];
    for (k, scratch) in rt.scratch.iter().enumerate() {
        if present[k] {
            pcm[rt.src_plan[k]] = Some(Pcm { format: rt.format, samples: &scratch[..frames * 2] });
        }
    }
    if rt.p.render(frames, &pcm[..rt.scratch.len()]).is_err() {
        RENDER_ERR.fetch_add(1, Relaxed);
        for o in &rt.outputs {
            filter.get_dsp_buffer::<f32>(o, frames as u32).unwrap_or(&mut []).fill(0.0);
        }
        return;
    }
    for (m, &pm) in rt.mix_plan.iter().enumerate() {
        let mix = rt.p.mix_samples(pm).unwrap();
        for ch in 0..2 {
            let out = filter.get_dsp_buffer::<f32>(&rt.outputs[2 * m + ch], frames as u32).unwrap_or(&mut []);
            for (j, s) in out.iter_mut().enumerate() {
                *s = mix[2 * j + ch];
            }
        }
    }
}

struct Control {
    filter: FilterRc,
    sources: usize,
    mixes: usize,
    rate: u32,
    max_frames: usize,
    gains: Vec<GainLine>,
    inputs: Vec<FilterPort>,
    outputs: Vec<FilterPort>,
    next: rtrb::Producer<Box<Core>>,
    garbage: rtrb::Consumer<Box<Core>>,
    cmds: rtrb::Producer<Cmd>,
}

impl Control {
    fn republish(&mut self) {
        let t = Instant::now();
        let core = compile_core(self.sources, self.mixes, self.rate, self.max_frames, &self.gains, self.inputs.clone(), self.outputs.clone());
        let _ = self.next.push(core);
        eprintln!("topology sources={} mixes={} compiled_in_us={}", self.sources, self.mixes, t.elapsed().as_micros());
    }
    fn handle(&mut self, line: &str) {
        while let Ok(old) = self.garbage.pop() {
            drop(old); // freed on the main loop, never on RT
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["g", s, m, gain, ramp] => {
                let (s, m): (usize, usize) = (s.parse().unwrap_or(0), m.parse().unwrap_or(0));
                let gain: f64 = gain.parse().unwrap_or(0.0);
                if let Some(g) = self.gains.iter_mut().find(|g| g.source == s && g.mix == m) {
                    g.lin = gain;
                    g.muted = false;
                }
                let _ = self.cmds.push(Cmd { source: s as u16, mix: m as u16, gain, ramp: ramp.parse().unwrap_or(0) });
            }
            // addsrc K MIX GAIN: two new live input ports and one send.
            ["addsrc", k, m, gain] => {
                let k: usize = k.parse().unwrap();
                assert_eq!(k, self.sources, "sources are added in order");
                for ch in ["FL", "FR"] {
                    self.inputs.push(port(&self.filter, Direction::Input, &format!("in{k}_{ch}")));
                }
                self.sources += 1;
                self.gains.push(GainLine { source: k, mix: m.parse().unwrap(), lin: gain.parse().unwrap(), muted: false });
                self.republish();
            }
            // addmix M GAIN: two new live output ports; every source sends at GAIN.
            ["addmix", m, gain] => {
                let m: usize = m.parse().unwrap();
                assert_eq!(m, self.mixes, "mixes are added in order");
                for ch in ["FL", "FR"] {
                    self.outputs.push(port(&self.filter, Direction::Output, &format!("mix{m}_{ch}")));
                }
                self.mixes += 1;
                for s in 0..self.sources {
                    self.gains.push(GainLine { source: s, mix: m, lin: gain.parse().unwrap(), muted: false });
                }
                self.republish();
            }
            _ => {}
        }
        eprintln!("cmd {line}");
    }
}

fn run_matrix(a: &Args) {
    let sources: usize = a.get("sources", 8);
    let mixes: usize = a.get("mixes", 6);
    let rate: u32 = a.get("rate", 48_000);
    let max_frames: usize = a.get("max-frames", 8192);
    let name = a.s("name", "mxmatrix");
    let gains = read_gains(&a.s("gains", "gains.txt"));

    let (ml, _ctx, core) = pw_core();
    let f = new_filter(&core, &name);
    let inputs: Vec<FilterPort> = (0..sources)
        .flat_map(|k| ["FL", "FR"].map(|ch| (k, ch)))
        .map(|(k, ch)| port(&f, Direction::Input, &format!("in{k}_{ch}")))
        .collect();
    let outputs: Vec<FilterPort> = (0..mixes)
        .flat_map(|m| ["FL", "FR"].map(|ch| (m, ch)))
        .map(|(m, ch)| port(&f, Direction::Output, &format!("mix{m}_{ch}")))
        .collect();
    let first = compile_core(sources, mixes, rate, max_frames, &gains, inputs.clone(), outputs.clone());
    let (next_tx, next_rx) = rtrb::RingBuffer::<Box<Core>>::new(4);
    let (garbage_tx, garbage_rx) = rtrb::RingBuffer::<Box<Core>>::new(4);
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::<Cmd>::new(1024);
    let holder = Holder { core: first, next: next_rx, garbage: garbage_tx, cmds: cmd_rx };
    let _l = f
        .add_local_listener_with_user_data(holder)
        .process(process_matrix)
        .register()
        .expect("listener");
    f.connect(FilterFlags::RT_PROCESS, &mut []).expect("connect");

    let control = std::cell::RefCell::new(Control {
        filter: f.clone(),
        sources,
        mixes,
        rate,
        max_frames,
        gains,
        inputs,
        outputs,
        next: next_tx,
        garbage: garbage_rx,
        cmds: cmd_tx,
    });
    let (line_tx, line_rx) = pw::channel::channel::<String>();
    let _attached = line_rx.attach(ml.loop_(), move |line| control.borrow_mut().handle(&line));
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = line_tx.send(line);
        }
    });
    stats_thread(name, 1);
    ml.run();
}

// ---------------------------------------------------------------- sends (B)

struct SendCtl {
    gain_bits: AtomicU64,
    ramp: AtomicU32,
    generation: AtomicU32,
}
struct SendRt {
    ctl: Arc<SendCtl>,
    seen: u32,
    from: f64,
    to: f64,
    pos: usize,
    frames: usize,
}
impl SendRt {
    fn value(&self, k: usize) -> f64 {
        if k >= self.frames {
            self.to
        } else {
            self.from + (self.to - self.from) * (k as f64 / self.frames as f64)
        }
    }
}

fn run_sends(a: &Args) {
    let gains = read_gains(&a.s("gains", "gains.txt"));
    let (ml, _ctx, core) = pw_core();
    let mut keep = Vec::new();
    let mut ctls: HashMap<(usize, usize), Arc<SendCtl>> = HashMap::new();
    for g in &gains {
        // Pipeweaver semantics: a muted send keeps its filter; the daemon removes its links.
        let name = format!("mxsend_{}_{}", g.source, g.mix);
        let f = new_filter(&core, &name);
        let ins = [port(&f, Direction::Input, "in_FL"), port(&f, Direction::Input, "in_FR")];
        let outs = [port(&f, Direction::Output, "out_FL"), port(&f, Direction::Output, "out_FR")];
        let ctl = Arc::new(SendCtl { gain_bits: AtomicU64::new(g.lin.to_bits()), ramp: AtomicU32::new(0), generation: AtomicU32::new(0) });
        ctls.insert((g.source, g.mix), ctl.clone());
        let rt = SendRt { ctl, seen: 0, from: g.lin, to: g.lin, pos: 0, frames: 0 };
        let l = f
            .add_local_listener_with_user_data(rt)
            .process(move |filter, rt, pos| {
                let _g = Rt::enter();
                let frames = pos.clock.duration as usize;
                let gen = rt.ctl.generation.load(std::sync::atomic::Ordering::Acquire);
                if gen != rt.seen {
                    rt.seen = gen;
                    rt.from = rt.value(rt.pos);
                    rt.to = f64::from_bits(rt.ctl.gain_bits.load(Relaxed));
                    rt.frames = rt.ctl.ramp.load(Relaxed) as usize;
                    rt.pos = 0;
                }
                for ch in 0..2 {
                    let i = filter.get_dsp_buffer::<f32>(&ins[ch], frames as u32).unwrap_or(&mut []);
                    let o = filter.get_dsp_buffer::<f32>(&outs[ch], frames as u32).unwrap_or(&mut []);
                    if o.is_empty() {
                        continue;
                    }
                    if i.len() != o.len() {
                        o.fill(0.0);
                        continue;
                    }
                    if rt.pos >= rt.frames {
                        let g = rt.to as f32;
                        for (o, i) in o.iter_mut().zip(i.iter()) {
                            *o = *i * g;
                        }
                    } else {
                        for (j, (o, i)) in o.iter_mut().zip(i.iter()).enumerate() {
                            *o = (*i as f64 * rt.value(rt.pos + j + 1)) as f32;
                        }
                    }
                }
                rt.pos = (rt.pos + frames).min(rt.frames);
            })
            .register()
            .expect("listener");
        f.connect(FilterFlags::RT_PROCESS, &mut []).expect("connect");
        keep.push((f, l));
    }
    let n = keep.len();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() == 5 && f[0] == "g" {
                let key = (f[1].parse().unwrap_or(0), f[2].parse().unwrap_or(0));
                if let Some(c) = ctls.get(&key) {
                    c.gain_bits.store(f[3].parse::<f64>().unwrap_or(0.0).to_bits(), Relaxed);
                    c.ramp.store(f[4].parse().unwrap_or(0), Relaxed);
                    c.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
                    CMDS.fetch_add(1, Relaxed);
                    eprintln!("cmd {line}");
                }
            }
        }
    });
    stats_thread(a.s("name", "mxsends"), n);
    ml.run();
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let a = Args::parse(&argv[2.min(argv.len())..]);
    match argv.get(1).map(String::as_str) {
        Some("gen") => run_gen(&a),
        Some("matrix") => run_matrix(&a),
        Some("sends") => run_sends(&a),
        _ => {
            eprintln!("usage: pw-matrix-spike gen|matrix|sends [--key value]...");
            std::process::exit(2);
        }
    }
}
