//! The N-mix matrix filter: one PipeWire filter node whose process callback
//! renders every mix (see the `mixyard-engine-matrix` crate).
//!
//! Each source slot is an input port pair and each mix slot an output port
//! pair. The filter gets every pair, in slot order, before it connects, and
//! never adds or removes one later: PipeWire's filter appends a new port to
//! the list its process loop walks, without locking, so adding one to the
//! running filter races with the data thread. The filter's local port id of a
//! slot's channel is therefore always `slot * 2 + channel`, which is what
//! links address. A pair without a link costs PipeWire and the callback a
//! skipped entry per cycle. A freed slot is reused by the next source or mix.

use super::{PortLocation, PortRef, Store};
use crate::{Direction, MatrixProperties, MatrixSyncRequest};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use mixyard_engine_matrix::{Control, Mark, PortIo, Slot, Spec};
use mixyard_engine_matrix::{MAX_MIXES, MAX_SOURCES, RAMP_MS};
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
    ticks: u32,
    /// Missing-input counts per source slot at the last stats line.
    logged_missing: Vec<u64>,
    /// Oversized-cycle count at the last stats line.
    logged_oversized: u64,
    /// Sync requests whose ports PipeWire knows, waiting for the callback to
    /// render exactly their spec (see [`Control::settled`]). There is no
    /// fallback: the daemon gives up after its own timeout and reports it,
    /// rather than link ports the callback may skip or render stale.
    waiting: Vec<MatrixWaiter>,
    ready_sender: Option<Sender<()>>,

    // Dropped in Drop below: the filter is disconnected first, so the data
    // thread no longer runs the process callback the listener owns (both
    // leaked if the disconnect fails).
    listener: Option<FilterListener<()>>,
    filter: FilterRc,
}

impl Drop for ManagedMatrix {
    fn drop(&mut self) {
        // pw_filter_disconnect takes the node off the data loop (a blocking
        // invoke on it), so the callback is not running and will not run when
        // the listener, with the Rt and its cores, is freed.
        if let Err(e) = self.filter.disconnect() {
            // The callback may still run: leak its state, and the filter and
            // ports it points into, rather than free them under the data
            // thread. (An extra reference that is never dropped keeps the
            // pw_filter alive when the field drops.)
            warn!(
                "[{}] Matrix disconnect failed, leaking its state: {e}",
                self.id
            );
            std::mem::forget(self.listener.take());
            std::mem::forget(self.filter.clone());
            return;
        }
        self.listener.take();
    }
}

/// A sync request: fires once the callback renders the spec, and for a fade
/// once one ramp has been rendered after that.
pub(crate) struct MatrixWaiter {
    done: Option<Sender<()>>,
    fade: bool,
    /// The published state to wait for, once everything is published.
    mark: Option<Mark>,
    /// Rendered time (ns) at which the fade has ended, once reached.
    until: Option<u64>,
}

impl ManagedMatrix {
    /// Fire every sync request the callback has caught up with. A request
    /// marks the matrix once its spec (and anything newer) is published, then
    /// waits for the callback to reach that mark, so later changes never hold
    /// it back.
    fn release_waiters(&mut self) {
        if self.waiting.is_empty() {
            return;
        }
        let control = &self.control;
        // Loaded before `reached` below: the cycle that first renders the
        // mark adds its time after publishing that, so the fade's start is
        // never counted late. Time, not frames, so a rate change cannot cut it short.
        let rendered = control.shared().rendered_ns.load(Ordering::Acquire);
        let ramp = u64::from(RAMP_MS) * 1_000_000;
        let published = control.published();
        self.waiting.retain_mut(|waiter| {
            if waiter.mark.is_none() && published {
                waiter.mark = Some(control.mark());
            }
            match waiter.mark {
                Some(mark) if control.reached(mark) => {}
                _ => return true,
            }
            if waiter.fade {
                let until = *waiter.until.get_or_insert(rendered + ramp);
                if rendered < until {
                    return true;
                }
            }
            if let Some(done) = waiter.done.take() {
                let _ = done.send(());
            }
            false
        });
    }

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
        let oversized = shared.oversized_cycles.load(Ordering::Relaxed);
        if oversized > self.logged_oversized {
            warn!(
                "[{}] Matrix silent for {} cycles longer than {} frames: lower the graph quantum",
                self.id,
                oversized - self.logged_oversized,
                mixyard_engine_matrix::MAX_FRAMES
            );
        }
        self.logged_oversized = oversized;
        self.logged_missing.resize(MAX_SOURCES, 0);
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

/// Add one slot's port pair. The binding's `add_port` cannot report a failure
/// (pw_filter_add_port fails only beyond filter.c's 1024 ports, or out of
/// memory, and the binding then panics); the matrix has 192 ports, so a lone
/// port that would shift later slots' `slot * 2 + channel` ids cannot occur.
/// The name of a matrix port: unique among the filter's ports of its
/// direction, and what links to it name (see [`PortRef`]).
fn port_name(input: bool, slot: Slot, location: PortLocation) -> String {
    if input {
        format!("source_{slot}_input_{location}")
    } else {
        format!("mix_{slot}_output_{location}")
    }
}

fn add_pair(filter: &FilterRc, direction: utils::Direction, slot: Slot) -> Result<[MatrixPort; 2]> {
    let input = matches!(direction, utils::Direction::Input);
    let mut ports = vec![];
    for location in PortLocation::iter() {
        let port = filter
            .add_port(
                direction,
                PortFlags::MAP_BUFFERS,
                properties! {
                    *FORMAT_DSP => "32 bit float mono audio",
                    *PORT_NAME => port_name(input, slot, location),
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
        let (mut control, mut rt) =
            mixyard_engine_matrix::new::<MatrixPort>(props.rate, props.shared)
                .map_err(|e| anyhow!("Unable to create the matrix: {e}"))?;
        // Every port pair now, before the filter runs (see the module docs).
        for slot in 0..MAX_SOURCES as Slot {
            control.set_input_ports(slot, add_pair(&filter, utils::Direction::Input, slot)?);
        }
        for slot in 0..MAX_MIXES as Slot {
            control.set_output_ports(slot, add_pair(&filter, utils::Direction::Output, slot)?);
        }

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
                let frames = usize::try_from(position.clock.duration).unwrap_or(usize::MAX);
                let rate = position.clock.rate.denom;
                // Rt::process skips a cycle longer than MAX_FRAMES, but still
                // zeroes the outputs: never ask PipeWire for more samples than
                // a matrix buffer holds, whatever the clock reports.
                let mut io = Io {
                    filter,
                    frames: frames.min(mixyard_engine_matrix::MAX_FRAMES) as u32,
                };
                rt.process(rate, frames, &mut io);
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
            ticks: 0,
            logged_missing: vec![],
            logged_oversized: 0,
            waiting: vec![],
            ready_sender: props.ready_sender,
            listener: Some(listener),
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

    /// Make the request's spec the rendered matrix. `done` fires once the
    /// callback renders exactly the spec ([`Control::settled`]), and for a
    /// fade once one ramp has been rendered after that.
    pub fn matrix_sync(
        &mut self,
        id: Ulid,
        request: MatrixSyncRequest,
        done: Sender<()>,
    ) -> Result<()> {
        let MatrixSyncRequest { spec, fade } = request;
        self.matrix_apply(id, spec)?;
        let matrix = self.matrix_mut(id)?;
        matrix.waiting.push(MatrixWaiter {
            done: Some(done),
            fade,
            mark: None,
            until: None,
        });
        matrix.release_waiters();
        Ok(())
    }

    pub fn matrix_apply(&mut self, id: Ulid, spec: Spec) -> Result<()> {
        let matrix = self.matrix_mut(id)?;
        matrix
            .control
            .apply(spec)
            .map_err(|e| anyhow!("Matrix rejected the spec: {e}"))
    }

    /// Periodic housekeeping: handle links that failed after they were
    /// confirmed, free returned cores, follow the graph rate and retry anything
    /// a full ring held back.
    pub fn matrix_tick(&mut self) {
        for (parent, link) in std::mem::take(&mut self.failed_links) {
            self.managed_link_error(parent, link);
        }
        let Some(matrix) = self.matrix.as_mut() else {
            return;
        };
        if let Err(e) = matrix.control.tick() {
            warn!("[{}] Matrix tick failed: {e}", matrix.id);
        }
        matrix.release_waiters();
        matrix.ticks = matrix.ticks.wrapping_add(1);
        if matrix.ticks % STATS_EVERY_TICKS == 0 {
            matrix.log_stats();
        }
    }

    /// The node and port name of a matrix slot's channel. Links name matrix
    /// ports, never number them: PipeWire would read a node-local number as
    /// another port's global id first (see [`PortRef`]).
    pub(crate) fn matrix_port(
        &self,
        id: Ulid,
        slot: Slot,
        direction: Direction,
        location: PortLocation,
    ) -> Result<(u32, PortRef)> {
        let matrix = self
            .matrix
            .as_ref()
            .filter(|m| m.id == id)
            .ok_or_else(|| anyhow!("Matrix {id} not found"))?;
        let pw_id = matrix.pw_id.ok_or_else(|| anyhow!("Matrix not ready"))?;
        let (input, pairs) = match direction {
            Direction::In => (true, MAX_SOURCES),
            Direction::Out => (false, MAX_MIXES),
        };
        if slot as usize >= pairs {
            bail!("Matrix slot {slot} has no ports");
        }
        Ok((pw_id, PortRef::Name(port_name(input, slot, location))))
    }
}
