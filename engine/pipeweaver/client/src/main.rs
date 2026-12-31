mod cli;

use anyhow::{Result, anyhow, bail};
use clap::Parser;
use pipeweaver_ipc::client::Client;
use pipeweaver_ipc::clients::ipc::IPCClient;
use pipeweaver_ipc::clients::web::WebClient;
use pipeweaver_ipc::commands::{
    APICommand, DaemonCommand, DaemonRequest, DaemonResponse, DaemonStatus, PWCommandResponse,
};
use pipeweaver_profile::Profile;
use pipeweaver_shared::{AppDefinition, DeviceType, FilterProperty, FilterValue};
use std::collections::HashMap;
use std::path::PathBuf;
use ulid::Ulid;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = cli::Cli::parse();

    // Attempt an IPC connection
    let mut client: Box<dyn Client> = if let Some(url) = cli.use_http {
        Box::new(WebClient::new(format!("{url}/api/command")))
    } else {
        let path = get_socket_path()?;
        Box::new(IPCClient::connect(path).await?)
    };

    // Poll the Status. Mixyard: a revoke or a disarm does not wait for a command before it.
    let status = match cli.command.as_ref().and_then(taken_from) {
        Some((kind, device)) => match client.send(&DaemonRequest::GetLastStatus).await {
            Ok(DaemonResponse::Status(status)) if find_device(&status, kind, device).is_ok() => {
                status
            }
            _ => client.get_status().await?,
        },
        None => client.get_status().await?,
    };

    let msg = cli.command.map(|command| match command {
        cli::Commands::Node { command } => handle_node_command(&status, command),
        cli::Commands::Filter { id, command } => handle_filter_command(&status, id, command),
        cli::Commands::App { command } => handle_app_command(&status, command),
        cli::Commands::Mix { command } => handle_mix_command(&status, command),
        cli::Commands::Consent { command } => match command {
            cli::ConsentCommands::Grant { device } => {
                let (id, listing) = find_device(&status, DeviceType::Source, &device)?;
                Ok(DaemonRequest::Pipewire(APICommand::SetMicConsent(
                    id, listing, true,
                )))
            }
            cli::ConsentCommands::Revoke { device } => {
                withdraw(&status, DeviceType::Source, &device)
            }
        },
        cli::Commands::Arm { device } => {
            let (id, listing) = find_device(&status, DeviceType::Target, &device)?;
            Ok(DaemonRequest::Pipewire(APICommand::SetOutputArmed(
                id, listing, true,
            )))
        }
        cli::Commands::Disarm { device } => withdraw(&status, DeviceType::Target, &device),
        cli::Commands::Daemon { command } => handle_daemon_command(&status, command),
    });

    if let Some(msg) = msg {
        let msg = msg?;
        let response = client.send(&msg).await?;
        if let (DaemonRequest::Pipewire(cmd), DaemonResponse::Pipewire(PWCommandResponse::Ok)) =
            (&msg, &response)
        {
            for note in connection_notes(&status.audio.profile, cmd) {
                println!("{note}");
            }
        }
        match response {
            DaemonResponse::Ok => {}
            DaemonResponse::Err(e) => {
                bail!("A General Error Occurred: {}", e);
            }
            DaemonResponse::Pipewire(e) => match e {
                PWCommandResponse::Ok => {}
                PWCommandResponse::Id(e) => {
                    println!("Received: {}", e);
                }
                PWCommandResponse::EffectLevels(levels) => {
                    println!("{}", serde_json::to_string_pretty(&levels)?);
                }
                PWCommandResponse::Resumed(devices) => {
                    println!("{}", serde_json::to_string_pretty(&devices)?);
                }
                PWCommandResponse::Err(e) => bail!("{}", e),
            },
            _ => bail!("Unexpected Response"),
        }
    }

    if cli.status {
        // Ok, convert this object to json for outputs
        let out = serde_json::to_string_pretty(&status)?;
        println!("{}", out);
    }

    Ok(())
}

fn handle_node_command(status: &DaemonStatus, cmd: cli::NodeCommands) -> Result<DaemonRequest> {
    use cli::NodeCommands::*;
    use cli::NodeIdCommands as IdCmd;
    let api_cmd = match cmd {
        Create { node_type, name } => APICommand::CreateNode(node_type, name),
        Edit {
            name: src_name,
            command,
        } => {
            let id = get_node_id_by_name(status, &src_name)?;
            match command {
                IdCmd::Rename { name } => APICommand::RenameNode(id, name),
                IdCmd::SetColour { colour } => APICommand::SetNodeColour(id, colour),
                IdCmd::Remove => APICommand::RemoveNode(id),
                IdCmd::SetVolume { volume } => {
                    if is_source(status, id) {
                        APICommand::SetSourceVolume(id, volume)
                    } else {
                        APICommand::SetTargetVolume(id, volume)
                    }
                }
                IdCmd::SetTargetMix { mix } => {
                    APICommand::SetTargetMix(id, get_mix_id(status, &mix)?)
                }
                IdCmd::AddSourceMuteTarget { target } => {
                    APICommand::AddSourceMuteTarget(id, target)
                }
                IdCmd::DelSourceMuteTarget { target } => {
                    APICommand::DelSourceMuteTarget(id, target)
                }
                IdCmd::AddMuteTargetMix { target, mix } => {
                    APICommand::AddMuteTargetMix(id, target, get_mix_id(status, &mix)?)
                }
                IdCmd::DelMuteTargetMix { target, mix } => {
                    APICommand::DelMuteTargetMix(id, target, get_mix_id(status, &mix)?)
                }
                IdCmd::ClearMuteTargetNodes { target } => {
                    APICommand::ClearMuteTargetNodes(id, target)
                }
                IdCmd::SetTargetMuteState { state } => APICommand::SetTargetMuteState(id, state),
                IdCmd::AttachPhysicalNode { device } => APICommand::AttachPhysicalNode(id, device),
                IdCmd::RemovePhysicalNode { index } => APICommand::RemovePhysicalNode(id, index),
                IdCmd::SetOrderGroup { group } => APICommand::SetOrderGroup(id, group),
                IdCmd::SetOrder { order } => APICommand::SetOrder(id, order),
            }
        }
    };
    Ok(DaemonRequest::Pipewire(api_cmd))
}

fn handle_filter_command(
    status: &DaemonStatus,
    id: Ulid,
    cmd: cli::FilterCommands,
) -> Result<DaemonRequest> {
    use cli::FilterCommands::*;

    let api_cmd = match cmd {
        Set { symbol, value } => {
            // Ok, this is kinda complicated, so we need to find stuff.
            let Some(config) = status.audio.filter_config.get(&id) else {
                bail!("Filter not Found");
            };

            let find = |p: &&FilterProperty| p.symbol == symbol;
            let Some(prop) = config.parameters.iter().find(find) else {
                bail!("Symbol not found");
            };

            let value = match prop.value {
                FilterValue::Int32(_) => FilterValue::Int32(value.parse()?),
                FilterValue::Float32(_) => FilterValue::Float32(value.parse()?),
                FilterValue::UInt8(_) => FilterValue::UInt8(value.parse()?),
                FilterValue::UInt32(_) => FilterValue::UInt32(value.parse()?),
                FilterValue::String(_) => FilterValue::String(value.to_string()),
                FilterValue::Bool(_) => FilterValue::Bool(value.parse()?),
                FilterValue::Enum(_, _) => {
                    // We need to find the enum value that matches the label
                    let Some(enum_def) = &prop.enum_def else {
                        bail!("No enum definition found for property");
                    };

                    let key = enum_def
                        .iter()
                        .find_map(|(id, label)| if label == &value { Some(id) } else { None });

                    let Some(value) = key else {
                        bail!("No enum value found for label");
                    };

                    // Enums are represented as Int32s
                    FilterValue::Int32(*value as i32)
                }
            };
            APICommand::SetFilterValue(id, prop.id, value)
        }
    };
    Ok(DaemonRequest::Pipewire(api_cmd))
}

fn handle_app_command(status: &DaemonStatus, cmd: cli::AppCommands) -> Result<DaemonRequest> {
    use cli::AppCommands::*;
    let api_cmd = match cmd {
        SetRoute {
            device_type,
            process,
            name,
            target,
        } => {
            let target = get_node_id_by_name(status, &target)?;
            let definition = AppDefinition {
                device_type,
                process,
                name,
            };

            APICommand::SetApplicationRoute(definition, target)
        }
        ClearRoute {
            device_type,
            process,
            name,
        } => {
            let definition = AppDefinition {
                device_type,
                process,
                name,
            };

            APICommand::ClearApplicationRoute(definition)
        }
        SetTransientRoute { process_id, target } => {
            let target = get_node_id_by_name(status, &target)?;
            APICommand::SetTransientApplicationRoute(process_id, target)
        }
        ClearTransientRoute { process_id } => {
            APICommand::ClearTransientApplicationRoute(process_id)
        }
        SetVolume { process_id, volume } => APICommand::SetApplicationVolume(process_id, volume),
        SetMute { process_id, muted } => APICommand::SetApplicationMute(process_id, muted),
    };
    Ok(DaemonRequest::Pipewire(api_cmd))
}

fn handle_mix_command(status: &DaemonStatus, cmd: cli::MixCommands) -> Result<DaemonRequest> {
    use cli::MixCommands::*;
    let node = |name: &str| get_node_id_by_name(status, name);
    let mix = |name: &str| get_mix_id(status, name);
    let api_cmd = match cmd {
        Create { name } => APICommand::CreateMix(name),
        Rename { mix: m, name } => APICommand::RenameMix(mix(&m)?, name),
        Delete { mix: m } => APICommand::DeleteMix(mix(&m)?),
        AddSend {
            source,
            mix: m,
            gain_db,
        } => APICommand::AddSend(node(&source)?, mix(&m)?, gain_db),
        RemoveSend { source, mix: m } => APICommand::RemoveSend(node(&source)?, mix(&m)?),
        SetSendGain {
            source,
            mix: m,
            gain_db,
        } => APICommand::SetSendGain(node(&source)?, mix(&m)?, gain_db),
        SetSendMute {
            source,
            mix: m,
            muted,
        } => APICommand::SetSendMute(node(&source)?, mix(&m)?, muted),
        AddMixSend {
            from,
            into,
            gain_db,
        } => APICommand::AddSubmixSend(mix(&from)?, mix(&into)?, gain_db),
        RemoveMixSend { from, into } => APICommand::RemoveSubmixSend(mix(&from)?, mix(&into)?),
        SetMixSendGain {
            from,
            into,
            gain_db,
        } => APICommand::SetSubmixSendGain(mix(&from)?, mix(&into)?, gain_db),
        SetMixSendMute { from, into, muted } => {
            APICommand::SetSubmixSendMute(mix(&from)?, mix(&into)?, muted)
        }
    };
    Ok(DaemonRequest::Pipewire(api_cmd))
}

/// What a new send does beyond the obvious: the sources that get into other mixes with it, and
/// those that now get into a mix in several ways.
fn connection_notes(before: &Profile, cmd: &APICommand) -> Vec<String> {
    let mut after = before.clone();
    // A source's own send into its mix goes without saying.
    let (added, obvious) = match *cmd {
        APICommand::AddSend(source, mix, db) => (after.add_send(source, mix, db), Some(mix)),
        APICommand::AddSubmixSend(from, into, db) => (after.add_submix_send(from, into, db), None),
        _ => return vec![],
    };
    if added.is_err() {
        return vec![];
    }
    let devices = &before.devices.sources;
    let names: HashMap<Ulid, &str> = (devices.physical_devices.iter().map(|d| &d.description))
        .chain(devices.virtual_devices.iter().map(|d| &d.description))
        .map(|d| (d.id, d.name.as_str()))
        .collect();
    let (old, new) = (before.ways(), after.ways());
    let mut notes = vec![];
    for mix in &before.mixes {
        let gained = |several: bool| {
            let pairs = new.iter().filter(|((_, m), _)| *m == mix.id);
            let gained: Vec<&str> = pairs
                .filter(|(pair, ways)| {
                    old.get(pair).unwrap_or(&0) < ways && (**ways > 1) == several
                })
                .map(|((source, _), _)| names.get(source).copied().unwrap_or("?"))
                .collect();
            gained.join(", ")
        };
        let (first, again) = (gained(false), gained(true));
        if obvious != Some(mix.id) && !first.is_empty() {
            notes.push(format!("{} now also has: {first}", mix.name));
        }
        if !again.is_empty() {
            notes.push(format!(
                "In {} in more than one way, which adds up and is louder: {again}",
                mix.name
            ));
        }
    }
    notes
}

fn handle_daemon_command(_: &DaemonStatus, cmd: cli::DaemonCommands) -> Result<DaemonRequest> {
    use cli::DaemonCommands::*;
    let daemon_cmd = match cmd {
        SetAutoStart { enabled } => DaemonCommand::SetAutoStart(enabled),
        SetAudioQuantum { quantum } => DaemonCommand::SetAudioQuantum(Some(quantum)),
        ClearAudioQuantum => DaemonCommand::SetAudioQuantum(None),
        OpenInterface => DaemonCommand::OpenInterface,
        ResetAudio => DaemonCommand::ResetAudio,
    };
    Ok(DaemonRequest::Daemon(daemon_cmd))
}

pub fn get_socket_path() -> Result<PathBuf> {
    pipeweaver_ipc::socket_path::socket_path()
}

fn get_node_id_by_name(status: &DaemonStatus, name: &str) -> Result<Ulid> {
    for device in &status.audio.profile.devices.sources.physical_devices {
        if device.description.name == name {
            return Ok(device.description.id);
        }
    }
    for device in &status.audio.profile.devices.sources.virtual_devices {
        if device.description.name == name {
            return Ok(device.description.id);
        }
    }
    for device in &status.audio.profile.devices.targets.physical_devices {
        if device.description.name == name {
            return Ok(device.description.id);
        }
    }
    for device in &status.audio.profile.devices.targets.virtual_devices {
        if device.description.name == name {
            return Ok(device.description.id);
        }
    }

    // This name wasn't found, so return none
    bail!("Node name {} not Found", name);
}

/// The device a command revokes or disarms.
fn taken_from(command: &cli::Commands) -> Option<(DeviceType, &str)> {
    match command {
        cli::Commands::Consent {
            command: cli::ConsentCommands::Revoke { device },
        } => Some((DeviceType::Source, device)),
        cli::Commands::Disarm { device } => Some((DeviceType::Target, device)),
        _ => None,
    }
}

/// Revoke or disarm a device the daemon lists. By its name, which stays its own when it goes away
/// meanwhile.
fn withdraw(status: &DaemonStatus, kind: DeviceType, device: &str) -> Result<DaemonRequest> {
    let (id, listing) = find_device(status, kind, device)?;
    let mut devices = status.audio.devices[kind].iter();
    let name = devices
        .find(|d| d.id == listing)
        .and_then(|d| d.name.clone())
        .ok_or_else(|| anyhow!("Device {id} has no name, so it is never used"))?;
    Ok(DaemonRequest::Pipewire(APICommand::WithdrawDevice(
        kind, name,
    )))
}

/// A real device the daemon lists, by PipeWire node id or node.name: its node id and the id
/// of its listing, as a grant names it.
fn find_device(status: &DaemonStatus, kind: DeviceType, device: &str) -> Result<(u32, Ulid)> {
    let devices = &status.audio.devices[kind];
    let found = match device.parse::<u32>() {
        Ok(id) => devices.iter().find(|d| d.node_id == id),
        Err(_) => devices.iter().find(|d| d.name.as_deref() == Some(device)),
    };
    match found {
        Some(d) => Ok((d.node_id, d.id)),
        None => bail!("No {:?} device {} found", kind, device),
    }
}

fn is_source(status: &DaemonStatus, id: Ulid) -> bool {
    let sources = &status.audio.profile.devices.sources;
    sources
        .physical_devices
        .iter()
        .any(|d| d.description.id == id)
        || sources
            .virtual_devices
            .iter()
            .any(|d| d.description.id == id)
}

/// Finds a mix by its ID, or else by name (the daemon refuses names that
/// read as an ID, so the two cannot be confused).
fn get_mix_id(status: &DaemonStatus, name: &str) -> Result<Ulid> {
    let mixes = &status.audio.profile.mixes;
    if let Ok(id) = name.parse::<Ulid>()
        && mixes.iter().any(|m| m.id == id)
    {
        return Ok(id);
    }
    if let Some(mix) = mixes.iter().find(|m| m.name == name) {
        return Ok(mix.id);
    }
    bail!("Mix {} not Found", name);
}
