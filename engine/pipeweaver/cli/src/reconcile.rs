//! What it takes to bring the running engine to the desired state: the daemon
//! commands, in order, and what no command can fix (a device that is not
//! there). Pure: it reads a daemon status and returns steps.
//!
//! The engine's objects are matched to the desired ones by name. Everything
//! routing-related that the desired state does not name is removed: strips,
//! mixes, sends (also those from mix to mix, which a Mixyard profile cannot
//! name) and attached devices. Filters, colours, order, mute buttons,
//! input trim and application assignments are not part of a Mixyard profile
//! and are left as they are.
//!
//! One pass cannot do everything: a strip or mix created in this pass has no
//! id yet, so its sends, mix choice, volume and devices come in the next pass,
//! and a new target's own mix (the daemon makes one per new target) is deleted
//! once the target plays its desired mix. Mixes are created only while the
//! engine has room for them. [`plan`] returns an empty list once the engine
//! holds the desired state.
//!
//! Nothing is heard that the desired state does not route, also between
//! steps (in the engine's own graph): an output that waits for its own mix is
//! muted; devices that go change first; sends that get quieter or go and
//! outputs that get quieter change before an output moves to a mix; new
//! devices, sends that get louder and outputs that get louder change after
//! it. What cannot happen yet (no room for a mix, say) is listed as waiting,
//! so an empty plan with nothing waiting means the engine holds the desired
//! state.

use crate::mapping::{Desired, DesiredSend};
use pipeweaver_ipc::commands::{APICommand, DaemonStatus};
use pipeweaver_profile::{MAX_MIXES, MIN_SEND_DB, PhysicalDeviceDescriptor};
use pipeweaver_shared::{DeviceType, MuteState, NodeType};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use ulid::Ulid;

/// Send levels closer than this are the same (the UI's slider resolution is coarser).
pub const SEND_DB_TOLERANCE: f32 = 0.001;

/// One daemon command and what it does, in Mixyard's names.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub action: &'static str,
    pub subject: String,
    pub detail: String,
    #[serde(skip)]
    pub command: APICommand,
}

/// Something the engine cannot be brought to by a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocked {
    pub reason: &'static str,
    pub strip: String,
    pub device: String,
}

/// Something that differs but waits for an earlier step: no room for a mix or an
/// output yet, or an output whose mix does not exist yet. Or for an engine restart: a source
/// that lost its link into the mixes (`source-not-connected`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub reason: &'static str,
    pub subject: String,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub blocked: Vec<Blocked>,
    pub waiting: Vec<Waiting>,
}

/// A strip in the daemon's profile.
#[derive(Debug, Clone)]
pub struct Strip {
    pub id: Ulid,
    pub name: String,
    pub kind: NodeType,
    pub attached: Vec<PhysicalDeviceDescriptor>,
    /// Targets only.
    pub mix: Option<Ulid>,
    pub volume: u8,
    pub muted: bool,
}

/// The daemon's strips, sources first, each list physical first.
pub fn strips(status: &DaemonStatus) -> Vec<Strip> {
    let devices = &status.audio.profile.devices;
    let mut out = Vec::new();
    for d in &devices.sources.physical_devices {
        out.push(Strip {
            id: d.description.id,
            name: d.description.name.clone(),
            kind: NodeType::PhysicalSource,
            attached: d.attached_devices.clone(),
            mix: None,
            volume: 100,
            muted: false,
        });
    }
    for d in &devices.sources.virtual_devices {
        out.push(Strip {
            id: d.description.id,
            name: d.description.name.clone(),
            kind: NodeType::VirtualSource,
            attached: vec![],
            mix: None,
            volume: d.volume,
            muted: false,
        });
    }
    for d in &devices.targets.physical_devices {
        out.push(Strip {
            id: d.description.id,
            name: d.description.name.clone(),
            kind: NodeType::PhysicalTarget,
            attached: d.attached_devices.clone(),
            mix: Some(d.mix),
            volume: d.volume,
            muted: d.mute_state == MuteState::Muted,
        });
    }
    for d in &devices.targets.virtual_devices {
        out.push(Strip {
            id: d.description.id,
            name: d.description.name.clone(),
            kind: NodeType::VirtualTarget,
            attached: d.attached_devices.clone(),
            mix: Some(d.mix),
            volume: d.volume,
            muted: d.mute_state == MuteState::Muted,
        });
    }
    out
}

fn is_target(kind: NodeType) -> bool {
    matches!(kind, NodeType::PhysicalTarget | NodeType::VirtualTarget)
}

fn kind_name(kind: NodeType) -> &'static str {
    match kind {
        NodeType::PhysicalSource => "physical source",
        NodeType::VirtualSource => "virtual source",
        NodeType::PhysicalTarget => "physical output",
        NodeType::VirtualTarget => "virtual input",
    }
}

fn step(
    action: &'static str,
    subject: impl Into<String>,
    detail: String,
    command: APICommand,
) -> Step {
    Step {
        action,
        subject: subject.into(),
        detail,
        command,
    }
}

/// The desired strips: name, kind and device.
fn desired_strips(desired: &Desired) -> Vec<(String, NodeType, Option<String>)> {
    let sources = desired.sources.iter().map(|s| {
        let kind = if s.device.is_some() {
            NodeType::PhysicalSource
        } else {
            NodeType::VirtualSource
        };
        (s.name.clone(), kind, s.device.clone())
    });
    let targets = desired.targets.iter().map(|t| {
        let kind = if t.device.is_some() {
            NodeType::PhysicalTarget
        } else {
            NodeType::VirtualTarget
        };
        (t.name.clone(), kind, t.device.clone())
    });
    sources.chain(targets).collect()
}

pub fn plan(desired: &Desired, status: &DaemonStatus) -> Plan {
    let profile = &status.audio.profile;
    let existing = strips(status);
    let wanted = desired_strips(desired);
    let wanted_kind: BTreeMap<&str, NodeType> =
        wanted.iter().map(|(n, k, _)| (n.as_str(), *k)).collect();
    let mut out = Plan::default();

    // 1. Strips that are not wanted, or wanted as another kind, go first.
    let mut kept: BTreeMap<&str, &Strip> = BTreeMap::new();
    for strip in &existing {
        match wanted_kind.get(strip.name.as_str()) {
            // The daemon's profile can hold two strips of one name: the first is kept.
            Some(&kind) if kind == strip.kind && kept.contains_key(strip.name.as_str()) => {
                out.steps.push(step(
                    "remove-strip",
                    &strip.name,
                    format!("a second {} of that name", kind_name(strip.kind)),
                    APICommand::RemoveNode(strip.id),
                ))
            }
            Some(&kind) if kind == strip.kind => {
                kept.insert(&strip.name, strip);
            }
            Some(&kind) => out.steps.push(step(
                "remove-strip",
                &strip.name,
                format!(
                    "is a {}, the profile wants a {}",
                    kind_name(strip.kind),
                    kind_name(kind)
                ),
                APICommand::RemoveNode(strip.id),
            )),
            None => out.steps.push(step(
                "remove-strip",
                &strip.name,
                format!("{} not in the profile", kind_name(strip.kind)),
                APICommand::RemoveNode(strip.id),
            )),
        }
    }

    // One mix per name: the first, if the daemon's profile holds two of one name. The
    // others are extra and go like any mix the profile does not name.
    let mut mix_id: BTreeMap<&str, Ulid> = BTreeMap::new();
    for m in &profile.mixes {
        mix_id.entry(m.name.as_str()).or_insert(m.id);
    }
    let mix_name: BTreeMap<Ulid, &str> = profile
        .mixes
        .iter()
        .map(|m| (m.id, m.name.as_str()))
        .collect();
    let wanted_mixes: BTreeSet<&str> = desired.mixes.iter().map(String::as_str).collect();
    let is_extra = |mix: Ulid| {
        mix_name
            .get(&mix)
            .is_some_and(|name| !wanted_mixes.contains(name) || mix_id.get(name) != Some(&mix))
    };

    // Mixes cost slots (the engine holds MAX_MIXES), and the daemon gives every new
    // target a mix of its own. Unplayed extra mixes go first; what does not fit waits
    // for a later pass.
    let plays_now: BTreeSet<Ulid> = kept.values().filter_map(|s| s.mix).collect();
    let delete_first: Vec<&pipeweaver_profile::Mix> = profile
        .mixes
        .iter()
        .filter(|m| is_extra(m.id) && !plays_now.contains(&m.id))
        .collect();
    let mut free = MAX_MIXES.saturating_sub(profile.mixes.len() - delete_first.len());
    let mut create_mixes = Vec::new();
    for name in &desired.mixes {
        if mix_id.contains_key(name.as_str()) {
            continue;
        }
        if free > 0 {
            create_mixes.push(name);
            free -= 1;
        } else {
            out.waiting.push(Waiting {
                reason: "no-room-for-mix",
                subject: name.clone(),
            });
        }
    }
    let mut create_strips = Vec::new();
    for (name, kind, _) in &wanted {
        if kept.contains_key(name.as_str()) {
            continue;
        }
        if is_target(*kind) {
            if free == 0 {
                out.waiting.push(Waiting {
                    reason: "no-room-for-output",
                    subject: name.clone(),
                });
                continue;
            }
            free -= 1;
        }
        create_strips.push((name, *kind));
    }

    // The mix each kept target plays after this pass: its desired mix once that exists.
    // One left on an extra mix while its own does not exist yet moves to a parking mix,
    // so the extra one can go: a wanted mix, or, when the engine is full and none
    // exists yet, one extra mix that all of them share. A target that cannot reach
    // its own mix in this pass is muted, so it never carries a mix meant for others.
    let full = !out.waiting.is_empty();
    for strip in kept.values() {
        if !is_target(strip.kind) && status.audio.unwired.contains(&strip.id) {
            out.waiting.push(Waiting {
                reason: "source-not-connected",
                subject: strip.name.clone(),
            });
        }
    }
    let parking = desired
        .mixes
        .iter()
        .find_map(|name| mix_id.get(name.as_str()).copied())
        .or_else(|| {
            desired
                .targets
                .iter()
                .filter_map(|t| kept.get(t.name.as_str())?.mix)
                .find(|&mix| full && is_extra(mix))
        });
    struct TargetPlan<'a> {
        name: &'a str,
        strip: &'a Strip,
        after: Ulid,
        on_own_mix: bool,
        volume: u8,
        muted: bool,
    }
    let mut targets = Vec::new();
    for t in &desired.targets {
        let Some(strip) = kept.get(t.name.as_str()).copied() else {
            continue;
        };
        let current = strip.mix.expect("targets play a mix");
        let (after, on_own_mix) = match mix_id.get(t.mix.as_str()) {
            Some(&own) => (own, true),
            None => match parking {
                Some(park) if is_extra(current) => (park, false),
                _ => (current, false),
            },
        };
        if !on_own_mix {
            out.waiting.push(Waiting {
                reason: "own-mix-missing",
                subject: t.name.clone(),
            });
        }
        targets.push(TargetPlan {
            name: &t.name,
            strip,
            after,
            on_own_mix,
            volume: t.volume,
            muted: t.muted || !on_own_mix,
        });
    }
    let plays_after: BTreeSet<Ulid> = targets.iter().map(|t| t.after).collect();
    let delete_last: Vec<&pipeweaver_profile::Mix> = profile
        .mixes
        .iter()
        .filter(|m| is_extra(m.id) && plays_now.contains(&m.id) && !plays_after.contains(&m.id))
        .collect();
    let deleted: BTreeSet<Ulid> = delete_first
        .iter()
        .chain(delete_last.iter())
        .map(|m| m.id)
        .collect();
    let mute_step = |name: &str, id: Ulid, muted: bool| {
        step(
            if muted {
                "mute-output"
            } else {
                "unmute-output"
            },
            name,
            String::new(),
            APICommand::SetTargetMuteState(
                id,
                if muted {
                    MuteState::Muted
                } else {
                    MuteState::Unmuted
                },
            ),
        )
    };

    // 2. Mixes nobody plays.
    for mix in &delete_first {
        out.steps.push(step(
            "delete-mix",
            &mix.name,
            "not in the profile".into(),
            APICommand::DeleteMix(mix.id),
        ));
    }

    // 3. Missing mixes and strips, as many as fit.
    for name in create_mixes {
        out.steps.push(step(
            "create-mix",
            name,
            String::new(),
            APICommand::CreateMix(name.clone()),
        ));
    }
    for (name, kind) in create_strips {
        out.steps.push(step(
            "create-strip",
            name,
            kind_name(kind).into(),
            APICommand::CreateNode(kind, name.clone()),
        ));
    }

    // 4. Devices of kept strips: what goes, first, so muting and volume changes below
    // never reach a device on its way out (a strip that syncs with its devices sets
    // their system volume); what comes, once outputs and sends are where they belong
    // (step 8), so a new device is never heard through routing that is about to go.
    let mut attach = Vec::new();
    for (name, kind, device) in &wanted {
        let Some(strip) = kept.get(name.as_str()) else {
            continue;
        };
        if matches!(kind, NodeType::VirtualSource) {
            continue;
        }
        // A single attachment of the wanted device stays and every other one goes. The
        // daemon unlinks a device when any of its attachments goes, so duplicates of the
        // wanted device all go and it is attached again.
        let matching: Vec<usize> = device
            .as_ref()
            .map(|d| {
                strip
                    .attached
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.name.as_deref() == Some(d.as_str()))
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        let keep_index = match matching.as_slice() {
            [only] => Some(*only),
            _ => None,
        };
        for (index, attached) in strip.attached.iter().enumerate().rev() {
            if Some(index) != keep_index {
                out.steps.push(step(
                    "detach-device",
                    name,
                    attached.name.clone().unwrap_or_else(|| "(unnamed)".into()),
                    APICommand::RemovePhysicalNode(strip.id, index),
                ));
            }
        }
        // A device from before the start that would come back to this strip, by itself or with
        // `mixyard resume`.
        for known in &status.audio.known_devices {
            let attached = |a: &PhysicalDeviceDescriptor| a.name.as_ref() == Some(&known.name);
            if known.strips.contains(&strip.id)
                && device.as_ref() != Some(&known.name)
                && !strip.attached.iter().any(attached)
            {
                out.steps.push(step(
                    "forget-device",
                    name,
                    known.name.clone(),
                    APICommand::ForgetDevice(known.direction, known.name.clone(), strip.id),
                ));
            }
        }
        if let (Some(device), None) = (device, keep_index) {
            let side = if is_target(*kind) {
                DeviceType::Target
            } else {
                DeviceType::Source
            };
            let mut named = status.audio.devices[side]
                .iter()
                .filter(|d| d.name.as_deref() == Some(device.as_str()));
            match named.next() {
                // The daemon does not attach a device whose name another one has too.
                Some(_) if named.next().is_some() => out.blocked.push(Blocked {
                    reason: "ambiguous-device",
                    strip: name.clone(),
                    device: device.clone(),
                }),
                Some(found) if found.is_usable => attach.push(step(
                    "attach-device",
                    name,
                    device.clone(),
                    APICommand::AttachPhysicalNode(strip.id, found.node_id),
                )),
                Some(_) => out.blocked.push(Blocked {
                    reason: "unusable-device",
                    strip: name.clone(),
                    device: device.clone(),
                }),
                None => out.blocked.push(Blocked {
                    reason: "missing-device",
                    strip: name.clone(),
                    device: device.clone(),
                }),
            }
        }
    }

    // 5. Kept targets that must be silent go silent, and those that get quieter do so,
    // before any output moves.
    for t in &targets {
        if t.muted && !t.strip.muted {
            out.steps.push(mute_step(t.name, t.strip.id, true));
        }
    }
    let volume_step = |t: &TargetPlan| {
        step(
            "set-output-volume",
            t.name,
            format!("{} -> {}", t.strip.volume, t.volume),
            APICommand::SetTargetVolume(t.strip.id, t.volume),
        )
    };
    for t in &targets {
        if t.volume < t.strip.volume {
            out.steps.push(volume_step(t));
        }
    }

    // 6. Sends between kept sources and existing mixes: what gets quieter first (before
    // any output changes mix), what gets louder last.
    let source_id: BTreeMap<&str, Ulid> = kept
        .values()
        .filter(|s| !is_target(s.kind))
        .map(|s| (s.name.as_str(), s.id))
        .collect();
    let source_name: BTreeMap<Ulid, &str> = source_id.iter().map(|(n, id)| (*id, *n)).collect();
    let mut wanted_sends: BTreeMap<(Ulid, Ulid), &DesiredSend> = BTreeMap::new();
    for send in &desired.sends {
        if let (Some(&s), Some(&m)) = (
            source_id.get(send.source.as_str()),
            mix_id.get(send.mix.as_str()),
        ) {
            wanted_sends.insert((s, m), send);
        }
    }
    // A mix that goes into another one: no Mixyard profile says so, and whatever is added to it
    // below would be heard there too. Those of a mix that is gone by now went with it.
    for send in &profile.submix_sends {
        let gone = |id| delete_first.iter().any(|m| m.id == id);
        if gone(send.from) || gone(send.into) {
            continue;
        }
        let name = |id| mix_name.get(&id).copied().unwrap_or("?");
        out.steps.push(step(
            "remove-mix-send",
            format!("{} -> {}", name(send.from), name(send.into)),
            "a profile holds no sends from mix to mix".into(),
            APICommand::RemoveSubmixSend(send.from, send.into),
        ));
    }
    let mut louder = Vec::new();
    for send in &profile.sends {
        let (Some(source), Some(mix)) = (source_name.get(&send.source), mix_name.get(&send.mix))
        else {
            continue; // its strip or mix goes with this pass
        };
        if deleted.contains(&send.mix) {
            continue;
        }
        let subject = format!("{source} -> {mix}");
        match wanted_sends.remove(&(send.source, send.mix)) {
            None => out.steps.push(step(
                "remove-send",
                subject,
                "not in the profile".into(),
                APICommand::RemoveSend(send.source, send.mix),
            )),
            Some(want) => {
                if want.muted && !send.muted {
                    out.steps.push(step(
                        "mute-send",
                        subject.clone(),
                        String::new(),
                        APICommand::SetSendMute(send.source, send.mix, true),
                    ));
                }
                // Silence is exact (the engine plays -90 dB and below as nothing), so
                // the tolerance never hides the step into or out of it.
                let silent = |db: f32| db <= MIN_SEND_DB;
                if (send.gain_db - want.gain_db).abs() > SEND_DB_TOLERANCE
                    || silent(send.gain_db) != silent(want.gain_db)
                {
                    let set = step(
                        "set-send",
                        subject.clone(),
                        format!("{} dB -> {} dB", send.gain_db, want.gain_db),
                        APICommand::SetSendGain(send.source, send.mix, want.gain_db),
                    );
                    if want.gain_db < send.gain_db {
                        out.steps.push(set);
                    } else {
                        louder.push(set);
                    }
                }
                if !want.muted && send.muted {
                    louder.push(step(
                        "unmute-send",
                        subject,
                        String::new(),
                        APICommand::SetSendMute(send.source, send.mix, false),
                    ));
                }
            }
        }
    }
    for ((source, mix), want) in wanted_sends {
        let subject = format!("{} -> {}", want.source, want.mix);
        if want.muted {
            // Added silent and muted first, so a muted send is never heard.
            louder.push(step(
                "add-send",
                subject.clone(),
                format!("muted, {} dB", want.gain_db),
                APICommand::AddSend(source, mix, MIN_SEND_DB),
            ));
            louder.push(step(
                "mute-send",
                subject.clone(),
                String::new(),
                APICommand::SetSendMute(source, mix, true),
            ));
            if want.gain_db > MIN_SEND_DB {
                louder.push(step(
                    "set-send",
                    subject,
                    format!("{} dB", want.gain_db),
                    APICommand::SetSendGain(source, mix, want.gain_db),
                ));
            }
        } else {
            louder.push(step(
                "add-send",
                subject,
                format!("{} dB", want.gain_db),
                APICommand::AddSend(source, mix, want.gain_db),
            ));
        }
    }

    // 7. Outputs move to their mix (silent, or onto what that mix will carry).
    for t in &targets {
        let current = t.strip.mix.expect("targets play a mix");
        // An output cut off from the matrix (see `AudioConfiguration::unwired`) is silent; the
        // daemon links it anew when it is told its mix again.
        let unwired = status.audio.unwired.contains(&t.strip.id);
        if t.after != current || unwired {
            let name_of = |m: Ulid| mix_name.get(&m).copied().unwrap_or("?");
            out.steps.push(step(
                "set-output-mix",
                t.name,
                format!(
                    "{} -> {}{}",
                    name_of(current),
                    name_of(t.after),
                    if t.on_own_mix {
                        ""
                    } else {
                        " (muted until its own mix exists)"
                    }
                ),
                APICommand::SetTargetMix(t.strip.id, t.after),
            ));
        }
    }

    // 8. New devices, louder sends, mixes left behind, then louder volumes and unmutes.
    out.steps.extend(attach);
    out.steps.extend(louder);
    for mix in &delete_last {
        out.steps.push(step(
            "delete-mix",
            &mix.name,
            "not in the profile".into(),
            APICommand::DeleteMix(mix.id),
        ));
    }
    for t in &targets {
        if t.volume > t.strip.volume {
            out.steps.push(volume_step(t));
        }
        if !t.muted && t.strip.muted {
            out.steps.push(mute_step(t.name, t.strip.id, false));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::{DesiredSource, DesiredTarget};
    use pipeweaver_ipc::commands::PhysicalDevice;
    use pipeweaver_profile::{
        DeviceDescription, Mix, MixSend, PhysicalSourceDevice, PhysicalTargetDevice, Profile,
        VirtualSourceDevice, VirtualTargetDevice,
    };

    fn desired() -> Desired {
        Desired {
            revision: 1,
            sources: vec![
                DesiredSource {
                    name: "voice".into(),
                    device: Some("mic.node".into()),
                },
                DesiredSource {
                    name: "music".into(),
                    device: None,
                },
            ],
            mixes: vec!["stream".into()],
            sends: vec![
                DesiredSend {
                    source: "voice".into(),
                    mix: "stream".into(),
                    gain_db: 0.0,
                    muted: false,
                },
                DesiredSend {
                    source: "music".into(),
                    mix: "stream".into(),
                    gain_db: -6.0,
                    muted: true,
                },
            ],
            targets: vec![DesiredTarget {
                name: "stream-in".into(),
                device: None,
                mix: "stream".into(),
                volume: 100,
                muted: false,
            }],
            ..Desired::default()
        }
    }

    fn description(name: &str) -> DeviceDescription {
        DeviceDescription {
            id: Ulid::generate(),
            name: name.into(),
            colour: Default::default(),
        }
    }

    fn mic_device(usable: bool) -> PhysicalDevice {
        PhysicalDevice {
            node_id: 42,
            name: Some("mic.node".into()),
            is_usable: usable,
            ..Default::default()
        }
    }

    /// The engine as `desired()` wants it.
    fn matching() -> DaemonStatus {
        let mut profile = Profile::default();
        let mix = Mix {
            id: Ulid::generate(),
            name: "stream".into(),
        };
        let voice = description("voice");
        let music = description("music");
        profile
            .devices
            .sources
            .physical_devices
            .push(PhysicalSourceDevice {
                description: voice.clone(),
                attached_devices: vec![PhysicalDeviceDescriptor {
                    name: Some("mic.node".into()),
                    description: None,
                }],
                ..Default::default()
            });
        profile
            .devices
            .sources
            .virtual_devices
            .push(VirtualSourceDevice {
                description: music.clone(),
                ..Default::default()
            });
        profile
            .devices
            .targets
            .virtual_devices
            .push(VirtualTargetDevice {
                description: description("stream-in"),
                mix: mix.id,
                ..Default::default()
            });
        profile.sends = vec![
            MixSend {
                source: voice.id,
                mix: mix.id,
                gain_db: 0.0,
                muted: false,
            },
            MixSend {
                source: music.id,
                mix: mix.id,
                gain_db: -6.0,
                muted: true,
            },
        ];
        profile.mixes.push(mix);
        let mut status = DaemonStatus::default();
        status.audio.profile = profile;
        status.audio.devices[DeviceType::Source].push(mic_device(true));
        status
    }

    fn actions(plan: &Plan) -> Vec<(&'static str, &str)> {
        plan.steps
            .iter()
            .map(|s| (s.action, s.subject.as_str()))
            .collect()
    }

    #[test]
    fn apply_forgets_a_device_that_would_come_back_where_the_profile_wants_another() {
        use pipeweaver_ipc::commands::{KnownDeviceState, KnownDeviceStatus};
        let mut status = matching();
        let strip = strips(&status)[0].id;
        let known = |name: &str| KnownDeviceStatus {
            direction: DeviceType::Source,
            name: name.into(),
            description: None,
            strips: vec![strip],
            state: KnownDeviceState::Missing,
            listing: None,
            at_start: true,
            unrecognisable: None,
            built_in: false,
            problem: None,
            by_itself: false,
        };
        status.audio.known_devices = vec![known("mic.node"), known("other.mic")];
        let steps = plan(&desired(), &status).steps;
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(matches!(
            &steps[0].command,
            APICommand::ForgetDevice(DeviceType::Source, name, id)
                if name == "other.mic" && *id == strip
        ));
    }

    #[test]
    fn an_engine_that_holds_the_profile_needs_nothing() {
        let plan = plan(&desired(), &matching());
        assert!(plan.steps.is_empty(), "{:?}", actions(&plan));
        assert!(plan.blocked.is_empty());
    }

    #[test]
    fn an_empty_engine_gets_mixes_and_strips_first() {
        let plan = plan(&desired(), &DaemonStatus::default());
        assert_eq!(
            actions(&plan),
            vec![
                ("create-mix", "stream"),
                ("create-strip", "voice"),
                ("create-strip", "music"),
                ("create-strip", "stream-in"),
            ]
        );
        assert!(matches!(
            plan.steps[1].command,
            APICommand::CreateNode(NodeType::PhysicalSource, _)
        ));
        assert!(matches!(
            plan.steps[3].command,
            APICommand::CreateNode(NodeType::VirtualTarget, _)
        ));
    }

    #[test]
    fn a_changed_send_is_one_step_on_that_send() {
        let mut status = matching();
        status.audio.profile.sends[0].gain_db = -12.0;
        let plan = plan(&desired(), &status);
        assert_eq!(actions(&plan), vec![("set-send", "voice -> stream")]);
        assert!(matches!(
            plan.steps[0].command,
            APICommand::SetSendGain(_, _, db) if db == 0.0
        ));
        // A UI-sized difference below the tolerance is the same level.
        let mut status = matching();
        status.audio.profile.sends[0].gain_db = -0.0001;
        assert!(super::plan(&desired(), &status).steps.is_empty());
    }

    #[test]
    fn a_missing_muted_send_is_added_silent_then_muted_then_set() {
        let mut status = matching();
        status.audio.profile.sends.remove(1);
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("add-send", "music -> stream"),
                ("mute-send", "music -> stream"),
                ("set-send", "music -> stream"),
            ]
        );
        assert!(
            matches!(plan.steps[0].command, APICommand::AddSend(_, _, db) if db == MIN_SEND_DB)
        );
    }

    #[test]
    fn strips_mixes_and_sends_outside_the_profile_are_removed() {
        let mut status = matching();
        let extra = description("System");
        let mix = Mix {
            id: Ulid::generate(),
            name: "Chat Mic".into(),
        };
        let target = description("Chat Mic");
        let profile = &mut status.audio.profile;
        profile
            .devices
            .sources
            .virtual_devices
            .push(VirtualSourceDevice {
                description: extra.clone(),
                ..Default::default()
            });
        profile
            .devices
            .targets
            .virtual_devices
            .push(VirtualTargetDevice {
                description: target,
                mix: mix.id,
                ..Default::default()
            });
        profile.sends.push(MixSend {
            source: extra.id,
            mix: profile.mixes[0].id,
            gain_db: 0.0,
            muted: false,
        });
        profile.mixes.push(mix);
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("remove-strip", "System"),
                ("remove-strip", "Chat Mic"),
                ("delete-mix", "Chat Mic"),
            ]
        );
    }

    #[test]
    fn a_strip_of_the_wrong_kind_is_replaced() {
        let mut status = matching();
        // "music" exists as a physical source; the profile wants a virtual one.
        let profile = &mut status.audio.profile;
        let music = profile.devices.sources.virtual_devices.remove(0);
        profile
            .devices
            .sources
            .physical_devices
            .push(PhysicalSourceDevice {
                description: music.description,
                ..Default::default()
            });
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![("remove-strip", "music"), ("create-strip", "music")]
        );
    }

    #[test]
    fn a_strip_without_its_matrix_link_is_a_difference() {
        let mut status = matching();
        let devices = &status.audio.profile.devices;
        let output = devices.targets.virtual_devices[0].description.id;
        let source = devices.sources.virtual_devices[0].description.id;
        status.audio.unwired = vec![output];
        let mix = status.audio.profile.mixes[0].id;
        let repair = plan(&desired(), &status);
        assert_eq!(actions(&repair), vec![("set-output-mix", "stream-in")]);
        assert!(matches!(
            repair.steps[0].command,
            APICommand::SetTargetMix(id, played) if id == output && played == mix
        ));
        status.audio.unwired = vec![source];
        let cut = plan(&desired(), &status);
        assert!(cut.steps.is_empty());
        assert_eq!(cut.waiting[0].reason, "source-not-connected");
        assert_eq!(cut.waiting[0].subject, "music");
    }

    #[test]
    fn sends_from_mix_to_mix_go_before_anything_gets_louder() {
        let mut status = matching();
        let mut want = desired();
        want.mixes.push("phones".into());
        want.sends[1].muted = false;
        let profile = &mut status.audio.profile;
        let stream = profile.mixes[0].id;
        let phones = profile.create_mix("phones").unwrap();
        let old = profile.create_mix("old").unwrap();
        profile.add_submix_send(stream, phones, -90.0).unwrap();
        profile.add_submix_send(stream, old, 0.0).unwrap();
        let plan = plan(&want, &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("delete-mix", "old"), // Its mix send goes with it.
                ("remove-mix-send", "stream -> phones"),
                ("unmute-send", "music -> stream"),
            ]
        );
    }

    #[test]
    fn a_target_moves_to_its_mix_before_its_old_mix_is_deleted() {
        let mut status = matching();
        let other = Mix {
            id: Ulid::generate(),
            name: "stream-in".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = other.id;
        status.audio.profile.mixes.push(other);
        let first = plan(&desired(), &status);
        assert_eq!(
            actions(&first),
            vec![("set-output-mix", "stream-in"), ("delete-mix", "stream-in")]
        );
        // A target whose mix is created in this pass keeps its old mix until the next one.
        let mut status = matching();
        let stream = status.audio.profile.mixes.remove(0);
        let other = Mix {
            id: Ulid::generate(),
            name: "stream-in".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = other.id;
        status.audio.profile.sends.retain(|s| s.mix != stream.id);
        status.audio.profile.mixes.push(other);
        // Meanwhile it is muted: it must not carry a mix meant for other outputs.
        assert_eq!(
            actions(&plan(&desired(), &status)),
            vec![("create-mix", "stream"), ("mute-output", "stream-in")]
        );
    }

    #[test]
    fn an_output_moves_only_after_sends_it_must_not_hear_are_gone() {
        // The engine has voice in "stream"; the profile drops it. The output now plays an
        // old mix and moves to "stream": voice must be gone before it does.
        let mut want = desired();
        want.sends.remove(0);
        let mut status = matching();
        let old = Mix {
            id: Ulid::generate(),
            name: "old".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = old.id;
        status.audio.profile.mixes.push(old);
        assert_eq!(
            actions(&plan(&want, &status)),
            vec![
                ("remove-send", "voice -> stream"),
                ("set-output-mix", "stream-in"),
                ("delete-mix", "old"),
            ]
        );
    }

    #[test]
    fn quieter_sends_change_before_an_output_moves_and_louder_ones_after() {
        let mut status = matching();
        let old = Mix {
            id: Ulid::generate(),
            name: "old".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = old.id;
        status.audio.profile.mixes.push(old);
        // voice should be at 0 dB (engine: +6, louder than wanted); music should be muted
        // (engine: unmuted).
        status.audio.profile.sends[0].gain_db = 6.0;
        status.audio.profile.sends[1].muted = false;
        let mut want = desired();
        want.sends[0].gain_db = 0.0;
        let quiet = plan(&want, &status);
        assert_eq!(
            actions(&quiet),
            vec![
                ("set-send", "voice -> stream"),
                ("mute-send", "music -> stream"),
                ("set-output-mix", "stream-in"),
                ("delete-mix", "old"),
            ]
        );
        // Raising voice to +6 happens after the move.
        want.sends[0].gain_db = 6.0;
        status.audio.profile.sends[0].gain_db = 0.0;
        status.audio.profile.sends[1].muted = true;
        assert_eq!(
            actions(&plan(&want, &status)),
            vec![
                ("set-output-mix", "stream-in"),
                ("set-send", "voice -> stream"),
                ("delete-mix", "old"),
            ]
        );
    }

    #[test]
    fn an_output_whose_mix_does_not_exist_yet_leaves_an_extra_mix_muted() {
        let mut want = desired();
        want.mixes.push("new".into());
        want.targets[0].mix = "new".into();
        let mut status = matching();
        let old = Mix {
            id: Ulid::generate(),
            name: "old".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = old.id;
        status.audio.profile.mixes.push(old);
        let plan = plan(&want, &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("create-mix", "new"),
                ("mute-output", "stream-in"),
                ("set-output-mix", "stream-in"),
                ("delete-mix", "old"),
            ]
        );
        // It waits on "stream", a mix the profile keeps.
        let stream = status.audio.profile.mixes[0].id;
        assert!(matches!(
            plan.steps[2].command,
            APICommand::SetTargetMix(_, mix) if mix == stream
        ));
    }

    #[test]
    fn mixes_and_outputs_are_created_only_while_the_engine_has_room() {
        let mut want = desired();
        want.mixes = (0..MAX_MIXES - 1).map(|i| format!("m{i}")).collect();
        want.sends.clear();
        want.targets = (0..2)
            .map(|i| DesiredTarget {
                name: format!("out{i}"),
                device: None,
                mix: "m0".into(),
                volume: 100,
                muted: false,
            })
            .collect();
        let plan = plan(&want, &DaemonStatus::default());
        let count = |action: &str, prefix: &str| {
            plan.steps
                .iter()
                .filter(|s| s.action == action && s.subject.starts_with(prefix))
                .count()
        };
        assert_eq!(count("create-mix", "m"), MAX_MIXES - 1);
        // The daemon gives a new output a mix of its own: one fits now, one next time.
        assert_eq!(count("create-strip", "out"), 1);
    }

    #[test]
    fn a_device_attached_twice_is_detached_and_attached_once() {
        let mut status = matching();
        status.audio.profile.devices.sources.physical_devices[0]
            .attached_devices
            .push(PhysicalDeviceDescriptor {
                name: Some("mic.node".into()),
                description: Some("same node, other description".into()),
            });
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("detach-device", "voice"),
                ("detach-device", "voice"),
                ("attach-device", "voice"),
            ]
        );
    }

    #[test]
    fn devices_are_attached_by_node_name_and_others_detached() {
        let mut status = matching();
        status.audio.profile.devices.sources.physical_devices[0].attached_devices = vec![
            PhysicalDeviceDescriptor {
                name: Some("other.mic".into()),
                description: None,
            },
            PhysicalDeviceDescriptor {
                name: Some("third.mic".into()),
                description: None,
            },
        ];
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("detach-device", "voice"),
                ("detach-device", "voice"),
                ("attach-device", "voice"),
            ]
        );
        // Highest index first, so the second removal's index is still valid.
        assert!(matches!(
            plan.steps[0].command,
            APICommand::RemovePhysicalNode(_, 1)
        ));
        assert!(matches!(
            plan.steps[1].command,
            APICommand::RemovePhysicalNode(_, 0)
        ));
        assert!(matches!(
            plan.steps[2].command,
            APICommand::AttachPhysicalNode(_, 42)
        ));
    }

    #[test]
    fn a_missing_or_unusable_device_is_blocked_not_a_step() {
        let mut status = matching();
        status.audio.profile.devices.sources.physical_devices[0]
            .attached_devices
            .clear();
        status.audio.devices[DeviceType::Source].clear();
        let plan_missing = plan(&desired(), &status);
        assert!(plan_missing.steps.is_empty());
        assert_eq!(plan_missing.blocked[0].reason, "missing-device");
        status.audio.devices[DeviceType::Source].push(mic_device(false));
        assert_eq!(
            plan(&desired(), &status).blocked[0].reason,
            "unusable-device"
        );
        // Two devices with the name: neither is attached.
        status.audio.devices[DeviceType::Source] = vec![mic_device(true), mic_device(true)];
        let plan_twins = plan(&desired(), &status);
        assert!(plan_twins.steps.is_empty());
        assert_eq!(plan_twins.blocked[0].reason, "ambiguous-device");
    }

    #[test]
    fn output_volume_and_mute_follow_the_profile() {
        let mut want = desired();
        want.targets[0].volume = 79;
        want.targets[0].muted = true;
        let plan = plan(&want, &matching());
        assert_eq!(
            actions(&plan),
            vec![
                ("mute-output", "stream-in"),
                ("set-output-volume", "stream-in")
            ]
        );
    }

    #[test]
    fn a_new_device_is_attached_only_after_sends_it_must_not_reach_are_gone() {
        let mut want = desired();
        want.sends.remove(0); // voice no longer feeds stream
        let mut status = matching();
        status.audio.profile.devices.sources.physical_devices[0].attached_devices =
            vec![PhysicalDeviceDescriptor {
                name: Some("other.mic".into()),
                description: None,
            }];
        let plan = plan(&want, &status);
        assert_eq!(
            actions(&plan),
            vec![
                ("detach-device", "voice"),
                ("remove-send", "voice -> stream"),
                ("attach-device", "voice"),
            ]
        );
    }

    #[test]
    fn an_output_gets_quieter_before_it_moves_and_louder_after() {
        for (from, to, volume_first) in [(100, 79, true), (50, 100, false)] {
            let mut want = desired();
            want.mixes.push("other".into());
            want.targets[0].volume = to;
            let mut status = matching();
            let other = Mix {
                id: Ulid::generate(),
                name: "other".into(),
            };
            let target = &mut status.audio.profile.devices.targets.virtual_devices[0];
            target.mix = other.id;
            target.volume = from;
            status.audio.profile.mixes.push(other);
            let plan = plan(&want, &status);
            let expected = if volume_first {
                vec![
                    ("set-output-volume", "stream-in"),
                    ("set-output-mix", "stream-in"),
                ]
            } else {
                vec![
                    ("set-output-mix", "stream-in"),
                    ("set-output-volume", "stream-in"),
                ]
            };
            assert_eq!(actions(&plan), expected);
        }
    }

    #[test]
    fn a_send_into_or_out_of_silence_is_never_within_tolerance() {
        let mut want = desired();
        want.sends[0].gain_db = MIN_SEND_DB;
        let mut status = matching();
        status.audio.profile.sends[0].gain_db = MIN_SEND_DB + 0.0005;
        assert_eq!(
            actions(&plan(&want, &status)),
            vec![("set-send", "voice -> stream")]
        );
        let mut status = matching();
        status.audio.profile.sends[0].gain_db = MIN_SEND_DB;
        assert!(plan(&want, &status).steps.is_empty());
    }

    #[test]
    fn a_full_engine_parks_its_outputs_on_one_old_mix_to_make_room() {
        // Every slot holds an old mix, each played by one output; the profile wants
        // all of them on one new mix.
        let mut want = desired();
        want.sources.clear();
        want.sends.clear();
        want.mixes = vec!["all".into()];
        want.targets = (0..MAX_MIXES)
            .map(|i| DesiredTarget {
                name: format!("out{i}"),
                device: None,
                mix: "all".into(),
                volume: 100,
                muted: false,
            })
            .collect();
        let mut status = DaemonStatus::default();
        for i in 0..MAX_MIXES {
            let mix = Mix {
                id: Ulid::generate(),
                name: format!("old{i}"),
            };
            status
                .audio
                .profile
                .devices
                .targets
                .virtual_devices
                .push(VirtualTargetDevice {
                    description: description(&format!("out{i}")),
                    mix: mix.id,
                    ..Default::default()
                });
            status.audio.profile.mixes.push(mix);
        }
        let first = plan(&want, &status);
        assert!(first.waiting.contains(&Waiting {
            reason: "no-room-for-mix",
            subject: "all".into(),
        }));
        let count =
            |plan: &Plan, action: &str| plan.steps.iter().filter(|s| s.action == action).count();
        assert_eq!(count(&first, "mute-output"), MAX_MIXES);
        assert_eq!(count(&first, "set-output-mix"), MAX_MIXES - 1);
        assert_eq!(count(&first, "delete-mix"), MAX_MIXES - 1);
        let park = status.audio.profile.mixes[0].id;
        assert!(first.steps.iter().all(|s| match s.command {
            APICommand::SetTargetMix(_, mix) => mix == park,
            _ => true,
        }));
        let position = |action: &str| first.steps.iter().position(|s| s.action == action);
        assert!(position("mute-output") < position("set-output-mix"));
        assert!(position("set-output-mix") < position("delete-mix"));

        // After that pass: one old mix, every output muted on it. Now the new mix fits.
        status.audio.profile.mixes.truncate(1);
        for target in &mut status.audio.profile.devices.targets.virtual_devices {
            target.mix = park;
            target.mute_state = MuteState::Muted;
        }
        let second = plan(&want, &status);
        assert_eq!(actions(&second), vec![("create-mix", "all")]);
        assert!(
            !second.waiting.is_empty(),
            "the outputs still wait for their mix"
        );
    }

    #[test]
    fn an_old_device_is_detached_before_its_output_is_muted_or_turned_down() {
        // A strip that syncs with its devices sets their system volume and mute: the
        // device on its way out must not be left at the new level.
        let mut want = desired();
        want.targets.push(DesiredTarget {
            name: "speaker".into(),
            device: Some("b.sink".into()),
            mix: "stream".into(),
            volume: 40,
            muted: false,
        });
        let mut status = matching();
        let stream = status.audio.profile.mixes[0].id;
        status
            .audio
            .profile
            .devices
            .targets
            .physical_devices
            .push(PhysicalTargetDevice {
                description: description("speaker"),
                attached_devices: vec![PhysicalDeviceDescriptor {
                    name: Some("a.sink".into()),
                    description: None,
                }],
                mix: stream,
                volume: 100,
                sync_with_devices: true,
                ..Default::default()
            });
        status.audio.devices[DeviceType::Target].push(PhysicalDevice {
            node_id: 9,
            name: Some("b.sink".into()),
            is_usable: true,
            ..Default::default()
        });
        assert_eq!(
            actions(&plan(&want, &status)),
            vec![
                ("detach-device", "speaker"),
                ("set-output-volume", "speaker"),
                ("attach-device", "speaker"),
            ]
        );
    }

    #[test]
    fn a_second_mix_or_strip_of_one_name_goes() {
        // The output plays the second "stream": it moves to the first, then that goes.
        let mut status = matching();
        let second = Mix {
            id: Ulid::generate(),
            name: "stream".into(),
        };
        status.audio.profile.devices.targets.virtual_devices[0].mix = second.id;
        status.audio.profile.mixes.push(second);
        let plan = plan(&desired(), &status);
        assert_eq!(
            actions(&plan),
            vec![("set-output-mix", "stream-in"), ("delete-mix", "stream")]
        );
        assert!(plan.waiting.is_empty());

        let mut status = matching();
        status
            .audio
            .profile
            .devices
            .sources
            .virtual_devices
            .push(VirtualSourceDevice {
                description: description("music"),
                ..Default::default()
            });
        assert_eq!(
            actions(&super::plan(&desired(), &status)),
            vec![("remove-strip", "music")]
        );
    }
}
