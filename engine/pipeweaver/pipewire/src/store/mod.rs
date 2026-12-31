//! `Store` is the single source of truth for everything the pipewire thread
//! knows about: the objects we manage ourselves (nodes/filters/links we
//! created) and the objects pipewire told us about that we don't own
//! (devices, clients, and their nodes/links). Because that's a lot of
//! ground to cover, the behaviour is split across submodules by concern
//! rather than living in one file:
//!
//! - [`types`] - the plain data records `Store` holds (`NodeStore`, `FilterStore`, ...)
//! - [`cuts`] - devices whose links go ahead of the command queue
//! - [`defaults`] - tracking/announcing the default sink & source
//! - [`nodes`] - lifecycle of nodes we manage (create -> ready -> remove), volume/mute
//! - [`filters`] - lifecycle of filters we manage
//! - [`links`] - lifecycle of links we manage, including the pending-sync dance
//! - [`unmanaged`] - lifecycle of devices/clients/links we don't manage
//! - [`remove`] - the generic "something with this id went away" dispatcher
//! - [`utils`] - small helpers shared by more than one submodule
//!
//! All of `Store`'s fields are private to this module, but Rust's privacy
//! rules mean every submodule listed above (being a descendant of `store`)
//! can still reach them directly. External code only ever sees the `pub`
//! surface re-exported below.

mod cuts;
mod defaults;
mod endpoints;
#[cfg(feature = "fault-injection")]
pub(crate) mod fault;
mod filters;
mod foreign;
mod initial;
mod links;
mod matrix;
mod nodes;
mod remove;
mod rt_port;
mod types;
mod unmanaged;

pub(crate) mod utils;

pub(crate) use links::create_port_link;
pub use types::{ManagedFilter, ManagedLink, ManagedLinkMap, NodeStoreState, PendingLinkSync};
pub(crate) use types::{ManagedNode, PortLocation, PortRef};
pub(crate) use types::{NOTHING_REMEMBERED, TargetKey};

use crate::default_device::DefaultDevice;
use crate::registry::client::RegistryClient;
use crate::registry::client_node::RegistryClientNode;
use crate::registry::device::RegistryDevice;
use crate::registry::device_node::RegistryDeviceNode;
use crate::registry::factory::RegistryFactory;
use crate::registry::link::RegistryLink;
use crate::registry::metadata::MetadataStore;
use crate::{DeviceLevel, PipewireReceiver, oneshot};
use log::{debug, info, warn};
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Instant;
use ulid::Ulid;

pub(crate) struct Store {
    // The main Session Proxy Metadata
    session_proxy: Option<MetadataStore>,
    /// Mixyard: the device WirePlumber remembers for streams, by either of their `memory_keys`.
    remembered_targets: [HashMap<String, String>; 2],
    pub(crate) remembers_by_application: bool,
    /// Mixyard: when the session manager's metadata came, which then tells what it holds already.
    session_since: Option<Instant>,
    settings_proxy: Option<MetadataStore>,

    // Pipewire Factories, helps us track types
    factories: HashMap<u32, RegistryFactory>,

    // The default Sink / Source
    default_sink: DefaultDevice,   // (eg mixyard_system)
    default_source: DefaultDevice, // (eg mixyard_chat_mic)

    // These are nodes, filters and links created by us
    managed_nodes: HashMap<Ulid, ManagedNode>,
    managed_filters: HashMap<Ulid, ManagedFilter>,
    /// Mixyard: a removed filter's disconnect failed (its state is leaked),
    /// so the engine stop is not a clean one (see `filters_close`).
    filters_leaked: bool,
    managed_links: HashMap<Ulid, ManagedLink>,

    // The N-mix matrix filter
    matrix: Option<matrix::ManagedMatrix>,

    // These are devices and device nodes not created by us
    pub(crate) unmanaged_devices: HashMap<u32, RegistryDevice>,
    pub(crate) unmanaged_device_nodes: HashMap<u32, RegistryDeviceNode>,

    // These are clients and client nodes not created by us
    unmanaged_clients: HashMap<u32, RegistryClient>,
    unmanaged_client_nodes: HashMap<u32, RegistryClientNode>,

    // These are links found which aren't specifically between managed targets
    unmanaged_links: HashMap<u32, RegistryLink>,

    // Mixyard: every node global, and the state of the foreign-link rules.
    graph_nodes: HashMap<u32, foreign::GraphNode>,
    foreign: foreign::ForeignLinkState,
    // Mixyard: the ends the registry reports for each link Mixyard made (see `endpoints`).
    own_link_globals: HashMap<u32, crate::endpoints::ActualEnds>,

    // Usable Nodes are unmanaged device / client nodes with a stereo setup
    usable_client_nodes: Vec<u32>,

    // Pending Stuff
    pub(crate) pending_link_syncs: Vec<PendingLinkSync>,
    pub(crate) pending_device_syncs: HashMap<i32, (u32, u32)>,
    /// Mixyard: who waits for a device node's level, by the sync after which it is known, with the
    /// node's id and serial.
    pending_levels: HashMap<i32, (u32, u32, oneshot::Sender<anyhow::Result<DeviceLevel>>)>,
    /// Mixyard: device nodes Mixyard unmuted whose report PipeWire has not
    /// sent yet, and when the unmute was sent.
    pub(crate) pending_unmutes: HashMap<u32, std::time::Instant>,
    /// Mixyard: confirmed links (parent, link) that later entered the error
    /// state, handled on the next tick rather than inside their own listener.
    pub(crate) failed_links: Vec<(Ulid, Ulid)>,
    // Mixyard: confirmed link groups whose device's serial changed (see managed_link_ready_check).
    pub(crate) mismatched_links: Vec<Ulid>,
    /// Mixyard: the devices cut off now, by cut: their `object.serial` and side (see `cuts`).
    device_cuts: HashMap<u64, (crate::CutDevice, crate::CutSide)>,
    /// Mixyard (#193): the sync whose `done` ends the listing of the graph at connection.
    initial_sync_seq: Option<i32>,
    /// Mixyard (#193): the devices of that listing still to be reported (see `initial`).
    initial_devices: initial::InitialDevices,

    callback_tx: mpsc::Sender<PipewireReceiver>,
}

impl Store {
    pub fn new(callback_tx: mpsc::Sender<PipewireReceiver>) -> Self {
        Self {
            session_proxy: None,
            remembered_targets: Default::default(),
            remembers_by_application: false,
            session_since: None,
            settings_proxy: None,

            factories: HashMap::new(),

            default_sink: DefaultDevice::default(),
            default_source: DefaultDevice::default(),

            managed_nodes: HashMap::new(),
            managed_filters: HashMap::new(),
            filters_leaked: false,
            managed_links: HashMap::new(),

            matrix: None,

            device_cuts: HashMap::new(),
            unmanaged_devices: HashMap::new(),
            unmanaged_device_nodes: HashMap::new(),

            unmanaged_clients: HashMap::new(),
            unmanaged_client_nodes: HashMap::new(),

            unmanaged_links: HashMap::new(),

            graph_nodes: HashMap::new(),
            foreign: Default::default(),
            own_link_globals: HashMap::new(),

            pending_link_syncs: vec![],
            pending_device_syncs: HashMap::new(),
            pending_levels: HashMap::new(),
            pending_unmutes: HashMap::new(),
            failed_links: vec![],
            mismatched_links: vec![],
            initial_sync_seq: None,
            initial_devices: Default::default(),

            usable_client_nodes: vec![],

            callback_tx,
        }
    }

    // ----- SESSION HANDLING -----
    pub fn set_session_proxy(&mut self, session: MetadataStore) {
        if self.session_proxy.is_some() {
            warn!("Attempting to redefine default Session Manager, aborting.");
            return;
        }
        info!("Session Proxy Found");
        self.session_proxy = Some(session);
        self.session_since = Some(Instant::now());
        let _ = self.callback_tx.send(PipewireReceiver::SessionStarted);
    }

    /// Mixyard: WirePlumber ended, and what it kept about the streams with it. The next one's
    /// takes this one's place.
    pub fn session_removed(&mut self, id: u32) -> bool {
        if (self.session_proxy.as_ref()).is_none_or(|session| session.id != id) {
            return false;
        }
        warn!("The session manager is gone");
        self.session_proxy = None;
        for node in self.unmanaged_client_nodes.values_mut() {
            node.target_object = None;
            node.target_node = None;
            node.target_memory = None;
            node.own_changes.clear();
        }
        self.unmanaged_client_nodes_target_update();
        true
    }

    pub fn set_settings_proxy(&mut self, settings: MetadataStore) {
        if self.settings_proxy.is_some() {
            warn!("Attempting to redefine default Settings Manager, aborting.");
            return;
        }
        info!("Settings Proxy Found");
        self.settings_proxy = Some(settings);
    }

    pub fn announce_clock_rate(&self, rate: Option<u32>) {
        let _ = self
            .callback_tx
            .send(PipewireReceiver::AnnouncedClock(rate));
    }

    // ----- FACTORIES -----
    pub fn factory_add(&mut self, id: u32, factory: RegistryFactory) {
        self.factories.insert(id, factory);
    }

    #[allow(unused)]
    pub fn factory_get(&self, id: u32) -> Option<&RegistryFactory> {
        self.factories.get(&id)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        debug!("Dropping Pipewire Store");
    }
}
