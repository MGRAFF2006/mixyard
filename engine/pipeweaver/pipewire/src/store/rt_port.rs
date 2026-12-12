//! Port buffers for the process callbacks of every filter Mixyard creates
//! (the matrix and the per-source filters), read and written the same way:
//!
//! - an input takes every queued buffer and uses the newest, so a backlog
//!   left by a skipped cycle never delays the port for good;
//! - an output whose last buffer is still unconsumed is skipped for the
//!   cycle, so the port loses a quantum once instead of staying a quantum
//!   late for good (see "Output buffers" in docs/foundation-decision.md);
//! - every span is bounded by what the buffer holds.
//!
//! Nothing here allocates, locks or panics: it runs on PipeWire's data thread.

use anyhow::{Result, anyhow, bail};
use pipewire::filter::{FilterRc, PortFlags};
use pipewire::properties::PropertiesBox;
use pipewire::spa::sys::{SPA_IO_Buffers, SPA_STATUS_HAVE_DATA, spa_hook, spa_io_buffers};
use pipewire::spa::utils;
use pipewire::sys as pw_sys;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::{AtomicPtr, Ordering};

/// Queued input buffers one cycle takes at most from a port (see [`RtPort::input`]).
const MAX_INPUT_BACKLOG: usize = 16;

const SAMPLE: usize = size_of::<f32>();
const HAVE_DATA: i32 = SPA_STATUS_HAVE_DATA as i32;

/// A filter port handle the process callback may use: the port data pointer
/// `pw_filter_add_port` returned. The port data itself is the port's buffer
/// io area, as PipeWire last set it (see [`on_io_changed`]).
#[derive(Clone)]
pub(crate) struct RtPort(NonNull<c_void>);

// SAFETY: the pointer is the user data PipeWire allocated for the port; it
// stays valid until the filter is destroyed. Ports are never removed from a
// filter, and the process callback that uses them is freed only after the
// filter is disconnected from the data loop (see ManagedMatrix::close and
// ManagedFilter::close).
unsafe impl Send for RtPort {}

/// What [`RtPort::output`] found for this cycle.
pub(crate) enum PortOutput<'a> {
    /// The cycle's samples to write, at most the requested frames.
    Buffer(&'a mut [f32]),
    /// The consumer has not taken the last buffer yet: skip the port.
    Held,
    /// No buffer (the port is not linked, or the buffer is unusable).
    Missing,
}

impl RtPort {
    fn io(&self) -> &AtomicPtr<spa_io_buffers> {
        // SAFETY: the port data is a pointer-sized block PipeWire allocated
        // zeroed (a null pointer) and aligned (checked in add_port), used
        // only as this atomic, and alive as long as the port (see Send above).
        unsafe { self.0.cast::<AtomicPtr<spa_io_buffers>>().as_ref() }
    }

    /// This cycle's input samples, or None without a buffer.
    ///
    /// Each dequeue takes the oldest queued buffer and hands it back to
    /// PipeWire. Take all of them and use the newest: a backlog left by a
    /// skipped cycle would otherwise delay the port by a quantum for good.
    /// Every input must be read once per cycle, on silent cycles too: PipeWire
    /// 1.0.5 hands an input buffer back to the port's mixer only if the
    /// callback took it.
    ///
    /// # Safety
    ///
    /// Only from the process callback of the filter that owns the port; the
    /// span is valid until the callback returns.
    pub(crate) unsafe fn input<'a>(&self) -> Option<&'a [f32]> {
        let mut newest = None;
        for _ in 0..MAX_INPUT_BACKLOG {
            // SAFETY: called from this filter's process callback.
            match unsafe { dsp_buffer(self, None) } {
                Some(samples) => newest = Some(samples),
                None => break,
            }
        }
        // SAFETY: the span lies in a buffer mapped for this cycle (see
        // dsp_buffer), which the callback only reads; an input may be mapped
        // read-only, so it is never borrowed mutably.
        newest.map(|(data, len)| unsafe { slice::from_raw_parts(data.cast_const(), len) })
    }

    /// This cycle's output buffer for `frames` samples.
    ///
    /// PipeWire moves a queued output buffer to the port's io area only once
    /// the consumer has taken the one there, and only one per cycle. A buffer
    /// queued while the last one is still unconsumed (or while the port has no
    /// io area) would wait behind it, and the port would stay a quantum late
    /// for good, behind its other channel. Such a port is [`PortOutput::Held`]
    /// instead: its consumer gets the waiting buffer.
    ///
    /// # Safety
    ///
    /// Only from the process callback of the filter that owns the port, once
    /// per port and cycle; the span is valid until the callback returns.
    pub(crate) unsafe fn output<'a>(&self, frames: u32) -> PortOutput<'a> {
        let io = self.io().load(Ordering::Acquire);
        if io.is_null() {
            return PortOutput::Missing;
        }
        // SAFETY: PipeWire keeps an io area valid while it is set on the port;
        // the status is read the way filter.c reads it in the same cycle.
        if unsafe { ptr::read_volatile(&raw const (*io).status) } == HAVE_DATA {
            return PortOutput::Held;
        }
        // SAFETY: called from this filter's process callback; an output
        // buffer is this filter's to write for the cycle, and each port's
        // buffer is borrowed once per cycle.
        match unsafe { dsp_buffer(self, Some(frames)) } {
            Some((data, len)) => {
                PortOutput::Buffer(unsafe { slice::from_raw_parts_mut(data, len) })
            }
            None => PortOutput::Missing,
        }
    }
}

/// Add a DSP port whose port data holds its buffer io area, so the process
/// callback can check its buffers (see [`RtPort::output`]). The binding's
/// `add_port` hides the port pointer, so PipeWire is called directly, with
/// the same arguments. Only on a filter that is not connected yet: PipeWire
/// appends a port added to a running filter to the list its data thread
/// walks, without locking.
pub(crate) fn add_port(
    filter: &FilterRc,
    direction: utils::Direction,
    properties: PropertiesBox,
) -> Result<RtPort> {
    // SAFETY: a live filter that is not connected yet; PipeWire takes the
    // properties.
    let port = unsafe {
        pw_sys::pw_filter_add_port(
            filter.as_raw_ptr(),
            direction.as_raw(),
            PortFlags::MAP_BUFFERS.bits(),
            size_of::<*mut c_void>(),
            properties.into_raw(),
            ptr::null_mut(),
            0,
        )
    };
    let port = NonNull::new(port).ok_or_else(|| anyhow!("Filter port creation failed"))?;
    if !port.cast::<AtomicPtr<spa_io_buffers>>().is_aligned() {
        bail!("Filter port data is not aligned");
    }
    Ok(RtPort(port))
}

/// Filter events with only `io_changed` set (see [`on_io_changed`]).
static IO_EVENTS: pw_sys::pw_filter_events = {
    // SAFETY: every field is an integer or an optional function pointer,
    // for which zero is valid (none).
    let mut events: pw_sys::pw_filter_events = unsafe { std::mem::zeroed() };
    events.version = pw_sys::PW_VERSION_FILTER_EVENTS;
    events.io_changed = Some(on_io_changed);
    events
};

/// Record a port's buffer io area in its port data, where [`RtPort::output`]
/// reads it. PipeWire sets the area (or clears it) on the main loop and
/// keeps it valid until it sets another one.
unsafe extern "C" fn on_io_changed(
    _data: *mut c_void,
    port_data: *mut c_void,
    id: u32,
    area: *mut c_void,
    size: u32,
) {
    if port_data.is_null() || id != SPA_IO_Buffers {
        return;
    }
    // As filter.c itself takes the area.
    let io = if !area.is_null() && size as usize >= size_of::<spa_io_buffers>() {
        area.cast()
    } else {
        ptr::null_mut()
    };
    // SAFETY: every port of a filter with this hook was made by add_port,
    // whose port data is the atomic (see RtPort::io).
    let port = RtPort(unsafe { NonNull::new_unchecked(port_data) });
    port.io().store(io, Ordering::Release);
}

/// The [`IO_EVENTS`] registration on a filter whose ports all come from
/// [`add_port`]. Dropping it unregisters, so it must drop before the filter
/// does; add it before the filter connects and its ports get io areas.
pub(crate) struct IoHook(Box<spa_hook>);

impl IoHook {
    pub(crate) fn add(filter: &FilterRc) -> Self {
        // SAFETY: a zeroed hook is an unlinked one; it stays boxed, in place,
        // until Drop removes it.
        let mut hook = IoHook(Box::new(unsafe { std::mem::zeroed() }));
        // SAFETY: a live filter; the events are static and take no data.
        unsafe {
            pw_sys::pw_filter_add_listener(
                filter.as_raw_ptr(),
                &mut *hook.0,
                &IO_EVENTS,
                ptr::null_mut(),
            );
        }
        hook
    }
}

impl Drop for IoHook {
    fn drop(&mut self) {
        utils::hook::remove(*self.0);
    }
}

/// `pw_filter_get_dsp_buffer` with bounds: dequeue the port's next buffer,
/// hand it back, and return where its samples are and how many. An input
/// returns only its chunk's valid span; an output (given the cycle's frames)
/// returns at most what the buffer holds, and its chunk says exactly that much
/// was written (the callback writes every sample it is given). None when the
/// port has no buffer, or one the callback cannot use. No reference into the
/// buffer is made here: the caller decides whether it reads or writes.
///
/// # Safety
///
/// Only from the process callback of the filter that owns `port`; the span is
/// valid until the callback returns.
unsafe fn dsp_buffer(port: &RtPort, output_frames: Option<u32>) -> Option<(*mut f32, usize)> {
    let port = port.0.as_ptr();
    // SAFETY: a port of this filter, in its process callback.
    let buffer = unsafe { pw_sys::pw_filter_dequeue_buffer(port) };
    if buffer.is_null() {
        return None;
    }
    // SAFETY: PipeWire owns the dequeued buffer until it is queued again,
    // which happens below; the memory it maps stays mapped for the cycle,
    // exactly as with pw_filter_get_dsp_buffer.
    let samples = unsafe { buffer_samples(buffer, output_frames) };
    // SAFETY: the buffer was dequeued from this port above.
    unsafe { pw_sys::pw_filter_queue_buffer(port, buffer) };
    samples
}

/// The samples of a dequeued buffer, see [`dsp_buffer`].
///
/// # Safety
///
/// `buffer` is a buffer dequeued from a port in the running process callback.
unsafe fn buffer_samples(
    buffer: *mut pw_sys::pw_buffer,
    output_frames: Option<u32>,
) -> Option<(*mut f32, usize)> {
    // SAFETY: a dequeued pw_buffer points to its spa_buffer, whose datas
    // array holds n_datas entries; every pointer is checked before use, and
    // fields are read and written through raw pointers only (an input's
    // chunk may be read-only).
    unsafe {
        let spa = (*buffer).buffer;
        if spa.is_null() || (*spa).n_datas == 0 || (*spa).datas.is_null() {
            return None;
        }
        let data = (*spa).datas;
        let base = (*data).data.cast::<u8>();
        let chunk = (*data).chunk;
        if base.is_null() || chunk.is_null() || !base.cast::<f32>().is_aligned() {
            return None;
        }
        let max = (*data).maxsize as usize;
        let (offset, bytes) = match output_frames {
            Some(frames) => {
                let samples = (frames as usize).min(max / SAMPLE);
                (*chunk).offset = 0;
                (*chunk).size = (samples * SAMPLE) as u32;
                (*chunk).stride = SAMPLE as i32;
                (*chunk).flags = 0;
                (0, samples * SAMPLE)
            }
            None => {
                // As PipeWire's own converters read a chunk.
                let offset = ((*chunk).offset as usize).min(max);
                let bytes = ((*chunk).size as usize).min(max - offset);
                if !offset.is_multiple_of(SAMPLE) {
                    return None;
                }
                (offset, bytes)
            }
        };
        Some((base.add(offset).cast::<f32>(), bytes / SAMPLE))
    }
}
