//! One-way migration of A/B profiles (version 1, upstream Pipeweaver's
//! layout) to the N-mix matrix (version 2).
//!
//! Version 1 gave every source two volume banks, A and B, a set of targets
//! per source (routes), and every target one bank. Version 2 has explicit
//! mixes and per-send levels. The migration keeps what every target hears:
//!
//! - Targets on the same bank with the same routed sources and the same mute
//!   button coverage hear the same audio, so they share one mix. Every other
//!   target gets its own mix, named after its targets.
//! - A routed source becomes a send at `76 * log10(v / 100)` dB, where `v` is
//!   its 0-100 volume on the target's bank (the same curve as Pipeweaver's
//!   volume filter). A volume of 0 becomes a muted send at -90 dB.
//! - A source not routed to a target has no send to that target's mix.
//! - Mute button lists name targets in version 1 and mixes in version 2.
//! - A/B volume linking has no equivalent and is dropped.
//! - Virtual source node volumes start at 100: their old value mirrored bank
//!   A, which now lives in the sends.

use crate::{MAX_MIX_NAME_LENGTH, MAX_MIXES, MAX_SOURCES, MIN_SEND_DB, PROFILE_VERSION};
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use ulid::Ulid;

/// The original A/B profile is copied once to `<profile path>` + this suffix
/// before it is migrated.
pub const AB_BACKUP_SUFFIX: &str = ".ab-backup";

const BUTTONS: [&str; 2] = ["TargetA", "TargetB"];

#[derive(Debug, PartialEq)]
pub enum MigrateError {
    /// Written by a newer Mixyard.
    Newer(u64),
    Malformed(String),
    /// Needs more mixes or sources than the matrix has. Migrating anyway
    /// would have to merge targets that hear different audio.
    TooLarge(String),
    /// Version 1 could read it, but what it meant depends on something the
    /// file no longer shows (the order of its keys). Migrating would guess.
    Ambiguous(String),
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrateError::Newer(v) => write!(
                f,
                "profile version {v} is newer than this build ({PROFILE_VERSION})"
            ),
            MigrateError::Malformed(e) => write!(f, "profile is malformed: {e}"),
            MigrateError::TooLarge(e) => write!(f, "profile does not fit the mix matrix: {e}"),
            MigrateError::Ambiguous(e) => write!(f, "profile cannot be migrated as it is: {e}"),
        }
    }
}

impl std::error::Error for MigrateError {}

fn malformed(what: &str) -> MigrateError {
    MigrateError::Malformed(what.to_string())
}

/// Bring a profile's JSON to [`PROFILE_VERSION`]. Returns the new JSON and
/// whether anything changed. `new_id` names created mixes.
pub fn migrate_to_current(
    mut profile: Value,
    new_id: &mut dyn FnMut() -> Ulid,
) -> Result<(Value, bool), MigrateError> {
    let version = match profile.get("version") {
        // Version 1 had no mixes or sends: such a file lost its version, and
        // migrating it again would drop them.
        None if profile.get("mixes").is_some() || profile.get("sends").is_some() => {
            return Err(malformed("version (missing, but the profile has mixes)"));
        }
        None => 1,
        Some(v) => v.as_u64().ok_or_else(|| malformed("version"))?,
    };
    match version {
        v if v > PROFILE_VERSION as u64 => Err(MigrateError::Newer(v)),
        v if v == PROFILE_VERSION as u64 => Ok((profile, false)),
        _ => {
            v1_to_v2(&mut profile, new_id)?;
            Ok((profile, true))
        }
    }
}

struct Source {
    id: String,
    volume: HashMap<String, u64>,
    /// Button -> targets, only for non-empty lists.
    mute_targets: HashMap<String, BTreeSet<String>>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Hears {
    bank: String,
    routed: Vec<String>,
    /// (source, button) pairs whose non-empty list names this target.
    covered_by: Vec<(String, String)>,
}

/// An id as migration compares it: version 1 read ids as ULIDs, which take
/// either case, so the same id may be spelled in upper case in one place and
/// lower case in another. Anything that is not a ULID is kept as it is.
fn canonical_id(id: &str) -> String {
    id.parse::<Ulid>()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| id.to_string())
}

fn id_of(device: &Value) -> Result<String, MigrateError> {
    device
        .pointer("/description/id")
        .and_then(Value::as_str)
        .map(canonical_id)
        .ok_or_else(|| malformed("device without description.id"))
}

fn name_of(device: &Value) -> String {
    device
        .pointer("/description/name")
        .and_then(Value::as_str)
        .unwrap_or("Mix")
        .to_string()
}

fn devices<'a>(profile: &'a Value, side: &str) -> Vec<&'a Value> {
    ["physical_devices", "virtual_devices"]
        .iter()
        .filter_map(|kind| profile.pointer(&format!("/devices/{side}/{kind}")))
        .filter_map(Value::as_array)
        .flatten()
        .collect()
}

/// The A/B routes (source id → target ids). Missing or null means none; any
/// other shape is malformed, so a migration never silently drops routing.
fn read_routes(profile: &Value) -> Result<HashMap<String, HashSet<String>>, MigrateError> {
    let routes = match profile.get("routes") {
        None | Some(Value::Null) => return Ok(HashMap::new()),
        Some(routes) => routes
            .as_object()
            .ok_or_else(|| malformed("routes is not an object"))?,
    };
    let mut result = HashMap::new();
    for (source, targets) in routes {
        let targets = targets
            .as_array()
            .ok_or_else(|| malformed("a route's targets are not a list"))?
            .iter()
            .map(|target| target.as_str().map(canonical_id))
            .collect::<Option<HashSet<_>>>()
            .ok_or_else(|| malformed("a route target is not an id"))?;
        // Version 1 kept the last of two keys naming the same source, in file
        // order, which this parsed map no longer has; refuse a profile where
        // that choice matters (fix the file by hand, then start again).
        match result.entry(canonical_id(source)) {
            Entry::Vacant(entry) => {
                entry.insert(targets);
            }
            Entry::Occupied(entry) if *entry.get() == targets => {}
            Entry::Occupied(_) => {
                return Err(MigrateError::Ambiguous(format!(
                    "two route keys name source {source} with different targets"
                )));
            }
        }
    }
    Ok(result)
}

fn read_sources(profile: &Value) -> Result<Vec<Source>, MigrateError> {
    let mut sources = vec![];
    for device in devices(profile, "sources") {
        let mut volume = HashMap::new();
        if let Some(banks) = device.pointer("/volumes/volume").and_then(Value::as_object) {
            for (bank, v) in banks {
                // Version 1 read a bank volume as a u8 and refused anything else.
                let v = v
                    .as_u64()
                    .filter(|v| *v <= u64::from(u8::MAX))
                    .ok_or_else(|| malformed("a bank volume is not a number from 0 to 255"))?;
                volume.insert(bank.clone(), v.min(100));
            }
        }
        let mut mute_targets = HashMap::new();
        for button in BUTTONS {
            let list: BTreeSet<String> = device
                .pointer(&format!("/mute_states/mute_targets/{button}"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(canonical_id)
                .collect();
            if !list.is_empty() {
                mute_targets.insert(button.to_string(), list);
            }
        }
        sources.push(Source {
            id: id_of(device)?,
            volume,
            mute_targets,
        });
    }
    Ok(sources)
}

/// `76 * log10(v / 100)` dB, the inverse of Pipeweaver's volume curve
/// (gain = (v / 100)^3.8), limited to the send range.
fn send_level(volume: u64) -> (f32, bool) {
    if volume == 0 {
        return (MIN_SEND_DB, true);
    }
    let db = 76.0 * (volume.min(100) as f64 / 100.0).log10();
    ((db as f32).max(MIN_SEND_DB), false)
}

fn mix_name(names: &[String], taken: &HashSet<String>) -> String {
    let joined = names.join(" + ");
    let base: String = joined.chars().take(MAX_MIX_NAME_LENGTH).collect();
    // A mix name must not read as an id (clients take either).
    let base = if base.trim().is_empty() || base.trim().parse::<Ulid>().is_ok() {
        "Mix".to_string()
    } else {
        base.trim().to_string()
    };
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| {
            let suffix = format!(" {n}");
            let keep = MAX_MIX_NAME_LENGTH - suffix.chars().count();
            format!("{}{suffix}", base.chars().take(keep).collect::<String>())
        })
        .find(|name| !taken.contains(name))
        .expect("an unused name exists")
}

fn v1_to_v2(profile: &mut Value, new_id: &mut dyn FnMut() -> Ulid) -> Result<(), MigrateError> {
    if !profile.is_object() {
        return Err(malformed("not an object"));
    }
    let sources = read_sources(profile)?;
    if sources.len() > MAX_SOURCES {
        return Err(MigrateError::TooLarge(format!(
            "{} sources, at most {MAX_SOURCES}",
            sources.len()
        )));
    }
    let routes = read_routes(profile)?;

    // What every target hears, in profile order.
    let mut targets: Vec<(String, String, Hears)> = vec![];
    for device in devices(profile, "targets") {
        let id = id_of(device)?;
        // Version 1 banks are A and B; anything else (a version 2 mix id) is
        // not a version 1 profile.
        let bank = match device.get("mix") {
            None | Some(Value::Null) => "A",
            Some(Value::String(bank)) if bank == "A" || bank == "B" => bank,
            Some(_) => return Err(malformed("target mix (not A or B)")),
        }
        .to_string();
        let routed = sources
            .iter()
            .filter(|s| routes.get(&s.id).is_some_and(|t| t.contains(&id)))
            .map(|s| s.id.clone())
            .collect();
        let covered_by = sources
            .iter()
            .flat_map(|s| {
                BUTTONS
                    .iter()
                    .filter(|&&button| {
                        s.mute_targets
                            .get(button)
                            .is_some_and(|list| list.contains(&id))
                    })
                    .map(|&button| (s.id.clone(), button.to_string()))
            })
            .collect();
        let hears = Hears {
            bank,
            routed,
            covered_by,
        };
        targets.push((id, name_of(device), hears));
    }

    // One mix per distinct Hears, in order of first appearance.
    let mut groups: Vec<(Hears, Vec<String>, Vec<String>)> = vec![];
    for (id, name, hears) in &targets {
        match groups.iter_mut().find(|(h, _, _)| h == hears) {
            Some((_, ids, names)) => {
                ids.push(id.clone());
                names.push(name.clone());
            }
            None => groups.push((hears.clone(), vec![id.clone()], vec![name.clone()])),
        }
    }
    if groups.len() > MAX_MIXES {
        return Err(MigrateError::TooLarge(format!(
            "targets hear {} different mixes, at most {MAX_MIXES}",
            groups.len()
        )));
    }
    let mut mix_of_target: HashMap<String, String> = HashMap::new();
    let mut mixes = vec![];
    let mut sends = vec![];
    let mut taken = HashSet::new();
    for (hears, ids, names) in &groups {
        let mix = new_id().to_string();
        let name = mix_name(names, &taken);
        taken.insert(name.clone());
        mixes.push(json!({ "id": mix, "name": name }));
        for target in ids {
            mix_of_target.insert(target.clone(), mix.clone());
        }
        for source in sources.iter().filter(|s| hears.routed.contains(&s.id)) {
            let volume = source.volume.get(&hears.bank).copied().unwrap_or(100);
            let (gain_db, muted) = send_level(volume);
            sends.push(json!({
                "source": source.id,
                "mix": mix,
                "gain_db": gain_db,
                "muted": muted,
            }));
        }
    }

    // Rewrite targets, sources and the top level.
    for kind in ["physical_devices", "virtual_devices"] {
        let pointer = format!("/devices/targets/{kind}");
        for device in profile
            .pointer_mut(&pointer)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let id = id_of(device)?;
            let mix = mix_of_target
                .get(&id)
                .cloned()
                .ok_or_else(|| malformed("target without a mix"))?;
            device["mix"] = Value::String(mix);
        }
    }
    for kind in ["physical_devices", "virtual_devices"] {
        let pointer = format!("/devices/sources/{kind}");
        for device in profile
            .pointer_mut(&pointer)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let object = device
                .as_object_mut()
                .ok_or_else(|| malformed("source is not an object"))?;
            object.remove("volumes");
            if kind == "virtual_devices" {
                object.insert("volume".into(), json!(100));
            }
            migrate_mute_lists(object, &mix_of_target);
        }
    }

    let object = profile.as_object_mut().expect("checked above");
    object.remove("routes");
    object.insert("version".into(), json!(PROFILE_VERSION));
    object.insert("mixes".into(), Value::Array(mixes));
    object.insert("sends".into(), Value::Array(sends));
    Ok(())
}

/// Turn a source's per-button target lists into mix lists. A list whose
/// targets all vanished would read as "mute to all" in version 2, so its
/// button is released instead (it muted nothing).
fn migrate_mute_lists(source: &mut Map<String, Value>, mix_of_target: &HashMap<String, String>) {
    let Some(states) = source.get_mut("mute_states").and_then(Value::as_object_mut) else {
        return;
    };
    let mut released = vec![];
    if let Some(lists) = states
        .get_mut("mute_targets")
        .and_then(Value::as_object_mut)
    {
        for (button, list) in lists.iter_mut() {
            let Some(targets) = list.as_array() else {
                continue;
            };
            if targets.is_empty() {
                continue;
            }
            let mixes: BTreeSet<String> = targets
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|t| mix_of_target.get(&canonical_id(t)).cloned())
                .collect();
            if mixes.is_empty() {
                released.push(button.clone());
            }
            *list = Value::Array(mixes.into_iter().map(Value::String).collect());
        }
    }
    if let Some(active) = states.get_mut("mute_state").and_then(Value::as_array_mut) {
        active.retain(|b| b.as_str().is_none_or(|b| !released.iter().any(|r| r == b)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_curve_matches_the_decision() {
        assert_eq!(send_level(100), (0.0, false));
        assert_eq!(send_level(0), (MIN_SEND_DB, true));
        let (db, muted) = send_level(50);
        assert!(!muted);
        assert!((db - (76.0 * 0.5f64.log10()) as f32).abs() < 1e-6, "{db}");
        // Below about 6.6 the curve passes -90 dB: silent but not muted.
        assert_eq!(send_level(5), (MIN_SEND_DB, false));
        assert!(send_level(7).0 > MIN_SEND_DB);
        assert_eq!(send_level(250), (0.0, false), "above 100 counts as 100");
    }

    #[test]
    fn a_profile_beyond_the_matrix_is_refused_not_merged() {
        let mut ids = Ulid::generate;
        let device = |id: String| json!({ "description": { "id": id, "name": "D" } });
        let v1 = |sources: usize, targets: usize| {
            let source_ids: Vec<String> =
                (0..sources).map(|_| Ulid::generate().to_string()).collect();
            let target_ids: Vec<String> =
                (0..targets).map(|_| Ulid::generate().to_string()).collect();
            // Source i plays only into target i: every target hears different audio.
            let routes: Map<String, Value> = source_ids
                .iter()
                .zip(&target_ids)
                .map(|(s, t)| (s.clone(), json!([t])))
                .collect();
            json!({
                "devices": {
                    "sources": { "virtual_devices": source_ids.iter().cloned().map(device).collect::<Vec<_>>() },
                    "targets": { "virtual_devices": target_ids.iter().cloned().map(device).collect::<Vec<_>>() },
                },
                "routes": routes,
            })
        };
        assert!(migrate_to_current(v1(MAX_MIXES, MAX_MIXES), &mut ids).is_ok());
        assert!(matches!(
            migrate_to_current(v1(MAX_MIXES + 1, MAX_MIXES + 1), &mut ids),
            Err(MigrateError::TooLarge(_))
        ));
        assert!(matches!(
            migrate_to_current(v1(MAX_SOURCES + 1, 1), &mut ids),
            Err(MigrateError::TooLarge(_))
        ));
    }

    #[test]
    fn current_and_newer_versions() {
        let mut ids = || Ulid::nil();
        let v2 = json!({ "version": 2, "devices": {} });
        assert_eq!(migrate_to_current(v2.clone(), &mut ids), Ok((v2, false)));
        assert_eq!(
            migrate_to_current(json!({ "version": 3 }), &mut ids),
            Err(MigrateError::Newer(3))
        );
        assert!(matches!(
            migrate_to_current(json!({ "version": "two" }), &mut ids),
            Err(MigrateError::Malformed(_))
        ));
        assert!(matches!(
            migrate_to_current(json!([]), &mut ids),
            Err(MigrateError::Malformed(_))
        ));
    }

    #[test]
    fn malformed_routes_are_refused_not_dropped() {
        let mut ids = || Ulid::nil();
        for routes in [
            json!("A"),
            json!({ "s": "t" }),
            json!({ "s": [1] }),
            json!({ "s": ["t", null] }),
        ] {
            assert!(
                matches!(
                    migrate_to_current(json!({ "version": 1, "routes": routes }), &mut ids),
                    Err(MigrateError::Malformed(_))
                ),
                "routes {routes}"
            );
        }
        for routes in [json!(null), json!({}), json!({ "s": [] })] {
            assert!(
                migrate_to_current(json!({ "version": 1, "routes": routes }), &mut ids).is_ok(),
                "routes {routes}"
            );
        }
    }

    /// A version 2 profile that lost its version is refused, not migrated
    /// again (which would drop its mixes and sends).
    #[test]
    fn a_v2_profile_without_a_version_is_refused() {
        let mut ids = || Ulid::nil();
        for profile in [
            json!({ "mixes": [] }),
            json!({ "sends": [] }),
            json!({ "devices": { "targets": { "virtual_devices": [
                { "description": { "id": "01H00000000000000000000000" },
                  "mix": "01H00000000000000000000001" }
            ] } } }),
        ] {
            assert!(
                matches!(
                    migrate_to_current(profile.clone(), &mut ids),
                    Err(MigrateError::Malformed(_))
                ),
                "{profile}"
            );
        }
    }

    #[test]
    fn case_variant_route_keys_must_agree() {
        let mut ids = || Ulid::nil();
        let source = "01H00000000000000000000AAA";
        let lower = source.to_lowercase();
        let t1 = "01H00000000000000000000BBB";
        let t2 = "01H00000000000000000000CCC";
        let conflicting = json!({ source: [t1], lower.clone(): [t2] });
        assert!(matches!(
            migrate_to_current(json!({ "version": 1, "routes": conflicting }), &mut ids),
            Err(MigrateError::Ambiguous(_))
        ));
        let same = json!({ source: [t1], lower: [t1.to_lowercase()] });
        assert!(migrate_to_current(json!({ "version": 1, "routes": same }), &mut ids).is_ok());
    }

    /// Version 1 read ids as ULIDs, in either case: a route or mute list that
    /// spells an id in lower case still names that device.
    #[test]
    fn ids_match_in_either_case() {
        let mut next = 0u128;
        let mut ids = || {
            next += 1;
            Ulid(next)
        };
        let source = "01H00000000000000000000AAA";
        let target = "01H00000000000000000000BBB";
        let profile = json!({
            "version": 1,
            "devices": {
                "sources": { "virtual_devices": [{
                    "description": { "id": source, "name": "Mic" },
                    "mute_states": {
                        "mute_state": ["TargetA"],
                        "mute_targets": { "TargetA": [target.to_lowercase()], "TargetB": [] }
                    }
                }] },
                "targets": { "virtual_devices": [{
                    "description": { "id": target, "name": "Stream" },
                    "mix": "A"
                }] },
            },
            "routes": { source.to_lowercase(): [target.to_lowercase()] },
        });
        let (v2, changed) = migrate_to_current(profile, &mut ids).unwrap();
        assert!(changed);
        let mix = v2.pointer("/mixes/0/id").and_then(Value::as_str).unwrap();
        assert_eq!(
            v2["sends"],
            json!([{ "source": source, "mix": mix, "gain_db": 0.0, "muted": false }])
        );
        let states = v2
            .pointer("/devices/sources/virtual_devices/0/mute_states")
            .unwrap();
        assert_eq!(states["mute_targets"]["TargetA"], json!([mix]));
        assert_eq!(states["mute_state"], json!(["TargetA"]));
    }

    #[test]
    fn mix_names_are_unique_and_bounded() {
        let mut taken = HashSet::new();
        let long = vec!["x".repeat(40)];
        let first = mix_name(&long, &taken);
        assert_eq!(first.chars().count(), MAX_MIX_NAME_LENGTH);
        taken.insert(first.clone());
        let second = mix_name(&long, &taken);
        assert_ne!(first, second);
        assert!(second.ends_with(" 2"));
        assert_eq!(second.chars().count(), MAX_MIX_NAME_LENGTH);
        assert_eq!(
            mix_name(&["A".into(), "B".into()], &HashSet::new()),
            "A + B"
        );
    }
}
