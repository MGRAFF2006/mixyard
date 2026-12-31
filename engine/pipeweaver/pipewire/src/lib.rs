pub extern crate oneshot;
mod default_device;
mod endpoints;
mod foreign;
mod manager;
mod registry;
mod store;

use crate::manager::run_pw_main_loop;
use anyhow::{Result, anyhow, bail};
use enum_map::{Enum, EnumMap};
use log::{info, trace, warn};
use oneshot::TryRecvError;
use pipeweaver_shared::{DeviceHardware, FilterProperty, FilterValue, ForeignLinkReport};
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};
use strum_macros::EnumIter;
use ulid::Ulid;

pub use mixyard_engine_matrix::{
    MAX_MIXES as MATRIX_MAX_MIXES, MAX_SOURCES as MATRIX_MAX_SOURCES, RAMP_MS as MATRIX_RAMP_MS,
    SendSpec as MatrixSend, Shared as MatrixShared, Slot as MatrixSlot, Spec as MatrixSpec,
};

type PWSender = pipewire::channel::Sender<PipewireInternalMessage>;
type PWReceiver = pipewire::channel::Receiver<PipewireInternalMessage>;

type Sender = mpsc::Sender<PipewireInternalMessage>;
type Receiver = mpsc::Receiver<PipewireInternalMessage>;

/// Mixyard: how the PipeWire side of the engine stopped. Ordered by severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PipewireStop {
    Clean,
    /// A thread panicked or the engine failed to start.
    Unclean,
    /// PipeWire refused to disconnect the matrix filter, which was leaked:
    /// its node may still be in the graph.
    Leaked,
}

#[derive(Debug)]
pub enum PipewireMessage {
    CreateDeviceNode(NodeProperties),
    CreateFilterNode(FilterProperties),
    /// The sender reports whether PipeWire created every port link. The list holds each real
    /// device's node id with the `object.serial` the caller expects it to have: a link is
    /// refused when PipeWire reused the id for another node meanwhile.
    CreateDeviceLink(LinkType, LinkType, Vec<(u32, u32)>, oneshot::Sender<bool>),

    /// Create the matrix filter; its `ready_sender` fires once it has a node id.
    CreateMatrix(MatrixProperties),
    /// Make the spec the rendered matrix; the sender fires once the callback
    /// renders exactly that (see [`MatrixSyncRequest`]), so links to its
    /// slots' ports can be created.
    MatrixSync(Ulid, MatrixSyncRequest, oneshot::Sender<()>),
    /// Make this the rendered matrix (gains ramp; topology changes swap in).
    MatrixApply(Ulid, MatrixSpec),

    RemoveDeviceNode(Ulid),
    RemoveFilterNode(Ulid),
    RemoveDeviceLink(LinkType, LinkType),

    GetFilterParameters(Ulid, oneshot::Sender<Result<Vec<FilterProperty>>>),
    SetFilterValue(Ulid, u32, FilterValue, oneshot::Sender<Result<String>>),
    SetFilterValues(Ulid, Vec<(u32, FilterValue)>),

    SetNodeVolume(Ulid, u8),
    SetNodeMute(Ulid, bool),

    SetApplicationTarget(u32, Ulid),
    SetApplicationVolume(u32, u8),
    SetApplicationMute(u32, bool),

    SetDeviceVolume(u32, u8),
    SetDeviceMute(u32, bool),
    /// Mixyard: the device's volume and mute as PipeWire last reported them.
    GetDeviceLevel(u32, oneshot::Sender<Result<DeviceLevel>>),
    /// Mixyard: answered by [`PipewireReceiver::DeviceMarked`], after every report until now.
    MarkDevice(u32),
    /// Mixyard: report [`PipewireReceiver::InitialDevicesReported`] now, whatever is missing.
    EndInitialDevices,
    /// Mixyard: mute the device unless PipeWire last reported it muted; the
    /// sender gets the route the mute was sent to, or `None` if it was not.
    MuteDeviceIfUnmuted(u32, oneshot::Sender<Result<Option<DeviceRoute>>>),
    /// Mixyard: unmute the device if it is still on the route Mixyard muted.
    ReleaseDeviceMute(u32, DeviceRoute),

    ClearApplicationTarget(u32),

    SetDefaultDevice(MediaClass, NodeTarget),

    DestroyUnmanagedLinks(u32),

    Quit(bool),
}

pub enum PipewireInternalMessage {
    CreateDeviceNode(NodeProperties, oneshot::Sender<Result<()>>),
    CreateFilterNode(FilterProperties, oneshot::Sender<Result<()>>),
    CreateDeviceLink(
        LinkType,
        LinkType,
        Vec<(u32, u32)>,
        oneshot::Sender<bool>,
        oneshot::Sender<Result<()>>,
    ),

    CreateMatrix(MatrixProperties, oneshot::Sender<Result<()>>),
    MatrixSync(
        Ulid,
        MatrixSyncRequest,
        oneshot::Sender<()>,
        oneshot::Sender<Result<()>>,
    ),
    MatrixApply(Ulid, MatrixSpec, oneshot::Sender<Result<()>>),

    RemoveDeviceNode(Ulid, oneshot::Sender<Result<()>>),
    RemoveFilterNode(Ulid, oneshot::Sender<Result<()>>),
    RemoveDeviceLink(LinkType, LinkType, oneshot::Sender<Result<()>>),

    GetFilterParameters(Ulid, oneshot::Sender<Result<Vec<FilterProperty>>>),
    SetFilterValue(Ulid, u32, FilterValue, oneshot::Sender<Result<String>>),
    SetFilterValues(Ulid, Vec<(u32, FilterValue)>, oneshot::Sender<Result<()>>),

    SetNodeVolume(Ulid, u8, oneshot::Sender<Result<()>>),
    SetNodeMute(Ulid, bool, oneshot::Sender<Result<()>>),
    SetApplicationVolume(u32, u8, oneshot::Sender<Result<()>>),
    SetApplicationMute(u32, bool, oneshot::Sender<Result<()>>),

    SetDeviceVolume(u32, u8, oneshot::Sender<Result<()>>),
    SetDeviceMute(u32, bool, oneshot::Sender<Result<()>>),
    GetDeviceLevel(u32, oneshot::Sender<Result<DeviceLevel>>),
    MarkDevice(u32, oneshot::Sender<Result<()>>),
    EndInitialDevices(oneshot::Sender<Result<()>>),
    MuteDeviceIfUnmuted(u32, oneshot::Sender<Result<Option<DeviceRoute>>>),
    ReleaseDeviceMute(u32, DeviceRoute, oneshot::Sender<Result<()>>),

    SetApplicationTarget(u32, Ulid, oneshot::Sender<Result<()>>),
    ClearApplicationTarget(u32, oneshot::Sender<Result<()>>),

    SetDefaultDevice(MediaClass, NodeTarget, oneshot::Sender<Result<()>>),

    DestroyUnmanagedLinks(u32, oneshot::Sender<Result<()>>),
    Quit(bool, oneshot::Sender<Result<()>>),
    /// A [`DeviceCut`] of this id begins, on this device, or ends.
    CutDevice(u64, CutDevice, CutSide),
    EndDeviceCut(u64),
    /// The PipeWire thread has ended (see [`Ended`]).
    Ended,
}

/// Mixyard: tells the message loop that the PipeWire thread has ended, also after a panic.
/// PipeWire's channel keeps taking messages when nothing reads them any more, so whoever waited
/// for an answer to one would wait for ever, and the engine could neither restart nor stop.
/// After a panic it also reports the end of the connection, which the thread did not get to.
struct Ended(Sender, mpsc::Sender<PipewireReceiver>);

impl Drop for Ended {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = self.1.send(PipewireReceiver::Exited);
        }
        let _ = self.0.send(PipewireInternalMessage::Ended);
    }
}

/// Mixyard: which links of a real device a [`DeviceCut`] takes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutSide {
    /// What Mixyard captures from it.
    Capture,
    /// What Mixyard plays into it.
    Playback,
}

/// Mixyard: the device a [`DeviceCut`] takes away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutDevice {
    /// The one with this node id now.
    Node(u32),
    /// Every one with this `node.name`, also one that appears during the cut.
    Named(String),
}

/// Mixyard: cuts real devices off without waiting for anything (see `store/cuts.rs`).
#[derive(Clone)]
pub struct DeviceCutter(Sender);

impl DeviceCutter {
    /// Removes the device's links on this side; none is made again until the cut is dropped.
    pub fn cut(&self, device: CutDevice, side: CutSide) -> DeviceCut {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        // An engine that has stopped has no links either.
        let _ = (self.0).send(PipewireInternalMessage::CutDevice(id, device, side));
        DeviceCut {
            id,
            sender: self.0.clone(),
        }
    }
}

/// Mixyard: a device stays cut off while this lives.
pub struct DeviceCut {
    id: u64,
    sender: Sender,
}

impl Drop for DeviceCut {
    fn drop(&mut self) {
        let _ = (self.sender).send(PipewireInternalMessage::EndDeviceCut(self.id));
    }
}

/// Mixyard: a device route, by its route device (the node's profile port) and
/// its index. Two routes on one port are two inputs with their own mutes,
/// such as a built-in microphone and a headset on a combo jack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceRoute {
    pub device: u32,
    pub index: u32,
}

/// Mixyard: a real device's volume (0 to 100, as in `SetDeviceVolume`) and mute; none where PipeWire
/// has not reported it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DeviceLevel {
    pub volume: Option<u8>,
    pub muted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PipewireReceiver {
    Quit,
    Exited,

    AnnouncedClock(Option<u32>),

    DefaultChanged(MediaClass, NodeTarget),

    DeviceAdded(DeviceNode),
    DeviceUsable(u32, bool),
    DeviceVolumeChanged(u32, u8),
    DeviceMuteChanged(u32, bool),
    DeviceRemoved(u32),
    /// Mixyard: the answer to `MarkDevice`.
    DeviceMarked(u32),
    /// Mixyard (#193): every device that existed when the engine connected is reported
    /// (sent once per connection).
    InitialDevicesReported,

    /// Mixyard: a program's stream exists, running or not, until `StreamRemoved`.
    StreamAdded(ApplicationStream),
    StreamRemoved(u32),
    /// Mixyard: there is a session manager, also a new one after it was started again. It knows no
    /// stream's target.
    SessionStarted,
    ApplicationAdded(ApplicationNode),
    ApplicationTargetChanged(u32, Option<NodeTarget>),
    ApplicationTitleChanged(u32, String),
    ApplicationVolumeChanged(u32, u8),
    ApplicationMuteChanged(u32, bool),
    ApplicationRemoved(u32),

    /// The louder side's volume, and whether both sides have it.
    NodeVolumeChanged(Ulid, u8, bool),
    NodeMuteChanged(Ulid, bool),

    ManagedLinkDropped(LinkType, LinkType),

    /// Mixyard: the foreign links now, after removing those that closed a loop.
    ForeignLinks(ForeignLinkReport),
}

pub struct NamingScheme {
    pub app_id: String,
    pub app_name: String,
    pub group_prefix: String,
}

// We'll use Options on the thread handles, so we can take them during drop
pub struct PipewireRunner {
    pipewire_thread: Option<JoinHandle<PipewireStop>>,
    messaging_thread: Option<JoinHandle<()>>,
    message_sender: Sender,
}

impl PipewireRunner {
    pub fn new(callback_tx: mpsc::Sender<PipewireReceiver>) -> Result<Self> {
        // First, we need our pipewire messaging queue, so establish that here
        let (pw_tx, pw_rx) = pipewire::channel::channel();
        let (tx, rx) = mpsc::channel();

        // This channel lets us call back once the pipewire code is ready
        let (start_tx, start_rx) = oneshot::channel();

        // Next, spawn up the pipewire mainloop in a separate thread
        let ended = Ended(tx.clone(), callback_tx.clone());
        let pipewire_handle = thread::spawn(move || {
            let _ended = ended;
            run_pw_main_loop(pw_rx, start_tx, callback_tx)
        });

        // Await a response from that thread to indicate we're ready to handle messages
        loop {
            match start_rx.try_recv() {
                Ok(Ok(())) => {
                    break;
                }
                Ok(Err(error)) => {
                    warn!("Error Starting Pipewire Manager: {}", error);
                    bail!(error.to_string());
                }
                Err(e) => {
                    if e == TryRecvError::Disconnected {
                        panic!("Channel Closed before Response");
                    }
                    sleep(Duration::from_millis(5));
                }
            }
        }

        let message_handle = thread::spawn(|| run_message_loop(rx, pw_tx));

        Ok(Self {
            pipewire_thread: Some(pipewire_handle),
            messaging_thread: Some(message_handle),
            message_sender: tx,
        })
    }

    /// Mixyard: one without PipeWire, for unit tests: whoever has the receiver answers in its place.
    pub fn detached() -> (Self, mpsc::Receiver<PipewireInternalMessage>) {
        let (message_sender, receiver) = mpsc::channel();
        let runner = Self {
            pipewire_thread: None,
            messaging_thread: None,
            message_sender,
        };
        (runner, receiver)
    }

    /// Mixyard: a handle that cuts devices off from any thread.
    pub fn device_cutter(&self) -> DeviceCutter {
        DeviceCutter(self.message_sender.clone())
    }

    pub fn send_message(&self, message: PipewireMessage) -> Result<()> {
        let start = Instant::now();
        trace!("Sending Message to Pipewire: {:?}", message);

        // Check if this is a message that handles its own response channel
        let uses_own_channel = matches!(
            message,
            PipewireMessage::GetFilterParameters(..)
                | PipewireMessage::SetFilterValue(..)
                | PipewireMessage::MuteDeviceIfUnmuted(..)
                | PipewireMessage::GetDeviceLevel(..)
        );
        let (tx, rx) = oneshot::channel();

        let message = match message {
            PipewireMessage::CreateDeviceNode(n) => {
                PipewireInternalMessage::CreateDeviceNode(n, tx)
            }
            PipewireMessage::CreateFilterNode(f) => {
                PipewireInternalMessage::CreateFilterNode(f, tx)
            }
            PipewireMessage::CreateDeviceLink(lt, lt2, serials, cb) => {
                PipewireInternalMessage::CreateDeviceLink(lt, lt2, serials, cb, tx)
            }
            PipewireMessage::CreateMatrix(props) => {
                PipewireInternalMessage::CreateMatrix(props, tx)
            }
            PipewireMessage::MatrixSync(id, request, done) => {
                PipewireInternalMessage::MatrixSync(id, request, done, tx)
            }
            PipewireMessage::MatrixApply(id, spec) => {
                PipewireInternalMessage::MatrixApply(id, spec, tx)
            }
            PipewireMessage::RemoveDeviceNode(id) => {
                PipewireInternalMessage::RemoveDeviceNode(id, tx)
            }
            PipewireMessage::RemoveFilterNode(id) => {
                PipewireInternalMessage::RemoveFilterNode(id, tx)
            }
            PipewireMessage::RemoveDeviceLink(lt, lt2) => {
                PipewireInternalMessage::RemoveDeviceLink(lt, lt2, tx)
            }
            PipewireMessage::DestroyUnmanagedLinks(id) => {
                PipewireInternalMessage::DestroyUnmanagedLinks(id, tx)
            }
            PipewireMessage::GetFilterParameters(id, tx) => {
                PipewireInternalMessage::GetFilterParameters(id, tx)
            }
            PipewireMessage::SetFilterValue(id, prop, value, tx) => {
                PipewireInternalMessage::SetFilterValue(id, prop, value, tx)
            }
            PipewireMessage::SetFilterValues(id, values) => {
                PipewireInternalMessage::SetFilterValues(id, values, tx)
            }
            PipewireMessage::SetNodeVolume(id, volume) => {
                PipewireInternalMessage::SetNodeVolume(id, volume, tx)
            }
            PipewireMessage::SetNodeMute(id, muted) => {
                PipewireInternalMessage::SetNodeMute(id, muted, tx)
            }
            PipewireMessage::SetApplicationTarget(app_id, target) => {
                PipewireInternalMessage::SetApplicationTarget(app_id, target, tx)
            }
            PipewireMessage::SetApplicationVolume(id, volume) => {
                PipewireInternalMessage::SetApplicationVolume(id, volume, tx)
            }
            PipewireMessage::SetApplicationMute(id, state) => {
                PipewireInternalMessage::SetApplicationMute(id, state, tx)
            }
            PipewireMessage::SetDeviceVolume(id, volume) => {
                PipewireInternalMessage::SetDeviceVolume(id, volume, tx)
            }
            PipewireMessage::SetDeviceMute(id, state) => {
                PipewireInternalMessage::SetDeviceMute(id, state, tx)
            }
            PipewireMessage::GetDeviceLevel(id, tx) => {
                PipewireInternalMessage::GetDeviceLevel(id, tx)
            }
            PipewireMessage::MarkDevice(id) => PipewireInternalMessage::MarkDevice(id, tx),
            PipewireMessage::EndInitialDevices => PipewireInternalMessage::EndInitialDevices(tx),
            PipewireMessage::MuteDeviceIfUnmuted(id, sent) => {
                PipewireInternalMessage::MuteDeviceIfUnmuted(id, sent)
            }
            PipewireMessage::ReleaseDeviceMute(id, route) => {
                PipewireInternalMessage::ReleaseDeviceMute(id, route, tx)
            }
            PipewireMessage::SetDefaultDevice(class, target) => {
                PipewireInternalMessage::SetDefaultDevice(class, target, tx)
            }
            PipewireMessage::ClearApplicationTarget(id) => {
                PipewireInternalMessage::ClearApplicationTarget(id, tx)
            }
            PipewireMessage::Quit(send) => PipewireInternalMessage::Quit(send, tx),
        };

        self.message_sender
            .send(message)
            .map_err(|e| anyhow!("Unable to Send Message: {}", e))?;

        // Only wait for response if the message doesn't handle its own channel
        if !uses_own_channel {
            let resp = rx.recv().map_err(|e| anyhow!("Error: {}", e))?;
            let stop = start.elapsed().as_millis();

            trace!("Received Response: {:?} in {}ms", resp, stop);
            resp
        } else {
            let stop = start.elapsed().as_millis();
            trace!("Message sent (uses own response channel) in {}ms", stop);
            Ok(())
        }
    }
}

impl PipewireRunner {
    /// Mixyard: stops the PipeWire and messaging threads and reports how they ended
    /// (unclean if either panicked, leaked if the matrix filter did not disconnect), so a
    /// failed teardown is not taken for a clean one.
    pub fn stop(mut self) -> PipewireStop {
        self.shutdown()
    }

    fn shutdown(&mut self) -> PipewireStop {
        if self.pipewire_thread.is_none() && self.messaging_thread.is_none() {
            return PipewireStop::Clean;
        }
        info!("[PIPEWIRE] Stopping");
        // Send an exit message
        let _ = self.send_message(PipewireMessage::Quit(true));
        let mut stop = PipewireStop::Clean;

        // Wait on the threads to exit..
        if let Some(pipewire_thread) = self.pipewire_thread.take() {
            match pipewire_thread.join() {
                // Mixyard: the main loop ended, perhaps with a failed teardown.
                Ok(ended) => stop = ended,
                Err(e) => {
                    warn!("Unable to Join Pipewire Thread: {:?}", e);
                    stop = PipewireStop::Unclean;
                }
            }
        }

        info!("[PIPEWIRE] Main Thread Stopped");

        if let Some(messaging_thread) = self.messaging_thread.take()
            && let Err(e) = messaging_thread.join()
        {
            warn!("Unable to Join Message Thread: {:?}", e);
            stop = stop.max(PipewireStop::Unclean);
        }

        info!("[PIPEWIRE] Message Thread Stopped");
        info!("[PIPEWIRE] Stopped");
        stop
    }
}

impl Drop for PipewireRunner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// Maps messages from an mpsc::channel to a pipewire::channel. Mixyard: until the PipeWire thread
// has ended; the messages it did not take go with the channels then, which fails their waits.
fn run_message_loop(receiver: Receiver, sender: PWSender) {
    loop {
        match receiver.recv() {
            Ok(PipewireInternalMessage::Quit(send, incoming_tx)) => {
                if !send {
                    break;
                }
                let _ = sender.send(PipewireInternalMessage::Quit(send, incoming_tx));
            }
            Ok(PipewireInternalMessage::Ended) => break,
            Ok(message) => {
                let _ = sender.send(message);
            }
            Err(_) => break,
        }
    }
    info!("[PW-LIB] Message Loop Stopped");
}

#[derive(Debug)]
pub struct NodeProperties {
    pub node_id: Ulid,

    // Node specific variables..
    pub node_name: String,
    pub node_nick: String,
    pub node_description: String,

    // Setup
    pub initial_volume: u8,

    // App specific variables..
    pub app_id: String,
    pub app_name: String,

    // Node Configuration
    pub linger: bool,
    pub class: MediaClass,
    pub managed_volume: bool,

    // Latency Configuration
    pub buffer: Option<u32>,
    pub rate: u32,

    // Ready Sender
    pub ready_sender: Option<oneshot::Sender<()>>,
}

pub struct FilterProperties {
    pub filter_id: Ulid,

    pub filter_name: String,
    pub filter_nick: String,
    pub filter_description: String,

    pub app_id: String,
    pub app_name: String,

    pub class: MediaClass,
    pub linger: bool,
    /// The parameters, on the main loop.
    pub callback: Box<dyn FilterHandler>,
    /// The audio processing, in the real-time process callback.
    pub processor: Box<dyn FilterProcessor>,

    pub ready_sender: Option<oneshot::Sender<()>>,
}
impl Debug for FilterProperties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterProperties")
            .field("filter_id", &self.filter_id)
            .field("filter_name", &self.filter_name)
            .field("filter_nick", &self.filter_nick)
            .field("filter_description", &self.filter_description)
            .field("app_id", &self.app_id)
            .field("app_name", &self.app_name)
            .field("class", &self.class)
            .field("linger", &self.linger)
            .finish()
    }
}

/// A [`PipewireMessage::MatrixSync`] request.
#[derive(Debug)]
pub struct MatrixSyncRequest {
    pub spec: MatrixSpec,
    /// Also wait until one ramp has been rendered after the callback took the
    /// spec: a fade started by it has ended.
    pub fade: bool,
}

/// The N-mix matrix filter.
pub struct MatrixProperties {
    pub matrix_id: Ulid,
    pub name: String,
    pub description: String,
    pub app_id: String,

    /// The graph rate to compile for first; the matrix follows the real one.
    pub rate: u32,
    /// Meters and counters the process callback publishes.
    pub shared: Arc<MatrixShared>,

    pub ready_sender: Option<oneshot::Sender<()>>,
}

impl Debug for MatrixProperties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixProperties")
            .field("matrix_id", &self.matrix_id)
            .field("name", &self.name)
            .field("rate", &self.rate)
            .finish()
    }
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum MediaClass {
    Source,
    Sink,
    Duplex,
}

#[derive(Debug, Copy, Clone, Enum, EnumIter)]
pub enum Direction {
    In,
    Out,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LinkType {
    Node(Ulid),
    Filter(Ulid),
    /// A port pair of the matrix filter: a source slot as a link target, a
    /// mix slot as a link source.
    Matrix(Ulid, MatrixSlot),
    UnmanagedNode(u32, Option<LinkPorts>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkPorts {
    left: String,
    right: String,
}

#[derive(Debug, Copy, Clone, PartialEq)]
pub enum NodeTarget {
    Node(Ulid),
    UnmanagedNode(u32),
}

/// The control side of a filter Mixyard creates: describes and changes its
/// parameters on the PipeWire main loop. It shares them with its
/// [`FilterProcessor`] through atomics only (see [`AtomicF32`]); the process
/// callback picks a change up at the start of its next cycle. A filter whose
/// callback reads several parameters publishes each change, and each batch
/// from [`Self::set_properties`], as one set (see [`ParamSeq`]).
pub trait FilterHandler: Send + 'static {
    fn get_properties(&self) -> Vec<FilterProperty>;
    fn get_property(&self, id: u32) -> FilterProperty;
    fn set_property(&mut self, id: u32, value: FilterValue) -> Result<String>;
    fn set_properties(&mut self, values: Vec<(u32, FilterValue)>) -> Result<()> {
        // Default behaviour is to just send them all through
        for value in values {
            self.set_property(value.0, value.1)?;
        }
        Ok(())
    }
}

/// The audio side of a filter Mixyard creates: runs in the filter's process
/// callback on PipeWire's real-time data thread. It must not allocate or
/// free memory, take a lock, block, make a system call or panic; everything it
/// needs is allocated when the filter is created, and it is dropped on the
/// main loop once the filter is off the data loop.
///
/// Every input and output slice holds the cycle's frames. An input port
/// without a buffer reads silence; what is written to an output that cannot
/// take the cycle (unlinked, or its last buffer still unconsumed) is dropped.
/// A processor that must know which outputs are unlinked can ask for those
/// as empty slices instead (see [`Self::unlinked_outputs_empty`]).
pub trait FilterProcessor: Send + 'static {
    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]);

    /// Called before each cycle with the id of the driver whose clock runs it.
    fn set_driver(&mut self, _driver: u32) {}

    /// Called before each cycle with the graph's sample rate, which can change while the filter
    /// runs.
    fn set_rate(&mut self, _rate: u32) {}

    /// True: an output port with no buffer this cycle (not linked) is passed
    /// as an empty slice rather than a full-length one whose samples are
    /// dropped. Read once, when the filter is created.
    fn unlinked_outputs_empty(&self) -> bool {
        false
    }
}

/// An `f32` shared between a filter's control side and its process callback,
/// stored as its bits in an [`AtomicU32`](std::sync::atomic::AtomicU32).
/// Lock-free on every platform PipeWire runs on.
#[derive(Debug, Default)]
pub struct AtomicF32(std::sync::atomic::AtomicU32);

impl AtomicF32 {
    pub fn new(value: f32) -> Self {
        Self(std::sync::atomic::AtomicU32::new(value.to_bits()))
    }

    /// The last value stored. Relaxed: a parameter needs no ordering with
    /// other memory (use a [`ParamSeq`] where several must arrive together).
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn store(&self, value: f32) {
        self.0
            .store(value.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Lets a filter's process callback read the parameters its control side
/// changes together as one set (a sequence lock over atomics). The control
/// side stores them while it holds [`Self::write`]; the callback loads them in
/// [`Self::read_newer`], which never waits: when a write is open or overlaps
/// the loads, it reports nothing and the callback keeps its previous set.
#[derive(Debug, Default)]
pub struct ParamSeq {
    /// Odd while a write is open; raised by two for every write.
    seq: std::sync::atomic::AtomicU32,
    /// Open writes, nested ones included. Only the control side (one thread,
    /// the main loop) touches it.
    depth: std::sync::atomic::AtomicU32,
}

/// An open [`ParamSeq::write`]: the changes are published when the outermost
/// one drops. Not `Send`: a write opens and closes on the one control thread
/// (`depth` counts that thread's nesting only).
pub struct ParamWrite<'a>(&'a ParamSeq, std::marker::PhantomData<*const ()>);

impl ParamSeq {
    /// Open a write. Nested writes (a batch calling the single-value setter)
    /// publish once, when the outermost closes.
    pub fn write(&self) -> ParamWrite<'_> {
        use std::sync::atomic::{Ordering, fence};
        if self.depth.fetch_add(1, Ordering::Relaxed) == 0 {
            self.seq.fetch_add(1, Ordering::Relaxed);
            // A reader that loads any store made after this sees the odd count.
            fence(Ordering::Release);
        }
        ParamWrite(self, std::marker::PhantomData)
    }

    /// The set `load` reads, unless it is still the set `seen` names or a
    /// write was open or overlapped the loads. `seen` then names the new set.
    /// Lock-free and allocation-free: for the process callback.
    pub fn read_newer<T>(&self, seen: &mut u32, load: impl FnOnce() -> T) -> Option<T> {
        use std::sync::atomic::{Ordering, fence};
        let before = self.seq.load(Ordering::Acquire);
        if before == *seen || before % 2 == 1 {
            return None;
        }
        let value = load();
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != before {
            return None;
        }
        *seen = before;
        Some(value)
    }
}

impl Drop for ParamWrite<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if self.0.depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.0.seq.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod param_seq_tests {
    use super::*;

    #[test]
    fn a_batch_is_read_whole_or_not_at_all() {
        let seq = ParamSeq::default();
        let (a, b) = (AtomicF32::new(0.0), AtomicF32::new(0.0));
        let mut seen = 0;
        assert_eq!(seq.read_newer(&mut seen, || (a.load(), b.load())), None);

        let batch = seq.write();
        {
            // The single-value setter inside the batch.
            let _one = seq.write();
            a.store(1.0);
        }
        assert_eq!(seq.read_newer(&mut seen, || (a.load(), b.load())), None);
        b.store(2.0);
        drop(batch);
        assert_eq!(
            seq.read_newer(&mut seen, || (a.load(), b.load())),
            Some((1.0, 2.0))
        );
        assert_eq!(seq.read_newer(&mut seen, || (a.load(), b.load())), None);
    }

    #[test]
    fn a_write_during_the_loads_is_not_read() {
        let seq = ParamSeq::default();
        let a = AtomicF32::new(0.0);
        let mut seen = 0;
        drop(seq.write());
        let torn = seq.read_newer(&mut seen, || {
            let _write = seq.write();
            a.store(1.0);
            a.load()
        });
        assert_eq!(torn, None);
        assert_eq!(seq.read_newer(&mut seen, || a.load()), Some(1.0));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceNode {
    pub node_id: u32,
    /// Mixyard: the node's `object.serial`, which PipeWire never reuses while it runs, so a
    /// device that went away and came back has a new one.
    pub serial: u32,
    pub node_class: MediaClass,

    pub is_usable: bool,

    pub name: Option<String>,
    pub nickname: Option<String>,
    pub description: Option<String>,
    pub hardware: DeviceHardware,

    pub volume: u8,
    pub muted: bool,

    pub ports: EnumMap<Direction, Vec<NodePort>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodePort {
    pub name: String,
    pub channel: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApplicationNode {
    pub node_id: u32,
    pub node_class: MediaClass,
    pub media_target: Option<Option<NodeTarget>>,
    /// Mixyard: its program forbids to move it; a route does not reach it.
    pub dont_move: bool,

    pub volume: u8,
    pub muted: bool,

    pub title: Option<String>,

    pub process_name: String,
    /// Mixyard: as the program says: behind pipewire-pulse the connection is not its own.
    pub process_id: Option<u32>,
    pub name: String,
}

/// Mixyard: a program's audio stream, known before it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplicationStream {
    pub node_id: u32,
    /// `Source` plays, `Sink` records.
    pub node_class: MediaClass,
    pub process_name: String,
    pub name: String,
}

#[cfg(test)]
mod message_loop_tests {
    use super::*;

    #[test]
    fn waits_end_with_the_pipewire_thread() {
        let (pw_tx, _pw_rx) = pipewire::channel::channel();
        let (tx, rx) = mpsc::channel();
        let (events, reported) = mpsc::channel();
        let ended = Ended(tx.clone(), events);
        let messages = thread::spawn(|| run_message_loop(rx, pw_tx));

        // Taken by nobody: the PipeWire thread is on its way out.
        let (answer, waiting) = oneshot::channel();
        tx.send(PipewireInternalMessage::DestroyUnmanagedLinks(1, answer))
            .unwrap();
        let (answer, quitting) = oneshot::channel();
        tx.send(PipewireInternalMessage::Quit(true, answer))
            .unwrap();
        drop(_pw_rx);
        drop(ended);
        messages.join().unwrap();
        assert!(waiting.recv_timeout(Duration::from_secs(5)).is_err());
        assert!(quitting.recv_timeout(Duration::from_secs(5)).is_err());
        assert!(reported.recv().is_err());
    }

    #[test]
    fn a_panicked_pipewire_thread_is_reported() {
        let (tx, _rx) = mpsc::channel();
        let (events, reported) = mpsc::channel();
        let ended = Ended(tx, events);
        let panicked = thread::spawn(move || {
            let _ended = ended;
            panic!("on purpose");
        });
        assert!(panicked.join().is_err());
        assert_eq!(reported.recv(), Ok(PipewireReceiver::Exited));
    }
}
