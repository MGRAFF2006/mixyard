//! Lifecycle of the filters we create (e.g. volume/mute processing nodes
//! implemented as pipewire filters rather than plain nodes), and access to
//! their runtime parameters.

use super::rt_port::{self, IoHook, PortOutput, RtPort};
use super::types::FilterStats;
use super::{ManagedFilter, PortLocation, Store};
use crate::{
    Direction, FilterProcessor, FilterProperties, FilterProperty, FilterValue, LinkType, MediaClass,
};
use anyhow::{Result, anyhow};
use enum_map::{EnumMap, enum_map};
use log::{debug, warn};
use mixyard_engine_matrix::MAX_FRAMES;
use pipewire::core::CoreRc;
use pipewire::filter::{FilterFlags, FilterRc, FilterState};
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
use std::sync::Arc;
use std::sync::atomic::Ordering;
use strum::IntoEnumIterator;
use ulid::Ulid;

/// Mixyard: prefix of every filter node's `node.name`.
pub const FILTER_NODE_PREFIX: &str = "mixyard.";

/// Mixyard: ports per direction of a filter (one per [`PortLocation`]).
const CHANNELS: usize = 2;

/// Mixyard: a filter's process callback state. Everything is allocated when
/// the filter is created; [`FilterRt::process`] runs on PipeWire's data thread
/// and takes no locks, makes no system calls and never allocates, frees or
/// panics.
struct FilterRt {
    inputs: Vec<RtPort>,
    outputs: Vec<RtPort>,
    processor: Box<dyn FilterProcessor>,
    /// Per input: silence for a port without a buffer, or a short buffer
    /// padded with silence. [`MAX_FRAMES`] samples each.
    input_scratch: Vec<Box<[f32]>>,
    /// Per output: where the processor writes when the port cannot take the
    /// cycle (no buffer, or its last one unconsumed), and the cycle's samples
    /// for a buffer shorter than the cycle. [`MAX_FRAMES`] samples each.
    output_scratch: Vec<Box<[f32]>>,
    /// The processor's [`FilterProcessor::unlinked_outputs_empty`].
    unlinked_outputs_empty: bool,
    stats: Arc<FilterStats>,
}

impl FilterRt {
    fn new(
        inputs: Vec<RtPort>,
        outputs: Vec<RtPort>,
        processor: Box<dyn FilterProcessor>,
        stats: Arc<FilterStats>,
    ) -> Self {
        assert!(inputs.len() <= CHANNELS && outputs.len() <= CHANNELS);
        let scratch = |n: usize| -> Vec<Box<[f32]>> {
            (0..n)
                .map(|_| vec![0.0; MAX_FRAMES].into_boxed_slice())
                .collect()
        };
        Self {
            input_scratch: scratch(inputs.len()),
            output_scratch: scratch(outputs.len()),
            unlinked_outputs_empty: processor.unlinked_outputs_empty(),
            inputs,
            outputs,
            processor,
            stats,
        }
    }

    /// One cycle of `frames` samples (at most [`MAX_FRAMES`]: PipeWire's
    /// default maximum quantum; a longer cycle is processed up to that).
    fn process(&mut self, frames: usize) {
        self.stats.record_frames(frames);
        let frames = frames.min(MAX_FRAMES);
        let mut missing = 0;
        let mut held = 0;

        // Read every input once per cycle, on silent cycles too (see
        // RtPort::input). A missing or short buffer reads as silence.
        let mut inputs: [&[f32]; CHANNELS] = [&[]; CHANNELS];
        for ((input, port), scratch) in inputs
            .iter_mut()
            .zip(&self.inputs)
            .zip(self.input_scratch.iter_mut())
        {
            // SAFETY: this filter's process callback, which owns the port.
            let samples = unsafe { port.input() }.unwrap_or(&[]);
            *input = if samples.len() >= frames {
                &samples[..frames]
            } else {
                missing += 1;
                let scratch = &mut scratch[..frames];
                scratch[..samples.len()].copy_from_slice(samples);
                scratch[samples.len()..].fill(0.0);
                scratch
            };
        }

        let mut outputs: [&mut [f32]; CHANNELS] = Default::default();
        // A real buffer shorter than the cycle: its samples come from scratch.
        let mut short: [Option<&mut [f32]>; CHANNELS] = Default::default();
        for (((output, short), port), scratch) in outputs
            .iter_mut()
            .zip(short.iter_mut())
            .zip(&self.outputs)
            .zip(self.output_scratch.iter_mut())
        {
            // SAFETY: this filter's process callback, once per port and cycle.
            let found = unsafe { port.output(frames as u32) };
            if matches!(found, PortOutput::Held) {
                held += 1;
            }
            *output = output_slice(found, scratch, frames, self.unlinked_outputs_empty, short);
        }

        self.processor.process_samples(
            &inputs[..self.inputs.len()],
            &mut outputs[..self.outputs.len()],
        );

        for (short, output) in short.iter_mut().zip(&outputs) {
            if let Some(buffer) = short {
                let n = buffer.len();
                buffer.copy_from_slice(&output[..n]);
            }
        }

        self.stats.cycles.fetch_add(1, Ordering::Relaxed);
        if missing > 0 {
            self.stats
                .missing_inputs
                .fetch_add(missing, Ordering::Relaxed);
        }
        if held > 0 {
            self.stats.held_outputs.fetch_add(held, Ordering::Relaxed);
        }
    }
}

impl FilterStats {
    /// Called from the process callback, the only writer: a load and a store,
    /// no read-modify-write. A zero-frame cycle counts too.
    fn record_frames(&self, frames: usize) {
        let frames = u32::try_from(frames).unwrap_or(u32::MAX);
        if frames < self.min_frames.load(Ordering::Relaxed) {
            self.min_frames.store(frames, Ordering::Relaxed);
        }
        if frames > self.max_frames.load(Ordering::Relaxed) {
            self.max_frames.store(frames, Ordering::Relaxed);
        }
    }
}

/// Where the processor writes one output port's cycle of `frames` samples:
/// the port's buffer when it holds exactly the cycle, scratch otherwise. A
/// shorter buffer goes to `short`, to be copied from scratch afterwards. An
/// unlinked port gets an empty slice if `unlinked_empty`
/// (see [`FilterProcessor::unlinked_outputs_empty`]).
fn output_slice<'a>(
    found: PortOutput<'a>,
    scratch: &'a mut [f32],
    frames: usize,
    unlinked_empty: bool,
    short: &mut Option<&'a mut [f32]>,
) -> &'a mut [f32] {
    match found {
        PortOutput::Buffer(buffer) if buffer.len() == frames => buffer,
        PortOutput::Buffer(buffer) => {
            *short = Some(buffer);
            &mut scratch[..frames]
        }
        PortOutput::Held => &mut scratch[..frames],
        PortOutput::Missing if unlinked_empty => &mut scratch[..0],
        PortOutput::Missing => &mut scratch[..frames],
    }
}

impl ManagedFilter {
    /// Take the filter off the data loop, then free its process callback.
    /// False if PipeWire refused the disconnect; the callback's state is
    /// leaked then, since the data thread may still run it.
    pub(crate) fn close(&mut self) -> bool {
        if self.closed {
            return true;
        }
        self.closed = true;
        // pw_filter_disconnect takes the node off the data loop (a blocking
        // invoke on it), so the callback is not running and will not run when
        // the process listener, with the processor, is freed.
        if let Err(e) = self.filter.disconnect() {
            // The callback may still run, so these counts are not final.
            warn!(
                "[{}] Filter disconnect failed, leaking its state (cycles so far {}): {e}",
                self.id,
                self.stats.cycles.load(Ordering::Relaxed),
            );
            std::mem::forget(self.process_listener.take());
            std::mem::forget(self.io_hook.take());
            std::mem::forget(self.filter.clone());
            return false;
        }
        // The callback no longer runs, so these are its final counts.
        let stats = &self.stats;
        let min_frames = stats.min_frames.load(Ordering::Relaxed);
        debug!(
            "[{}] Filter closing: cycles {}, frames {} to {}, held outputs {}, inputs read as silence {}",
            self.id,
            stats.cycles.load(Ordering::Relaxed),
            if min_frames == u32::MAX {
                0
            } else {
                min_frames
            },
            stats.max_frames.load(Ordering::Relaxed),
            stats.held_outputs.load(Ordering::Relaxed),
            stats.missing_inputs.load(Ordering::Relaxed),
        );
        self.process_listener.take();
        self.io_hook.take();
        self.state_listener.take();
        true
    }
}

impl Drop for ManagedFilter {
    fn drop(&mut self) {
        self.close();
    }
}

impl Store {
    pub fn create_filter(
        &mut self,
        core: &CoreRc,
        props: FilterProperties,
        store: Weak<RefCell<Store>>,
    ) -> Result<()> {
        // Mixyard: every filter node is named `mixyard.<filter>`, so none takes a generic or
        // upstream name ("Volume", "Meter", "bridge-get.<device>") in the user's graph.
        let node_name = format!("{}{}", FILTER_NODE_PREFIX, props.filter_name);

        // For now, we assume a mono implementation... We should separately support both varying
        // input and output counts and have upstream handle it
        let properties = properties!(
            *APP_ID => &*props.app_id,
            *NODE_NAME => &*node_name,
            *NODE_NICK => &*props.filter_nick,
            *NODE_DESCRIPTION => &*props.filter_description,

            // READ NOTE IN state_changed BEFORE CHANGING THIS VALUE!
            *NODE_ALWAYS_PROCESS => "true",

            *MEDIA_TYPE => "Audio",
            *MEDIA_CATEGORY => "Filter",
            *MEDIA_ROLE => "DSP",

            *OBJECT_LINGER => "false",
        );

        debug!(
            "[{}] Attempting to Create Filter '{}'",
            props.filter_id, node_name
        );
        let filter = FilterRc::new(core.clone(), &node_name, properties)
            .map_err(|e| anyhow!("Unable to Create Filter: {}", e))?;
        // Mixyard: the ports the process callback reads and writes, created
        // before the filter connects and never changed afterwards.
        let mut input_ports = Vec::with_capacity(CHANNELS);
        let mut output_ports = Vec::with_capacity(CHANNELS);

        let mut input_port_map = EnumMap::default();
        let mut output_port_map = EnumMap::default();

        if props.class == MediaClass::Source || props.class == MediaClass::Duplex {
            debug!("[{}] Registering Input Ports", props.filter_id);
            for (index, port) in PortLocation::iter().enumerate() {
                let properties = properties! {
                    *FORMAT_DSP => "32 bit float mono audio",
                    *PORT_NAME => format!("input_{}", port),
                    *AUDIO_CHANNEL => format!("{}", port)
                };
                input_ports.push(
                    rt_port::add_port(&filter, utils::Direction::Input, properties)
                        .map_err(|e| anyhow!("Filter Input Creation Failed: {}", e))?,
                );
                input_port_map[port] = index as u32;
            }
        }

        if props.class == MediaClass::Sink || props.class == MediaClass::Duplex {
            debug!("[{}] Registering Output Ports", props.filter_id);

            for (index, port) in PortLocation::iter().enumerate() {
                let properties = properties! {
                    *FORMAT_DSP => "32 bit float mono audio",
                    *PORT_NAME => format!("output_{}", port),
                    *AUDIO_CHANNEL => format!("{}", port)
                };
                output_ports.push(
                    rt_port::add_port(&filter, utils::Direction::Output, properties)
                        .map_err(|e| anyhow!("Filter Output Creation Failed: {}", e))?,
                );
                output_port_map[port] = index as u32;
            }
        }

        // Mixyard: the process callback owns the processor, its ports and its
        // scratch buffers outright. Parameters reach it through atomics the
        // control side shares (see FilterHandler), never through a lock.
        let stats = Arc::new(FilterStats::new());
        let mut rt = FilterRt::new(input_ports, output_ports, props.processor, stats.clone());

        debug!("[{}] Registering Filter Listeners", props.filter_id);
        // Mixyard: one listener per thread. The binding hands each callback a
        // `&mut` to its listener's whole callback set, so a main-loop event
        // (state_changed) and the data thread's process must never share one.
        let listener_state_store = store.clone();
        let listener_id = props.filter_id;
        let state_listener = filter
            .add_local_listener_with_user_data(())
            .state_changed(move |filter, _data, _old, new| {
                // Note, this ONLY works because NODE_ALWAYS_PROCESS is true. There's no way via
                // the filter API to know when the ports have appeared, meaning it would have to
                // be tracked in the global registry handler, however, because we're always process
                // we enter a streaming state once all our ports arrive, meaning that we don't have
                // to track them directly.
                //
                // TODO: We should probably track the ports in the global registry handler anyway.
                if new == FilterState::Streaming {
                    debug!("[{}] Filter Connected and Ready", listener_id);
                    if let Some(listener_state_store) = listener_state_store.upgrade() {
                        let mut store = listener_state_store.borrow_mut();
                        store.managed_filter_set_pw_id(listener_id, filter.node_id());
                        store.managed_filter_send(listener_id);
                    }
                }
            })
            .register()
            .map_err(|e| anyhow!("Unable to Register Filter: {:?}", e))?;
        let process_listener = filter
            .add_local_listener_with_user_data(())
            .process(move |_, _, position| {
                // Real-time thread: FilterRt::process takes no locks and never
                // allocates, frees or panics.
                let frames = usize::try_from(position.clock.duration).unwrap_or(usize::MAX);
                rt.processor.set_driver(position.clock.id);
                rt.processor.set_rate(position.clock.rate.denom);
                rt.process(frames);
            })
            .register()
            .map_err(|e| anyhow!("Unable to Register Filter: {:?}", e))?;
        // The binding's io_changed hides the port data, so listen directly,
        // before the filter connects and its ports get io areas.
        let io_hook = IoHook::add(&filter);

        let mut buffer = vec![];
        let builder = Builder::new(&mut buffer);

        let latency = spa_process_latency_info {
            quantum: 0.,
            rate: 0,
            ns: 1,
        };
        let pod = unsafe {
            Pod::from_raw(spa_process_latency_build(
                builder.as_raw_ptr(),
                SPA_TYPE_OBJECT_ParamProcessLatency,
                &latency,
            ))
        };
        let mut params = [pod];

        debug!("[{}] Connecting Filter", props.filter_id);
        filter
            .connect(FilterFlags::RT_PROCESS, &mut params)
            .map_err(|e| anyhow!("Unable to Connect Filter: {}", e))?;

        let filter = ManagedFilter {
            pw_id: None,
            id: props.filter_id,

            port_map: enum_map! {
                Direction::In => input_port_map,
                Direction::Out=> output_port_map,
            },

            ready_sender: Some(props.ready_sender),
            control: props.callback,
            stats,
            state_listener: Some(state_listener),
            process_listener: Some(process_listener),
            io_hook: Some(io_hook),
            filter,
            closed: false,
        };

        self.managed_filter_add(filter);

        Ok(())
    }

    pub fn managed_filter_add(&mut self, filter: ManagedFilter) {
        debug!("[{}] Filter Added to Store", filter.id);
        self.managed_filters.insert(filter.id, filter);
    }

    pub fn managed_filter_send(&mut self, id: Ulid) {
        let filter = self.managed_filters.get_mut(&id).expect("Broke");
        if let Some(sender) = filter.take_ready_sender() {
            let _ = sender.send(());
        }
    }

    pub fn managed_filter_get(&self, id: Ulid) -> Option<&ManagedFilter> {
        self.managed_filters.get(&id)
    }

    /// Mixyard: remove every filter at shutdown. False if any disconnect
    /// failed, now or when a filter was removed earlier, so the engine stop
    /// is not taken for a clean one.
    pub fn filters_close(&mut self) -> bool {
        let mut clean = !self.filters_leaked;
        for (_, mut filter) in self.managed_filters.drain() {
            clean &= filter.close();
        }
        clean
    }

    pub fn managed_filter_remove(&mut self, filter: Ulid) {
        self.managed_link_remove_for_type(LinkType::Filter(filter));
        if let Some(mut filter) = self.managed_filters.remove(&filter) {
            self.filters_leaked |= !filter.close();
        }
    }

    pub fn managed_filter_set_pw_id(&mut self, id: Ulid, pw_id: u32) {
        let filter = self.managed_filters.get_mut(&id).expect("Broke");
        filter.pw_id = Some(pw_id);
    }

    pub fn managed_filter_set_parameter(
        &mut self,
        id: Ulid,
        key: u32,
        value: FilterValue,
    ) -> Result<String> {
        // Find the filter
        let filter = self
            .managed_filters
            .get_mut(&id)
            .ok_or(anyhow!("Filter Not Found"))?;

        // Set the Property
        filter.control.set_property(key, value)
    }

    pub fn managed_filter_set_parameters(
        &mut self,
        id: Ulid,
        value: Vec<(u32, FilterValue)>,
    ) -> Result<()> {
        // Find the filter
        let filter = self
            .managed_filters
            .get_mut(&id)
            .ok_or(anyhow!("Filter Not Found"))?;

        // Set the Property
        filter.control.set_properties(value)
    }

    pub fn managed_filter_get_parameters(&self, id: Ulid) -> Result<Vec<FilterProperty>> {
        // Find the filter
        let filter = self
            .managed_filters
            .get(&id)
            .ok_or(anyhow!("Filter Missing"))?;

        // Send the Properties
        Ok(filter.control.get_properties())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unlinked_output_is_empty_only_when_asked() {
        let mut scratch = [1.0; 8];
        let output = output_slice(PortOutput::Missing, &mut scratch, 4, true, &mut None);
        assert!(output.is_empty());
        let output = output_slice(PortOutput::Missing, &mut scratch, 4, false, &mut None);
        assert_eq!(output.len(), 4);
    }

    #[test]
    fn a_held_output_keeps_the_cycle_length() {
        // Held is linked: a processor that asks for empty unlinked outputs
        // still consumes its share (#166 keeps the channels aligned that way).
        let mut scratch = [0.0; 8];
        let mut short = None;
        let output = output_slice(PortOutput::Held, &mut scratch, 4, true, &mut short);
        assert_eq!(output.len(), 4);
    }

    #[test]
    fn a_short_buffer_is_written_through_scratch() {
        let mut buffer = [0.0; 2];
        let mut scratch = [0.0; 8];
        let mut short = None;
        let output = output_slice(
            PortOutput::Buffer(&mut buffer),
            &mut scratch,
            4,
            false,
            &mut short,
        );
        assert_eq!(output.len(), 4);
        assert_eq!(short.map(|buffer| buffer.len()), Some(2));
    }

    #[test]
    fn the_frame_range_keeps_every_cycle_a_zero_frame_one_too() {
        let stats = FilterStats::new();
        for frames in [64, 0, 64] {
            stats.record_frames(frames);
        }
        assert_eq!(stats.min_frames.load(Ordering::Relaxed), 0);
        assert_eq!(stats.max_frames.load(Ordering::Relaxed), 64);
        stats.record_frames(128);
        assert_eq!(stats.max_frames.load(Ordering::Relaxed), 128);
    }
}
