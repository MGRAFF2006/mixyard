use enum_map::EnumMap;
use json_patch::Patch;
use pipeweaver_profile::{Filter, MediaKeys, Profile};
use pipeweaver_shared::{
    AppDefinition, AppTarget, Colour, DeviceHardware, DeviceType, EffectLevels, FilterConfig,
    FilterValue, FilterValueSet, ForeignLinkReport, MuteState, MuteTarget, NodeType, OrderGroup, PortDirection, Quantum,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use ulid::Ulid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonRequest {
    /// Simple ping, will get an Ok / Error response
    Ping,

    /// This fetches the full status for all devices
    GetStatus,

    /// Mixyard: the status before the command that runs now, if one does. `GetStatus` waits for
    /// that command, which would hold up a revoke or a disarm that looks its device up.
    GetLastStatus,

    Daemon(DaemonCommand),
    Pipewire(APICommand),

    /// Mixyard: a command that runs only while the profile is still the one of this
    /// `AudioConfiguration::profile_revision`; else the answer is `ProfileChanged`. For a client
    /// that decided on what it read, while others (the web UI) may change the profile (#184).
    PipewireAt(u64, APICommand),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebsocketRequest {
    pub id: u64,
    pub data: DaemonRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum DaemonResponse {
    Ok,
    Err(String),
    Patch(Patch),
    Status(DaemonStatus),
    Pipewire(PWCommandResponse),
    /// Mixyard: the answer to a `PipewireAt` that ran, with the profile's revision after it.
    PipewireAt(u64, PWCommandResponse),
    /// Mixyard: a `PipewireAt` did not run, the profile has changed since that revision.
    ProfileChanged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebsocketResponse {
    pub id: u64,
    pub data: DaemonResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonCommand {
    SetAutoStart(bool),
    SetAudioQuantum(Option<Quantum>),
    SetMetering(bool),
    SetUseBrowser(bool),
    OpenInterface,
    ResetAudio,
    /// Mixyard: stop the daemon, as SIGTERM does. Accepted on the local socket only.
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum APICommand {
    CreateNode(NodeType, String),
    RenameNode(Ulid, String),
    SetNodeColour(Ulid, Colour),
    RemoveNode(Ulid),

    /// Input trim of a virtual source (its PipeWire volume), 0-100.
    SetSourceVolume(Ulid, u8),
    SetTargetVolume(Ulid, u8),
    /// Mixyard: virtual target; whether its level stays when another program changes it.
    SetTargetKeepLevel(Ulid, bool),
    /// Mixyard: physical target; what the play and skip buttons of its devices act on.
    SetTargetMediaKeys(Ulid, MediaKeys),

    // The N-mix matrix. Mixes are rendered by the engine; every target plays
    // one mix; a source reaches a mix only through a send, its own or that of a mix it is in.
    /// Name -> the new mix's id.
    CreateMix(String),
    RenameMix(Ulid, String),
    /// Rejected while a target plays the mix. Its sends go, also those into and from other mixes.
    DeleteMix(Ulid),
    /// Source, mix, level in dB (-90 to +12).
    AddSend(Ulid, Ulid, f32),
    RemoveSend(Ulid, Ulid),
    SetSendGain(Ulid, Ulid, f32),
    SetSendMute(Ulid, Ulid, bool),
    /// Mixyard: a mix, the mix it goes into, level in dB (-90 to +12). Rejected if it closes a loop.
    AddSubmixSend(Ulid, Ulid, f32),
    RemoveSubmixSend(Ulid, Ulid),
    SetSubmixSendGain(Ulid, Ulid, f32),
    SetSubmixSendMute(Ulid, Ulid, bool),
    /// Target, mix.
    SetTargetMix(Ulid, Ulid),

    /// Press or release a source's mute button.
    AddSourceMuteTarget(Ulid, MuteTarget),
    DelSourceMuteTarget(Ulid, MuteTarget),

    /// Source, button, mix: which mixes a mute button silences (none = all).
    AddMuteTargetMix(Ulid, MuteTarget, Ulid),
    DelMuteTargetMix(Ulid, MuteTarget, Ulid),

    ClearMuteTargetNodes(Ulid, MuteTarget),
    SetTargetMuteState(Ulid, MuteState),

    // Attach or Detach physical nodes
    AttachPhysicalNode(Ulid, u32),

    RemovePhysicalNode(Ulid, usize),
    /// Mixyard: detach the device of this name from a strip, wherever it is in the strip's list now.
    DetachDevice(Ulid, String),

    /// Mixyard: microphone consent for a real input, for this engine session.
    /// Node id, then the `id` its status shows for this listing of the device, then granted.
    /// Granting fails when the daemon lists the node under another id now (the device changed,
    /// or PipeWire restarted and another device has its node id). To revoke use `WithdrawDevice`:
    /// here a node id that names another device by now is an error, after that one was silenced.
    SetMicConsent(u32, Ulid, bool),
    /// Mixyard: arm or disarm a real output, like `SetMicConsent`.
    SetOutputArmed(u32, Ulid, bool),
    /// Mixyard: revoke or disarm every device of this direction and name, and forget it, whether it
    /// is connected or not.
    WithdrawDevice(DeviceType, String),
    /// Mixyard: attach and allow these known devices again, and change nothing else. Each by its
    /// direction, its name, and the `listing` that `known_devices` showed for it. Answered by
    /// `Resumed`: one that fails does not keep the others from it.
    ResumeDevices(Vec<(DeviceType, String, Ulid)>),
    /// Mixyard: whether a known device is attached and allowed without asking at every start. Switched
    /// on only for the device in use under this `listing` of `known_devices`.
    SetAllowedAtStart(DeviceType, String, Option<Ulid>, bool),
    /// Mixyard: a known device does not come back to this strip.
    ForgetDevice(DeviceType, String, Ulid),

    // Used for Application Routing
    SetApplicationRoute(AppDefinition, Ulid),
    ClearApplicationRoute(AppDefinition),

    SetTransientApplicationRoute(u32, Ulid),
    ClearTransientApplicationRoute(u32),

    SetApplicationVolume(u32, u8),
    SetApplicationMute(u32, bool),

    SetPhysicalDeviceVolume(Ulid, u8),
    SetPhysicalDeviceMute(Ulid, bool),

    // Set the position of a node in the order tree
    SetOrderGroup(Ulid, OrderGroup),
    SetOrderGroupByName(String, OrderGroup),

    SetOrder(Ulid, u8),
    SetOrderByName(String, u8),

    // Node Map Handling
    // NodeId, Name, Left Channel, Right Channel
    CreatePhysicalNodePortMap(u32, String, String, String),
    DeletePhysicalNodePortMap(Ulid),

    AttachPhysicalNodePortMap(Ulid, Ulid),
    DetachPhysicalNodePortMap(Ulid, Ulid),

    // Commands for Default Device changing
    SetDefaultInput(Ulid),
    SetDefaultOutput(Ulid),

    // Ability to create filters for a node
    AddFilterToNode(Ulid, Filter),
    SetFilterValue(Ulid, u32, FilterValue),
    SetFilterValues(Ulid, Vec<FilterValueSet>),
    RemoveFilter(Ulid),
    MoveFilter(Ulid, usize),

    /// Mixyard: source or target, the id of one of the presets (`GET /api/effect-presets`). Sets the
    /// strip's effects, all but the input gain, and gives it effects if it has none.
    SetEffectPreset(Ulid, String),
    /// Mixyard: the largest levels in the strip's effects over the last milliseconds, 60 seconds at
    /// most.
    GetEffectLevels(Ulid, u32),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PWCommandResponse {
    Ok,
    Id(Ulid),
    EffectLevels(EffectLevels),
    /// Mixyard: what became of each device of `ResumeDevices`.
    Resumed(Vec<ResumedDevice>),
    Err(String),
}

/// Mixyard: a device of `ResumeDevices`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumedDevice {
    pub direction: DeviceType,
    pub name: String,
    pub used: bool,
    /// Why it is not used, or what is missing although it is, such as one of its strips.
    pub problem: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub config: DaemonConfig,
    pub audio: AudioConfiguration,
    /// Mixyard: grows with each patch sent, which sets it too. A client that has just read the
    /// status leaves out a patch with a serial it already has.
    #[serde(default)]
    pub serial: u64,
    /// Mixyard: every physical target whose devices' buttons Mixyard was asked to handle.
    #[serde(default)]
    pub media_keys: HashMap<Ulid, MediaKeysState>,
}

/// Mixyard: how far the buttons of an output's devices work (`PhysicalTargetDevice::media_keys`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaKeysState {
    /// For each attached device, in the order of its `attached_devices`.
    pub buttons: Vec<ButtonState>,
    /// The players the buttons act on now: those heard there, or the primary one of them.
    pub players: Vec<MediaPlayer>,
    /// Players that play although Mixyard cannot tell where, so no button acts on them.
    pub unplaced: Vec<String>,
    /// The session bus, which players are controlled through, cannot be reached.
    pub no_session_bus: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaPlayer {
    pub name: String,
    pub playing: bool,
}

/// Mixyard: whether Mixyard gets the buttons of an attached device, and if not, why.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ButtonState {
    /// Mixyard alone gets them.
    Active,
    /// The sound device is not there.
    NotConnected,
    /// No input device belongs to it.
    NotFound,
    /// Several input devices could be its buttons.
    Ambiguous,
    /// Its buttons come with other keys, such as volume, which the desktop would lose.
    OtherKeys,
    /// The user may not read input devices.
    NoAccess,
    /// Another program has them for itself.
    Busy,
    /// Another output with the same device has them already.
    Shared,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AudioConfiguration {
    pub profile: Profile,
    /// Mixyard: grows whenever `profile` changes a device appears, goes or is replaced, or a
    /// strip loses or gets its link to the mixes. Not repeated by a daemon started later.
    #[serde(default)]
    pub profile_revision: u64,
    pub filter_config: HashMap<Ulid, FilterConfig>,
    pub devices: EnumMap<DeviceType, Vec<PhysicalDevice>>,

    // Default device assignments. The defaults field is legacy, and defaults_id should be used
    // going forward. The original defaults is maintained for backwards compatibility and
    // deserialization reasons.
    pub defaults: EnumMap<DeviceType, Option<AppTarget>>,
    pub defaults_id: EnumMap<DeviceType, Option<Ulid>>,

    pub applications: EnumMap<DeviceType, HashMap<String, HashMap<String, Vec<Application>>>>,

    /// Mixyard: for each physical source, physical target and virtual target strip, the state of
    /// each attached device, in the order of its `attached_devices`.
    pub attachments: HashMap<Ulid, Vec<AttachmentState>>,
    /// Mixyard: the real devices the user allowed, in use now or not. After a start those that are
    /// not in use wait for `ResumeDevices`, or come back by themselves (`at_start`).
    #[serde(default)]
    pub known_devices: Vec<KnownDeviceStatus>,
    /// Mixyard: links other programs made to Mixyard's nodes (see the engine README).
    pub foreign_links: ForeignLinkReport,
    /// Mixyard: how often another program changed the level of a virtual target that keeps its
    /// own, since the engine started.
    #[serde(default)]
    pub level_attempts: HashMap<Ulid, u32>,
    /// Mixyard: strips without their link to the matrix (PipeWire refused it and a repair failed):
    /// they carry nothing, whatever the profile says. Setting a target's mix again, or restarting
    /// the engine, makes the link anew.
    #[serde(default)]
    pub unwired: Vec<Ulid>,
}

/// Mixyard: the error for a request while the audio engine is down (starting, or starting again).
pub const ENGINE_NOT_READY: &str = "PipeWire manager is not running";
/// Mixyard: what a connection is told before it is closed because the audio engine stopped.
pub const ENGINE_STOPPED: &str = "PipeWire manager stopped";

/// Mixyard: whether an attached device is linked, and if not, why.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum AttachmentState {
    /// Linked: audio flows.
    Active,
    /// An input without microphone consent in this engine session.
    NeedsConsent,
    /// An output that is not armed in this engine session.
    Disarmed,
    /// No device with this node name is present.
    Missing,
    /// The device is present but PipeWire cannot use it (for example, no usable ports).
    Unusable,
}

/// Mixyard: a real device the user allowed (`Profile::known_devices`), as it is now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownDeviceStatus {
    pub direction: DeviceType,
    pub name: String,
    pub description: Option<String>,
    /// The strips it belongs to, whether attached now or not.
    pub strips: Vec<Ulid>,
    pub state: KnownDeviceState,
    /// The `id` of the one device with this name now, for `ResumeDevices`.
    pub listing: Option<Ulid>,
    /// It is attached and allowed without asking at every start.
    pub at_start: bool,
    /// Why Mixyard cannot tell it from every other device, so that `at_start` is not possible.
    pub unrecognisable: Option<String>,
    /// The computer's own sound card, whose jack can belong to the same device.
    pub built_in: bool,
    /// Why it did not come back by itself this time, or not to every strip.
    pub problem: Option<String>,
    /// It is in use because of `at_start`: nobody allowed it since the audio engine started.
    pub by_itself: bool,
}

impl KnownDeviceStatus {
    pub fn is(&self, direction: DeviceType, name: Option<&str>) -> bool {
        self.direction == direction && Some(self.name.as_str()) == name
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum KnownDeviceState {
    InUse,
    /// It is there and is the same device: it waits for the user.
    Waiting,
    /// As `Waiting`, but it may be another device of its kind.
    Unsure,
    /// The device with its name is other hardware.
    Different,
    /// It is not connected.
    Missing,
    /// Several devices have its name.
    Ambiguous,
    /// PipeWire cannot use it.
    Unusable,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    pub global_settings: GlobalSettings,
    pub http_settings: HttpSettings,
    pub auto_start: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HttpSettings {
    pub enabled: bool,
    pub bind_address: String,
    pub cors_enabled: bool,
    pub port: u16,
}

#[derive(Debug, Default, Copy, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
    #[serde(default)]
    pub use_browser: bool,
}

/// The API generally doesn't need to care about all the general minutia of how a Pipewire
/// node actually looks, so instead we just have a very simple Device object that provides
/// an ID to be passed back to the daemon in IPC calls, and the nodes name.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PhysicalDevice {
    pub id: Ulid,

    pub node_id: u32,
    /// Mixyard: the node's `object.serial`. A device that went away and came back has a new one.
    pub serial: u32,
    /// Mixyard: an input with microphone consent in this engine session.
    pub consented: bool,
    /// Mixyard: an output armed in this engine session.
    pub armed: bool,
    pub name: Option<String>,
    pub description: Option<String>,
    pub is_usable: bool,
    #[serde(default)]
    pub hardware: DeviceHardware,

    pub volume: u8,
    pub muted: bool,

    pub ports: EnumMap<PortDirection, Vec<PhysicalDevicePort>>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
/// Just port information about the device
pub struct PhysicalDevicePort {
    pub name: String,
    pub channel: String,
}

/// This will be extended over time, for now we'll just include the node id and the name.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Application {
    pub node_id: u32,
    pub name: String,

    pub volume: u8,
    pub muted: bool,
    pub title: Option<String>,

    pub target: Option<AppTarget>,

    // This is an alternative to the above, and is now the preferred method, but I'm keeping the
    // previous behaviour for backwards compatibility reasons, and to prevent deserialization
    // breaking in apps that inherit this.
    pub target_id: Option<Ulid>,

    /// Mixyard: its program forbids to move it, so a route does not reach it.
    #[serde(default)]
    pub dont_move: bool,
    /// Mixyard: its process, as the program says.
    #[serde(default)]
    pub process_id: Option<u32>,
}
