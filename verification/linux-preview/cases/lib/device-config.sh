# device_config FILE [SINK_NODE_NAME]: the runtime cases' config with real devices:
# app source a and mic source mic (ci_hw_source); m1 = a, m3 = mic;
# o1: m1 -> virtual mic v1, spk: m1 -> device SINK (default ci_hw_sink),
# o3: m3 -> virtual mic v3.
device_config() {
  cat > "$1" << JSON
{"schemaVersion": 2, "revision": 1,
 "sources": [{"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}},
             {"id": "mic", "selector": {"kind": "mic", "deviceUid": "${DEV}ci_hw_source"}}],
 "mixes": [{"id": "m1", "name": "Music", "channels": 2, "sampleRateHz": $MIXYARD_PW_RATE},
           {"id": "m3", "name": "Voice", "channels": 2, "sampleRateHz": $MIXYARD_PW_RATE}],
 "sends": [{"source": "a", "mix": "m1", "gain": 1}, {"source": "mic", "mix": "m3", "gain": 1}],
 "outputs": [{"id": "o1", "mix": "m1", "target": {"kind": "virtual-input", "endpointId": "v1"}, "gain": 1},
             {"id": "spk", "mix": "m1", "target": {"kind": "device", "deviceUid": "${DEV}${2:-ci_hw_sink}"}, "gain": 1},
             {"id": "o3", "mix": "m3", "target": {"kind": "virtual-input", "endpointId": "v3"}, "gain": 1}]}
JSON
}

# grant SOURCE true|false / arm OUTPUT true|false: prints the reply; fails unless it is a result.
grant() { ipc mic-consent "{\"sourceId\":\"$1\",\"grant\":$2}"; }
arm() { ipc arm-output "{\"outputId\":\"$1\",\"armed\":$2}"; }
