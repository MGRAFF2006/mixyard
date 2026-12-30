//! How a Mixyard routing setup (`mixyard::Config`) becomes the engine daemon's
//! strips, mixes and sends. Pure: no daemon, no files.
//!
//! The daemon knows objects by name, so every Mixyard id becomes a daemon name:
//!
//! - a source becomes a source strip named after its id: a `mic` source a
//!   physical source with the microphone (PipeWire `node.name` = `deviceUid`)
//!   attached, an `app` or `call-return` source a virtual source that the
//!   application plays into (Mixyard does not move applications; choose the
//!   device in the system's sound settings);
//! - a mix becomes a daemon mix named after its id;
//! - an output becomes a target strip named after its id that plays its mix: a
//!   `device` output a physical target with that device attached, a
//!   `virtual-input` output a virtual target (a recording device);
//! - a send's level is its gain times its mix's master, in dB (−90 dB and below
//!   is silence); it is muted when the send or the master is muted;
//! - an output's gain becomes the target's volume (0–100, in 1 % steps on the
//!   daemon's volume curve) and its mute the target's mute.

use mixyard::{Config, Selector, Target};
use pipeweaver_profile::{MAX_MIX_NAME_LENGTH, MAX_MIXES, MAX_SEND_DB, MAX_SOURCES, MIN_SEND_DB};
use serde::Serialize;
use std::collections::BTreeMap;

/// The daemon's limit for strip names (`MAX_NODE_NAME_LENGTH`, in bytes).
pub const MAX_NODE_NAME_LENGTH: usize = 20;

/// Exponent of a virtual target's volume: PipeWire's channel volume is `(v/100)^3`.
const VIRTUAL_VOLUME_POWER: f64 = 3.0;
/// Exponent of a physical target's volume filter: `(v/100)^3.8`.
const PHYSICAL_VOLUME_POWER: f64 = 3.8;

/// The engine state a Config asks for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Desired {
    pub revision: u64,
    pub sources: Vec<DesiredSource>,
    /// Mix names, in Config order.
    pub mixes: Vec<String>,
    pub sends: Vec<DesiredSend>,
    /// The sources each mix must not have (call returns it excludes), by (source, mix).
    pub excluded: Vec<(String, String)>,
    pub targets: Vec<DesiredTarget>,
    /// What the engine does not do as the Config says.
    pub notes: Vec<Note>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesiredSource {
    pub name: String,
    /// The microphone's PipeWire `node.name` for a physical source; `None` for a virtual one.
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesiredSend {
    pub source: String,
    pub mix: String,
    pub gain_db: f32,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesiredTarget {
    pub name: String,
    /// The output device's PipeWire `node.name` for a physical target; `None` for a virtual one.
    pub device: Option<String>,
    pub mix: String,
    pub volume: u8,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Note {
    pub code: &'static str,
    pub subject: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MappingError {
    pub code: &'static str,
    pub message: String,
}

fn refuse(code: &'static str, message: String) -> MappingError {
    MappingError { code, message }
}

/// The PipeWire node name the daemon gives a strip (`mixyard_<name>`, lower case,
/// spaces as underscores). Two strips with the same node name would clash.
pub fn node_name(strip: &str) -> String {
    format!("mixyard {strip}").to_lowercase().replace(' ', "_")
}

fn check_strip_name(kind: &str, name: &str) -> Result<(), MappingError> {
    // The daemon names a new output's own mix after it and trims that name, so a
    // padded id could collide with a mix of the same name.
    let valid = !name.is_empty()
        && name.trim() == name
        && name.len() <= MAX_NODE_NAME_LENGTH
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(refuse(
            "unsupported-by-engine",
            format!(
                "{kind} id {name:?} cannot name an engine strip: use 1 to {MAX_NODE_NAME_LENGTH} \
                 bytes of letters, digits, spaces, '-' and '_', without leading or trailing \
                 spaces"
            ),
        ))
    }
}

fn check_mix_name(name: &str) -> Result<(), MappingError> {
    let trimmed = name.trim();
    if trimmed != name
        || name.is_empty()
        || name.chars().count() > MAX_MIX_NAME_LENGTH
        || name.parse::<ulid::Ulid>().is_ok()
    {
        return Err(refuse(
            "unsupported-by-engine",
            format!(
                "mix id {name:?} cannot name an engine mix: use 1 to {MAX_MIX_NAME_LENGTH} \
                 characters without leading or trailing spaces, not shaped like a ULID"
            ),
        ));
    }
    Ok(())
}

/// A send level in dB from a linear gain: silence at or below −90 dB.
pub fn gain_to_db(gain: f64) -> f32 {
    if gain <= 10f64.powf(f64::from(MIN_SEND_DB) / 20.0) {
        return MIN_SEND_DB;
    }
    // MAX_SEND_GAIN is +12 dB up to rounding; keep it inside the daemon's range.
    ((20.0 * gain.log10()) as f32).clamp(MIN_SEND_DB, MAX_SEND_DB)
}

/// A linear send gain from a level in dB (the inverse of [`gain_to_db`]).
pub fn db_to_gain(db: f32) -> f64 {
    if db <= MIN_SEND_DB {
        0.0
    } else {
        10f64.powf(f64::from(db) / 20.0)
    }
}

/// A target volume (0–100) for a linear output gain in [0, 1].
pub fn gain_to_volume(gain: f64, physical: bool) -> u8 {
    let power = if physical {
        PHYSICAL_VOLUME_POWER
    } else {
        VIRTUAL_VOLUME_POWER
    };
    (100.0 * gain.clamp(0.0, 1.0).powf(1.0 / power)).round() as u8
}

/// The linear gain a target volume gives.
pub fn volume_to_gain(volume: u8, physical: bool) -> f64 {
    let power = if physical {
        PHYSICAL_VOLUME_POWER
    } else {
        VIRTUAL_VOLUME_POWER
    };
    (f64::from(volume.min(100)) / 100.0).powf(power)
}

/// Map a Config to engine state, or refuse it when the engine cannot hold it.
pub fn desired(config: &Config) -> Result<Desired, MappingError> {
    config.validate().map_err(|e| refuse("invalid-policy", e))?;
    if config.sources.len() > MAX_SOURCES {
        return Err(refuse(
            "unsupported-by-engine",
            format!(
                "{} sources; the engine holds at most {MAX_SOURCES}",
                config.sources.len()
            ),
        ));
    }
    // The daemon gives every new output a mix of its own before it can play another, so
    // one mix stays free.
    if config.mixes.len() >= MAX_MIXES {
        return Err(refuse(
            "unsupported-by-engine",
            format!(
                "{} mixes; a profile can use at most {} (the engine holds {MAX_MIXES} and needs \
                 one free to add an output)",
                config.mixes.len(),
                MAX_MIXES - 1
            ),
        ));
    }

    // Sources and outputs share one namespace of PipeWire node names.
    let mut nodes: BTreeMap<String, String> = BTreeMap::new();
    let mut claim = |kind: &str, id: &str| -> Result<(), MappingError> {
        check_strip_name(kind, id)?;
        if let Some(other) = nodes.insert(node_name(id), id.to_string()) {
            return Err(refuse(
                "unsupported-by-engine",
                format!(
                    "{kind} id {id:?} and {other:?} would both be the engine node {:?}",
                    node_name(id)
                ),
            ));
        }
        Ok(())
    };

    let mut notes = Vec::new();
    let mut sources = Vec::new();
    for source in &config.sources {
        claim("source", &source.id)?;
        let device = match &source.selector {
            Selector::Mic { device_uid } => Some(device_uid.clone()),
            Selector::App { application_id } | Selector::CallReturn { application_id, .. } => {
                notes.push(Note {
                    code: "application-routing-manual",
                    subject: source.id.clone(),
                    message: format!(
                        "a profile does not move {application_id}: choose where it goes once, \
                         in the UI or with `mixyard apps route APPLICATION '{}'`",
                        source.id
                    ),
                });
                None
            }
        };
        sources.push(DesiredSource {
            name: source.id.clone(),
            device,
        });
    }

    let mut mixes = Vec::new();
    for mix in &config.mixes {
        check_mix_name(&mix.id)?;
        if mix.channels != 2 {
            notes.push(Note {
                code: "mix-rendered-stereo",
                subject: mix.id.clone(),
                message: format!(
                    "the engine renders every mix in stereo; this mix asks for {} channel(s)",
                    mix.channels
                ),
            });
        }
        if mix.sample_rate_hz != 48_000 {
            notes.push(Note {
                code: "mix-follows-graph-rate",
                subject: mix.id.clone(),
                message: format!(
                    "the engine renders at the PipeWire graph rate, not the {} Hz this mix asks for",
                    mix.sample_rate_hz
                ),
            });
        }
        mixes.push(mix.id.clone());
    }

    let sends = config
        .sends
        .iter()
        .map(|send| {
            let mix = config
                .mixes
                .iter()
                .find(|m| m.id == send.mix)
                .expect("validated: every send names a mix");
            DesiredSend {
                source: send.source.clone(),
                mix: send.mix.clone(),
                gain_db: gain_to_db(send.gain * mix.master.gain),
                muted: send.mute || mix.master.mute,
            }
        })
        .collect();

    let excluded = (config.sources.iter())
        .filter_map(|source| match &source.selector {
            Selector::CallReturn { group, .. } => Some((source, group)),
            _ => None,
        })
        .flat_map(|(source, group)| {
            let mixes = (config.mixes.iter()).filter(|m| m.exclude_groups.contains(group));
            mixes.map(|mix| (source.id.clone(), mix.id.clone()))
        })
        .collect();

    let mut targets = Vec::new();
    for output in &config.outputs {
        claim("output", &output.id)?;
        let device = match &output.target {
            Target::Device { device_uid } => Some(device_uid.clone()),
            Target::VirtualInput { .. } => None,
        };
        let volume = gain_to_volume(output.gain, device.is_some());
        let applied = volume_to_gain(volume, device.is_some());
        if (applied - output.gain).abs() > 1e-9 {
            notes.push(Note {
                code: "output-gain-quantized",
                subject: output.id.clone(),
                message: format!(
                    "output gain {} becomes volume {volume} %, a gain of {applied:.4}",
                    output.gain
                ),
            });
        }
        targets.push(DesiredTarget {
            name: output.id.clone(),
            device,
            mix: output.mix.clone(),
            volume,
            muted: output.mute,
        });
    }

    if !config.media_controls.is_empty() {
        notes.push(Note {
            code: "media-controls-not-applied",
            subject: "mediaControls".into(),
            message: "the engine has no media controls; they are kept in the profile only".into(),
        });
    }

    Ok(Desired {
        revision: config.revision,
        sources,
        mixes,
        sends,
        excluded,
        targets,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(value: serde_json::Value) -> Config {
        serde_json::from_value(value).unwrap()
    }

    fn base() -> serde_json::Value {
        json!({
            "schemaVersion": 2, "revision": 4,
            "sources": [
                {"id": "voice", "selector": {"kind": "mic", "deviceUid": "alsa_input.usb-mic"}},
                {"id": "music", "selector": {"kind": "app", "applicationId": "app:music"}}
            ],
            "mixes": [
                {"id": "stream", "name": "Stream", "channels": 2},
                {"id": "phones", "name": "Headphones", "channels": 2, "master": {"gain": 0.5}}
            ],
            "sends": [
                {"source": "voice", "mix": "stream", "gain": 1},
                {"source": "music", "mix": "stream", "gain": 0.5},
                {"source": "music", "mix": "phones", "gain": 1, "mute": true}
            ],
            "outputs": [
                {"id": "stream-in", "mix": "stream",
                 "target": {"kind": "virtual-input", "endpointId": "e:stream"}, "gain": 1},
                {"id": "headphones", "mix": "phones",
                 "target": {"kind": "device", "deviceUid": "alsa_output.phones"}, "gain": 0.5}
            ]
        })
    }

    #[test]
    fn every_config_object_becomes_a_named_engine_object() {
        let d = desired(&config(base())).unwrap();
        assert_eq!(d.revision, 4);
        assert_eq!(
            d.sources,
            vec![
                DesiredSource {
                    name: "voice".into(),
                    device: Some("alsa_input.usb-mic".into())
                },
                DesiredSource {
                    name: "music".into(),
                    device: None
                },
            ]
        );
        assert_eq!(d.mixes, vec!["stream", "phones"]);
        assert_eq!(d.targets[0].device, None);
        assert_eq!(d.targets[0].mix, "stream");
        assert_eq!(d.targets[1].device.as_deref(), Some("alsa_output.phones"));
        assert_eq!(d.targets[1].mix, "phones");
    }

    #[test]
    fn send_levels_include_the_mix_master_and_its_mute() {
        let d = desired(&config(base())).unwrap();
        let send = |s: &str, m: &str| {
            d.sends
                .iter()
                .find(|x| x.source == s && x.mix == m)
                .unwrap()
        };
        assert_eq!(send("voice", "stream").gain_db, 0.0);
        assert!((send("music", "stream").gain_db - (-6.0206)).abs() < 1e-3);
        // 1.0 send into a mix with master 0.5: -6.02 dB, and the send's own mute stays.
        assert!((send("music", "phones").gain_db - (-6.0206)).abs() < 1e-3);
        assert!(send("music", "phones").muted);

        let mut muted_master = base();
        muted_master["mixes"][0]["master"] = json!({"gain": 1, "mute": true});
        let d = desired(&config(muted_master)).unwrap();
        assert!(
            d.sends
                .iter()
                .filter(|s| s.mix == "stream")
                .all(|s| s.muted)
        );
    }

    #[test]
    fn silent_and_boosted_sends_stay_inside_the_engine_range() {
        assert_eq!(gain_to_db(0.0), MIN_SEND_DB);
        assert_eq!(gain_to_db(1e-6), MIN_SEND_DB);
        assert_eq!(gain_to_db(mixyard::MAX_SEND_GAIN), MAX_SEND_DB);
        assert!((db_to_gain(-6.0) - 0.501187).abs() < 1e-6);
        assert_eq!(db_to_gain(MIN_SEND_DB), 0.0);
    }

    #[test]
    fn output_gain_becomes_the_volume_on_each_target_kind_curve() {
        // Full and zero gain are exact on both curves.
        for physical in [false, true] {
            assert_eq!(gain_to_volume(1.0, physical), 100);
            assert_eq!(gain_to_volume(0.0, physical), 0);
        }
        // Half amplitude: (79/100)^3 = 0.493 on a virtual target, (83/100)^3.8 = 0.493 on a physical one.
        assert_eq!(gain_to_volume(0.5, false), 79);
        assert_eq!(gain_to_volume(0.5, true), 83);
        let d = desired(&config(base())).unwrap();
        assert_eq!(d.targets[0].volume, 100);
        assert_eq!(d.targets[1].volume, 83);
        assert!(
            d.notes
                .iter()
                .any(|n| n.code == "output-gain-quantized" && n.subject == "headphones")
        );
    }

    #[test]
    fn ids_the_engine_cannot_name_are_refused() {
        for (path, id) in [
            ("/sources/0/id", "voice.main"),
            ("/sources/0/id", "a-source-id-over-20-bytes"),
            ("/outputs/0/id", "out:1"),
            // The daemon trims the name of the output's own mix: "Stream" would clash.
            ("/outputs/0/id", "Stream "),
        ] {
            let mut value = base();
            *value.pointer_mut(path).unwrap() = json!(id);
            // Keep references consistent so only the name is at fault.
            if path.starts_with("/sources") {
                value["sends"][0]["source"] = json!(id);
            }
            let error = desired(&config(value)).unwrap_err();
            assert_eq!(error.code, "unsupported-by-engine", "{id}");
        }
        let mut value = base();
        value["mixes"][0]["id"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        for send in value["sends"].as_array_mut().unwrap() {
            if send["mix"] == "stream" {
                send["mix"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAV");
            }
        }
        value["outputs"][0]["mix"] = json!("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        assert_eq!(
            desired(&config(value)).unwrap_err().code,
            "unsupported-by-engine"
        );
    }

    #[test]
    fn a_source_and_an_output_that_share_a_node_name_are_refused() {
        let mut value = base();
        // "Stream In" and "stream-in" differ, but "Stream_In" and "stream_in" are one node.
        value["outputs"][0]["id"] = json!("stream_in");
        value["sources"][1]["id"] = json!("Stream In");
        for send in value["sends"].as_array_mut().unwrap() {
            if send["source"] == "music" {
                send["source"] = json!("Stream In");
            }
        }
        let error = desired(&config(value)).unwrap_err();
        assert_eq!(error.code, "unsupported-by-engine");
        assert!(
            error.message.contains("mixyard_stream_in"),
            "{}",
            error.message
        );
    }

    #[test]
    fn an_invalid_config_is_a_policy_error() {
        let mut value = base();
        value["sends"][0]["gain"] = json!(5.0);
        assert_eq!(desired(&config(value)).unwrap_err().code, "invalid-policy");
    }

    #[test]
    fn what_the_engine_cannot_honour_is_noted() {
        let mut value = base();
        value["mixes"][0]["channels"] = json!(1);
        value["mediaControls"] = json!([{"deviceUid": "alsa_output.phones",
            "policy": {"mode": "os-default"}}]);
        let d = desired(&config(value)).unwrap();
        let codes: Vec<_> = d.notes.iter().map(|n| n.code).collect();
        assert!(codes.contains(&"mix-rendered-stereo"));
        assert!(codes.contains(&"media-controls-not-applied"));
        assert!(codes.contains(&"application-routing-manual"));
    }

    #[test]
    fn the_example_profile_maps_to_the_engine() {
        let example = include_str!("../../../../examples/config.json");
        let d = desired(&serde_json::from_str(example).unwrap()).unwrap();
        assert_eq!(d.sources.len(), 4);
        assert_eq!(d.mixes.len(), 6);
        assert_eq!(d.targets.len(), 7);
        assert!(
            d.sends
                .iter()
                .any(|s| s.source == "spotify" && s.mix == "monitor")
        );
    }

    #[test]
    fn a_profile_keeps_one_engine_mix_free_for_new_outputs() {
        let mut value = base();
        let mixes: Vec<_> = (0..MAX_MIXES - 1)
            .map(|i| json!({"id": format!("m{i}"), "name": format!("M{i}"), "channels": 2}))
            .collect();
        value["mixes"] = json!(mixes);
        value["sends"] = json!([]);
        value["outputs"][0]["mix"] = json!("m0");
        value["outputs"][1]["mix"] = json!("m1");
        assert!(desired(&config(value.clone())).is_ok());
        value["mixes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "one-more", "name": "One more", "channels": 2}));
        assert_eq!(
            desired(&config(value)).unwrap_err().code,
            "unsupported-by-engine"
        );
    }

    #[test]
    fn a_call_stays_out_of_the_mixes_that_exclude_it() {
        let mut value = base();
        value["sources"].as_array_mut().unwrap().push(json!({
            "id": "caller",
            "selector": {"kind": "call-return", "applicationId": "app:call", "group": "work"}
        }));
        assert!(desired(&config(value.clone())).unwrap().excluded.is_empty());
        value["mixes"][0]["excludeGroups"] = json!(["work"]);
        assert_eq!(
            desired(&config(value)).unwrap().excluded,
            [("caller".to_string(), "stream".to_string())]
        );
    }
}
