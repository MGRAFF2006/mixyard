use crate::handler::pipewire::components::application::{
    ApplicationManagement, Stream, get_application_type,
};
use crate::handler::pipewire::components::audio_filters::pwv::effects::EffectHandle;
use crate::handler::pipewire::components::defaults::DefaultHandlers;
use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::known::{KnownManagement, Return};
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::load_profile::LoadProfile;
use crate::handler::pipewire::components::matrix::{MatrixManagement, MatrixState};
use crate::handler::pipewire::components::mute::MuteManager;
pub(crate) use crate::handler::pipewire::components::mute::OwnedDeviceMutes;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::components::session::{
    Grant, Grants, SessionGrants, device_cuts_through,
};
use crate::handler::pipewire::components::volume::{OwnLevels, VolumeManager};
use crate::handler::pipewire::ipc::IPCHandler;
use crate::handler::pipewire::revision::Revision;
use crate::handler::primary_worker::WorkerMessage::{ManagerStopped, TransientChange};
use crate::handler::primary_worker::{ManagerMessage, WorkerMessage};
use crate::servers::http_server::MeterEvent;
use enum_map::{EnumMap, enum_map};
use log::{debug, error, info, warn};
use pipeweaver_ipc::commands::{
    Application, AudioConfiguration, PWCommandResponse, PhysicalDevice, PhysicalDevicePort,
};
use pipeweaver_pipewire::{
    ApplicationNode, DeviceNode, Direction, LinkType, MediaClass, NodeTarget, PipewireMessage,
    PipewireReceiver, PipewireRunner, PipewireStop,
};
use pipeweaver_profile::Profile;
use pipeweaver_shared::{AppTarget, DeviceType, FilterConfig, ForeignLinkReport, PortDirection};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Weak;
use std::thread;
use std::time::{Duration, Instant};
use strum::IntoEnumIterator;
use tokio::select;
use tokio::sync::mpsc::Sender;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::{self, JoinHandle};
use tokio::time::sleep;
use ulid::Ulid;

type StdRecv = std::sync::mpsc::Receiver<PipewireReceiver>;

/// Mixyard (#193): how long the engine waits, once its profile is loaded, for the devices
/// that existed when it connected before it reports ready anyway. A device is reported about a
/// second after the engine connects; one that never completes must not hold the start up.
const INITIAL_DEVICES_TIMEOUT: Duration = Duration::from_secs(3);

/// Resolves only when the Pipewire thread has flagged that it exited.
async fn wait_for_exit(exit: &mut watch::Receiver<bool>) {
    let res = exit.wait_for(|exited| *exited).await.map(|_| ());
    if res.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Mixyard (#193): the next PipeWire message, those held back until the profile was loaded
/// first, in the order they arrived, before anything that came in later.
async fn next_message(
    replay: &mut VecDeque<PipewireReceiver>,
    recv: &mut mpsc::Receiver<PipewireReceiver>,
) -> Option<PipewireReceiver> {
    match replay.pop_front() {
        Some(msg) => Some(msg),
        None => recv.recv().await,
    }
}

/// Races a future against the Pipewire-exited flag.
async fn or_exit<T>(exit: &mut watch::Receiver<bool>, fut: impl Future<Output = T>) -> Option<T> {
    select! {
        _ = wait_for_exit(exit) => None,
        result = fut => Some(result),
    }
}

/// A helper macro for the above
macro_rules! guard {
    ($exit:expr, $fut:expr, $flag:ident) => {
        match or_exit($exit, $fut).await {
            Some(value) => value,
            None => {
                debug!("Pipewire exited while waiting on a handler");
                $flag = true;
                break;
            }
        }
    };
}

pub(crate) struct PipewireManager {
    command_receiver: mpsc::Receiver<ManagerMessage>,
    pub(crate) worker_sender: Sender<WorkerMessage>,
    ready_sender: Option<oneshot::Sender<()>>,

    pub(crate) pipewire: Option<PipewireRunner>,
    pub(crate) clock_rate: Option<u32>,
    pub(crate) default_source: Option<NodeTarget>,
    pub(crate) default_target: Option<NodeTarget>,

    pub(crate) profile: Profile,
    /// The N-mix matrix filter and its wiring.
    pub(crate) matrix: MatrixState,

    // Maps the connection of a PassThrough filter to a Physical Source id
    pub(crate) physical_source: HashMap<Ulid, Vec<u32>>,
    pub(crate) physical_target: HashMap<Ulid, Vec<u32>>,

    // Devices Mixyard muted because every source they feed is silent; only
    // these are ever unmuted by Mixyard (see MuteManager::sync_device_mutes).
    // Shared with the next engine of this daemon session.
    pub(crate) owned_device_mutes: OwnedDeviceMutes,
    // Device mute reconciliations held back while a batch runs.
    pub(crate) device_mute_batch: Option<HashMap<u32, Option<bool>>>,
    // How many batches are open; the outermost one's end reconciles.
    pub(crate) device_mute_batch_depth: u32,
    // The mute Mixyard last sent each device, and when, until PipeWire
    // reports it back (see MuteManager::device_mute_observed).
    pub(crate) sent_device_mutes: HashMap<u32, (bool, Instant)>,

    // Volume syncs which we're waiting for a response from Pipewire
    pub(crate) pending_volume_syncs: HashMap<u32, u8>,

    // Maps node to a Meter
    pub(crate) meter_enabled: bool,
    pub(crate) meter_map: HashMap<Ulid, Ulid>,
    pub(crate) meter_callback: Sender<(Ulid, u8)>,

    meter_receiver: Option<mpsc::Receiver<(Ulid, u8)>>,
    pub(crate) meter_broadcast: broadcast::Sender<MeterEvent>,
    // Custom filter configs
    pub(crate) filter_config: HashMap<Ulid, FilterConfig>,
    /// The running effects' meters, which their filters own.
    pub(crate) effect_handles: HashMap<Ulid, Weak<EffectHandle>>,
    /// Strips whose filter chain has a gap PipeWire refused to close.
    pub(crate) broken_chains: HashSet<Ulid>,

    // These two define which nodes should be considered the start / end points for
    // a route, this is so we can keep filter management isolated.
    pub(crate) source_filter_end: HashMap<Ulid, Ulid>,
    pub(crate) target_filter_start: HashMap<Ulid, Ulid>,

    // A list of physical nodes
    pub(crate) node_list: EnumMap<DeviceType, Vec<PhysicalDevice>>,
    pub(crate) device_nodes: HashMap<u32, DeviceNode>,

    // For incoming physical sources, these filters bridge them to the pipeweaver tree without
    // the devices themselves becoming attached, allowing them to maintain their own clocks.
    pub(crate) bridged_filters: HashMap<u32, (Ulid, Ulid)>,

    // A list of application nodes
    pub(crate) application_nodes: HashMap<u32, ApplicationNode>,
    /// Mixyard: every program's stream, also one that does not run (`application_nodes` run).
    pub(crate) streams: HashMap<u32, Stream>,
    /// Streams with a route that were moved elsewhere by hand, and where to.
    pub(crate) application_target_ignore: HashMap<u32, Option<NodeTarget>>,

    /// Mixyard: microphone consent and output arming for this engine session (session.rs).
    pub(crate) grants: Grants,
    /// Mixyard: the devices (by serial) that were to come back by themselves (known.rs) and were
    /// tried.
    pub(crate) returned_devices: HashMap<(DeviceType, u32), Return>,
    /// Mixyard: outputs whose reports from before they were at their strip's level are still on
    /// their way (level.rs).
    pub(crate) settling_outputs: HashSet<u32>,
    /// Mixyard: the foreign links the PipeWire thread last reported (`foreign.rs` there).
    pub(crate) foreign_links: ForeignLinkReport,
    /// How often another program changed the level of a target that keeps its own.
    pub(crate) level_attempts: HashMap<Ulid, u32>,
    /// The levels Mixyard set on a virtual target that PipeWire has not reported back yet.
    pub(crate) own_levels: HashMap<Ulid, OwnLevels>,
    /// Mixyard: counts the changes of `profile` and `node_list` (#184).
    revision: Revision,
}

impl PipewireManager {
    pub fn new(config: PipewireManagerConfig) -> Self {
        let (meter_tx, meter_rx) = mpsc::channel(32);

        Self {
            command_receiver: config.command_receiver,
            worker_sender: config.worker_sender,
            ready_sender: config.ready_sender,

            pipewire: None,
            clock_rate: None,
            default_source: None,
            default_target: None,

            profile: config.profile,

            matrix: MatrixState::new(),

            physical_source: HashMap::default(),
            physical_target: HashMap::default(),

            owned_device_mutes: config.owned_device_mutes,
            device_mute_batch: None,
            device_mute_batch_depth: 0,
            sent_device_mutes: HashMap::default(),
            pending_volume_syncs: HashMap::default(),

            meter_enabled: false,
            meter_map: HashMap::default(),
            meter_callback: meter_tx,
            meter_receiver: Some(meter_rx),
            meter_broadcast: config.meter_sender,

            filter_config: Default::default(),
            effect_handles: Default::default(),
            broken_chains: Default::default(),
            source_filter_end: Default::default(),
            target_filter_start: Default::default(),

            node_list: Default::default(),
            device_nodes: Default::default(),
            bridged_filters: Default::default(),

            application_nodes: Default::default(),
            streams: Default::default(),
            application_target_ignore: Default::default(),

            grants: Grants::default(),
            returned_devices: HashMap::default(),
            settling_outputs: HashSet::default(),
            foreign_links: ForeignLinkReport::default(),
            level_attempts: Default::default(),
            own_levels: Default::default(),
            revision: Revision::default(),
        }
    }

    pub(crate) fn pipewire(&self) -> &PipewireRunner {
        if let Some(pipewire) = &self.pipewire {
            return pipewire;
        }
        panic!("Attempted to Get Pipewire before starting");
    }

    fn profile_revision(&mut self) -> u64 {
        let unwired = self.matrix.unwired(&self.profile);
        (self.revision).of(&self.profile, &self.node_list, unwired)
    }

    async fn get_audio_config(&mut self) -> AudioConfiguration {
        AudioConfiguration {
            profile: self.profile.clone(),
            profile_revision: self.profile_revision(),
            filter_config: self.filter_config.clone(),
            devices: {
                let mut devices = self.node_list.clone();
                for device in devices.values_mut().flat_map(|list| list.iter_mut()) {
                    device.consented = self.capture_allowed(device.node_id);
                    device.armed = self.playback_allowed(device.node_id);
                }
                devices
            },
            attachments: self.attachment_states(),
            known_devices: self.known_status(),
            foreign_links: self.foreign_links.clone(),
            level_attempts: self.level_attempts.clone(),
            unwired: self.matrix.unwired(&self.profile),
            defaults: enum_map! {
                DeviceType::Source => match &self.default_source {
                    None => None,
                    Some(target) => match target {
                        NodeTarget::Node(id) => Some(AppTarget::Managed(*id)),
                        NodeTarget::UnmanagedNode(id) => Some(AppTarget::Unmanaged(*id)),
                    }
                },
                DeviceType::Target => match &self.default_target {
                    None => None,
                    Some(target) => match target {
                        NodeTarget::Node(id) => Some(AppTarget::Managed(*id)),
                        NodeTarget::UnmanagedNode(id) => Some(AppTarget::Unmanaged(*id)),
                    }
                },
            },
            defaults_id: enum_map! {
                DeviceType::Source => match &self.default_source {
                    None => None,
                    Some(target) => match target {
                        NodeTarget::Node(id) => Some(*id),
                        NodeTarget::UnmanagedNode(id) => self.find_ulid_for_pw_id(*id),
                    }
                },
                DeviceType::Target => match &self.default_target {
                    None => None,
                    Some(target) => match target {
                        NodeTarget::Node(id) => Some(*id),
                        NodeTarget::UnmanagedNode(id) => self.find_ulid_for_pw_id(*id),
                    }
                },
            },

            applications: {
                let mut sources: HashMap<String, HashMap<String, Vec<Application>>> =
                    HashMap::new();
                let mut targets: HashMap<String, HashMap<String, Vec<Application>>> =
                    HashMap::new();

                for (id, application) in &self.application_nodes {
                    let app_type = get_application_type(application.node_class);
                    let map = match app_type {
                        DeviceType::Source => &mut sources,
                        DeviceType::Target => &mut targets,
                    };

                    let app = Application {
                        node_id: *id,
                        name: application.name.clone(),

                        volume: application.volume,
                        muted: application.muted,
                        title: application.title.clone(),
                        dont_move: application.dont_move,
                        process_id: application.process_id,

                        target: match application.media_target {
                            None => None,
                            Some(None) => None,
                            Some(Some(target)) => match target {
                                NodeTarget::Node(id) => Some(AppTarget::Managed(id)),
                                NodeTarget::UnmanagedNode(id) => Some(AppTarget::Unmanaged(id)),
                            },
                        },
                        target_id: match application.media_target {
                            None => None,
                            Some(None) => None,
                            Some(Some(target)) => match target {
                                NodeTarget::Node(id) => Some(id),
                                NodeTarget::UnmanagedNode(id) => self.find_ulid_for_pw_id(id),
                            },
                        },
                    };

                    if let Some(process) = map.get_mut(&application.process_name) {
                        if let Some(title) = process.get_mut(&application.name) {
                            title.push(app);
                        } else {
                            process.insert(application.name.clone(), vec![app]);
                        }
                    } else {
                        map.insert(
                            application.process_name.clone(),
                            HashMap::from([(application.name.clone(), vec![app])]),
                        );
                    }
                }

                enum_map! {
                    DeviceType::Source => sources.clone(),
                    DeviceType::Target => targets.clone(),
                }
            },
        }
    }

    /// Lets the primary worker know the engine is ready (once).
    fn report_ready(&mut self) {
        if let Some(ready) = self.ready_sender.take() {
            let _ = ready.send(());
        }
    }

    /// Mixyard: attaches the devices that were there when the engine started. Only once all of
    /// them are listed is it known which names two of them share: until then the first to come
    /// would get the volume and mute of a strip that may mean the other.
    async fn attach_present_devices(&mut self) {
        for direction in DeviceType::iter() {
            for device in self.node_list[direction].clone() {
                if !device.is_usable {
                    continue;
                }
                let sender = self.worker_sender.clone();
                let attached = match direction {
                    DeviceType::Source => self.source_device_added(device, sender).await,
                    DeviceType::Target => self.target_device_added(device, sender).await,
                };
                if let Err(e) = attached {
                    warn!("Attaching a device present at the start failed: {e}");
                }
            }
        }
        self.known_come_back().await;
    }

    /// Runs the engine until it is told to stop. Mixyard: reports how it stopped (unclean if a
    /// thread it ran panicked), so the daemon can report a failed shutdown.
    pub async fn run(&mut self) -> PipewireStop {
        debug!("[Pipewire Runner] Starting Event Loop");
        let (send, recv) = std::sync::mpsc::channel();
        let send_sync = send.clone();

        // We need a largish buffer here because it's impossible to know how much data pipewire is
        // going to throw at us at any given point in time, especially seeing as devices and volume
        // changes are going to flood in, especially on load.
        let (send_async, mut recv_async) = mpsc::channel(2048);

        // Side channel: the wrapper thread raises this the instant it sees `Exited`, independent
        // of whether the manager loop is currently free to read from `recv_async`. Any handler
        // which awaits the Pipewire thread is raced against this via `guard!` / `or_exit`.
        let (exit_tx, mut exit_rx) = watch::channel(false);

        // Spawn up the Sync -> Async task loop
        let receiver = thread::spawn(move || run_receiver_wrapper(recv, send_async, exit_tx));

        // Run up the Pipewire Handler. Mixyard: this and the joins below block, so they run
        // off the async workers (`block_in_place`); with a single worker, the signal handler
        // and the shutdown deadline would otherwise wait behind them.
        let pipewire = task::block_in_place(|| PipewireRunner::new(send.clone()));
        self.pipewire = match pipewire {
            Ok(pipewire) => {
                device_cuts_through(Some(pipewire.device_cutter()));
                Some(pipewire)
            }
            Err(e) => {
                error!("Error Connecting to Pipewire: {}", e);

                // Stop the receiver wrapper
                let _ = send_sync.send(PipewireReceiver::Quit);
                return if task::block_in_place(|| receiver.join()).is_ok() {
                    PipewireStop::Clean
                } else {
                    PipewireStop::Unclean
                };
            }
        };

        // Hold until we receive a clock value
        let mut loaded_profile = false;

        // Mixyard (#193): the engine reports ready once its profile is loaded and every device
        // that existed when it connected is in its device list; until then a device that is
        // plugged in would read as missing. `INITIAL_DEVICES_TIMEOUT` bounds the wait.
        let mut initial_devices_reported = false;
        let mut ready_waiting = false;
        let mut ready_overdue = false;
        let mut ready_deadline = Box::pin(sleep(INITIAL_DEVICES_TIMEOUT));

        // Wait 1 second to process volume inputs from Pipewire
        let mut initial_ready = false;
        let mut initial_ready_timer = Box::pin(sleep(Duration::from_secs(1)));

        // This is a simple timer for applications. Because they won't appear with their default
        // routes, it's best to give them half a second for pipewire to read the data and propagate
        // it. The Pipeweaver frontend will briefly wait before presenting it.
        let mut application_timers: HashMap<u32, JoinHandle<()>> = HashMap::new();
        let (application_ready_tx, mut application_ready_rx) = mpsc::channel(256);

        // A simple list of applications which have been discovered, but not flagged 'Ready'
        let mut discovered_applications: HashMap<u32, ApplicationNode> = HashMap::new();
        let mut requeue: Vec<PipewireReceiver> = vec![];
        // Mixyard (#193): the held-back messages, handled before the channel once the profile is
        // loaded. Sending them back into the channel put them behind newer messages, so a device
        // added before the clock could come after the engine reported ready, or after its removal.
        let mut replay: VecDeque<PipewireReceiver> = VecDeque::new();

        // Pull out the Meter Receiver
        let mut meter_receiver = self.meter_receiver.take().unwrap();
        let mut meter_buffer: Vec<(Ulid, u8)> = Vec::with_capacity(64);

        // Mix meters come from the matrix callback's peak atomics.
        let mut mix_meter_tick = tokio::time::interval(Duration::from_millis(100));
        mix_meter_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut pipewire_exited = false;

        loop {
            select!(
                biased;
                // Mixyard (#193): first, so a steady stream of PipeWire messages cannot hold
                // the start up past the deadline.
                _ = ready_deadline.as_mut(), if ready_waiting && !ready_overdue => {
                    warn!(
                        "Not every device present at the start was reported within {:?}; reporting ready",
                        INITIAL_DEVICES_TIMEOUT
                    );
                    // Its answer, `InitialDevicesReported`, comes after the devices already
                    // reported, so that two of one name are both known before either is attached
                    // or a client can arm it.
                    ready_overdue = true;
                    if let Err(e) = self.pipewire().send_message(PipewireMessage::EndInitialDevices) {
                        warn!("Cannot end the wait for devices: {e}");
                    }
                }
                Some(command) = self.command_receiver.recv() => {
                    match command {
                        ManagerMessage::Execute(command, tx) => {
                            match or_exit(&mut exit_rx, self.handle_command(command)).await {
                                Some(result) => {
                                    // Map the result to a PW Response and send it
                                    let _ = tx.send(match result {
                                        Ok(response) => response,
                                        Err(e) => PWCommandResponse::Err(e.to_string())
                                    });
                                }
                                None => {
                                    let _ = tx.send(PWCommandResponse::Err("Pipewire exited".to_string()));
                                    debug!("Pipewire exited while executing a command");
                                    pipewire_exited = true;
                                    break;
                                }
                            }
                        }
                        ManagerMessage::ExecuteAt(revision, command, tx) => {
                            // Nothing else changes the profile between this look, the command
                            // and the revision after it: this loop takes the changes one by one.
                            if self.profile_revision() != revision {
                                let _ = tx.send(None);
                                continue;
                            }
                            let Some(result) = or_exit(&mut exit_rx, self.handle_command(command)).await else {
                                let gone = PWCommandResponse::Err("Pipewire exited".to_string());
                                let _ = tx.send(Some((revision, gone)));
                                debug!("Pipewire exited while executing a command");
                                pipewire_exited = true;
                                break;
                            };
                            let response = result.unwrap_or_else(|e| PWCommandResponse::Err(e.to_string()));
                            let after = self.profile_revision();
                            let _ = tx.send(Some((after, response)));
                        }
                        ManagerMessage::GetAudioConfiguration(tx) => {
                            let _ = tx.send(self.get_audio_config().await);
                        }
                        ManagerMessage::SetMetering(enabled) => {
                            let _ = guard!(&mut exit_rx, self.set_metering(enabled), pipewire_exited);
                        }
                        ManagerMessage::SetAudioQuantum(value, callback) => {
                            self.profile.audio_node_quantum = value;
                            let _ = callback.send(());
                        }
                        ManagerMessage::Quit => {
                            info!("[Manager] Stopping");
                            break;
                        }
                    }
                }
                Some(msg) = next_message(&mut replay, &mut recv_async) => {
                    if let PipewireReceiver::AnnouncedClock(clock) = msg {
                        if loaded_profile {
                            warn!("Clock Received after Profile Loaded");
                            continue;
                        }

                        if let Some(clock) = clock {
                            self.clock_rate = Some(clock);
                        } else {
                            self.clock_rate = Some(48000);
                        }

                        if !loaded_profile {
                            // Requeue all previous messages before loading the profile, this
                            // needs to be done here to prevent messages during loading from
                            // superseding what we've already received. Mixyard: they are
                            // handled next, ahead of the channel (see `replay`).
                            replay.extend(requeue.drain(..));

                            debug!("Loading Profile, Clock Rate: {:?}", self.clock_rate);
                            // Mixyard: devices are judged for mute sync once every strip is back.
                            self.begin_device_mute_batch();
                            let loaded = guard!(&mut exit_rx, self.load_profile(), pipewire_exited);
                            self.end_device_mute_batch();
                            loaded_profile = true;

                            // Mixyard: without its matrix (or with a half-built graph) the
                            // engine would run silent. Stop without reporting ready: the
                            // primary worker restarts it after its back-off, from the
                            // session's profile, which this attempt has not touched.
                            if let Err(e) = loaded {
                                error!("Error Loading Profile, restarting the engine: {}", e);
                                self.ready_sender.take();
                                break;
                            }

                            // Let the primary worker know we're ready, once the devices are in.
                            if initial_devices_reported {
                                self.report_ready();
                            } else {
                                debug!("Profile loaded, waiting for the devices present at the start");
                                ready_waiting = true;
                                ready_deadline
                                    .as_mut()
                                    .reset(tokio::time::Instant::now() + INITIAL_DEVICES_TIMEOUT);
                            }
                            continue;
                        }
                    } else if !loaded_profile && msg != PipewireReceiver::Exited {
                        // Profile hasn't been loaded yet, queue this for after it has. Mixyard:
                        // not the end of the connection, or no clock would ever come and the
                        // engine would neither start nor be started again.
                        requeue.push(msg.clone());
                        continue;
                    }

                    match msg {
                        PipewireReceiver::Exited => {
                            // The pipewire connection has apparently gone, we need to stop
                            pipewire_exited = true;
                            break;
                        }

                        PipewireReceiver::AnnouncedClock(_) => {
                            warn!("This shouldn't happen twice!");
                        }

                        PipewireReceiver::InitialDevicesReported => {
                            if !initial_devices_reported {
                                initial_devices_reported = true;
                                guard!(&mut exit_rx, self.attach_present_devices(), pipewire_exited);
                            }
                            if ready_waiting {
                                debug!("Devices present at the start are reported");
                                ready_waiting = false;
                                self.report_ready();
                            }
                        }

                        PipewireReceiver::DefaultChanged(class, target) => {
                            match class {
                                MediaClass::Source => {
                                    self.default_source = Some(target);
                                }
                                MediaClass::Sink => {
                                    self.default_target = Some(target);
                                }
                                _ => error!("Invalid MediaClass for Default")
                            }

                            debug!("Default {:?} Changed to {:?}", class, target);
                            let _ = self.worker_sender.send(TransientChange).await;
                        }

                        PipewireReceiver::DeviceAdded(node) => {
                            debug!("Device Found: {:?}, Type: {:?}", node.description, node.node_class);

                            // Create the 'Status' object
                            let physical_node = PhysicalDevice {
                                id: Ulid::generate(),

                                node_id: node.node_id,
                                serial: node.serial,
                                consented: false,
                                armed: false,
                                name: node.name.clone(),
                                description: node.description.clone(),
                                is_usable: node.is_usable,
                                hardware: node.hardware.clone(),
                                volume: node.volume,
                                muted: node.muted,

                                ports: enum_map!{
                                    PortDirection::In => node.ports[Direction::In].iter().map(|port| PhysicalDevicePort {
                                        name: port.name.clone(),
                                        channel: port.channel.clone(),
                                    }).collect(),
                                    PortDirection::Out => node.ports[Direction::Out].iter().map(|port| PhysicalDevicePort {
                                        name: port.name.clone(),
                                        channel: port.channel.clone(),
                                    }).collect(),
                                }
                            };

                            let (is_source, is_target) = match node.node_class {
                                MediaClass::Source => (true, false),
                                MediaClass::Sink => (false, true),
                                MediaClass::Duplex => (true, true),
                            };
                            let is_usable = node.is_usable;

                            // Add node to our definitive list before attaching, so the consent and
                            // arming checks see this device rather than none.
                            self.device_nodes.insert(node.node_id, node);

                            if is_source {
                                self.node_list[DeviceType::Source].push(physical_node.clone());
                                if is_usable && initial_devices_reported {
                                    let sender = self.worker_sender.clone();
                                    let _ = guard!(
                                        &mut exit_rx,
                                        self.source_device_added(physical_node.clone(), sender.clone()),
                                        pipewire_exited
                                    );
                                }
                            }
                            if is_target {
                                self.node_list[DeviceType::Target].push(physical_node.clone());
                                if is_usable && initial_devices_reported {
                                    let sender = self.worker_sender.clone();
                                    let _ = guard!(
                                        &mut exit_rx,
                                        self.target_device_added(physical_node, sender),
                                        pipewire_exited
                                    );
                                }
                            }
                            if initial_devices_reported {
                                guard!(&mut exit_rx, self.known_come_back(), pipewire_exited);
                            }

                            if self.worker_sender.capacity() > 0 {
                                let _ = self.worker_sender.send(TransientChange).await;
                            }
                        }
                        PipewireReceiver::DeviceVolumeChanged(id, volume) => {
                            if let Some(node) = self.device_nodes.get_mut(&id) {
                                node.volume = volume;
                            }

                            for device_type in DeviceType::iter() {
                                for device in self.node_list[device_type].iter_mut() {
                                    if device.node_id == id {
                                        device.volume = volume;
                                    }
                                }
                            }

                            let _ = guard!(&mut exit_rx, self.device_sync_volume(id, volume), pipewire_exited);
                            let _ = self.worker_sender.send(TransientChange).await;
                        }
                        PipewireReceiver::DeviceMuteChanged(id, muted) => {
                            self.device_mute_observed(id, muted);
                            if let Some(node) = self.device_nodes.get_mut(&id) {
                                node.muted = muted;
                            }

                            for device_type in DeviceType::iter() {
                                for device in self.node_list[device_type].iter_mut() {
                                    if device.node_id == id {
                                        device.muted = muted;
                                    }
                                }
                            }

                            let _ = guard!(&mut exit_rx, self.device_sync_mute(id, muted), pipewire_exited);
                            let _ = self.worker_sender.send(TransientChange).await;
                        }
                        PipewireReceiver::DeviceRemoved(id) => {
                            debug!("Device Removed: {}", id);
                            // Mixyard: PipeWire may reuse the id for another device.
                            self.owned_device_mutes.remove(id);
                            self.sent_device_mutes.remove(&id);
                            // An echo still expected from this device would swallow the
                            // first volume change of the next device with its id.
                            self.pending_volume_syncs.remove(&id);
                            self.settling_outputs.remove(&id);
                            // Mixyard: PipeWire also reports a device whose ports changed as
                            // removed, while its node and links stay. Unlink it as a revoke or
                            // disarm would, before its grants go.
                            if self.capture_allowed(id) {
                                let _ = guard!(&mut exit_rx, self.grant_take(id, Grant::Capture), pipewire_exited);
                            }
                            if self.playback_allowed(id) {
                                let _ = guard!(&mut exit_rx, self.grant_take(id, Grant::Playback), pipewire_exited);
                            }
                            if let Some(node) = self.device_nodes.remove(&id) {
                                // Mixyard: consent and arming end with this appearance of the device.
                                self.grants.forget(node.serial);
                                match node.node_class {
                                    MediaClass::Source => {
                                        let _ = guard!(&mut exit_rx, self.source_device_removed(id), pipewire_exited);
                                    }
                                    MediaClass::Sink => {
                                        let _ = guard!(&mut exit_rx, self.target_device_removed(id), pipewire_exited);
                                    }
                                    MediaClass::Duplex => {
                                        let _ = guard!(&mut exit_rx, self.source_device_removed(id), pipewire_exited);
                                        let _ = guard!(&mut exit_rx, self.target_device_removed(id), pipewire_exited);
                                    }
                                }
                                let _ = self.worker_sender.send(TransientChange).await;
                            }
                            if let Some((input, output)) = self.bridged_filters.remove(&id) {
                                // Physical node is gone, remove the bridge filters
                                let _ = guard!(&mut exit_rx, self.filter_remove(input), pipewire_exited);
                                let _ = guard!(&mut exit_rx, self.filter_remove(output), pipewire_exited);
                            }
                            if initial_devices_reported {
                                // It may have shared its name with one that waited.
                                guard!(&mut exit_rx, self.known_come_back(), pipewire_exited);
                            }
                        }
                        PipewireReceiver::DeviceMarked(id) => {
                            self.settling_outputs.remove(&id);
                        }
                        PipewireReceiver::DeviceUsable(id, usable) => {
                            // TODO: I shouldn't need to call this anymore
                            // The usability of a device is known as soon as it arrives, and isn't
                            // updated during runtime anymore (I think?)

                            if let Some(dev) = self.device_nodes.get_mut(&id) {
                                if dev.is_usable == usable {
                                    continue;
                                }

                                debug!("Usability Changed for Node {}: {} -> {}", id, dev.is_usable, usable);
                                dev.is_usable = usable;

                                let node_class = dev.node_class;

                                // Create physical node for attachment
                                let physical_node = PhysicalDevice {
                                    id: Ulid::generate(),

                                    node_id: id,
                                    serial: dev.serial,
                                    consented: false,
                                    armed: false,
                                    name: dev.name.clone(),
                                    description: dev.description.clone(),
                                    is_usable: usable,
                                    hardware: dev.hardware.clone(),

                                    volume: dev.volume,
                                    muted: false,

                                    ports: enum_map!{
                                        PortDirection::In => dev.ports[Direction::In].iter().map(|port| PhysicalDevicePort {
                                            name: port.name.clone(),
                                            channel: port.channel.clone(),
                                        }).collect(),
                                        PortDirection::Out => dev.ports[Direction::Out].iter().map(|port| PhysicalDevicePort {
                                            name: port.name.clone(),
                                            channel: port.channel.clone(),
                                        }).collect(),
                                    }
                                };

                                // Update node_list
                                match node_class {
                                    MediaClass::Source => {
                                        if let Some(node) = self.node_list[DeviceType::Source]
                                            .iter_mut()
                                            .find(|n| n.node_id == id)
                                        {
                                            node.is_usable = usable;
                                        }
                                    }
                                    MediaClass::Sink => {
                                        if let Some(node) = self.node_list[DeviceType::Target]
                                            .iter_mut()
                                            .find(|n| n.node_id == id)
                                        {
                                            node.is_usable = usable;
                                        }
                                    }
                                    MediaClass::Duplex => {
                                        if let Some(node) = self.node_list[DeviceType::Source]
                                            .iter_mut()
                                            .find(|n| n.node_id == id)
                                        {
                                            node.is_usable = usable;
                                        }
                                        if let Some(node) = self.node_list[DeviceType::Target]
                                            .iter_mut()
                                            .find(|n| n.node_id == id)
                                        {
                                            node.is_usable = usable;
                                        }
                                    }
                                }

                                // Handle connection/disconnection based on usability
                                if usable && !initial_devices_reported {
                                    // With the others, once all are listed.
                                } else if usable {
                                    // Device became usable, connect it
                                    match node_class {
                                        MediaClass::Source => {
                                            let sender = self.worker_sender.clone();
                                            let _ = guard!(
                                                &mut exit_rx,
                                                self.source_device_added(physical_node, sender),
                                                pipewire_exited
                                            );
                                        }
                                        MediaClass::Sink => {
                                            let sender = self.worker_sender.clone();
                                            let _ = guard!(
                                                &mut exit_rx,
                                                self.target_device_added(physical_node, sender),
                                                pipewire_exited
                                            );
                                        }
                                        MediaClass::Duplex => {
                                            let sender = self.worker_sender.clone();
                                            let _ = guard!(
                                                &mut exit_rx,
                                                self.source_device_added(physical_node.clone(), sender.clone()),
                                                pipewire_exited
                                            );
                                            let _ = guard!(
                                                &mut exit_rx,
                                                self.target_device_added(physical_node, sender),
                                                pipewire_exited
                                            );
                                        }
                                    }
                                } else {
                                    // Device became unusable, disconnect it
                                    match node_class {
                                        MediaClass::Source => {
                                            let _ = guard!(&mut exit_rx, self.source_device_disconnect(id), pipewire_exited);
                                        }
                                        MediaClass::Sink => {
                                            let _ = guard!(&mut exit_rx, self.target_device_disconnect(id), pipewire_exited);
                                        }
                                        MediaClass::Duplex => {
                                            let _ = guard!(&mut exit_rx, self.source_device_disconnect(id), pipewire_exited);
                                            let _ = guard!(&mut exit_rx, self.target_device_disconnect(id), pipewire_exited);
                                        }
                                    }
                                }
                                if initial_devices_reported {
                                    guard!(&mut exit_rx, self.known_come_back(), pipewire_exited);
                                }
                            }
                            let _ = self.worker_sender.send(TransientChange).await;
                        }
                        PipewireReceiver::ManagedLinkDropped(source, target) => {
                            warn!("Managed Link Removed: {:?} {:?}, reestablishing", source, target);

                            // This can happen and be flagged if pipewire has failed to create a link,
                            // often this is caused due to it being unable to create a buffer due to
                            // a huge volume of links being sent at once. Before sending the new
                            // request, we need to wait for a moment for pipewire to catch up,
                            // otherwise we may end up with dodgy links or other problems.
                            if or_exit(&mut exit_rx, sleep(Duration::from_millis(100))).await.is_none() {
                                debug!("Pipewire exited while waiting to reestablish link");
                                pipewire_exited = true;
                                break;
                            }

                            // The wiring may have moved on while we waited (a
                            // target switched mixes); don't bring an old route back.
                            // Mixyard: nor one to a real device the user detached,
                            // revoked consent for or disarmed meanwhile (#153).
                            if !self.matrix_link_wanted(&source, &target)
                                || !self.device_link_wanted(&source, &target)
                                || !self.chain_link_wanted(&source, &target)
                            {
                                debug!("Dropped link is no longer wanted, not reestablishing");
                                continue;
                            }

                            // Mixyard: a matrix link carries a whole source or
                            // mix; it is re-created checked, with retries.
                            let matrix = matches!(source, LinkType::Matrix(..))
                                || matches!(target, LinkType::Matrix(..));
                            let result = if matrix {
                                guard!(
                                    &mut exit_rx,
                                    self.matrix_link_repair(source, target),
                                    pipewire_exited
                                )
                            } else {
                                // Mixyard: checked, so a link to a real device that cannot be
                                // made again withdraws the device's grant instead of leaving
                                // it reported active.
                                let (from, to) = (source.clone(), target.clone());
                                let result = guard!(
                                    &mut exit_rx,
                                    self.link_create_type_to_type_checked(source, target),
                                    pipewire_exited
                                );
                                if result.is_err() {
                                    guard!(&mut exit_rx, self.device_link_failed(&from, &to), pipewire_exited);
                                }
                                result
                            };
                            if let Err(e) = result {
                                error!("Unable to reestablish link: {}", e);
                                // The status shows what is no longer wired, or the withdrawn grant.
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                            }
                        }
                        PipewireReceiver::StreamAdded(stream) => {
                            if let Err(e) = self.stream_added(stream) {
                                warn!("Unable to send a new stream to its channel: {e}");
                            }
                        }
                        PipewireReceiver::StreamRemoved(id) => self.stream_removed(id),
                        PipewireReceiver::SessionStarted => {
                            if let Err(e) = self.session_started() {
                                warn!("Unable to send the streams to their channels: {e}");
                            }
                        }
                        PipewireReceiver::ApplicationAdded(node) => {
                            if node.media_target.is_some() {
                                // We already have a target defined, no point waiting for it.
                                let _ = self.application_appeared(node);

                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                                continue;
                            }

                            if application_timers.contains_key(&node.node_id) {
                                continue;
                            }

                            let done = application_ready_tx.clone();
                            let handle = tokio::spawn(async move {
                                sleep(Duration::from_millis(250)).await;
                                let _ = done.send(node.node_id).await;
                            });
                            application_timers.insert(node.node_id, handle);
                            discovered_applications.insert(node.node_id, node);
                        }
                        PipewireReceiver::ApplicationTargetChanged(id, target) => {
                            if let Some(handle) = application_timers.remove(&id) {
                                if let Some(mut node) = discovered_applications.remove(&id) {
                                    debug!("Route Received During Discovery: {}, {:?}", id, target);

                                    // Ok, set this target, and flag this application as appeared.
                                    node.media_target = Some(target);
                                    let _ = self.application_appeared(node);
                                }
                                handle.abort();
                            }
                            let _ = self.application_target_changed(id, Some(target));

                            if self.worker_sender.capacity() > 0 {
                                let _ = self.worker_sender.send(TransientChange).await;
                            }
                        }
                        PipewireReceiver::ApplicationVolumeChanged(id, volume) => {
                            // Are we still waiting for this application to finalise?
                            if let Some(application) = discovered_applications.get_mut(&id) {
                                debug!("Application Volume Changed during Discovery Phase: {}", volume);
                                application.volume = volume;
                            } else {
                                let _ = self.application_volume_changed(id, volume);
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                            }
                        }
                        PipewireReceiver::ApplicationTitleChanged(id, title) => {
                            if let Some(application) = discovered_applications.get_mut(&id) {
                                debug!("Application Title Changed during Discovery Phase: {}", title);
                                application.title = Some(title);
                            } else {
                                let _ = self.application_title_changed(id, title);
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                            }
                        }
                        PipewireReceiver::ApplicationMuteChanged(id, muted) => {
                            if let Some(application) = discovered_applications.get_mut(&id) {
                                debug!("Application Muted Changed during Discovery Phase: {}", muted);
                                application.muted = muted;
                            } else {
                                let _ = self.application_mute_changed(id, muted);
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                            }
                        }
                        PipewireReceiver::ApplicationRemoved(id) => {
                            // If this application disappears during the 'discovery' phase, clean it
                            if let Some(handle) = application_timers.remove(&id) {
                                debug!("Application Disappeared During Discovery Period: {}", id);
                                discovered_applications.remove(&id);
                                handle.abort();
                            } else {
                                let _ = self.application_removed(id);
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(TransientChange).await;
                                }
                            }
                        }
                        PipewireReceiver::NodeVolumeChanged(id, volume, even) => {
                            if initial_ready {
                                if let Err(e) = guard!(&mut exit_rx, self.sync_node_volume(id, volume, even), pipewire_exited) {
                                    warn!("Error Setting Volume: {}", e);
                                }
                                if self.worker_sender.capacity() > 0 {
                                    let _ = self.worker_sender.send(WorkerMessage::ProfileChanged).await;
                                }
                            }
                        }
                        PipewireReceiver::NodeMuteChanged(id, muted) => {
                            if let Err(e) = guard!(&mut exit_rx, self.sync_node_mute(id, muted), pipewire_exited) {
                                warn!("Error Setting Mute State: {}", e);
                            }

                            // Save the change in the profile
                            if self.worker_sender.capacity() > 0 {
                                let _ = self.worker_sender.send(WorkerMessage::ProfileChanged).await;
                            }
                        }
                        PipewireReceiver::ForeignLinks(report) => {
                            self.foreign_links = report;
                            if self.worker_sender.capacity() > 0 {
                                let _ = self.worker_sender.send(TransientChange).await;
                            }
                        }
                        PipewireReceiver::Quit => {
                            // Note: the receiver wrapper consumes Quit and never forwards it, so
                            // this arm shouldn't be reachable in practice.
                            break;
                        }
                    }
                }
                _ = Pin::as_mut(&mut initial_ready_timer), if !initial_ready => {
                    debug!("Activating Pipewire Volume Manager");
                    guard!(&mut exit_rx, self.sync_all_pipewire_volumes(), pipewire_exited);
                    guard!(&mut exit_rx, self.sync_all_pipewire_mutes(), pipewire_exited);
                    initial_ready = true;
                }
                Some(node_id) = application_ready_rx.recv() => {
                    // An Application has been hanging around for 200ms without receiving a route,
                    // proceed assuming it's using a default.
                    application_timers.remove(&node_id);
                    if let Some(node) = discovered_applications.remove(&node_id) {
                        debug!("Node Arrived without Route, {}", node_id);
                        let _ = self.application_appeared(node);

                        if self.worker_sender.capacity() > 0 {
                            let _ = self.worker_sender.send(TransientChange).await;
                        }
                    }
                }
                _ = mix_meter_tick.tick(), if self.meter_enabled && loaded_profile => {
                    for (id, percent) in self.matrix_meters() {
                        let _ = self.meter_broadcast.send(MeterEvent::Level { id, percent });
                    }
                }
                result = meter_receiver.recv_many(&mut meter_buffer, 64) => {
                    if result > 0 {
                        for (id, percent) in meter_buffer.drain(..result) {
                            let _ = self.meter_broadcast.send(MeterEvent::Level {
                                id,
                                percent
                            });
                        }
                    }
                }
            );
        }
        info!("[Manager] Stopping Pipewire");
        let _ = self
            .pipewire()
            .send_message(PipewireMessage::Quit(!pipewire_exited));
        let pipewire_stopped = match self.pipewire.take() {
            Some(runtime) => task::block_in_place(|| runtime.stop()),
            None => PipewireStop::Clean,
        };

        info!("[Manager] Stopping Message Wrapper");

        // Close the async side first
        recv_async.close();

        let _ = send_sync.send(PipewireReceiver::Quit);
        let wrapper_stopped = task::block_in_place(|| receiver.join()).is_ok();

        let _ = self.worker_sender.send(ManagerStopped).await;

        info!("[Manager] Stopped");
        if wrapper_stopped {
            pipewire_stopped
        } else {
            pipewire_stopped.max(PipewireStop::Unclean)
        }
    }
}

// Kinda ugly, but we're going to wrap around a blocking receiver, and bounce messages to an async
pub fn run_receiver_wrapper(
    recv: StdRecv,
    resend: Sender<PipewireReceiver>,
    exit_tx: watch::Sender<bool>,
) {
    info!("[MessageWrapper] Starting Receive Wrapper");
    while let Ok(msg) = recv.recv() {
        if msg == PipewireReceiver::Quit {
            info!("[MessageWrapper] Stopping");
            // Received Quit message, break out.
            break;
        }
        if msg == PipewireReceiver::Exited {
            // Raise the flag *before* forwarding: if the async channel is full, blocking_send
            // could otherwise stall behind a stuck manager and the flag would never be set.
            debug!("[MessageWrapper] Pipewire Exited, raising exit flag");
            exit_tx.send_replace(true);
        }
        let _ = resend.blocking_send(msg);
    }
    info!("[MessageWrapper] Stopped");
}

/// Sends how the engine stopped on `stopped`; a panic here drops `stopped` without sending.
pub async fn run_pipewire_manager(
    config: PipewireManagerConfig,
    stopped: oneshot::Sender<PipewireStop>,
) {
    let mut manager = PipewireManager::new(config);
    let stop = manager.run().await;

    drop(manager);
    let _ = stopped.send(stop);
}

pub(crate) struct PipewireManagerConfig {
    pub(crate) profile: Profile,

    pub(crate) command_receiver: mpsc::Receiver<ManagerMessage>,
    pub(crate) worker_sender: Sender<WorkerMessage>,

    pub(crate) meter_sender: broadcast::Sender<MeterEvent>,

    pub(crate) ready_sender: Option<oneshot::Sender<()>>,

    /// Mixyard: device mutes Mixyard set, kept across engine resets.
    pub(crate) owned_device_mutes: OwnedDeviceMutes,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn held_back_messages_come_before_newer_ones_in_order() {
        let (tx, mut rx) = mpsc::channel(8);
        // Arrived after the profile was loaded, while the held-back ones were not handled yet.
        tx.send(PipewireReceiver::InitialDevicesReported)
            .await
            .unwrap();
        tx.send(PipewireReceiver::DeviceRemoved(7)).await.unwrap();
        let mut replay = VecDeque::from([
            PipewireReceiver::DeviceUsable(7, true),
            PipewireReceiver::DeviceUsable(8, true),
        ]);

        let mut order = vec![];
        for _ in 0..4 {
            order.push(next_message(&mut replay, &mut rx).await.unwrap());
        }
        assert_eq!(
            order,
            [
                PipewireReceiver::DeviceUsable(7, true),
                PipewireReceiver::DeviceUsable(8, true),
                PipewireReceiver::InitialDevicesReported,
                PipewireReceiver::DeviceRemoved(7),
            ]
        );
    }
}
