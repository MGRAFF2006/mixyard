//! The N-mix matrix filter: one PipeWire filter node whose process callback
//! renders every mix (see the `mixyard-engine-matrix` crate).
//!
//! Each source slot is an input port pair and each mix slot an output port
//! pair. Ports are added in slot order and never removed, so the filter's
//! local port id of a slot's channel is always `slot * 2 + channel`, which is
//! what links address. A freed slot is reused by the next source or mix.

use super::{PortLocation, Store};
use crate::{Direction, MatrixProperties};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use mixyard_engine_matrix::{Control, PortIo, Slot, Spec};
use oneshot::Sender;
use pipewire::core::CoreRc;
use pipewire::filter::{
    Filter, FilterFlags, FilterListener, FilterPort, FilterRc, FilterState, PortFlags,
};
use pipewire::keys::{
    APP_ID, AUDIO_CHANNEL, FORMAT_DSP, MEDIA_CATEGORY, MEDIA_ROLE, MEDIA_TYPE, NODE_ALWAYS_PROCESS,
    NODE_DESCRIPTION, NODE_NAME, NODE_NICK, OBJECT_LINGER, PORT_NAME,
};
use pipewire::properties::properties;
use pipewire::spa::pod::Pod;
use pipewire::spa::pod::builder::Builder;
use pipewire::spa::sys::{
    SPA_TYPE_OBJECT_ParamProcessLatency, spa_process_latency_build, spa_process_latency_info,
};
use pipewire::spa::utils;
use std::cell::RefCell;
use std::rc::Weak;
use std::sync::atomic::Ordering;
use strum::IntoEnumIterator;
use ulid::Ulid;

/// A filter port handle the process callback may use.
#[derive(Clone)]
pub(crate) struct MatrixPort(FilterPort);

// SAFETY: a FilterPort is the user-data pointer PipeWire allocated for the
// port; it stays valid until the filter is destroyed. The matrix never removes
// ports, and the filter (with the process callback that owns the Rt side) is
// dropped together with the ManagedMatrix on the main loop.
unsafe impl Send for MatrixPort {}

/// The current cycle's port buffers.
struct Io<'a> {
    filter: &'a Filter,
    frames: u32,
}

impl PortIo<MatrixPort> for Io<'_> {
    fn input(&mut self, port: &MatrixPort) -> Option<&[f32]> {
        // get_dsp_buffer takes the oldest queued buffer and hands it back to
        // PipeWire. Take all of them and use the newest: a backlog left by a
        // skipped cycle would otherwise delay this source by a quantum for good.
        let mut newest: &[f32] = &[];
        for _ in 0..MAX_INPUT_BACKLOG {
            match self.filter.get_dsp_buffer::<f32>(&port.0, self.frames) {
                Ok(buffer) if !buffer.is_empty() => newest = buffer,
                _ => break,
            }
        }
        (!newest.is_empty()).then_some(newest)
    }

    fn output(&mut self, port: &MatrixPort) -> Option<&mut [f32]> {
        let buffer = self
            .filter
            .get_dsp_buffer::<f32>(&port.0, self.frames)
            .ok()?;
        (!buffer.is_empty()).then_some(buffer)
    }
}

/// Most queued buffers one input port gives up per cycle.
const MAX_INPUT_BACKLOG: usize = 16;

/// Matrix statistics go to the debug log every this many ticks (about 5 s).
const STATS_EVERY_TICKS: u32 = 250;

pub(crate) struct ManagedMatrix {
    pub(crate) id: Ulid,
    pub(crate) pw_id: Option<u32>,
    control: Control<MatrixPort>,
    input_pairs: u16,
    output_pairs: u16,
    ticks: u32,
    /// Missing-input counts per source slot at the last stats line.
    logged_missing: Vec<u64>,
    /// Port requests PipeWire has confirmed, waiting for the callback to
    /// render with the new ports (see [`Control::ports_live`]). There is no
    /// fallback: the daemon gives up after its own timeout and reports it,
    /// rather than link ports the callback may skip.
    waiting_ports: Vec<Sender<()>>,
    ready_sender: Option<Sender<()>>,

    // Declared last: dropped after the control, the listener (which owns the
    // process callback) before the filter.
    _listener: FilterListener<()>,
    filter: FilterRc,
}

impl ManagedMatrix {
    /// One debug line with the callback's counters, and a warning for every
    /// source slot that had cycles without input since the last line.
    fn log_stats(&mut self) {
        let shared = self.control.shared();
        debug!(
            "[{}] Matrix: cycles {}, core swaps {}, gain commands {}, silent cycles {}, \
             dropped source blocks {}, render errors {}",
            self.id,
            shared.cycles.load(Ordering::Relaxed),
            shared.swaps.load(Ordering::Relaxed),
            shared.commands.load(Ordering::Relaxed),
            shared.silent_cycles.load(Ordering::Relaxed),
            shared.dropped_sources.load(Ordering::Relaxed),
            shared.render_errors.load(Ordering::Relaxed),
        );
        self.logged_missing.resize(self.input_pairs as usize, 0);
        for (slot, logged) in self.logged_missing.iter_mut().enumerate() {
            let now = shared.missing_inputs(slot as Slot);
            if now > *logged {
                debug!(
                    "[{}] Matrix source slot {slot}: {} cycles without input",
                    self.id,
                    now - *logged
                );
            }
            *logged = now;
        }
    }
}

fn add_pair(filter: &FilterRc, direction: utils::Direction, slot: Slot) -> Result<[MatrixPort; 2]> {
    let (prefix, flow) = match direction {
        utils::Direction::Input => ("source", "input"),
        _ => ("mix", "output"),
    };
    let mut ports = vec![];
    for location in PortLocation::iter() {
        let port = filter
            .add_port(
                direction,
                PortFlags::MAP_BUFFERS,
                properties! {
                    *FORMAT_DSP => "32 bit float mono audio",
                    *PORT_NAME => format!("{prefix}_{slot}_{flow}_{location}"),
                    *AUDIO_CHANNEL => format!("{location}")
                },
                &mut [],
            )
            .map_err(|e| anyhow!("Matrix port creation failed: {e}"))?;
        ports.push(MatrixPort(port));
    }
    let right = ports.pop().expect("two ports");
    let left = ports.pop().expect("two ports");
    Ok([left, right])
}

impl Store {
    pub fn create_matrix(
        &mut self,
        props: MatrixProperties,
        core: &CoreRc,
        store: Weak<RefCell<Store>>,
    ) -> Result<()> {
        if self.matrix.is_some() {
            bail!("The matrix already exists");
        }
        let properties = properties!(
            *APP_ID => &*props.app_id,
            *NODE_NAME => &*props.name,
            *NODE_NICK => &*props.name,
            *NODE_DESCRIPTION => &*props.description,
            *NODE_ALWAYS_PROCESS => "true",
            *MEDIA_TYPE => "Audio",
            *MEDIA_CATEGORY => "Filter",
            *MEDIA_ROLE => "DSP",
            *OBJECT_LINGER => "false",
        );
        let filter = FilterRc::new(core.clone(), &props.name, properties)
            .map_err(|e| anyhow!("Unable to create the matrix filter: {e}"))?;
        let (control, mut rt) = mixyard_engine_matrix::new::<MatrixPort>(props.rate, props.shared)
            .map_err(|e| anyhow!("Unable to create the matrix: {e}"))?;

        let id = props.matrix_id;
        let listener = filter
            .add_local_listener_with_user_data(())
            .state_changed(move |filter, _, _old, new| {
                if matches!(new, FilterState::Paused | FilterState::Streaming)
                    && let Some(store) = store.upgrade()
                    && let Ok(mut store) = store.try_borrow_mut()
                {
                    store.matrix_ready(id, filter.node_id());
                }
                if let FilterState::Error(e) = new {
                    warn!("[{id}] Matrix filter error: {e}");
                }
            })
            .process(move |filter, _, position| {
                // Real-time thread: Rt::process takes no locks and never
                // allocates, frees or panics.
                let frames = position.clock.duration as u32;
                let rate = position.clock.rate.denom;
                let mut io = Io { filter, frames };
                rt.process(rate, frames as usize, &mut io);
            })
            .register()
            .map_err(|e| anyhow!("Unable to register the matrix filter: {e:?}"))?;

        // Zero added latency: the matrix renders within the cycle.
        let mut buffer = vec![];
        let builder = Builder::new(&mut buffer);
        let latency = spa_process_latency_info {
            quantum: 0.,
            rate: 0,
            ns: 0,
        };
        let pod = unsafe {
            Pod::from_raw(spa_process_latency_build(
                builder.as_raw_ptr(),
                SPA_TYPE_OBJECT_ParamProcessLatency,
                &latency,
            ))
        };
        filter
            .connect(FilterFlags::RT_PROCESS, &mut [pod])
            .map_err(|e| anyhow!("Unable to connect the matrix filter: {e}"))?;

        debug!("[{id}] Matrix created at {} Hz", props.rate);
        self.matrix = Some(ManagedMatrix {
            id,
            pw_id: None,
            control,
            input_pairs: 0,
            output_pairs: 0,
            ticks: 0,
            logged_missing: vec![],
            waiting_ports: vec![],
            ready_sender: props.ready_sender,
            _listener: listener,
            filter,
        });
        Ok(())
    }

    fn matrix_ready(&mut self, id: Ulid, pw_id: u32) {
        if let Some(matrix) = self.matrix.as_mut().filter(|m| m.id == id) {
            matrix.pw_id = Some(pw_id);
            if let Some(sender) = matrix.ready_sender.take() {
                let _ = sender.send(());
            }
        }
    }

    fn matrix_mut(&mut self, id: Ulid) -> Result<&mut ManagedMatrix> {
        self.matrix
            .as_mut()
            .filter(|m| m.id == id)
            .ok_or_else(|| anyhow!("Matrix {id} not found"))
    }

    /// Make sure input pairs `0..sources` and output pairs `0..mixes` exist.
    /// `done` fires once PipeWire has processed the new ports, so links to
    /// them can be created.
    pub fn matrix_ensure_ports(
        &mut self,
        id: Ulid,
        sources: u16,
        mixes: u16,
        core: &CoreRc,
        done: Sender<()>,
    ) -> Result<()> {
        if sources as usize > mixyard_engine_matrix::MAX_SOURCES
            || mixes as usize > mixyard_engine_matrix::MAX_MIXES
        {
            bail!("Matrix port request {sources}x{mixes} exceeds the matrix size");
        }
        let matrix = self.matrix_mut(id)?;
        let mut added = false;
        while matrix.input_pairs < sources {
            let slot = matrix.input_pairs;
            let pair = add_pair(&matrix.filter, utils::Direction::Input, slot)?;
            matrix.control.set_input_ports(slot, pair);
            matrix.input_pairs += 1;
            added = true;
        }
        while matrix.output_pairs < mixes {
            let slot = matrix.output_pairs;
            let pair = add_pair(&matrix.filter, utils::Direction::Output, slot)?;
            matrix.control.set_output_ports(slot, pair);
            matrix.output_pairs += 1;
            added = true;
        }
        if added {
            // Hand the new ports to the callback before anything links them.
            if let Err(e) = matrix.control.tick() {
                warn!("[{id}] Matrix publish failed: {e}");
            }
            let seq = core.sync(0).map_err(|e| anyhow!("Core sync failed: {e}"))?;
            self.pending_matrix_syncs.insert(seq.raw(), done);
        } else {
            let _ = done.send(());
        }
        Ok(())
    }

    /// PipeWire has processed new ports. Links to them wait until the callback
    /// reads them every cycle: a linked input port it skips starves for good.
    pub fn matrix_sync_done(&mut self, seq: i32) -> bool {
        let Some(done) = self.pending_matrix_syncs.remove(&seq) else {
            return false;
        };
        match self.matrix.as_mut() {
            Some(matrix) if !matrix.control.ports_live() => {
                matrix.waiting_ports.push(done);
            }
            _ => {
                let _ = done.send(());
            }
        }
        true
    }

    pub fn matrix_apply(&mut self, id: Ulid, spec: Spec) -> Result<()> {
        let matrix = self.matrix_mut(id)?;
        for send in &spec.sends {
            if send.source >= matrix.input_pairs || send.mix >= matrix.output_pairs {
                bail!(
                    "Send {}->{} names a slot without ports",
                    send.source,
                    send.mix
                );
            }
        }
        matrix
            .control
            .apply(spec)
            .map_err(|e| anyhow!("Matrix rejected the spec: {e}"))
    }

    /// Periodic housekeeping: free returned cores, follow the graph rate and
    /// retry anything a full ring held back.
    pub fn matrix_tick(&mut self) {
        let Some(matrix) = self.matrix.as_mut() else {
            return;
        };
        if let Err(e) = matrix.control.tick() {
            warn!("[{}] Matrix tick failed: {e}", matrix.id);
        }
        if !matrix.waiting_ports.is_empty() && matrix.control.ports_live() {
            for done in matrix.waiting_ports.drain(..) {
                let _ = done.send(());
            }
        }
        matrix.ticks = matrix.ticks.wrapping_add(1);
        if matrix.ticks % STATS_EVERY_TICKS == 0 {
            matrix.log_stats();
        }
    }

    /// The (node, local port id) of a matrix slot's channel.
    pub(crate) fn matrix_port(
        &self,
        id: Ulid,
        slot: Slot,
        direction: Direction,
        location: PortLocation,
    ) -> Result<(u32, u32)> {
        let matrix = self
            .matrix
            .as_ref()
            .filter(|m| m.id == id)
            .ok_or_else(|| anyhow!("Matrix {id} not found"))?;
        let pw_id = matrix.pw_id.ok_or_else(|| anyhow!("Matrix not ready"))?;
        let pairs = match direction {
            Direction::In => matrix.input_pairs,
            Direction::Out => matrix.output_pairs,
        };
        if slot >= pairs {
            bail!("Matrix slot {slot} has no ports");
        }
        let channel = match location {
            PortLocation::Left => 0,
            PortLocation::Right => 1,
        };
        Ok((pw_id, slot as u32 * 2 + channel))
    }
}
