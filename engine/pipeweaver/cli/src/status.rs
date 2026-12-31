//! `mixyard status`: what the engine actually holds, compared with the desired
//! state in the profile store, with a typed reason for everything that keeps
//! the desired audio from playing. Pure: it reads a daemon status.

use crate::mapping::{Desired, Note};
use crate::reconcile::{self, Blocked, Step, Waiting, strips};
use pipeweaver_ipc::commands::{
    AttachmentState, ButtonState, DaemonStatus, KnownDeviceState, KnownDeviceStatus, MediaPlayer,
};
use pipeweaver_profile::MediaKeys;
use pipeweaver_shared::{DeviceType, NodeType};
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema_version: u8,
    pub mode: &'static str,
    pub daemon: Daemon,
    /// Config revision of the desired draft; null without one.
    pub desired_revision: Option<u64>,
    /// The engine holds the desired strips, mixes, sends, output mixes, volumes,
    /// mutes and devices. Null without a running daemon or a desired draft.
    pub matches_desired: Option<bool>,
    /// The daemon runs and matches the desired state. Devices waiting for
    /// consent or arming are silent by the user's choice and do not count.
    pub audio_applied: bool,
    /// What `mixyard apply` would change.
    pub differences: Vec<Step>,
    /// What differs but waits for an earlier step (the engine has no room for a mix yet,
    /// say); `mixyard apply` gets there in later passes.
    pub waiting: Vec<Waiting>,
    /// Desired devices no command can attach.
    pub blocked: Vec<Blocked>,
    /// Every real device attached to a strip, and every desired one.
    pub devices: Vec<DeviceReport>,
    /// The real devices the user allowed that are not in use: what `mixyard resume` brings back, or
    /// what keeps it from that.
    pub resume: Vec<KnownReport>,
    /// The outputs whose devices' play and skip buttons Mixyard was asked to handle.
    pub media_keys: Vec<MediaKeysReport>,
    pub warnings: Vec<Warning>,
    /// What the engine does not do as the profile says.
    pub notes: Vec<Note>,
    pub foreign_links: Option<ForeignLinks>,
    /// Why the desired draft cannot be mapped to the engine (`code`, `message`);
    /// `matchesDesired` is null then.
    pub desired_error: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct Daemon {
    pub running: bool,
    /// Why it has no status: `not-running`, `engine-not-ready` (it runs) or `unreachable`.
    pub reason: Option<&'static str>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceState {
    /// Linked: audio flows.
    Active,
    /// A microphone without consent in this engine session (`mixyard consent grant`).
    NeedsConsent,
    /// An output that is not armed in this engine session (`mixyard arm`).
    Disarmed,
    /// No device with this node name is present.
    Missing,
    /// Present, but PipeWire cannot use it.
    Unusable,
    /// Present and wanted, but not attached to its strip (`mixyard apply`).
    NotAttached,
    /// Attached, but the daemon reported no state for it.
    Unknown,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceReport {
    pub strip: String,
    pub device: String,
    pub state: DeviceState,
    /// Present in the desired state.
    pub desired: bool,
    /// For `mixyard consent` and `mixyard arm`: the device's PipeWire node id, if present.
    pub node_id: Option<u32>,
    /// It is attached and allowed without asking at every start (`mixyard at-start`).
    pub at_start: bool,
    /// It is in use because of that: nobody allowed it since the audio engine started.
    pub by_itself: bool,
}

/// A real device the user allowed before.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownReport {
    pub device: String,
    pub description: Option<String>,
    /// `microphone` or `output`.
    pub kind: &'static str,
    pub strips: Vec<String>,
    /// `in-use`, `waiting`, `unsure`, `different`, `missing`, `ambiguous` or `unusable`.
    pub state: &'static str,
    pub at_start: bool,
    /// Why Mixyard asks for it at every start; null if it need not.
    pub asks_because: Option<String>,
    /// Why it did not come back by itself; null if it was not to, or did.
    pub problem: Option<String>,
    pub message: &'static str,
}

pub fn kind(direction: DeviceType) -> &'static str {
    match direction {
        DeviceType::Source => "microphone",
        DeviceType::Target => "output",
    }
}

/// What a yes to every start for this device means beyond its name.
pub fn built_in_note(known: &KnownDeviceStatus) -> Option<&'static str> {
    known.built_in.then_some(match known.direction {
        DeviceType::Source => {
            "Built-in sound: it listens to whichever is in use, the built-in microphone or one \
             plugged into the jack"
        }
        DeviceType::Target => {
            "Built-in sound: without headphones in the jack it plays through the speakers"
        }
    })
}

pub fn known_report(known: &KnownDeviceStatus, status: &DaemonStatus) -> KnownReport {
    let (state, message) = match known.state {
        KnownDeviceState::InUse => ("in-use", "It is in use"),
        KnownDeviceState::Waiting => ("waiting", "`mixyard resume` uses it again"),
        KnownDeviceState::Unsure => (
            "unsure",
            "Mixyard cannot tell for certain that it is the same device; `mixyard resume` uses it",
        ),
        KnownDeviceState::Different => (
            "different",
            "Another device has its name now; `mixyard resume DEVICE` with that name uses it",
        ),
        KnownDeviceState::Missing if known.at_start => (
            "missing",
            "It is not connected; Mixyard uses it again as soon as it is",
        ),
        KnownDeviceState::Missing => (
            "missing",
            "It is not connected; once it is, `mixyard resume` uses it again",
        ),
        KnownDeviceState::Ambiguous => (
            "ambiguous",
            "Several devices have its name; disconnect the others",
        ),
        KnownDeviceState::Unusable => ("unusable", "PipeWire cannot use it"),
    };
    KnownReport {
        device: known.name.clone(),
        description: known.description.clone(),
        kind: kind(known.direction),
        strips: (strips(status).into_iter())
            .filter(|strip| known.strips.contains(&strip.id))
            .map(|strip| strip.name)
            .collect(),
        state,
        at_start: known.at_start,
        asks_because: known.unrecognisable.clone(),
        problem: known.problem.clone(),
        message,
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaKeysReport {
    pub output: String,
    /// `PROCESS/NAME` of the one application they act on; null for every player heard there.
    pub primary: Option<String>,
    pub buttons: Vec<ButtonsReport>,
    /// The players they act on now.
    pub players: Vec<MediaPlayer>,
    /// What keeps them from working; `warnings` says what to do.
    pub missing: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct ButtonsReport {
    pub device: String,
    /// `active`, or why Mixyard does not get them.
    pub state: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    pub code: &'static str,
    pub subject: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignLinks {
    /// Links other programs made to Mixyard nodes that stay.
    pub present: usize,
    /// Feedback-loop links removed since the audio engine started.
    pub removed_total: u32,
}

impl Report {
    /// The daemon could not be reached, or has no status yet.
    pub fn unreachable(reason: &'static str, message: String, desired: Option<&Desired>) -> Self {
        Self {
            schema_version: 1,
            mode: "engine-status",
            daemon: Daemon {
                running: reason == "engine-not-ready",
                reason: Some(reason),
                message: Some(message),
            },
            desired_revision: desired.map(|d| d.revision),
            matches_desired: None,
            audio_applied: false,
            differences: vec![],
            waiting: vec![],
            blocked: vec![],
            devices: vec![],
            resume: vec![],
            media_keys: vec![],
            warnings: vec![],
            notes: desired.map(|d| d.notes.clone()).unwrap_or_default(),
            foreign_links: None,
            desired_error: None,
        }
    }
}

fn attachment_state(state: AttachmentState) -> DeviceState {
    match state {
        AttachmentState::Active => DeviceState::Active,
        AttachmentState::NeedsConsent => DeviceState::NeedsConsent,
        AttachmentState::Disarmed => DeviceState::Disarmed,
        AttachmentState::Missing => DeviceState::Missing,
        AttachmentState::Unusable => DeviceState::Unusable,
    }
}

/// The report for a running daemon.
pub fn report(desired: Option<&Desired>, status: &DaemonStatus) -> Report {
    let plan = desired.map(|d| reconcile::plan(d, status));
    let (differences, waiting, mut blocked) = match plan {
        Some(p) => (p.steps, p.waiting, p.blocked),
        None => (vec![], vec![], vec![]),
    };

    // Devices: what is attached, then what is wanted and not attached.
    let audio = &status.audio;
    let node_id = |kind: NodeType, name: &str| {
        let side = if matches!(kind, NodeType::PhysicalSource) {
            DeviceType::Source
        } else {
            DeviceType::Target
        };
        audio.devices[side]
            .iter()
            .find(|d| d.name.as_deref() == Some(name))
            .map(|d| d.node_id)
    };
    let known = |kind: NodeType, name: &str| {
        let side = match kind {
            NodeType::PhysicalSource => DeviceType::Source,
            _ => DeviceType::Target,
        };
        (audio.known_devices.iter())
            // What is known is about another device then.
            .filter(|known| known.state != KnownDeviceState::Different)
            .find(|known| known.direction == side && known.name == name)
    };
    let wanted_device = |strip: &str| -> Option<&str> {
        let d = desired?;
        d.sources
            .iter()
            .find(|s| s.name == strip)
            .and_then(|s| s.device.as_deref())
            .or_else(|| {
                d.targets
                    .iter()
                    .find(|t| t.name == strip)
                    .and_then(|t| t.device.as_deref())
            })
    };
    let mut devices = Vec::new();
    for strip in strips(status) {
        let states = audio.attachments.get(&strip.id);
        for (index, attached) in strip.attached.iter().enumerate() {
            let name = attached.name.clone().unwrap_or_default();
            devices.push(DeviceReport {
                desired: wanted_device(&strip.name) == Some(name.as_str()),
                node_id: node_id(strip.kind, &name),
                at_start: known(strip.kind, &name).is_some_and(|known| known.at_start),
                by_itself: known(strip.kind, &name).is_some_and(|known| known.by_itself),
                strip: strip.name.clone(),
                device: name,
                state: states
                    .and_then(|s| s.get(index))
                    .map(|&s| attachment_state(s))
                    .unwrap_or(DeviceState::Unknown),
            });
        }
    }
    if let Some(d) = desired {
        let wanted = d
            .sources
            .iter()
            .filter_map(|s| {
                s.device
                    .as_ref()
                    .map(|dev| (NodeType::PhysicalSource, &s.name, dev))
            })
            .chain(d.targets.iter().filter_map(|t| {
                t.device
                    .as_ref()
                    .map(|dev| (NodeType::PhysicalTarget, &t.name, dev))
            }));
        for (kind, strip, device) in wanted {
            if devices
                .iter()
                .any(|r| r.strip == *strip && r.device == *device)
            {
                continue;
            }
            let reason = blocked
                .iter()
                .find(|b| b.strip == *strip && b.device == *device)
                .map(|b| b.reason);
            devices.push(DeviceReport {
                strip: strip.clone(),
                device: device.clone(),
                state: match reason {
                    Some("missing-device") => DeviceState::Missing,
                    Some(_) => DeviceState::Unusable,
                    None => DeviceState::NotAttached,
                },
                desired: true,
                node_id: node_id(kind, device),
                at_start: known(kind, device).is_some_and(|known| known.at_start),
                by_itself: false,
            });
        }
    }

    // The daemon does not use a device whose name another one has too.
    let is_ambiguous = |report: &DeviceReport| {
        let strips = strips(status);
        let strip = strips.iter().find(|s| s.name == report.strip);
        let side = match strip.map(|s| s.kind) {
            Some(NodeType::PhysicalSource) => DeviceType::Source,
            _ => DeviceType::Target,
        };
        let devices = audio.devices[side].iter();
        (devices.filter(|d| d.name.as_deref() == Some(&report.device))).count() > 1
    };
    // A desired device that was attached and then went away keeps its attachment (it
    // comes back on its own), so no step fixes it either: it is blocked too.
    for d in &devices {
        let reason = match d.state {
            DeviceState::Missing => "missing-device",
            DeviceState::Unusable if is_ambiguous(d) => "ambiguous-device",
            DeviceState::Unusable => "unusable-device",
            _ => continue,
        };
        if d.desired
            && !blocked
                .iter()
                .any(|b| b.strip == d.strip && b.device == d.device)
        {
            blocked.push(Blocked {
                reason,
                strip: d.strip.clone(),
                device: d.device.clone(),
            });
        }
    }
    let matches =
        desired.map(|_| differences.is_empty() && waiting.is_empty() && blocked.is_empty());

    Report {
        schema_version: 1,
        mode: "engine-status",
        daemon: Daemon {
            running: true,
            reason: None,
            message: None,
        },
        desired_revision: desired.map(|d| d.revision),
        matches_desired: matches,
        // Consent and arming are the user's choice and do not count; a desired device
        // in an unknown state does.
        audio_applied: matches == Some(true)
            && !devices
                .iter()
                .any(|d| d.desired && d.state == DeviceState::Unknown),
        differences,
        waiting,
        blocked,
        devices,
        resume: (audio.known_devices.iter())
            .filter(|known| known.state != KnownDeviceState::InUse)
            .map(|known| known_report(known, status))
            .collect(),
        media_keys: media_keys(status),
        warnings: excluded_calls(desired, status)
            .into_iter()
            .chain(warnings(status))
            .collect(),
        notes: desired.map(|d| d.notes.clone()).unwrap_or_default(),
        foreign_links: Some(ForeignLinks {
            present: audio.foreign_links.links.len(),
            removed_total: audio.foreign_links.removed_total,
        }),
        desired_error: None,
    }
}

/// Why the buttons of a device do not reach Mixyard: a code, and what to do.
fn no_buttons(state: ButtonState) -> Option<(&'static str, &'static str)> {
    Some(match state {
        ButtonState::Active => return None,
        ButtonState::NotConnected => ("not-connected", "is not connected"),
        ButtonState::NotFound => (
            "no-buttons-found",
            "has no buttons that Mixyard can find, so they do what the desktop makes of them",
        ),
        ButtonState::Ambiguous => (
            "ambiguous-buttons",
            "cannot be told from another device with the same name or several sets of buttons, so \
             the desktop keeps them",
        ),
        ButtonState::OtherKeys => (
            "other-keys",
            "has other keys too, such as volume, which would stop working; the desktop keeps them \
             all",
        ),
        ButtonState::NoAccess => (
            "no-access",
            "has buttons that you may not read: the group `input` allows it, but lets all of your \
             programs read every keyboard too",
        ),
        ButtonState::Busy => (
            "buttons-in-use",
            "has buttons that another program has taken",
        ),
        ButtonState::Shared => (
            "shared-device",
            "belongs to another output too, which has its buttons",
        ),
    })
}

pub fn media_keys(status: &DaemonStatus) -> Vec<MediaKeysReport> {
    let outputs = status.audio.profile.devices.targets.physical_devices.iter();
    outputs
        .filter(|output| output.media_keys != MediaKeys::Off)
        .map(|output| {
            let state = status.media_keys.get(&output.description.id);
            let state = state.cloned().unwrap_or_default();
            let buttons: Vec<_> = (output.attached_devices.iter().zip(&state.buttons)).collect();
            let mut missing: Vec<_> = (buttons.iter())
                .filter_map(|(_, state)| Some(no_buttons(**state)?.0))
                .collect();
            if output.attached_devices.is_empty() {
                missing.push("no-device");
            }
            if state.no_session_bus {
                missing.push("no-session-bus");
            } else if state.players.is_empty() {
                missing.push("no-player");
            }
            MediaKeysReport {
                output: output.description.name.clone(),
                primary: match &output.media_keys {
                    MediaKeys::Primary { process, name } => Some(format!("{process}/{name}")),
                    _ => None,
                },
                buttons: (buttons.into_iter())
                    .map(|(device, state)| ButtonsReport {
                        device: device.name.clone().unwrap_or_default(),
                        state: no_buttons(*state).map_or("active", |(code, _)| code),
                    })
                    .collect(),
                players: state.players,
                missing,
            }
        })
        .collect()
}

/// Buttons Mixyard was asked to handle and cannot. That nothing plays, or a device is not
/// connected, is no fault.
fn button_warnings(status: &DaemonStatus) -> Vec<Warning> {
    let mut out = vec![];
    for output in &status.audio.profile.devices.targets.physical_devices {
        let Some(state) = status.media_keys.get(&output.description.id) else {
            continue;
        };
        let mut warn = |message| {
            out.push(Warning {
                code: "media-keys",
                subject: output.description.name.clone(),
                message,
            });
        };
        for (device, &state) in output.attached_devices.iter().zip(&state.buttons) {
            if let Some((_, why)) = no_buttons(state).filter(|(code, _)| *code != "not-connected") {
                let name = device.description.as_ref().or(device.name.as_ref());
                warn(format!("{} {why}", name.map_or("its device", |n| n)));
            }
        }
        if state.no_session_bus {
            warn("Mixyard cannot reach the session bus, and so no player".into());
        }
        if !state.unplaced.is_empty() {
            warn(format!(
                "Mixyard cannot tell where these play, so the buttons leave them alone: {}",
                state.unplaced.join(", ")
            ));
        }
    }
    out
}

/// Calls that hear themselves: the draft keeps their sound out of a mix, and the engine has it there,
/// also muted, as it can be unmuted at any time.
fn excluded_calls(desired: Option<&Desired>, status: &DaemonStatus) -> Vec<Warning> {
    let profile = &status.audio.profile;
    let gains = profile.effective_gains();
    let strips = strips(status);
    let mut out = vec![];
    for (source, mix) in desired.into_iter().flat_map(|d| &d.excluded) {
        let ids = (strips.iter().filter(|s| s.name == *source))
            .flat_map(|s| profile.mixes.iter().map(move |m| (s.id, m)))
            .filter(|(_, m)| m.name == *mix);
        for (id, m) in ids {
            let Some(gain) = gains.get(&(id, m.id)) else {
                continue;
            };
            let nested = profile.submix_sends.iter().filter(|s| s.into == m.id);
            let through: Vec<&str> = nested
                .filter(|s| gains.contains_key(&(id, s.from)))
                .filter_map(|s| Some(profile.mix(s.from)?.name.as_str()))
                .collect();
            let through = match through.as_slice() {
                [] => String::new(),
                names => format!(" through {}", names.join(", ")),
            };
            let muted = if *gain == 0.0 { ", muted for now" } else { "" };
            out.push(Warning {
                code: "call-in-its-own-mix",
                subject: mix.clone(),
                message: format!(
                    "{source} gets into it{through}{muted}, and the profile keeps it out: people in \
                     the call would hear themselves. `mixyard apply` takes it out"
                ),
            });
        }
    }
    out
}

/// What silences or distorts the applied audio although no send says so.
fn warnings(status: &DaemonStatus) -> Vec<Warning> {
    let profile = &status.audio.profile;
    let mut out = Vec::new();
    // The conservative peak of each mix: every unmuted send at full scale, summed. Of one that is
    // only heard within others, those count.
    let peaks = profile.mix_peaks();
    for mix in &profile.mixes {
        let peak = peaks.get(&mix.id).copied().unwrap_or(0.0);
        let only_nested = profile.submix_sends.iter().any(|s| s.from == mix.id)
            && profile.targets_of_mix(mix.id).is_empty();
        if peak > 1.0 + 1e-9 && !only_nested {
            out.push(Warning {
                code: "peak-above-full-scale",
                subject: mix.name.clone(),
                message: format!(
                    "its sends can sum to {:+.1} dB above full scale; nothing limits it",
                    20.0 * peak.log10()
                ),
            });
        }
    }
    let name = |id| {
        profile
            .mixes
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| id.to_string())
    };
    for target in &profile.devices.targets.virtual_devices {
        if let Some(times) = status.audio.level_attempts.get(&target.description.id) {
            let often = match times {
                1 => "once".into(),
                times => format!("{times} times"),
            };
            out.push(Warning {
                code: "level-kept",
                subject: target.description.name.clone(),
                message: format!(
                    "another program tried to change its level ({often}); Mixyard kept yours. \
                     `mixyard keep-level '{}' off` lets programs change it",
                    target.description.name
                ),
            });
        }
    }
    for application in crate::apps::unmoved(status) {
        out.push(Warning {
            code: "application-not-moved",
            subject: application,
            message: "it does not let itself be moved, so its channel does not get it: choose \
                      the device in its own settings"
                .into(),
        });
    }
    out.extend(button_warnings(status));
    let sources = &profile.devices.sources;
    let buttons = sources
        .physical_devices
        .iter()
        .map(|d| (&d.description.name, &d.mute_states))
        .chain(
            sources
                .virtual_devices
                .iter()
                .map(|d| (&d.description.name, &d.mute_states)),
        );
    for (source, states) in buttons {
        for button in &states.mute_state {
            let mixes = &states.mute_targets[*button];
            let scope = if mixes.is_empty() {
                "every mix".to_string()
            } else {
                let mut names: Vec<_> = mixes.iter().map(|&m| name(m)).collect();
                names.sort();
                let nested = profile.submix_sends.iter().any(|s| mixes.contains(&s.from));
                let on = if nested {
                    ", and so in what goes on from there"
                } else {
                    ""
                };
                format!("{}{on}", names.join(", "))
            };
            out.push(Warning {
                code: "mute-button-pressed",
                subject: source.clone(),
                message: format!("its mute button {button:?} silences it in {scope}"),
            });
        }
    }
    for source in &sources.virtual_devices {
        if source.muted {
            out.push(Warning {
                code: "source-muted-from-desktop",
                subject: source.description.name.clone(),
                message: "its device is muted in the system's sound settings".into(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(state: KnownDeviceState, at_start: bool, strip: Ulid) -> KnownDeviceStatus {
        KnownDeviceStatus {
            direction: DeviceType::Source,
            name: "mic.node".into(),
            description: None,
            strips: vec![strip],
            state,
            listing: None,
            at_start,
            unrecognisable: None,
            built_in: false,
            problem: None,
            by_itself: state == KnownDeviceState::InUse,
        }
    }

    #[test]
    fn a_device_in_use_by_itself_and_one_that_waits_are_told_apart() {
        let mut status = engine(AttachmentState::Active);
        let strip = strips(&status)[0].id;
        status.audio.known_devices = vec![known(KnownDeviceState::InUse, true, strip)];
        let used = report(Some(&desired()), &status);
        assert!(used.devices[0].by_itself && used.devices[0].at_start);
        assert!(used.resume.is_empty());

        status.audio.known_devices = vec![known(KnownDeviceState::Missing, false, strip)];
        let waits = report(Some(&desired()), &status);
        assert!(!waits.devices[0].by_itself);
        assert_eq!(waits.resume[0].strips, ["voice"]);
        assert_eq!(waits.resume[0].state, "missing");
        assert!(waits.resume[0].message.contains("mixyard resume"));
    }
    use crate::mapping::{DesiredSend, DesiredSource, DesiredTarget};
    use pipeweaver_ipc::commands::{MediaKeysState, PhysicalDevice};
    use pipeweaver_profile::{
        DeviceDescription, Mix, MixSend, PhysicalDeviceDescriptor, PhysicalSourceDevice,
        PhysicalTargetDevice, VirtualTargetDevice,
    };
    use pipeweaver_shared::MuteTarget;
    use ulid::Ulid;

    fn desired() -> Desired {
        Desired {
            revision: 9,
            sources: vec![DesiredSource {
                name: "voice".into(),
                device: Some("mic.node".into()),
            }],
            mixes: vec!["stream".into()],
            sends: vec![DesiredSend {
                source: "voice".into(),
                mix: "stream".into(),
                gain_db: 0.0,
                muted: false,
            }],
            excluded: vec![],
            targets: vec![DesiredTarget {
                name: "stream-in".into(),
                device: None,
                mix: "stream".into(),
                volume: 100,
                muted: false,
            }],
            notes: vec![],
        }
    }

    /// The engine as `desired()` wants it, the microphone attached in `state`.
    fn engine(state: AttachmentState) -> DaemonStatus {
        let mut status = DaemonStatus::default();
        let mix = Mix {
            id: Ulid::generate(),
            name: "stream".into(),
        };
        let voice = DeviceDescription {
            id: Ulid::generate(),
            name: "voice".into(),
            colour: Default::default(),
        };
        let profile = &mut status.audio.profile;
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
            .targets
            .virtual_devices
            .push(VirtualTargetDevice {
                description: DeviceDescription {
                    id: Ulid::generate(),
                    name: "stream-in".into(),
                    colour: Default::default(),
                },
                mix: mix.id,
                ..Default::default()
            });
        profile.sends.push(MixSend {
            source: voice.id,
            mix: mix.id,
            gain_db: 0.0,
            muted: false,
        });
        profile.mixes.push(mix);
        status.audio.attachments.insert(voice.id, vec![state]);
        status.audio.devices[DeviceType::Source].push(PhysicalDevice {
            node_id: 31,
            name: Some("mic.node".into()),
            is_usable: true,
            ..Default::default()
        });
        status
    }

    #[test]
    fn a_matching_engine_is_applied_even_while_the_microphone_waits_for_consent() {
        let report = report(Some(&desired()), &engine(AttachmentState::NeedsConsent));
        assert_eq!(report.matches_desired, Some(true));
        assert!(report.audio_applied);
        assert_eq!(report.desired_revision, Some(9));
        assert_eq!(report.devices.len(), 1);
        assert_eq!(report.devices[0].state, DeviceState::NeedsConsent);
        assert_eq!(report.devices[0].node_id, Some(31));
        assert!(report.devices[0].desired);
    }

    #[test]
    fn a_changed_send_is_a_difference_and_not_applied() {
        let mut status = engine(AttachmentState::Active);
        status.audio.profile.sends[0].gain_db = -20.0;
        let report = report(Some(&desired()), &status);
        assert_eq!(report.matches_desired, Some(false));
        assert!(!report.audio_applied);
        assert_eq!(report.differences.len(), 1);
        assert_eq!(report.differences[0].action, "set-send");
    }

    #[test]
    fn a_missing_microphone_is_reported_with_its_reason() {
        let mut status = engine(AttachmentState::Active);
        status.audio.profile.devices.sources.physical_devices[0]
            .attached_devices
            .clear();
        status.audio.devices[DeviceType::Source].clear();
        let report = report(Some(&desired()), &status);
        assert!(!report.audio_applied);
        assert_eq!(report.devices[0].state, DeviceState::Missing);
        assert_eq!(report.blocked[0].reason, "missing-device");
    }

    fn report_for(state: AttachmentState) -> Report {
        report(Some(&desired()), &engine(state))
    }

    #[test]
    fn a_microphone_unplugged_after_it_was_attached_is_not_applied() {
        // The descriptor stays for reconnecting, so the structure still matches.
        let report = report(Some(&desired()), &engine(AttachmentState::Missing));
        assert!(report.differences.is_empty());
        assert_eq!(report.matches_desired, Some(false));
        assert!(!report.audio_applied);
        assert_eq!(report.devices[0].state, DeviceState::Missing);
        assert_eq!(report.blocked[0].reason, "missing-device");
        let unusable = report_for(AttachmentState::Unusable);
        assert_eq!(unusable.blocked[0].reason, "unusable-device");
        assert!(!unusable.audio_applied);
        let mut twins = engine(AttachmentState::Unusable);
        let microphone = twins.audio.devices[DeviceType::Source][0].clone();
        twins.audio.devices[DeviceType::Source].push(microphone);
        let twins = super::report(Some(&desired()), &twins);
        assert_eq!(twins.blocked[0].reason, "ambiguous-device");
        // Two outputs of the microphone's name are no reason for it to be unusable.
        let mut outputs = engine(AttachmentState::Unusable);
        let microphone = outputs.audio.devices[DeviceType::Source][0].clone();
        outputs.audio.devices[DeviceType::Target].extend([microphone.clone(), microphone]);
        let outputs = super::report(Some(&desired()), &outputs);
        assert_eq!(outputs.blocked[0].reason, "unusable-device");
    }

    #[test]
    fn without_a_desired_draft_nothing_is_claimed_applied() {
        let report = report(None, &engine(AttachmentState::Active));
        assert_eq!(report.matches_desired, None);
        assert!(!report.audio_applied);
        assert_eq!(report.devices[0].state, DeviceState::Active);
        assert!(!report.devices[0].desired);
    }

    #[test]
    fn sends_that_can_sum_above_full_scale_warn() {
        let mut status = engine(AttachmentState::Active);
        // Two unmuted sends at 0 dB: up to +6 dB.
        let mix = status.audio.profile.mixes[0].id;
        status.audio.profile.sends.push(MixSend {
            source: Ulid::generate(),
            mix,
            gain_db: 0.0,
            muted: false,
        });
        let report = report(None, &status);
        let warning = &report.warnings[0];
        assert_eq!(warning.code, "peak-above-full-scale");
        assert!(warning.message.contains("+6.0 dB"), "{}", warning.message);
        // Muted, the second send does not count.
        status.audio.profile.sends[1].muted = true;
        assert!(super::report(None, &status).warnings.is_empty());
    }

    #[test]
    fn a_nested_mix_counts_in_the_peak_and_in_what_a_mute_button_silences() {
        let mut status = engine(AttachmentState::Active);
        let profile = &mut status.audio.profile;
        let (voice, stream) = (profile.source_ids()[0], profile.mixes[0].id);
        let music = profile.create_mix("music").unwrap();
        profile.add_send(voice, music, 6.0).unwrap();
        profile.add_submix_send(music, stream, -6.0).unwrap();
        let warnings = super::report(None, &status).warnings;
        assert_eq!(warnings.len(), 1, "nobody hears music alone: {warnings:?}");
        assert_eq!(warnings[0].subject, "stream");
        assert!(warnings[0].message.contains("+6.0 dB"));

        let profile = &mut status.audio.profile;
        profile.set_submix_send_mute(music, stream, true).unwrap();
        let states = &mut profile.devices.sources.physical_devices[0].mute_states;
        states.mute_state.insert(MuteTarget::TargetA);
        states.mute_targets[MuteTarget::TargetA].insert(music);
        let warnings = super::report(None, &status).warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0]
                .message
                .contains("in music, and so in what goes on")
        );
    }

    #[test]
    fn a_call_that_gets_into_its_own_mix_through_another_is_reported() {
        let mut status = engine(AttachmentState::Active);
        let mut want = desired();
        want.excluded = vec![("voice".into(), "stream".into())];
        let profile = &mut status.audio.profile;
        let (voice, stream) = (profile.source_ids()[0], profile.mixes[0].id);
        profile.remove_send(voice, stream).unwrap();
        let music = profile.create_mix("music").unwrap();
        profile.add_send(voice, music, 0.0).unwrap();
        assert!(super::report(Some(&want), &status).warnings.is_empty());
        let profile = &mut status.audio.profile;
        profile.add_submix_send(music, stream, 0.0).unwrap();
        let warnings = super::report(Some(&want), &status).warnings;
        assert_eq!(warnings[0].code, "call-in-its-own-mix");
        assert!(
            warnings[0]
                .message
                .starts_with("voice gets into it through music, and")
        );
        let profile = &mut status.audio.profile;
        profile.set_submix_send_mute(music, stream, true).unwrap();
        let warnings = super::report(Some(&want), &status).warnings;
        assert!(warnings[0].message.contains("through music, muted for now"));
    }

    #[test]
    fn buttons_that_do_not_work_are_reported_with_the_reason() {
        let mut status = engine(AttachmentState::Active);
        let output = |name: &str, media_keys| PhysicalTargetDevice {
            description: DeviceDescription {
                id: Ulid::generate(),
                name: name.into(),
                colour: Default::default(),
            },
            attached_devices: vec![PhysicalDeviceDescriptor {
                name: Some(format!("bluez_output.{name}")),
                description: Some(format!("{name} headset")),
            }],
            media_keys,
            ..Default::default()
        };
        let primary = MediaKeys::Primary {
            process: "zen".into(),
            name: "Zen".into(),
        };
        let outputs = [
            output("Left", MediaKeys::Off),
            output("Right", primary),
            output("Room", MediaKeys::Heard),
        ];
        let state = |button, players| MediaKeysState {
            buttons: vec![button],
            players,
            ..Default::default()
        };
        let plays = MediaPlayer {
            name: "Zen".into(),
            playing: true,
        };
        for (output, state) in outputs[1..].iter().zip([
            state(ButtonState::NoAccess, vec![]),
            state(ButtonState::Active, vec![plays]),
        ]) {
            status.media_keys.insert(output.description.id, state);
        }
        status.audio.profile.devices.targets.physical_devices = outputs.to_vec();
        let report = report(None, &status);
        let keys = &report.media_keys;
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].primary.as_deref(), Some("zen/Zen"));
        assert_eq!(keys[0].missing, ["no-access", "no-player"]);
        assert_eq!(keys[1].buttons[0].state, "active");
        assert!(keys[1].missing.is_empty());
        let warnings = &report.warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(
            (warnings[0].code, &*warnings[0].subject),
            ("media-keys", "Right")
        );
        assert!(warnings[0].message.starts_with("Right headset has buttons"));
    }

    #[test]
    fn a_pressed_mute_button_is_named_with_its_mixes() {
        let mut status = engine(AttachmentState::Active);
        let states = &mut status.audio.profile.devices.sources.physical_devices[0].mute_states;
        states.mute_state.insert(MuteTarget::TargetA);
        let report = report(None, &status);
        assert_eq!(report.warnings[0].code, "mute-button-pressed");
        assert!(report.warnings[0].message.contains("every mix"));
    }
}
