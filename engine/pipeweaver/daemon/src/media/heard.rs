//! Which player is heard on which output. A player says over MPRIS that it plays, its process has
//! a stream in PipeWire, the stream goes to a channel, and the channel to an output's mix.

use pipeweaver_ipc::commands::{Application, AttachmentState, DaemonStatus};
use pipeweaver_profile::PhysicalTargetDevice;
use pipeweaver_shared::{DeviceType, MuteState};
use std::collections::BTreeMap;
use ulid::Ulid;

/// Where a stream goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A virtual source.
    Channel(Ulid),
    /// A device, by its node name: it has another id each time it is connected.
    Device(String),
    /// Whatever is the default device then: that may change while the player is paused.
    Default,
}

/// A stream of a player while it last ran. A paused player has none, so this is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub process: String,
    pub name: String,
    place: Place,
    /// Muted or turned down in Mixyard's list of applications.
    silent: bool,
    /// The channel the user had chosen for the application then.
    route: Option<Ulid>,
}

/// Where a stream with this target goes, if that is known.
fn place(status: &DaemonStatus, target: Option<Ulid>) -> Option<Place> {
    let Some(id) = target else {
        return Some(Place::Default);
    };
    let sources = &status.audio.profile.devices.sources.virtual_devices;
    if sources.iter().any(|source| source.description.id == id) {
        return Some(Place::Channel(id));
    }
    let device = (status.audio.devices[DeviceType::Target].iter()).find(|d| d.id == id)?;
    device.name.clone().map(Place::Device)
}

fn route(status: &DaemonStatus, process: &str, name: &str) -> Option<Ulid> {
    let routes = &status.audio.profile.application_routes[DeviceType::Source];
    routes.get(process)?.get(name).copied()
}

/// The streams that play now, by the process they belong to.
pub fn streams(status: &DaemonStatus) -> BTreeMap<u32, Vec<Seen>> {
    let mut found: BTreeMap<u32, Vec<Seen>> = BTreeMap::new();
    let mut add = |process: &String, name: &String, stream: &Application| {
        // One that forbids to be moved does not say where it goes.
        let target = stream.target_id;
        let place = place(status, target).filter(|_| target.is_some() || !stream.dont_move);
        if let (Some(pid), Some(place)) = (stream.process_id, place) {
            found.entry(pid).or_default().push(Seen {
                process: process.clone(),
                name: name.clone(),
                place,
                silent: stream.muted || stream.volume == 0,
                route: route(status, process, name),
            });
        }
    };
    for (process, names) in &status.audio.applications[DeviceType::Source] {
        for (name, streams) in names {
            streams.iter().for_each(|stream| add(process, name, stream));
        }
    }
    found
}

impl Seen {
    /// Where the stream goes, or would go if it played again.
    fn place_now(&self, status: &DaemonStatus) -> Option<Place> {
        let now = match route(status, &self.process, &self.name) {
            // Also one that was moved elsewhere by hand.
            route if route == self.route => Some(self.place.clone()),
            route => place(status, route),
        };
        match now {
            Some(Place::Default) => {
                let default = status.audio.defaults_id[DeviceType::Target];
                default.and_then(|device| place(status, Some(device)))
            }
            now => now,
        }
    }

    /// Whether it is heard on the `index`th device of `output`.
    pub fn heard_on(
        &self,
        status: &DaemonStatus,
        output: &PhysicalTargetDevice,
        index: usize,
    ) -> bool {
        if self.silent {
            return false;
        }
        let id = output.description.id;
        let device = (output.attached_devices.get(index)).and_then(|d| d.name.as_ref());
        match self.place_now(status) {
            None | Some(Place::Default) => false,
            Some(Place::Device(name)) => device == Some(&name),
            Some(Place::Channel(channel)) => {
                let profile = &status.audio.profile;
                let states = status.audio.attachments.get(&id);
                let active = states.and_then(|s| s.get(index)) == Some(&AttachmentState::Active);
                let sources = &profile.devices.sources.virtual_devices;
                active
                    && output.mute_state == MuteState::Unmuted
                    && output.volume > 0
                    && (sources.iter().filter(|s| s.description.id == channel))
                        .any(|source| !source.muted && source.volume > 0)
                    && (profile.effective_gains().get(&(channel, output.mix)))
                        .is_some_and(|gain| *gain > 0.0)
            }
        }
    }
}

/// The process and those that started it, nearest first.
pub fn lineage(pid: u32, parent: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut line = vec![pid];
    // The first process has no parent; the limit is for a line that changes while it is read.
    while let Some(next) = parent(line[line.len() - 1]).filter(|&next| next > 1)
        && line.len() < 64
    {
        line.push(next);
    }
    line
}

/// The parent of a process, from /proc.
pub fn parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (name) state parent ...`, where the name may hold anything.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Which of `players` (their processes) each stream belongs to: the nearest above its process, as a
/// browser plays from a child process. Where there is none, the players below it that have no
/// stream of their own: a helper process may speak for the program that plays.
pub fn owners(
    streams: &BTreeMap<u32, Vec<Seen>>,
    players: &[(String, u32)],
    parent: impl Fn(u32) -> Option<u32>,
) -> BTreeMap<String, Vec<Seen>> {
    let mut found: BTreeMap<String, Vec<Seen>> = BTreeMap::new();
    let mut orphans = vec![];
    for (&pid, seen) in streams {
        let line = lineage(pid, &parent);
        let nearest = (line.iter()).find(|pid| players.iter().any(|(_, player)| player == *pid));
        for (id, _) in players.iter().filter(|(_, pid)| Some(pid) == nearest) {
            found.entry(id.clone()).or_default().extend(seen.clone());
        }
        if nearest.is_none() {
            orphans.push((pid, seen));
        }
    }
    for (id, pid) in players {
        if !found.contains_key(id) && !orphans.is_empty() {
            let line = lineage(*pid, &parent);
            for (_, seen) in orphans.iter().filter(|(pid, _)| line.contains(pid)) {
                found.entry(id.clone()).or_default().extend(seen.to_vec());
            }
        }
    }
    found
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use pipeweaver_ipc::commands::PhysicalDevice;
    use pipeweaver_profile::{
        DeviceDescription, Mix, MixSend, PhysicalDeviceDescriptor, VirtualSourceDevice,
    };
    use pipeweaver_shared::MuteTarget;
    use std::collections::HashMap;

    pub const HEADSET: &str = "bluez_output.headset";
    const SPEAKER: &str = "bluez_output.speaker";

    fn description(name: &str) -> DeviceDescription {
        DeviceDescription {
            id: Ulid::generate(),
            name: name.into(),
            ..Default::default()
        }
    }

    /// Two outputs with a device and a mix each, and a source for each mix.
    pub fn status() -> DaemonStatus {
        let mut status = DaemonStatus::default();
        for (name, device) in [("Headset", HEADSET), ("Speaker", SPEAKER)] {
            let source = VirtualSourceDevice {
                description: description(&format!("For {name}")),
                ..Default::default()
            };
            let mix = Mix {
                id: Ulid::generate(),
                name: name.into(),
            };
            let output = PhysicalTargetDevice {
                description: description(name),
                mix: mix.id,
                attached_devices: vec![PhysicalDeviceDescriptor {
                    name: Some(device.into()),
                    description: None,
                }],
                ..Default::default()
            };
            let audio = &mut status.audio;
            audio.profile.sends.push(MixSend {
                source: source.description.id,
                mix: mix.id,
                gain_db: 0.0,
                muted: false,
            });
            let state = vec![AttachmentState::Active];
            audio.attachments.insert(output.description.id, state);
            audio.devices[DeviceType::Target].push(PhysicalDevice {
                id: Ulid::generate(),
                name: Some(device.into()),
                ..Default::default()
            });
            let devices = &mut audio.profile.devices;
            devices.sources.virtual_devices.push(source);
            devices.targets.physical_devices.push(output);
            audio.profile.mixes.push(mix);
        }
        status
    }

    pub fn channel(status: &DaemonStatus, index: usize) -> Ulid {
        status.audio.profile.devices.sources.virtual_devices[index]
            .description
            .id
    }

    pub fn play(status: &mut DaemonStatus, name: &str, pid: u32, target: Option<Ulid>) {
        let stream = Application {
            target_id: target,
            process_id: Some(pid),
            volume: 100,
            ..Default::default()
        };
        status.audio.applications[DeviceType::Source]
            .insert(name.into(), HashMap::from([(name.into(), vec![stream])]));
    }

    fn heard(status: &DaemonStatus, seen: &Seen) -> [bool; 2] {
        let outputs = &status.audio.profile.devices.targets.physical_devices;
        [0, 1].map(|output| seen.heard_on(status, &outputs[output], 0))
    }

    fn only(status: &DaemonStatus) -> Seen {
        streams(status).into_values().next().unwrap().remove(0)
    }

    #[test]
    fn a_stream_is_heard_where_its_channel_has_a_send() {
        let mut status = status();
        let to = channel(&status, 0);
        play(&mut status, "music", 7, Some(to));
        let seen = only(&status);
        assert_eq!(heard(&status, &seen), [true, false]);

        let mix = status.audio.profile.mixes[1].id;
        status.audio.profile.sends.push(MixSend {
            source: to,
            mix,
            gain_db: -20.0,
            muted: false,
        });
        assert_eq!(heard(&status, &seen), [true, true]);
        // The same through a mix that goes into that one, until that send is muted.
        let mut nested = status.clone();
        let profile = &mut nested.audio.profile;
        let inner = profile.create_mix("Music").unwrap();
        profile.sends[2].mix = inner;
        profile.add_submix_send(inner, mix, -20.0).unwrap();
        assert_eq!(heard(&nested, &seen), [true, true]);
        let profile = &mut nested.audio.profile;
        profile.set_submix_send_mute(inner, mix, true).unwrap();
        assert_eq!(heard(&nested, &seen), [true, false]);

        let quiet: [fn(&mut DaemonStatus); 7] = [
            |s| s.audio.profile.sends[2].muted = true,
            |s| s.audio.profile.sends[2].gain_db = pipeweaver_profile::MIN_SEND_DB,
            |s| {
                let source = &mut s.audio.profile.devices.sources.virtual_devices[0];
                let states = &mut source.mute_states;
                states.mute_state.insert(MuteTarget::TargetA);
                states.mute_targets[MuteTarget::TargetA].insert(s.audio.profile.mixes[1].id);
            },
            |s| {
                let outputs = &mut s.audio.profile.devices.targets.physical_devices;
                outputs[1].mute_state = MuteState::Muted;
            },
            |s| s.audio.profile.devices.targets.physical_devices[1].volume = 0,
            |s| {
                let states = s.audio.attachments.values_mut().flatten();
                states.for_each(|state| *state = AttachmentState::Disarmed);
            },
            |s| s.audio.profile.devices.sources.virtual_devices[0].muted = true,
        ];
        for (case, silence) in quiet.iter().enumerate() {
            let mut status = status.clone();
            silence(&mut status);
            assert!(!heard(&status, &seen)[1], "case {case}");
        }
    }

    #[test]
    fn a_stream_without_a_target_goes_to_the_default_device() {
        let mut status = status();
        play(&mut status, "music", 7, None);
        assert_eq!(heard(&status, &only(&status)), [false, false], "no default");
        let device = status.audio.devices[DeviceType::Target][1].id;
        status.audio.defaults_id[DeviceType::Target] = Some(device);
        assert_eq!(heard(&status, &only(&status)), [false, true]);
        status.audio.defaults_id[DeviceType::Target] = Some(channel(&status, 0));
        assert_eq!(heard(&status, &only(&status)), [true, false]);
        // It has no stream while it is paused, and the default device becomes another.
        let seen = only(&status);
        status.audio.defaults_id[DeviceType::Target] = Some(device);
        assert_eq!(heard(&status, &seen), [false, true]);
        let streams = status.audio.applications[DeviceType::Source].get_mut("music");
        streams.unwrap().get_mut("music").unwrap()[0].dont_move = true;
        assert!(super::streams(&status).is_empty(), "nobody knows where");
    }

    #[test]
    fn an_application_that_is_muted_is_heard_nowhere() {
        let mut status = status();
        let to = channel(&status, 0);
        play(&mut status, "music", 7, Some(to));
        assert_eq!(heard(&status, &only(&status)), [true, false]);
        let silence: [fn(&mut Application); 2] = [|s| s.muted = true, |s| s.volume = 0];
        for silence in silence {
            let mut status = status.clone();
            let streams = status.audio.applications[DeviceType::Source].get_mut("music");
            silence(&mut streams.unwrap().get_mut("music").unwrap()[0]);
            assert_eq!(heard(&status, &only(&status)), [false, false]);
        }
    }

    #[test]
    fn a_paused_player_follows_the_channel_chosen_for_it_meanwhile() {
        let mut status = status();
        let (one, other) = (channel(&status, 0), channel(&status, 1));
        let choose = |status: &mut DaemonStatus, to: Ulid| {
            status.audio.profile.application_routes[DeviceType::Source]
                .insert("music".into(), HashMap::from([("music".into(), to)]));
        };
        choose(&mut status, one);
        // Moved elsewhere by hand while it played.
        play(&mut status, "music", 7, Some(other));
        let seen = only(&status);
        status.audio.applications[DeviceType::Source].clear();
        assert_eq!(heard(&status, &seen), [false, true]);
        choose(&mut status, other);
        assert_eq!(heard(&status, &seen), [false, true]);
        choose(&mut status, one);
        status.audio.profile.application_routes[DeviceType::Source].clear();
        assert_eq!(heard(&status, &seen), [false, false], "no default device");
        status.audio.defaults_id[DeviceType::Target] = Some(one);
        assert_eq!(heard(&status, &seen), [true, false]);
    }

    #[test]
    fn a_stream_belongs_to_the_nearest_player_above_it() {
        let mut status = status();
        let to = Some(channel(&status, 0));
        // 10 is a browser that plays from 12 and has started the player 20; 30 is a program whose
        // helper 31 speaks for it; 40 plays and nobody speaks for it.
        for (name, pid) in [("web", 12), ("film", 20), ("app", 30), ("game", 40)] {
            play(&mut status, name, pid, to);
        }
        let parent = |pid| match pid {
            11 | 20 | 21 => Some(10),
            12 => Some(11),
            31 => Some(30),
            10 | 30 | 40 | 50 => Some(2),
            _ => Some(1),
        };
        let players = [("browser", 10), ("film", 20), ("helper", 31), ("mute", 50)];
        let players = players.map(|(id, pid)| (id.to_string(), pid));
        let owners = owners(&streams(&status), &players, parent);
        let names: Vec<_> = (owners.iter())
            .map(|(id, seen)| {
                (
                    id.as_str(),
                    seen.iter().map(|s| &*s.name).collect::<Vec<_>>(),
                )
            })
            .collect();
        let expected = [
            ("browser", vec!["web"]),
            ("film", vec!["film"]),
            ("helper", vec!["app"]),
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn a_process_knows_its_parent() {
        let own = std::process::id();
        assert_eq!(parent(own), Some(std::os::unix::process::parent_id()));
        assert_eq!(lineage(5, Some).len(), 64, "a loop ends");
    }
}
