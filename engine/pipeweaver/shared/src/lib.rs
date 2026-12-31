#[cfg(feature = "clap")]
use clap::ValueEnum;

#[cfg(feature = "enum-map")]
use enum_map::Enum;

#[cfg(feature = "strum")]
use strum_macros::{Display, EnumIter};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use std::collections::HashMap;
use std::fmt;
use std::fmt::Debug;
use std::str::FromStr;

use ulid::Ulid;

#[derive(Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum NodeType {
    PhysicalSource,
    PhysicalTarget,
    VirtualSource,
    VirtualTarget,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum DeviceType {
    #[default]
    Source,
    Target,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum PortDirection {
    #[default]
    In,
    Out,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum MuteState {
    #[default]
    Unmuted,
    Muted,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum MuteTarget {
    #[default]
    TargetA,
    TargetB,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum OrderGroup {
    #[default]
    Default,
    Pinned,
    Hidden,
}

#[derive(Default, Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
pub enum Quantum {
    Quantum8,
    Quantum16,
    Quantum32,
    Quantum64,
    Quantum128,
    Quantum256,
    #[default]
    Quantum512,
    Quantum768,
    Quantum1024,
    Quantum1280,
    Quantum1536,
    Quantum1792,
    Quantum2048,
    Quantum2304,
    Quantum2560,
    Quantum2816,
    Quantum3072,
    Quantum3328,
    Quantum3584,
    Quantum3840,
    Quantum4096,
}

impl From<Quantum> for u32 {
    fn from(value: Quantum) -> Self {
        match value {
            Quantum::Quantum8 => 8,
            Quantum::Quantum16 => 16,
            Quantum::Quantum32 => 32,
            Quantum::Quantum64 => 64,
            Quantum::Quantum128 => 128,
            Quantum::Quantum256 => 256,
            Quantum::Quantum512 => 512,
            Quantum::Quantum768 => 768,
            Quantum::Quantum1024 => 1024,
            Quantum::Quantum1280 => 1280,
            Quantum::Quantum1536 => 1536,
            Quantum::Quantum1792 => 1792,
            Quantum::Quantum2048 => 2048,
            Quantum::Quantum2304 => 2304,
            Quantum::Quantum2560 => 2560,
            Quantum::Quantum2816 => 2816,
            Quantum::Quantum3072 => 3072,
            Quantum::Quantum3328 => 3328,
            Quantum::Quantum3584 => 3584,
            Quantum::Quantum3840 => 3840,
            Quantum::Quantum4096 => 4096,
        }
    }
}

impl From<u32> for Quantum {
    fn from(value: u32) -> Self {
        match value {
            8 => Quantum::Quantum8,
            16 => Quantum::Quantum16,
            32 => Quantum::Quantum32,
            64 => Quantum::Quantum64,
            128 => Quantum::Quantum128,
            256 => Quantum::Quantum256,
            512 => Quantum::Quantum512,
            768 => Quantum::Quantum768,
            1024 => Quantum::Quantum1024,
            1280 => Quantum::Quantum1280,
            1536 => Quantum::Quantum1536,
            1792 => Quantum::Quantum1792,
            2048 => Quantum::Quantum2048,
            2304 => Quantum::Quantum2304,
            2560 => Quantum::Quantum2560,
            2816 => Quantum::Quantum2816,
            3072 => Quantum::Quantum3072,
            3328 => Quantum::Quantum3328,
            3584 => Quantum::Quantum3584,
            3840 => Quantum::Quantum3840,
            4096 => Quantum::Quantum4096,
            _ => panic!("Unsupported quantum size: {}", value),
        }
    }
}

#[derive(Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display, EnumIter))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum AppTarget {
    Managed(Ulid),
    Unmanaged(u32),
}

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct AppDefinition {
    pub device_type: DeviceType,
    pub process: String,
    pub name: String,
}

/// Mixyard: what tells which hardware a sound device belongs to, as PipeWire reports it: for a
/// Bluetooth device its address and the name it gave itself, for others their place in sysfs and
/// their ids.
#[derive(Debug, Default, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct DeviceHardware {
    pub bluetooth_address: Option<String>,
    pub bluetooth_name: Option<String>,
    pub sysfs_path: Option<String>,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
    /// As udev makes it: of a USB device without a serial number only its maker and model. So having
    /// one does not tell a USB device from another of its kind; `usb_serial` does.
    pub serial: Option<String>,
    /// The serial number the USB device itself reports; none if it has none.
    pub usb_serial: Option<String>,
}

#[derive(Debug, Copy, Clone, Hash, Eq, PartialEq)]
#[cfg_attr(feature = "enum-map", derive(Enum))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Colour {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Default for Colour {
    fn default() -> Self {
        Colour {
            red: 255,
            green: 255,
            blue: 0,
        }
    }
}

#[derive(Debug)]
pub struct InvalidColour;

impl fmt::Display for InvalidColour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid colour (expected #RGB or #RRGGBB)")
    }
}

impl std::error::Error for InvalidColour {}

impl FromStr for Colour {
    type Err = InvalidColour;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex = s.strip_prefix('#').unwrap_or(s);

        match hex.len() {
            6 => {
                // Full form: RRGGBB
                Ok(Colour {
                    red: parse_byte(&hex[0..2])?,
                    green: parse_byte(&hex[2..4])?,
                    blue: parse_byte(&hex[4..6])?,
                })
            }
            3 => {
                // Shorthand: RGB → duplicate each nibble
                Ok(Colour {
                    red: parse_nibble(hex.as_bytes()[0])?,
                    green: parse_nibble(hex.as_bytes()[1])?,
                    blue: parse_nibble(hex.as_bytes()[2])?,
                })
            }
            _ => Err(InvalidColour),
        }
    }
}

fn parse_byte(s: &str) -> Result<u8, InvalidColour> {
    u8::from_str_radix(s, 16).map_err(|_| InvalidColour)
}

fn parse_nibble(b: u8) -> Result<u8, InvalidColour> {
    let value = match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => return Err(InvalidColour),
    };

    // Expand nibble: e.g. A → AA
    Ok((value << 4) | value)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FilterValue {
    Int32(i32),
    Float32(f32),
    UInt8(u8),
    UInt32(u32),
    String(String),
    Bool(bool),
    Enum(String, u32),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterValueSet {
    pub id: u32,
    pub value: FilterValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterProperty {
    pub id: u32,
    pub name: String,
    pub symbol: String,
    pub value: FilterValue,

    pub min: f32,
    pub max: f32,

    pub is_input: bool,

    pub enum_def: Option<HashMap<u32, String>>,
}

/// Mixyard: what an effects rack measured: levels in dBFS (-120 is silence) and reductions in dB,
/// each the largest of its interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectLevels {
    /// After the input gain.
    pub input: f32,
    /// What the gate and the compressor compare with their thresholds; silence while they are off.
    pub gate: f32,
    pub compressor: f32,
    pub output: f32,
    pub gate_reduction: f32,
    pub compressor_reduction: f32,
    pub limiter_reduction: f32,
}

impl Default for EffectLevels {
    fn default() -> Self {
        Self {
            input: -120.0,
            gate: -120.0,
            compressor: -120.0,
            output: -120.0,
            gate_reduction: 0.0,
            compressor_reduction: 0.0,
            limiter_reduction: 0.0,
        }
    }
}

/// Mixyard: a ready-made setting of the effects rack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectPreset {
    pub id: String,
    pub name: String,
    pub description: String,
    /// For a microphone; the others are for what one listens to.
    pub microphone: bool,
    /// Every parameter's value by its symbol, but for the input gain, which a preset keeps.
    pub values: HashMap<String, FilterValue>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FilterConfig {
    pub name: String,
    pub identifier: String,
    pub state: FilterState,
    pub parameters: Vec<FilterProperty>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Eq, PartialEq)]
#[cfg_attr(feature = "strum", derive(Display))]
pub enum FilterState {
    Running,
    NotFound,
    NotCompatible,
    Error(String),

    // This one is for when the cargo feature for a filter isn't enabled.
    FeatureMissing(String),

    #[default]
    Stopped,
}

/// Mixyard: why a link that another program made to one of Mixyard's nodes is reported (see
/// `docs/ROADMAP.md`, foreign links). Only `Loop` links are removed; the others stay.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ForeignLinkKind {
    /// The link closes a feedback loop through Mixyard: Mixyard removed it.
    Loop,
    /// A Mixyard input or output plays into a sink that is not Mixyard's, outside output arming.
    IntoSink,
    /// A source that is not Mixyard's feeds a Mixyard node, outside microphone consent.
    FromSource,
    /// The link touches one of Mixyard's filters, capture bridges or its matrix.
    Internal,
    /// Any other link to or from a Mixyard node.
    Other,
}

/// Mixyard: a link that another program made to one of Mixyard's nodes.
#[derive(Debug, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ForeignLink {
    /// The PipeWire id of the link (of the removed link, for `Loop`).
    pub link_id: u32,
    pub kind: ForeignLinkKind,
    /// PipeWire ids and `node.name`s of the two ends, output side first.
    pub from_node: u32,
    pub from_name: Option<String>,
    pub to_node: u32,
    pub to_name: Option<String>,
}

/// Mixyard: the foreign links the engine sees now, and the ones it removed.
#[derive(Debug, Default, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ForeignLinkReport {
    /// Foreign links that stay, with why each is reported.
    pub links: Vec<ForeignLink>,
    /// The most recent removed loop links, oldest first (at most `FOREIGN_LINKS_REMEMBERED`).
    pub removed: Vec<ForeignLink>,
    /// Loop links removed since the audio engine started.
    pub removed_total: u32,
}

/// How many removed loop links a [`ForeignLinkReport`] lists.
pub const FOREIGN_LINKS_REMEMBERED: usize = 16;
