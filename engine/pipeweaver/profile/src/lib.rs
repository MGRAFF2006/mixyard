mod default;
mod known;
mod matrix;
pub use matrix::ButtonMute;
mod migrate;
mod session;

pub use known::{HardwareIdentity, KnownDevice, KnownDevices, Likeness};

pub use matrix::{
    MAX_MIX_NAME_LENGTH, MAX_MIXES, MAX_SEND_DB, MAX_SOURCES, MIN_SEND_DB, db_to_gain,
};
pub use migrate::{AB_BACKUP_SUFFIX, MigrateError, migrate_to_current};

use enum_map::EnumMap;
use pipeweaver_shared::{
    Colour, DeviceType, FilterValue, MuteState, MuteTarget, OrderGroup, Quantum,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use ulid::Ulid;

/// The profile schema this build reads and writes. Version 2 is the N-mix
/// matrix; older profiles go through [`migrate_to_current`] before parsing.
pub const PROFILE_VERSION: u32 = 2;

/// Main Profile Node
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    /// Schema version, [`PROFILE_VERSION`] once loaded.
    #[serde(default)]
    pub version: u32,

    /// A list of devices currently configured in this profile
    pub devices: Devices,

    /// The mixes, in display order. Every target plays exactly one mix.
    #[serde(default)]
    pub mixes: Vec<Mix>,

    /// Every source-to-mix send. A source without a send to a mix is not in
    /// that mix (mix-minus).
    #[serde(default)]
    pub sends: Vec<MixSend>,

    /// Mixyard: the mixes that go into other mixes, never in a loop.
    #[serde(default)]
    pub submix_sends: Vec<SubmixSend>,

    /// The expected Quantum of the audio devices
    #[serde(default)]
    pub audio_node_quantum: Option<Quantum>,

    /// Assignments from before Mixyard let users make any; never used, and emptied at each start.
    #[serde(default)]
    pub application_mapping: EnumMap<DeviceType, HashMap<String, HashMap<String, Ulid>>>,

    /// Mixyard: where the user wants applications: the virtual source an application plays into
    /// (`Source`) or the virtual target it records from (`Target`), by process and name.
    #[serde(default)]
    pub application_routes: EnumMap<DeviceType, HashMap<String, HashMap<String, Ulid>>>,

    /// Mixyard: the real devices the user allowed, to bring them back after a start.
    #[serde(default)]
    pub known_devices: KnownDevices,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Devices {
    /// Source devices (Devices that bring audio into the Mixer)
    pub sources: SourceDevices,

    /// Target devices (Devices that audio is routed into)
    pub targets: TargetDevices,

    /// Port Mapping for physical devices to stereo ports
    #[serde(default)]
    pub physical_device_port_maps: EnumMap<DeviceType, Vec<PortMap>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct SourceDevices {
    /// Sink Devices physically attached to Pipewire
    pub physical_devices: Vec<PhysicalSourceDevice>,

    /// Virtual Source devices
    pub virtual_devices: Vec<VirtualSourceDevice>,

    /// Device Orders
    pub device_order: EnumMap<OrderGroup, Vec<Ulid>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct TargetDevices {
    /// Source Devices attached to Pipewire
    pub physical_devices: Vec<PhysicalTargetDevice>,

    /// Virtual Sink Devices
    pub virtual_devices: Vec<VirtualTargetDevice>,

    /// Device Orders
    pub device_order: EnumMap<OrderGroup, Vec<Ulid>>,
}

/// One mix: a sum of sources at their send levels, rendered by the engine's
/// matrix and played by every target assigned to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mix {
    pub id: Ulid,
    pub name: String,
}

/// The level of one source in one mix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MixSend {
    pub source: Ulid,
    pub mix: Ulid,
    /// From [`MIN_SEND_DB`] (silence) to [`MAX_SEND_DB`]. Mixes may sum above
    /// full scale; that is a warning, not an error, and nothing limits it.
    pub gain_db: f32,
    pub muted: bool,
}

/// Mixyard: the level at which one mix goes into another, as a whole. The engine renders no mix from
/// a mix: it gets each source's gain in each mix ([`Profile::effective_gains`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmixSend {
    pub from: Ulid,
    pub into: Ulid,
    /// Same range as [`MixSend::gain_db`].
    pub gain_db: f32,
    pub muted: bool,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct DeviceDescription {
    pub id: Ulid,
    pub name: String,

    pub colour: Colour,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualSourceDevice {
    pub description: DeviceDescription,
    pub mute_states: MuteStates,

    /// Input trim: the PipeWire volume of this virtual sink, applied before
    /// the source reaches any mix.
    #[serde(default = "full_volume")]
    pub volume: u8,

    /// Its PipeWire node mute (set from the desktop), restored when the node is
    /// created again, before the source reaches any mix.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,

    #[serde(default)]
    pub filters: Vec<Filter>,
}

/// The two mute buttons of a source. An active button silences the source in
/// the mixes listed for it, or in every mix when its list is empty.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct MuteStates {
    pub mute_state: HashSet<MuteTarget>,
    /// Mix ids per button.
    pub mute_targets: EnumMap<MuteTarget, HashSet<Ulid>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, Hash, Eq, PartialEq)]
pub struct PhysicalDeviceDescriptor {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalSourceDevice {
    pub description: DeviceDescription,
    pub mute_states: MuteStates,

    #[serde(default)]
    pub filters: Vec<Filter>,

    pub attached_devices: Vec<PhysicalDeviceDescriptor>,

    #[serde(default)]
    pub sync_with_devices: bool,

    #[serde(default)]
    pub attached_port_maps: Vec<Ulid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualTargetDevice {
    pub description: DeviceDescription,

    pub mute_state: MuteState,
    pub volume: u8,
    /// The mix this target plays.
    pub mix: Ulid,

    #[serde(default)]
    pub filters: Vec<Filter>,

    pub attached_devices: Vec<PhysicalDeviceDescriptor>,

    #[serde(default)]
    pub attached_port_maps: Vec<Ulid>,

    /// Mixyard: the level is the user's. A program that records from this output, such as a call
    /// app that turns "its microphone" down, cannot keep another one.
    #[serde(default = "yes")]
    pub keep_level: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalTargetDevice {
    pub description: DeviceDescription,

    pub mute_state: MuteState,
    pub volume: u8,
    /// The mix this target plays.
    pub mix: Ulid,

    #[serde(default)]
    pub filters: Vec<Filter>,

    pub attached_devices: Vec<PhysicalDeviceDescriptor>,

    #[serde(default)]
    pub sync_with_devices: bool,

    #[serde(default)]
    pub attached_port_maps: Vec<Ulid>,

    /// Mixyard: what the play and skip buttons of its devices act on.
    #[serde(default)]
    pub media_keys: MediaKeys,
}

/// Mixyard: what the play, pause, next and previous buttons on a device act on.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKeys {
    /// Mixyard leaves the buttons alone: the desktop decides.
    #[default]
    Off,
    /// The players heard on this output.
    Heard,
    /// One application, while it is heard on this output.
    Primary { process: String, name: String },
}

impl Default for VirtualSourceDevice {
    fn default() -> Self {
        Self {
            description: Default::default(),
            mute_states: Default::default(),
            volume: full_volume(),
            muted: false,
            filters: Default::default(),
        }
    }
}

impl Default for PhysicalTargetDevice {
    fn default() -> Self {
        Self {
            description: Default::default(),
            volume: 100,

            mute_state: Default::default(),
            mix: Default::default(),

            filters: Default::default(),

            attached_devices: Default::default(),
            sync_with_devices: false,

            attached_port_maps: Default::default(),
            media_keys: MediaKeys::Off,
        }
    }
}

impl Default for VirtualTargetDevice {
    fn default() -> Self {
        Self {
            description: Default::default(),
            volume: 100,

            mute_state: Default::default(),
            mix: Default::default(),

            filters: Default::default(),

            attached_devices: Default::default(),
            attached_port_maps: Default::default(),
            keep_level: true,
        }
    }
}

/// This aids in allowing port mapping to occur for devices which aren't stereo to allow us
/// to connect them to the tree based on some user configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortMap {
    /// The physical device we're mapping
    pub device: PhysicalDeviceDescriptor,

    /// The configuration options for this device
    pub configuration: Vec<PortConfiguration>,
}

/// A Device Port Configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortConfiguration {
    /// The number of expected ports on this device to be usable
    pub num_ports: u32,

    /// A list of port assignments from the device, there can be many!
    pub assignments: Vec<PortAssignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortAssignment {
    pub id: Ulid,
    pub name: String,

    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Filter {
    #[serde(default = "generate_uid")]
    pub id: Ulid,

    pub filter: FilterType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FilterType {
    LV2(LV2Filter),
    PWV(PWVFilter),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LV2Filter {
    pub plugin_uri: String,
    pub values: HashMap<String, FilterValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PWVFilter {
    pub plugin_type: PWVFilters,
    pub values: HashMap<String, FilterValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PWVFilters {
    Gain,
    Bleep,
    RNNoise,
    /// Mixyard: the live effects rack (`mixyard::dsp::rack`), at most one per strip.
    Effects,
}

fn generate_uid() -> Ulid {
    Ulid::generate()
}

fn yes() -> bool {
    true
}

fn full_volume() -> u8 {
    100
}
