//! The Linux session runtime builds `PLAN.host` with `mixyard::session_plan`.
//! Prove the real engine accepts those requests through `mx_host_create`,
//! binds every endpoint under its PLAN key and renders the expected mix.
//! The request carries `"missingInput":"silence"`, which needs the engine's
//! silence-on-missing support (Linux preview W2).

use mixyard::session_plan::{self, Graph};
use mixyard::Config;
use mixyard_host::*;
use serde_json::{json, Value};
use std::ptr;

struct Host(*mut MxHost);
impl Drop for Host {
    fn drop(&mut self) {
        unsafe { mx_host_destroy(self.0) };
    }
}

fn create(request: &Value) -> Result<Host, String> {
    let bytes = serde_json::to_vec(request).unwrap();
    let mut host = ptr::null_mut();
    let mut error = [0u8; 1024];
    let code = unsafe {
        mx_host_create(
            bytes.as_ptr(),
            bytes.len(),
            &mut host,
            error.as_mut_ptr().cast(),
            error.len(),
        )
    };
    if code != MX_OK {
        let end = error.iter().position(|&b| b == 0).unwrap();
        return Err(format!(
            "code {code}: {}",
            String::from_utf8_lossy(&error[..end])
        ));
    }
    Ok(Host(host))
}

fn info(host: &Host, index: usize, source: bool) -> Value {
    let mut needed = 0;
    let mut bytes = vec![0u8; 4096];
    let code = unsafe {
        if source {
            mx_host_source_info(host.0, index, bytes.as_mut_ptr(), bytes.len(), &mut needed)
        } else {
            mx_host_output_info(host.0, index, bytes.as_mut_ptr(), bytes.len(), &mut needed)
        }
    };
    assert_eq!(code, MX_OK);
    serde_json::from_slice(&bytes[..needed]).unwrap()
}

fn keys(entries: &Value, field: &str) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry[field].as_str().unwrap().to_string())
        .collect()
}

/// Builds the PLAN, creates the engine host and checks that its source and
/// output slots carry exactly the PLAN keys in order.
fn accepted(config: Value, graph: Graph) -> (Value, Host) {
    let config: Config = serde_json::from_value(config).unwrap();
    let plan = session_plan::build(&config, &graph, 5).unwrap();
    let host = create(&plan["host"]).unwrap_or_else(|e| panic!("engine rejected PLAN.host: {e}"));
    let sources = unsafe { mx_host_source_count(host.0) };
    let outputs = unsafe { mx_host_output_count(host.0) };
    assert_eq!(sources, config.sources.len());
    assert_eq!(outputs, config.outputs.len());
    let source_keys: Vec<String> = (0..sources)
        .map(|i| info(&host, i, true)["observedId"].as_str().unwrap().into())
        .collect();
    let output_keys: Vec<String> = (0..outputs)
        .map(|i| info(&host, i, false)["observedId"].as_str().unwrap().into())
        .collect();
    assert_eq!(source_keys, keys(&plan["host"]["sources"], "observedId"));
    assert_eq!(output_keys, keys(&plan["host"]["outputs"], "observedId"));
    let mut expected_sources: Vec<_> = config
        .sources
        .iter()
        .map(|s| session_plan::source_key(&s.id))
        .collect();
    expected_sources.sort();
    let mut expected_outputs: Vec<_> = config
        .outputs
        .iter()
        .map(|o| session_plan::output_key(&o.id))
        .collect();
    expected_outputs.sort();
    assert_eq!(source_keys, expected_sources);
    assert_eq!(output_keys, expected_outputs);
    (plan, host)
}

/// Processes one block where every source carries a constant stereo value
/// (None: the input is missing, NULL/0) and returns each output's
/// interleaved samples.
fn render(host: &Host, plan: &Value, frames: usize, values: &[Option<f32>]) -> Vec<Vec<f64>> {
    let generation = plan["host"]["generation"].as_u64().unwrap();
    let revision = plan["host"]["config"]["revision"].as_u64().unwrap();
    let rate = plan["host"]["config"]["mixes"][0]["sampleRateHz"]
        .as_u64()
        .unwrap() as u32;
    let stamp = MxStamp {
        generation,
        revision,
        clock_id: 1,
        sequence: 0,
        first_frame: 0,
        captured_ns: 0,
        deadline_ns: 1_000_000_000,
    };
    let pcm: Vec<Vec<u8>> = values
        .iter()
        .map(|v| match v {
            Some(v) => std::iter::repeat_n(v.to_le_bytes(), frames * 2)
                .flatten()
                .collect(),
            None => Vec::new(),
        })
        .collect();
    let inputs: Vec<MxInput> = pcm
        .iter()
        .map(|bytes| MxInput {
            bytes: if bytes.is_empty() {
                ptr::null()
            } else {
                bytes.as_ptr()
            },
            byte_count: bytes.len(),
            encoding: 1, // f32-le
            sample_rate_hz: rate,
            channels: 2,
            stamp,
        })
        .collect();
    let code = unsafe { mx_host_process(host.0, 0, stamp, frames, inputs.as_ptr(), inputs.len()) };
    assert_eq!(code, MX_OK, "mx_host_process");
    let outputs = unsafe { mx_host_output_count(host.0) };
    (0..outputs)
        .map(|index| {
            let mut samples = ptr::null();
            let mut count = 0;
            let code = unsafe { mx_host_output(host.0, index, &mut samples, &mut count) };
            assert_eq!(code, MX_OK, "mx_host_output {index}");
            unsafe { std::slice::from_raw_parts(samples, count) }.to_vec()
        })
        .collect()
}

/// The spike's layout: 2 sources into 2 mixes into 2 virtual mics.
fn spike_config() -> Value {
    json!({
        "schemaVersion": 2, "revision": 3,
        "sources": [
            {"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}},
            {"id": "b", "selector": {"kind": "app", "applicationId": "app-b"}}
        ],
        "mixes": [
            {"id": "m1", "name": "One", "channels": 2, "excludeGroups": []},
            {"id": "m2", "name": "Two", "channels": 2, "excludeGroups": []}
        ],
        "sends": [
            {"source": "a", "mix": "m1", "gain": 0.5},
            {"source": "b", "mix": "m1", "gain": 0.5},
            {"source": "a", "mix": "m2", "gain": 0.25}
        ],
        "outputs": [
            {"id": "o1", "mix": "m1", "target": {"kind": "virtual-input", "endpointId": "v1"}, "gain": 1.0},
            {"id": "o2", "mix": "m2", "target": {"kind": "virtual-input", "endpointId": "v2"}, "gain": 0.8}
        ]
    })
}

const G48: Graph = Graph {
    rate_hz: 48_000,
    max_frames: 8192,
};

#[test]
fn two_sources_two_mixes_two_virtual_mics_like_the_spike() {
    let config = spike_config();
    let (plan, host) = accepted(config, G48);
    assert_eq!(keys(&plan["virtualSinks"], "key"), ["source:a", "source:b"]);
    assert_eq!(
        keys(&plan["virtualMics"], "key"),
        ["output:o1", "output:o2"]
    );
    // Full 8192-frame quantum: a = 0.5, b = 0.25.
    let outputs = render(&host, &plan, 8192, &[Some(0.5), Some(0.25)]);
    assert_eq!(outputs[0].len(), 8192 * 2);
    assert!(outputs[0].iter().all(|&v| (v - 0.375).abs() < 1e-12));
    assert!(outputs[1].iter().all(|&v| (v - 0.1).abs() < 1e-9));
}

#[test]
fn mic_source_to_device_output_with_mic_monitor() {
    let config = json!({
        "schemaVersion": 2, "revision": 1,
        "sources": [
            {"id": "mic", "selector": {"kind": "mic", "deviceUid": "pipewire:node.name:alsa_input.usb"}},
            {"id": "music", "selector": {"kind": "app", "applicationId": "org.music"}}
        ],
        "mixes": [{"id": "monitor", "name": "Monitor", "channels": 2, "excludeGroups": []}],
        "sends": [
            {"source": "mic", "mix": "monitor", "gain": 0.5},
            {"source": "music", "mix": "monitor", "gain": 0.5}
        ],
        "outputs": [
            {"id": "phones", "mix": "monitor", "target": {"kind": "device", "deviceUid": "pipewire:node.name:alsa_output.usb"}, "gain": 1.0, "allowMicMonitor": true}
        ]
    });
    let (plan, host) = accepted(config, G48);
    assert_eq!(keys(&plan["virtualSinks"], "key"), ["source:music"]);
    assert_eq!(plan["virtualMics"], json!([]));
    let outputs = render(&host, &plan, 256, &[Some(0.5), Some(0.5)]);
    assert!(outputs[0].iter().all(|&v| (v - 0.5).abs() < 1e-12));
}

#[test]
fn mono_mix_feeds_a_mono_output() {
    let config = json!({
        "schemaVersion": 2, "revision": 2,
        "sources": [{"id": "voice", "selector": {"kind": "app", "applicationId": "org.voice"}}],
        "mixes": [{"id": "mono", "name": "Mono", "channels": 1, "excludeGroups": []}],
        "sends": [{"source": "voice", "mix": "mono", "gain": 1.0}],
        "outputs": [
            {"id": "mono-mic", "mix": "mono", "target": {"kind": "virtual-input", "endpointId": "mono"}, "gain": 0.5}
        ]
    });
    let (plan, host) = accepted(config, G48);
    assert_eq!(plan["host"]["outputs"][0]["channels"], json!(["MONO"]));
    let outputs = render(&host, &plan, 128, &[Some(0.5)]);
    assert_eq!(outputs[0].len(), 128);
    assert!(outputs[0].iter().all(|&v| (v - 0.25).abs() < 1e-12));
}

#[test]
fn graph_at_44100_hz_overrides_configured_mix_rates() {
    let config = json!({
        "schemaVersion": 2, "revision": 6,
        "sources": [{"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}}],
        "mixes": [
            {"id": "m", "name": "M", "channels": 2, "sampleRateHz": 48000, "excludeGroups": []},
            {"id": "n", "name": "N", "channels": 1, "sampleRateHz": 96000, "excludeGroups": []}
        ],
        "sends": [{"source": "a", "mix": "m", "gain": 1.0}, {"source": "a", "mix": "n", "gain": 1.0}],
        "outputs": [
            {"id": "o", "mix": "m", "target": {"kind": "virtual-input", "endpointId": "o"}, "gain": 1.0},
            {"id": "p", "mix": "n", "target": {"kind": "virtual-input", "endpointId": "p"}, "gain": 1.0}
        ]
    });
    let graph = Graph {
        rate_hz: 44_100,
        max_frames: 1024,
    };
    let (plan, host) = accepted(config, graph);
    let outputs = render(&host, &plan, 1024, &[Some(0.5)]);
    assert!(outputs[0].iter().all(|&v| (v - 0.5).abs() < 1e-12));
    // Stereo source averaged into the mono mix.
    assert_eq!(outputs[1].len(), 1024);
    assert!(outputs[1].iter().all(|&v| (v - 0.5).abs() < 1e-12));
}

#[test]
fn call_return_is_excluded_from_the_call_mix() {
    let config = json!({
        "schemaVersion": 2, "revision": 8,
        "sources": [
            {"id": "call", "selector": {"kind": "call-return", "applicationId": "org.call", "group": "call-return"}},
            {"id": "music", "selector": {"kind": "app", "applicationId": "org.music"}}
        ],
        "mixes": [
            {"id": "to-call", "name": "To call", "channels": 2, "excludeGroups": ["call-return"]},
            {"id": "record", "name": "Record", "channels": 2, "excludeGroups": []}
        ],
        "sends": [
            {"source": "music", "mix": "to-call", "gain": 0.5},
            {"source": "call", "mix": "record", "gain": 0.5},
            {"source": "music", "mix": "record", "gain": 0.5}
        ],
        "outputs": [
            {"id": "call-mic", "mix": "to-call", "target": {"kind": "virtual-input", "endpointId": "call"}, "gain": 1.0},
            {"id": "record-mic", "mix": "record", "target": {"kind": "virtual-input", "endpointId": "record"}, "gain": 1.0}
        ]
    });
    let (plan, host) = accepted(config, G48);
    assert_eq!(
        keys(&plan["virtualSinks"], "key"),
        ["source:call", "source:music"]
    );
    // Sources in key order: call = 0.5, music = 0.25.
    let outputs = render(&host, &plan, 512, &[Some(0.5), Some(0.25)]);
    assert!(outputs[0].iter().all(|&v| (v - 0.125).abs() < 1e-12));
    assert!(outputs[1].iter().all(|&v| (v - 0.375).abs() < 1e-12));
}

#[test]
fn smallest_and_largest_blocks_are_accepted() {
    for max_frames in [1, 8192] {
        let config = json!({
            "schemaVersion": 2, "revision": 1,
            "sources": [{"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}}],
            "mixes": [{"id": "m", "name": "M", "channels": 2, "excludeGroups": []}],
            "sends": [{"source": "a", "mix": "m", "gain": 1.0}],
            "outputs": [{"id": "o", "mix": "m", "target": {"kind": "virtual-input", "endpointId": "o"}, "gain": 1.0}]
        });
        let graph = Graph {
            rate_hz: 48_000,
            max_frames,
        };
        let (plan, host) = accepted(config, graph);
        let outputs = render(&host, &plan, max_frames, &[Some(0.5)]);
        assert_eq!(outputs[0].len(), max_frames * 2);
    }
}

#[test]
fn limits_are_exact_not_padded() {
    let config: Config = serde_json::from_value(json!({
        "schemaVersion": 2, "revision": 1,
        "sources": [
            {"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}},
            {"id": "b", "selector": {"kind": "app", "applicationId": "app-b"}}
        ],
        "mixes": [
            {"id": "m", "name": "M", "channels": 2, "excludeGroups": []},
            {"id": "n", "name": "N", "channels": 1, "excludeGroups": []}
        ],
        "sends": [{"source": "a", "mix": "m", "gain": 0.5}, {"source": "b", "mix": "n", "gain": 0.5}],
        "outputs": [
            {"id": "o", "mix": "m", "target": {"kind": "virtual-input", "endpointId": "o"}, "gain": 1.0},
            {"id": "p", "mix": "n", "target": {"kind": "virtual-input", "endpointId": "p"}, "gain": 1.0}
        ]
    }))
    .unwrap();
    let plan = session_plan::build(&config, &G48, 5).unwrap();
    create(&plan["host"]).unwrap();
    for field in [
        "maxSources",
        "maxMixes",
        "maxSends",
        "maxOutputs",
        "maxBufferSamples",
        "maxTotalBytes",
    ] {
        let mut host = plan["host"].clone();
        let value = host["limits"][field].as_u64().unwrap();
        host["limits"][field] = json!(value - 1);
        assert!(create(&host).is_err(), "{field} - 1 still accepted");
    }
}

#[test]
fn control_delta_is_accepted_by_the_engine_and_takes_effect() {
    let previous: Config = serde_json::from_value(spike_config()).unwrap();
    let plan = session_plan::build(&previous, &G48, 5).unwrap();
    let host = create(&plan["host"]).unwrap();
    let mut next = previous.clone();
    next.revision += 1;
    next.sends[0].gain = 0.25; // a -> m1
    next.mixes[1].master.gain = 0.5; // m2
    next.outputs[1].mute = true; // o2
    let delta = session_plan::control_delta(&previous, &next).unwrap();
    assert_eq!(
        (delta.sends.len(), delta.mixes.len(), delta.outputs.len()),
        (1, 1, 1)
    );
    let bytes = serde_json::to_vec(&delta).unwrap();
    let mut sequence = 0;
    let mut error = [0u8; 1024];
    let code = unsafe {
        mx_host_control_v1(
            host.0,
            bytes.as_ptr(),
            bytes.len(),
            &mut sequence,
            error.as_mut_ptr().cast(),
            error.len(),
        )
    };
    let end = error.iter().position(|&b| b == 0).unwrap();
    assert_eq!(code, MX_OK, "{}", String::from_utf8_lossy(&error[..end]));
    // After the bounded ramp: o1 = 0.25 * 0.5 + 0.5 * 0.25, o2 muted.
    let outputs = render(&host, &plan, 8192, &[Some(0.5), Some(0.25)]);
    assert!(outputs[0][8000 * 2..]
        .iter()
        .all(|&v| (v - 0.25).abs() < 1e-12));
    assert!(outputs[1][8000 * 2..].iter().all(|&v| v == 0.0));
}

#[test]
fn a_missing_input_is_silence_not_a_revoked_host() {
    let config: Config = serde_json::from_value(spike_config()).unwrap();
    let plan = session_plan::build(&config, &G48, 5).unwrap();
    let host = create(&plan["host"]).unwrap();
    // Source b is missing: o1 = 0.5 * 0.5, o2 = 0.5 * 0.25 * 0.8.
    let outputs = render(&host, &plan, 256, &[Some(0.5), None]);
    assert!(outputs[0].iter().all(|&v| (v - 0.25).abs() < 1e-12));
    assert!(outputs[1].iter().all(|&v| (v - 0.1).abs() < 1e-9));
}
