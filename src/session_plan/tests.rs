use super::*;

fn config() -> Config {
    serde_json::from_value(json!({
        "schemaVersion": 2,
        "revision": 4,
        "sources": [
            {"id": "music", "selector": {"kind": "app", "applicationId": "org.music"}},
            {"id": "call", "selector": {"kind": "call-return", "applicationId": "org.call", "group": "call-return"}},
            {"id": "mic", "selector": {"kind": "mic", "deviceUid": "pipewire:node.name:alsa_input.usb"}}
        ],
        "mixes": [
            {"id": "stream", "name": "Stream", "channels": 2, "excludeGroups": []},
            {"id": "callmix", "name": "Call", "channels": 1, "excludeGroups": ["call-return"]}
        ],
        "sends": [
            {"source": "music", "mix": "stream", "gain": 0.5},
            {"source": "call", "mix": "stream", "gain": 0.25},
            {"source": "mic", "mix": "stream", "gain": 0.25},
            {"source": "music", "mix": "callmix", "gain": 0.5},
            {"source": "mic", "mix": "callmix", "gain": 0.5}
        ],
        "outputs": [
            {"id": "stream-mic", "mix": "stream", "target": {"kind": "virtual-input", "endpointId": "stream"}, "gain": 1.0},
            {"id": "call-mic", "mix": "callmix", "target": {"kind": "virtual-input", "endpointId": "call"}, "gain": 1.0},
            {"id": "phones", "mix": "stream", "target": {"kind": "device", "deviceUid": "pipewire:node.name:alsa_output.usb"}, "gain": 0.8, "allowMicMonitor": true}
        ]
    }))
    .unwrap()
}
const GRAPH: Graph = Graph {
    rate_hz: 48_000,
    max_frames: 1024,
};
fn ids(values: &Value, field: &str) -> Vec<String> {
    values
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v[field].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn virtual_nodes_have_keys_and_descriptions_in_planner_order() {
    let plan = build(&config(), &GRAPH, 3).unwrap();
    assert_eq!(
        plan["virtualSinks"],
        json!([
            {"key": "source:call", "name": "call", "description": "Mixyard: call"},
            {"key": "source:music", "name": "music", "description": "Mixyard: music"}
        ])
    );
    assert_eq!(
        plan["virtualMics"],
        json!([
            {"key": "output:call-mic", "name": "call", "description": "Mixyard Mic: Call"},
            {"key": "output:stream-mic", "name": "stream", "description": "Mixyard Mic: Stream"}
        ])
    );
    let mut fields: Vec<_> = plan.as_object().unwrap().keys().cloned().collect();
    fields.sort();
    assert_eq!(fields, ["host", "virtualMics", "virtualSinks"]);
}

#[test]
fn host_request_observes_every_endpoint_under_its_key() {
    let plan = build(&config(), &GRAPH, 3).unwrap();
    let host = &plan["host"];
    assert_eq!(host["generation"], 3);
    assert_eq!(host["clockId"], 1);
    assert_eq!(host["maxFrames"], 1024);
    assert_eq!(host["missingInput"], "silence");
    assert_eq!(
        ids(&host["sources"], "observedId"),
        ["source:call", "source:mic", "source:music"]
    );
    assert_eq!(
        ids(&host["outputs"], "observedId"),
        ["output:call-mic", "output:phones", "output:stream-mic"]
    );
    for source in host["sources"].as_array().unwrap() {
        assert_eq!(source["encoding"], "f32-le");
        assert_eq!(source["sampleRateHz"], 48_000);
        assert_eq!(source["channels"], json!(["FL", "FR"]));
        assert_eq!(source["mapping"], json!(["FL", "FR"]));
    }
    // Outputs take their mix's channels: the mono call mix gets MONO.
    assert_eq!(host["outputs"][0]["channels"], json!(["MONO"]));
    assert_eq!(host["outputs"][0]["mapping"], json!(["MONO"]));
    assert_eq!(host["outputs"][1]["channels"], json!(["FL", "FR"]));
    let inventory: Inventory = serde_json::from_value(host["inventory"].clone()).unwrap();
    assert_eq!(inventory.platform, Platform::Linux);
    assert_eq!(inventory.evidence, Evidence::Simulated);
    assert!(inventory
        .sources
        .iter()
        .all(|s| s.origin == Origin::External));
    let mic = inventory
        .sources
        .iter()
        .find(|s| s.observed_id == "source:mic")
        .unwrap();
    assert_eq!(mic.selector, config().sources[2].selector);
}

#[test]
fn graph_rate_overrides_every_mix_rate() {
    let mut config = config();
    config.mixes[1].sample_rate_hz = 96_000;
    let graph = Graph {
        rate_hz: 44_100,
        max_frames: 256,
    };
    let plan = build(&config, &graph, 1).unwrap();
    let host = &plan["host"];
    for mix in host["config"]["mixes"].as_array().unwrap() {
        assert_eq!(mix["sampleRateHz"], 44_100);
    }
    for entry in host["sources"]
        .as_array()
        .unwrap()
        .iter()
        .chain(host["outputs"].as_array().unwrap())
    {
        assert_eq!(entry["sampleRateHz"], 44_100);
    }
    for source in host["inventory"]["sources"].as_array().unwrap() {
        assert_eq!(source["format"]["sampleRateHz"], 44_100);
    }
    // The input config keeps its own value; only the host copy changes.
    assert_eq!(config.mixes[1].sample_rate_hz, 96_000);
    assert_eq!(host["config"]["revision"], 4);
}

#[test]
fn limits_follow_the_documented_formula() {
    let plan = build(&config(), &GRAPH, 3).unwrap();
    let limits = &plan["host"]["limits"];
    // S = 3 stereo sources = 6, M = 2 + 1 = 3, O = 1 + 2 + 2 = 5, F = 1024.
    let (s, m, o, f) = (6, 3, 5, 1024);
    assert_eq!(limits["maxSources"], 3);
    assert_eq!(limits["maxMixes"], 2);
    assert_eq!(limits["maxSends"], 5);
    assert_eq!(limits["maxOutputs"], 3);
    assert_eq!(limits["maxBufferSamples"], f * (2 * m + o));
    assert_eq!(
        limits["maxTotalBytes"],
        8 * f * (m + 4 * s + 2 * o) + 16 * f * s + 8 * f * (2 * m + o)
    );
    assert_eq!(limits["maxDspWorkUnitsPerBlock"], 0);
}

#[test]
fn invalid_graph_generation_or_config_is_rejected() {
    let code = |config: &Config, graph: Graph, generation| {
        build(config, &graph, generation).unwrap_err().code
    };
    for rate_hz in [0, 32_000, 88_200, 96_000] {
        let graph = Graph {
            rate_hz,
            max_frames: 1024,
        };
        assert_eq!(code(&config(), graph, 3), "unsupported-rate");
    }
    for max_frames in [0, MAX_FRAMES + 1] {
        let graph = Graph {
            rate_hz: 48_000,
            max_frames,
        };
        assert_eq!(code(&config(), graph, 3), "invalid-graph");
    }
    assert_eq!(code(&config(), GRAPH, 0), "invalid-generation");
    let mut unrevised = config();
    unrevised.revision = 0;
    assert_eq!(code(&unrevised, GRAPH, 3), "invalid-config");
    let mut empty = config();
    empty.mixes.clear();
    empty.sends.clear();
    empty.outputs.clear();
    assert_eq!(code(&empty, GRAPH, 3), "invalid-config");
    // Config policy is the core validator's: a mic to a device needs consent.
    let mut monitor = config();
    monitor.outputs[2].allow_mic_monitor = false;
    let error = build(&monitor, &GRAPH, 3).unwrap_err();
    assert_eq!(error.code, "invalid-config");
    assert!(error.message.contains("allowMicMonitor"), "{error}");
    assert_eq!(check(&monitor), Err(error));
}

#[test]
fn check_is_build_without_a_graph() {
    assert_eq!(check(&config()), Ok(()));
    let mut unrevised = config();
    unrevised.revision = 0;
    assert_eq!(check(&unrevised).unwrap_err().code, "invalid-config");
}

#[test]
fn duplicate_virtual_input_endpoints_are_rejected_up_front() {
    let mut config = config();
    config.outputs[1].target = Target::VirtualInput {
        endpoint_id: "stream".into(),
    };
    let error = check(&config).unwrap_err();
    assert_eq!(error.code, "duplicate-endpoint");
    assert!(error.message.contains("stream"), "{error}");
    assert_eq!(build(&config, &GRAPH, 3).unwrap_err(), error);
}

#[test]
fn node_names_use_plain_ids_or_a_short_hash() {
    assert_eq!(name_part("Music_2-b"), "Music_2-b");
    assert_eq!(name_part(&"a".repeat(64)), "a".repeat(64));
    for id in [
        "Mic 1",
        "",
        "ü",
        &"a".repeat(65),
        "a.b",
        "sink.music",
        "mic.call",
    ] {
        let part = name_part(id);
        let expected: String = Sha256::digest(id.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(part, format!("h{}", &expected[..16]), "{id:?}");
    }
    let mut config = config();
    config.sources[0].id = "My Music".into();
    for send in config.sends.iter_mut().filter(|s| s.source == "music") {
        send.source = "My Music".into();
    }
    config.outputs[0].target = Target::VirtualInput {
        endpoint_id: "stream/main".into(),
    };
    let plan = build(&config, &GRAPH, 3).unwrap();
    assert_eq!(plan["virtualSinks"][0]["name"], name_part("My Music"));
    assert_eq!(plan["virtualMics"][1]["name"], name_part("stream/main"));
    // A plain id equal to another id's hash cannot produce a second node.
    let hashed = name_part("My Music");
    config.sources.push(crate::Source {
        id: hashed,
        selector: Selector::App {
            application_id: "org.other".into(),
        },
    });
    let error = build(&config, &GRAPH, 3).unwrap_err();
    assert_eq!(error.code, "duplicate-endpoint");
    assert!(error.message.contains("sink."), "{error}");
    assert_eq!(check(&config).unwrap_err(), error);
}

#[test]
fn names_are_bare_worker_safe_and_unique_per_kind() {
    // Source `call` and endpoint `call` are a sink and a mic: no conflict.
    let plan = build(&config(), &GRAPH, 3).unwrap();
    assert_eq!(plan["virtualSinks"][0]["name"], "call");
    assert_eq!(plan["virtualMics"][0]["name"], "call");
    let mut config = config();
    config.sources[0].id = "a b".into();
    for send in config.sends.iter_mut().filter(|s| s.source == "music") {
        send.source = "a b".into();
    }
    let plan = build(&config, &GRAPH, 3).unwrap();
    for list in ["virtualSinks", "virtualMics"] {
        for entry in plan[list].as_array().unwrap() {
            let name = entry["name"].as_str().unwrap();
            assert!((1..=64).contains(&name.len()), "{name}");
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                "{name}"
            );
        }
    }
    // Two mics whose endpoint ids hash and sanitize to the same name.
    let mut config = self::config();
    config.outputs[1].target = Target::VirtualInput {
        endpoint_id: name_part("stream/main"),
    };
    config.outputs[0].target = Target::VirtualInput {
        endpoint_id: "stream/main".into(),
    };
    let error = check(&config).unwrap_err();
    assert_eq!(error.code, "duplicate-endpoint");
    assert!(error.message.contains("mic."), "{error}");
}

#[test]
fn worker_limits_are_rejected_up_front_with_their_own_code() {
    let limit = |config: &Config| {
        let error = check(config).unwrap_err();
        assert_eq!(error.code, "worker-limit", "{error}");
        assert_eq!(build(config, &GRAPH, 3).unwrap_err(), error);
        // Long ids are not echoed back.
        assert!(error.message.len() < 200, "{error}");
        error
    };
    // Descriptions: "Mixyard Mic: " + mix name, at most 511 bytes.
    let mut config = config();
    config.mixes[0].name = "n".repeat(WORKER_MAX_TEXT_BYTES - "Mixyard Mic: ".len());
    assert_eq!(check(&config), Ok(()));
    config.mixes[0].name.push('n');
    limit(&config);
    let mut config = self::config();
    config.mixes[0].name = "x".repeat(600);
    limit(&config);
    let mut config = self::config();
    config.mixes[0].name = "Stream\tA".into();
    assert!(limit(&config).message.contains("control"));
    // Keys: "source:" + id and "output:" + id, at most 255 bytes.
    let rename_source = |id: String| {
        let mut config = self::config();
        config.sources[0].id = id.clone();
        for send in config.sends.iter_mut().filter(|s| s.source == "music") {
            send.source = id.clone();
        }
        config
    };
    assert_eq!(check(&rename_source("s".repeat(255 - 7 - 9))), Ok(()));
    limit(&rename_source("s".repeat(255 - 7 + 1)));
    limit(&rename_source("bad\nid".into()));
    let mut config = self::config();
    config.outputs[2].id = "o".repeat(255 - 7 + 1);
    limit(&config);
    // Mix ids travel in control entries: at most 255 bytes.
    let mut config = self::config();
    let id = "m".repeat(256);
    config.mixes[1].id = id.clone();
    config
        .sends
        .iter_mut()
        .filter(|s| s.mix == "callmix")
        .for_each(|s| s.mix = id.clone());
    config.outputs[1].mix = id;
    limit(&config);
    // Counts: 64 sources/outputs, 256 sends/mixes.
    let mut config = self::config();
    for index in config.sources.len()..=WORKER_MAX_ENDPOINTS {
        config.sources.push(crate::Source {
            id: format!("s{index}"),
            selector: Selector::App {
                application_id: format!("org.s{index}"),
            },
        });
    }
    assert!(limit(&config).message.contains("65 sources"));
    config.sources.pop();
    assert_eq!(check(&config), Ok(()));
}

#[test]
fn build_is_deterministic_and_independent_of_config_entry_order() {
    let a = build(&config(), &GRAPH, 3).unwrap();
    assert_eq!(a, build(&config(), &GRAPH, 3).unwrap());
    let mut reordered = config();
    reordered.sources.reverse();
    reordered.outputs.reverse();
    let b = build(&reordered, &GRAPH, 3).unwrap();
    for field in ["virtualSinks", "virtualMics"] {
        assert_eq!(a[field], b[field]);
    }
    for field in ["sources", "outputs"] {
        assert_eq!(a["host"][field], b["host"][field]);
    }
}

#[test]
fn oversized_host_request_is_rejected() {
    // Within the worker's limits, an application id can still make the
    // engine request exceed 1 MiB.
    let mut config = config();
    config.sources[0].selector = Selector::App {
        application_id: "x".repeat(MAX_HOST_REQUEST_BYTES),
    };
    let error = build(&config, &GRAPH, 3).unwrap_err();
    assert_eq!(error.code, "too-large", "{error}");
    assert_eq!(check(&config).unwrap_err().code, "too-large");
}

#[test]
fn gain_only_changes_give_only_the_changed_entries() {
    let previous = config();
    let mut next = config();
    next.revision = 9;
    next.sends[1].gain = 0.125;
    next.outputs[2].gain = 0.5;
    let control = control_delta(&previous, &next).unwrap();
    assert_eq!(
        control,
        Control {
            sends: vec![SendLevel {
                source: "call".into(),
                mix: "stream".into(),
                gain: 0.125,
                mute: false
            }],
            mixes: vec![],
            outputs: vec![OutputLevel {
                output: "phones".into(),
                gain: 0.5,
                mute: false
            }],
        }
    );
    assert_eq!(
        serde_json::to_value(&control).unwrap(),
        json!({
            "sends": [{"source": "call", "mix": "stream", "gain": 0.125, "mute": false}],
            "mixes": [],
            "outputs": [{"output": "phones", "gain": 0.5, "mute": false}]
        })
    );
}

#[test]
fn mute_only_and_master_changes_are_controls() {
    let previous = config();
    let mut next = config();
    next.sends[0].mute = true;
    next.outputs[0].mute = true;
    next.mixes[1].master = Gain {
        gain: 0.5,
        mute: true,
    };
    let control = control_delta(&previous, &next).unwrap();
    assert_eq!(control.sends.len(), 1);
    assert_eq!(control.sends[0].source, "music");
    assert!(control.sends[0].mute);
    assert_eq!(control.sends[0].gain, 0.5);
    assert_eq!(
        control.mixes,
        [MixLevel {
            mix: "callmix".into(),
            gain: 0.5,
            mute: true
        }]
    );
    assert_eq!(control.outputs.len(), 1);
    assert_eq!(control.outputs[0].output, "stream-mic");
    assert!(control.outputs[0].mute);
}

#[test]
fn identical_levels_give_an_empty_control() {
    let mut next = config();
    next.revision = 5;
    let control = control_delta(&config(), &next).unwrap();
    assert!(control.is_empty());
}

#[test]
fn structural_changes_need_a_full_apply() {
    let changes: Vec<fn(&mut Config)> = vec![
        |c| {
            c.sends.push(crate::Send {
                source: "call".into(),
                mix: "callmix".into(),
                gain: 0.0,
                mute: false,
            });
            c.mixes[1].exclude_groups.clear();
        },
        |c| {
            c.sends.remove(0);
        },
        |c| {
            c.sources[0].selector = Selector::App {
                application_id: "org.other".into(),
            };
        },
        |c| {
            c.outputs[2].target = Target::Device {
                device_uid: "pipewire:node.name:other".into(),
            };
        },
        |c| c.mixes[0].channels = 1,
        |c| c.mixes[0].exclude_groups.push("other".into()),
        |c| c.mixes[0].name = "Renamed".into(),
        |c| c.outputs[2].allow_mic_monitor = false,
        |c| c.sends.swap(0, 1),
        |c| c.mixes[0].sample_rate_hz = 44_100,
        |c| c.outputs[0].mix = "callmix".into(),
        |c| c.outputs[0].id = "renamed".into(),
        |c| {
            c.outputs.remove(0);
        },
        |c| {
            c.outputs[0].target = Target::VirtualInput {
                endpoint_id: "other".into(),
            };
        },
        |c| {
            c.media_controls.push(crate::DeviceMediaPolicy {
                device_uid: "pipewire:node.name:alsa_output.usb".into(),
                policy: crate::MediaPolicy::OsDefault,
            });
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let mut next = config();
        change(&mut next);
        next.sends.iter_mut().for_each(|s| s.gain *= 0.5);
        assert_eq!(control_delta(&config(), &next), None, "change {index}");
    }
}
