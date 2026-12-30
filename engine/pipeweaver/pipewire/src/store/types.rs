//! Data types owned by the `Store`: the managed-object records (`NodeStore`,
//! `FilterStore`, `LinkStore`, ...) plus small value types shared across the
//! `store` submodules. Nothing in here touches `Store` itself - see the
//! individual submodules (`nodes`, `filters`, `links`, ...) for behaviour.

use super::rt_port::IoHook;
use crate::FilterHandler;
use crate::{Direction, LinkType};
use anyhow::{Result, bail};
use enum_map::{Enum, EnumMap};
use oneshot::Sender;
use pipewire::filter::{FilterListener, FilterRc};
use pipewire::link::{Link, LinkListener};
use pipewire::node::{Node, NodeListener, NodeState};
use pipewire::properties::PropertiesBox;
use pipewire::proxy::ProxyListener;
use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64};
use strum::IntoEnumIterator;
use strum_macros::EnumIter;
use ulid::Ulid;

/// A stream's metadata about where it goes. `Object` wins over `Node`, as in WirePlumber.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TargetKey {
    /// `target.object`: an object serial, or (Mixyard) a node's name.
    Object,
    /// `target.node`: a node id.
    Node,
    /// Mixyard's own note on a stream whose target it changed: the name of the device WirePlumber
    /// remembers for it and its like, or [`NOTHING_REMEMBERED`]. WirePlumber does not read it.
    Memory,
}

pub(crate) const NOTHING_REMEMBERED: &str = "-";

impl TargetKey {
    pub(crate) fn name(self) -> &'static str {
        match self {
            TargetKey::Object => "target.object",
            TargetKey::Node => "target.node",
            TargetKey::Memory => "mixyard.remembered-target",
        }
    }
}

pub(crate) struct ManagedNode {
    pub(crate) pw_id: Option<u32>,
    pub(crate) object_serial: Option<u32>,

    pub(crate) id: Ulid,
    pub(crate) props: PropertiesBox,

    pub(crate) proxy: Node,
    pub(crate) _proxy_listener: ProxyListener,
    pub(crate) _listener: NodeListener,

    // Nodes will always have inputs and outputs which directly link together, so we
    // don't need to track each side, we just need the ID and Location
    pub(crate) port_map: EnumMap<PortLocation, Option<u32>>,
    pub(crate) ports_ready: bool,
    pub(crate) node_state: NodeStoreState,

    pub(crate) ready_sender: Option<Option<Sender<()>>>,
}

impl ManagedNode {
    pub(crate) fn add_port(&mut self, location: PortLocation, port_id: u32) -> bool {
        self.port_map[location] = Some(port_id);
        PortLocation::iter().all(|location| self.port_map[location].is_some())
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.ports_ready
            && self.pw_id.is_some()
            && !matches!(
                self.node_state,
                NodeStoreState::Creating | NodeStoreState::Error(_)
            )
    }
}

#[derive(Debug, Clone)]
pub enum NodeStoreState {
    Error(String),
    Creating,
    Suspending,
    Idle,
    Running,
}

impl From<NodeState<'_>> for NodeStoreState {
    fn from(state: NodeState) -> Self {
        match state {
            NodeState::Error(e) => NodeStoreState::Error(e.to_owned()),
            NodeState::Creating => NodeStoreState::Creating,
            NodeState::Suspended => NodeStoreState::Suspending,
            NodeState::Idle => NodeStoreState::Idle,
            NodeState::Running => NodeStoreState::Running,
        }
    }
}

pub struct ManagedFilter {
    /// The Pipewire Node ID for this Filter
    pub(crate) pw_id: Option<u32>,

    /// The Ulid Identifier
    pub(crate) id: Ulid,

    // This maintains a general port map of location -> index
    pub(crate) port_map: EnumMap<Direction, EnumMap<PortLocation, u32>>,

    /// The 'Ready Sender' is called once the filter is setup and ready-to-go
    pub(crate) ready_sender: Option<Option<Sender<()>>>,

    /// Mixyard: the filter's parameters, on the main loop. The process
    /// callback has its own side ([`crate::FilterProcessor`]) and shares the
    /// parameters with this one through atomics only, never a lock.
    pub(crate) control: Box<dyn FilterHandler>,

    /// Mixyard: the process callback's counters.
    pub(crate) stats: Arc<FilterStats>,

    /// Mixyard: the main loop's state listener. Separate from the process
    /// listener: each callback gets a `&mut` to its listener's callbacks.
    pub(crate) state_listener: Option<FilterListener<()>>,
    // Mixyard: dropped in `ManagedFilter::close`: the filter is disconnected
    // first, so the data thread no longer runs the process callback this
    // listener owns (both leaked if the disconnect fails).
    pub(crate) process_listener: Option<FilterListener<()>>,
    /// The port io registration, removed like the process listener.
    pub(crate) io_hook: Option<IoHook>,
    pub(crate) filter: FilterRc,
    /// Set once `ManagedFilter::close` ran.
    pub(crate) closed: bool,
}

/// Counters a filter's process callback keeps (see `ManagedFilter::close`).
pub(crate) struct FilterStats {
    /// Cycles processed.
    pub(crate) cycles: AtomicU64,
    /// Output buffers still unconsumed, so the port skipped that cycle.
    pub(crate) held_outputs: AtomicU64,
    /// Input ports that had no buffer, or a short one, in a cycle: read as
    /// silence (or padded with it).
    pub(crate) missing_inputs: AtomicU64,
    /// The shortest cycle in frames (`u32::MAX`: none yet) and the longest
    /// (0: none yet). Only the process callback writes them.
    pub(crate) min_frames: AtomicU32,
    pub(crate) max_frames: AtomicU32,
}

impl FilterStats {
    pub(crate) fn new() -> Self {
        Self {
            cycles: AtomicU64::new(0),
            held_outputs: AtomicU64::new(0),
            missing_inputs: AtomicU64::new(0),
            min_frames: AtomicU32::new(u32::MAX),
            max_frames: AtomicU32::new(0),
        }
    }
}

impl ManagedFilter {
    pub(crate) fn take_ready_sender(&mut self) -> Option<Sender<()>> {
        self.ready_sender.take().flatten()
    }
}

pub struct ManagedLink {
    pub(crate) source: LinkType,
    pub(crate) destination: LinkType,

    pub(crate) links: EnumMap<PortLocation, Option<ManagedLinkMap>>,

    pub(crate) ready_sender: Option<Sender<bool>>,

    /// Mixyard: each real device's node id with the `object.serial` the caller expects (see
    /// [`crate::PipewireMessage::CreateDeviceLink`]).
    pub(crate) expected_serials: Vec<(u32, u32)>,
}

impl ManagedLink {
    pub(crate) fn ports_configured(&self) -> bool {
        PortLocation::iter().all(|port| self.links[port].is_some())
    }

    pub(crate) fn all_bound(&self) -> bool {
        PortLocation::iter().all(|port| {
            self.links[port]
                .as_ref()
                .is_some_and(|link| link.pw_id.is_some())
        })
    }
}

pub struct ManagedLinkMap {
    pub(crate) pw_id: Option<u32>,

    /// An internal ID so we can find this link
    pub(crate) internal_id: Ulid,

    /// Variables needed to keep this link alive
    pub(crate) pending_seq_id: Option<i32>,
    pub(crate) _link: Option<Link>,
    pub(crate) _proxy_listener: Option<ProxyListener>,
    pub(crate) _info_listener: Option<LinkListener>,

    /// Internal Port Index Mapping
    pub(crate) source_port: (u32, PortRef),
    pub(crate) destination_port: (u32, PortRef),

    /// Test only (`store/fault.rs`): the input node and port PipeWire is asked for instead.
    #[cfg(feature = "fault-injection")]
    pub(crate) misdirect: Option<(u32, u32)>,
}

/// How a link names a port of its node. PipeWire's link factory first tries a
/// number as a *global* id (in 1.0 on any node, in 1.4 on the same node), and
/// only then as the node's own port id; a port name is looked up among the
/// node's ports of the link's direction only.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PortRef {
    /// A global id, or one of the low node-local ids (0, 1) Pipeweaver's
    /// filters use, which no port's global id can take.
    Id(u32),
    /// A port name unique among the node's ports of that direction.
    Name(String),
}

impl PortRef {
    pub(crate) fn id(&self) -> Option<u32> {
        match self {
            PortRef::Id(id) => Some(*id),
            PortRef::Name(_) => None,
        }
    }
}

impl Display for PortRef {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            PortRef::Id(id) => write!(f, "{id}"),
            PortRef::Name(name) => write!(f, "{name}"),
        }
    }
}

#[derive(Debug, Enum, EnumIter, Copy, Clone, PartialEq)]
pub(crate) enum PortLocation {
    Left,
    Right,
}

impl Display for PortLocation {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            PortLocation::Left => write!(f, "FL"),
            PortLocation::Right => write!(f, "FR"),
        }
    }
}

impl FromStr for PortLocation {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "FL" | "AUX0" => Ok(Self::Left),
            "FR" | "AUX1" => Ok(Self::Right),
            _ => bail!("Unknown Channel"),
        }
    }
}

pub struct PendingLinkSync {
    pub parent_id: Ulid,
    pub group: ManagedLink,
    pub bound_ids: HashMap<Ulid, u32>, // link_id -> pw_id collected during sync wait
}
