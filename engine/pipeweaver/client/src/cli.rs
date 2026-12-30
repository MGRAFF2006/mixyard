use clap::ArgAction;
use clap::{Parser, Subcommand};
use pipeweaver_shared::{Colour, DeviceType, MuteState, MuteTarget, NodeType, OrderGroup, Quantum};
use ulid::Ulid;

/// Mixyard daemon control CLI
#[derive(Parser, Debug)]
#[command(about, version, author)]
#[command(arg_required_else_help = true)]
pub struct Cli {
    /// Display status after command.
    #[arg(long)]
    pub status: bool,

    /// Use HTTP Instead of IPC. Specify base path as the param (defaults to http://127.0.0.1:6498)
    #[arg(long, num_args=0..=1, default_missing_value="http://127.0.0.1:6498")]
    pub use_http: Option<String>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum Commands {
    /// Node-related commands (by node ID or for creation)
    Node {
        #[command(subcommand)]
        command: NodeCommands,
    },
    Filter {
        id: Ulid,
        #[command(subcommand)]
        command: FilterCommands,
    },
    /// Mix matrix commands: mixes and the sends from sources into them
    Mix {
        #[command(subcommand)]
        command: MixCommands,
    },
    /// Application-related commands
    App {
        #[command(subcommand)]
        command: AppCommands,
    },
    /// Microphone consent: whether Mixyard may capture from a real input, until the audio
    /// engine restarts
    Consent {
        #[command(subcommand)]
        command: ConsentCommands,
    },
    /// Let Mixyard play into a real output, until the audio engine restarts
    Arm {
        /// The output's PipeWire node id or node.name
        device: String,
    },
    /// Stop Mixyard playing into a real output
    Disarm {
        /// The output's PipeWire node id or node.name
        device: String,
    },
    /// Daemon/Device-related commands
    Daemon {
        #[command(subcommand)]
        command: DaemonCommands,
    },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum NodeCommands {
    /// Create a new node
    Create {
        #[arg(value_enum)]
        node_type: NodeType,
        name: String,
    },
    /// Operate on an existing node by ID
    Edit {
        name: String,
        #[command(subcommand)]
        command: NodeIdCommands,
    },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum NodeIdCommands {
    Rename {
        name: String,
    },
    SetColour {
        colour: Colour,
    },
    Remove,
    /// Set a target's output volume, or a virtual source's input trim
    SetVolume {
        /// Volume as a percentage (0-100)
        #[arg(value_parser = percent_value)]
        volume: u8,
    },
    /// Choose the mix a target plays (mix name or ID)
    SetTargetMix {
        mix: String,
    },
    AddSourceMuteTarget {
        #[arg(value_enum)]
        target: MuteTarget,
    },
    DelSourceMuteTarget {
        #[arg(value_enum)]
        target: MuteTarget,
    },
    /// Make a mute button silence this source in a mix (mix name or ID)
    AddMuteTargetMix {
        #[arg(value_enum)]
        target: MuteTarget,
        mix: String,
    },
    /// Stop a mute button from silencing this source in a mix (mix name or ID)
    DelMuteTargetMix {
        #[arg(value_enum)]
        target: MuteTarget,
        mix: String,
    },
    ClearMuteTargetNodes {
        #[arg(value_enum)]
        target: MuteTarget,
    },
    SetTargetMuteState {
        #[arg(value_enum)]
        state: MuteState,
    },
    AttachPhysicalNode {
        device: u32,
    },
    RemovePhysicalNode {
        index: usize,
    },
    SetOrderGroup {
        #[arg(value_enum)]
        group: OrderGroup,
    },
    SetOrder {
        order: u8,
    },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum FilterCommands {
    Set { symbol: String, value: String },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum MixCommands {
    /// Create an empty mix; prints its ID
    Create { name: String },
    /// Rename a mix (mix name or ID)
    Rename { mix: String, name: String },
    /// Delete a mix, with its sends into and from other mixes; refused while a target plays it
    Delete { mix: String },
    /// Send a source into a mix
    AddSend {
        source: String,
        mix: String,
        /// Send gain in dB (-90 to +12)
        #[arg(default_value_t = 0.0, allow_negative_numbers = true)]
        gain_db: f32,
    },
    /// Remove a source's send from a mix (the mix no longer contains the source)
    RemoveSend { source: String, mix: String },
    /// Set a send's gain in dB (-90 to +12)
    SetSendGain {
        source: String,
        mix: String,
        #[arg(allow_negative_numbers = true)]
        gain_db: f32,
    },
    /// Mute or unmute a send
    SetSendMute {
        source: String,
        mix: String,
        #[arg(value_parser, action = ArgAction::Set)]
        muted: bool,
    },
    /// Send a whole mix into another mix; refused if a mix would feed itself
    AddMixSend {
        from: String,
        into: String,
        /// Send gain in dB (-90 to +12)
        #[arg(default_value_t = 0.0, allow_negative_numbers = true)]
        gain_db: f32,
    },
    /// Take a mix out of another mix
    RemoveMixSend { from: String, into: String },
    /// Set the level of a mix in another mix in dB (-90 to +12)
    SetMixSendGain {
        from: String,
        into: String,
        #[arg(allow_negative_numbers = true)]
        gain_db: f32,
    },
    /// Mute or unmute a mix in another mix
    SetMixSendMute {
        from: String,
        into: String,
        #[arg(value_parser, action = ArgAction::Set)]
        muted: bool,
    },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum AppCommands {
    SetRoute {
        device_type: DeviceType,
        process: String,
        name: String,
        target: String,
    },
    ClearRoute {
        device_type: DeviceType,
        process: String,
        name: String,
    },
    SetTransientRoute {
        process_id: u32,
        target: String,
    },
    ClearTransientRoute {
        process_id: u32,
    },
    SetVolume {
        process_id: u32,
        /// Volume as a percentage (0-100)
        #[arg(value_parser = percent_value)]
        volume: u8,
    },
    SetMute {
        process_id: u32,

        #[arg(value_parser, action = ArgAction::Set)]
        muted: bool,
    },
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum DaemonCommands {
    SetAutoStart {
        #[arg(value_parser, action = ArgAction::Set)]
        enabled: bool,
    },
    SetAudioQuantum {
        #[arg(value_enum)]
        quantum: Quantum,
    },
    ClearAudioQuantum,
    OpenInterface,
    ResetAudio,
}

// Example argument validation function (if needed)
pub fn percent_value(s: &str) -> Result<u8, String> {
    let value = s
        .parse::<u8>()
        .map_err(|_| "Value must be between 0 and 100".to_string())?;
    if value > 100 {
        return Err("Value must be lower than 100".to_string());
    }
    Ok(value)
}

#[derive(Subcommand, Debug)]
#[command(arg_required_else_help = true)]
pub enum ConsentCommands {
    /// Allow Mixyard to capture from this input
    Grant {
        /// The input's PipeWire node id or node.name
        device: String,
    },
    /// Stop capturing from this input
    Revoke {
        /// The input's PipeWire node id or node.name
        device: String,
    },
}
