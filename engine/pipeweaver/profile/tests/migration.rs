//! A/B (version 1) to matrix (version 2) profile migration against golden
//! fixtures, plus an independent check that every target hears the same
//! sources at the same levels before and after.
//!
//! Regenerate the expected files with `BLESS=1 cargo test -p
//! mixyard-engine-profile --test migration` and review the diff by hand.

use mixyard_engine_profile::{MIN_SEND_DB, PROFILE_VERSION, Profile, migrate_to_current};
use pipeweaver_shared::MuteTarget;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use ulid::Ulid;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn read(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixture(name)).unwrap()).unwrap()
}

/// Mix ids 1, 2, 3, ... so the expected files are stable.
fn counter() -> impl FnMut() -> Ulid {
    let mut n = 0u128;
    move || {
        n += 1;
        Ulid::from_parts(0, n)
    }
}

/// Migrate `v1-<name>.json` and compare with `v2-<name>.json`.
fn golden(name: &str) -> (Value, Profile) {
    let v1 = read(&format!("v1-{name}.json"));
    let (v2, changed) = migrate_to_current(v1, &mut counter()).unwrap();
    assert!(changed);
    let expected = format!("v2-{name}.json");
    if std::env::var_os("BLESS").is_some() {
        let text = serde_json::to_string_pretty(&v2).unwrap() + "\n";
        std::fs::write(fixture(&expected), text).unwrap();
    }
    assert_eq!(
        v2,
        read(&expected),
        "{expected} differs; see the module docs"
    );

    // The result is a valid, consistent version 2 profile, and migrating it
    // again changes nothing.
    let mut profile: Profile = serde_json::from_value(v2.clone()).unwrap();
    assert_eq!(profile.version, PROFILE_VERSION);
    assert!(
        profile.repair_matrix().unwrap().is_empty(),
        "{:?}",
        profile.repair_matrix()
    );
    let (again, changed) = migrate_to_current(v2.clone(), &mut counter()).unwrap();
    assert!(!changed);
    assert_eq!(again, v2);
    (v2, profile)
}

const MIC: &str = "01J000000000000000000000A1";
const SYS: &str = "01J000000000000000000000A2";
const BRW: &str = "01J000000000000000000000A3";
const HP: &str = "01J000000000000000000000B1";
const REC: &str = "01J000000000000000000000B2";
const STR: &str = "01J000000000000000000000B3";
const VOD: &str = "01J000000000000000000000B4";
const CHAT: &str = "01J000000000000000000000B5";

fn id(s: &str) -> Ulid {
    s.parse().unwrap()
}

/// What a version 1 target heard from a source, computed from the version 1
/// JSON alone: routed, not cut by an active mute button (an empty button
/// list mutes everywhere, a non-empty one only the listed targets), at
/// Pipeweaver's volume-filter gain (v / 100)^3.8.
fn v1_gain(v1: &Value, source: &str, target: &str) -> f64 {
    let routed = v1["routes"][source]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t == target));
    let device = ["physical_devices", "virtual_devices"]
        .iter()
        .flat_map(|k| v1["devices"]["sources"][k].as_array().unwrap())
        .find(|d| d["description"]["id"] == source)
        .unwrap();
    let states = &device["mute_states"];
    let muted = states["mute_state"]
        .as_array()
        .unwrap()
        .iter()
        .any(|button| {
            let list = states["mute_targets"][button.as_str().unwrap()]
                .as_array()
                .unwrap();
            list.is_empty() || list.iter().any(|t| t == target)
        });
    let bank = ["physical_devices", "virtual_devices"]
        .iter()
        .flat_map(|k| v1["devices"]["targets"][k].as_array().unwrap())
        .find(|d| d["description"]["id"] == target)
        .unwrap()["mix"]
        .as_str()
        .unwrap();
    let volume = device["volumes"]["volume"][bank].as_f64().unwrap();
    if routed && !muted {
        (volume / 100.0).powf(3.8)
    } else {
        0.0
    }
}

fn v2_gain(profile: &Profile, source: &str, target: &str) -> f64 {
    let mix = profile.target_mix(id(target)).unwrap();
    let gains = profile.effective_gains();
    gains
        .get(&(id(source), mix))
        .map_or(0.0, |gain| *gain as f64)
}

#[test]
fn four_targets_on_two_banks_keep_what_every_target_hears() {
    let v1 = read("v1-four-banks.json");
    let (v2, profile) = golden("four-banks");

    for target in [HP, REC, STR, VOD, CHAT] {
        for source in [MIC, SYS, BRW] {
            let before = v1_gain(&v1, source, target);
            let after = v2_gain(&profile, source, target);
            assert!(
                (before - after).abs() <= 1e-5 * before.max(1e-3),
                "{source} -> {target}: v1 {before}, v2 {after}"
            );
        }
    }

    // Grouping: same bank, routes and mute coverage share a mix.
    let mix = |t| profile.target_mix(id(t)).unwrap();
    assert_eq!(mix(REC), mix(STR));
    let distinct = [mix(HP), mix(REC), mix(VOD), mix(CHAT)];
    for (i, a) in distinct.iter().enumerate() {
        assert!(!distinct[i + 1..].contains(a));
    }
    let names: Vec<&str> = profile.mixes.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        ["Headphones", "Recorder + Stream", "VOD", "Chat Mic"]
    );

    // Unrouted pairs have no send; a 0 volume became a muted send at -90 dB.
    assert!(profile.send(id(MIC), mix(HP)).is_none());
    assert!(profile.send(id(SYS), mix(CHAT)).is_none());
    let silent = profile.send(id(BRW), mix(HP)).unwrap();
    assert!(silent.muted);
    assert_eq!(silent.gain_db, MIN_SEND_DB);
    assert_eq!(profile.sends.len(), 2 + 3 + 3 + 1);

    // Mute lists name mixes now; a list of vanished targets released its button.
    let browser = &profile.devices.sources.virtual_devices[1].mute_states;
    assert!(browser.mute_state.contains(&MuteTarget::TargetA));
    assert_eq!(
        browser.mute_targets[MuteTarget::TargetA]
            .iter()
            .collect::<Vec<_>>(),
        [&mix(VOD)]
    );
    let mic = &profile.devices.sources.physical_devices[0].mute_states;
    assert!(mic.mute_state.is_empty());
    assert!(mic.mute_targets[MuteTarget::TargetB].is_empty());

    // Old fields are gone; everything unrelated survived.
    assert!(v2.get("routes").is_none());
    for source in v2["devices"]["sources"]["virtual_devices"]
        .as_array()
        .unwrap()
    {
        assert!(source.get("volumes").is_none());
        assert_eq!(source["volume"], 100);
    }
    assert!(
        v2["devices"]["sources"]["physical_devices"][0]
            .get("volumes")
            .is_none()
    );
    assert_eq!(v2["audio_node_quantum"], v1["audio_node_quantum"]);
    assert_eq!(v2["application_mapping"], v1["application_mapping"]);
    let recorder = &profile.devices.targets.physical_devices[1];
    assert_eq!((recorder.volume, recorder.mute_state as u8), (70, 1));
}

#[test]
fn first_start_profile_gets_one_empty_mix() {
    let (_, profile) = golden("first-start");
    assert_eq!(profile.mixes.len(), 1);
    assert_eq!(profile.mixes[0].name, "Chat Mic");
    assert!(profile.sends.is_empty());
}

#[test]
fn a_version_2_profile_round_trips_through_the_typed_schema() {
    let profile = Profile::base_settings();
    let value = serde_json::to_value(&profile).unwrap();
    assert_eq!(value["version"], PROFILE_VERSION);
    let (same, changed) = migrate_to_current(value.clone(), &mut counter()).unwrap();
    assert!(!changed);
    let back: Profile = serde_json::from_value(same).unwrap();
    assert_eq!(serde_json::to_value(back).unwrap(), value);
}

#[test]
fn identical_targets_on_different_banks_get_different_mixes() {
    let mut v1 = read("v1-four-banks.json");
    // Put Headphones on bank B with Recorder's routes: it now hears exactly
    // what Recorder and Stream hear and joins their mix.
    v1["devices"]["targets"]["physical_devices"][0]["mix"] = "B".into();
    for source in [MIC, SYS, BRW] {
        let routes = v1["routes"][source].as_array_mut().unwrap();
        if !routes.iter().any(|t| t == HP) {
            routes.push(HP.into());
        }
    }
    let (v2, _) = migrate_to_current(v1, &mut counter()).unwrap();
    let profile: Profile = serde_json::from_value(v2).unwrap();
    assert_eq!(
        profile.target_mix(id(HP)),
        profile.target_mix(id(REC)),
        "same bank, routes and coverage"
    );
    let by_mix: HashMap<Ulid, usize> =
        profile
            .target_ids()
            .iter()
            .fold(HashMap::new(), |mut acc, &t| {
                *acc.entry(profile.target_mix(t).unwrap()).or_default() += 1;
                acc
            });
    assert_eq!(by_mix.values().max(), Some(&3));
}
