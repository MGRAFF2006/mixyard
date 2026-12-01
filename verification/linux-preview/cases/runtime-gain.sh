#!/bin/bash
# Acceptance 2 and 3 through the runtime (mixyard-runtime serve -> worker ->
# session): two app sources into one mix into a virtual mic. `audio-set`
# changes a send gain live: the recording follows within the 5 ms ramp, the
# worker is not restarted, no sample is non-finite, mute gives exact zeros and
# unmute restores the gain exactly. After every step `status` shows
# appliedRevision == desiredRevision == the revision audio-set accepted.
source "$MIXYARD_HARNESS/lib.sh"
source "$(dirname "$0")/lib/runtime-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

cat > config.json << JSON
{"schemaVersion": 2, "revision": 1,
 "sources": [{"id": "a", "selector": {"kind": "app", "applicationId": "app-a"}},
             {"id": "b", "selector": {"kind": "app", "applicationId": "app-b"}}],
 "mixes": [{"id": "m1", "name": "Mix", "channels": 2, "sampleRateHz": $R}],
 "sends": [{"source": "a", "mix": "m1", "gain": 0.5}, {"source": "b", "mix": "m1", "gain": 0.5}],
 "outputs": [{"id": "o1", "mix": "m1", "target": {"kind": "virtual-input", "endpointId": "v1"}, "gain": 1}]}
JSON

rt_start gain
check "status before any apply: not available, nothing accepted" \
  python3 -c 'import json,sys; r=json.load(open(sys.argv[1]))["result"]; sys.exit(0 if r["backendAvailable"] is False and r["desiredRevision"] is None else 1)' \
  "$CASE_OUT/status-initial.json"
rt_apply config.json
rt_wait_applied "$ACCEPTED"
note "applied: $(cat status.json)"
wpid=$(rt_worker_pid)
filter_serial=$(pwh nodes --prop node.name=mixyard.gain.filter --expect-count 1 | json_get nodes.0.serial)
check "no Mixyard node became a default" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source

pwh gen a.wav --signal ramp --seconds 30 --rate "$R" > /dev/null
record_start mixyard.gain.mic.v1 v1.wav --monitor
play_into mixyard.gain.sink.a a.wav
RT_KILL_ON_EXIT+=("$PLAY_PID")

# set GAIN_JSON MUTE_JSON: audio-set on send a -> m1, then wait until applied.
step=0
set_send() {
  step=$((step + 1))
  local rev t0
  rev=$(rt_store_revision)
  t0=$(date +%s%N)
  ipc audio-set "{\"storeRevision\":$rev,\"sends\":[{\"source\":\"a\",\"mix\":\"m1\"$1}]}" > "set-$step.json" ||
    fail "audio-set $step: $(cat "set-$step.json")"
  local accepted
  accepted=$(json_get result.accepted < "set-$step.json")
  rt_wait_applied "$accepted"
  note "step $step ($1): accepted $accepted, applied after $(ms_since "$t0") ms: $(cat status.json)"
  check "step $step: worker not restarted" test "$(rt_worker_pid)" = "$wpid"
  check "step $step: audioApplied" status_is audioApplied True
}

sleep 1.5
set_send ',"gain":0.25'
sleep 1.5
set_send ',"mute":true'
sleep 1.5
set_send ',"mute":false'
sleep 1.5
record_stop $((R * 7))
kill "$PLAY_PID" 2> /dev/null || true
wait "$PLAY_PID" 2> /dev/null || true

check "send gain 0.5 -> 0.25 -> mute -> unmute, each within 480 frames, exact between, all finite" \
  wctl gainstep --captured v1.wav --gains 0.5,0.25,0,0.25 --max-ramp 480 --min-segment 24000
expect_fail "negative control: a different gain sequence is detected" \
  wctl gainstep --captured v1.wav --gains 0.5,0.125,0,0.25 --max-ramp 480 --min-segment 24000
check "audio-set did not rebuild the filter" \
  test "$(pwh nodes --prop node.name=mixyard.gain.filter --expect-count 1 | json_get nodes.0.serial)" = "$filter_serial"
check "every change went out as a control, never an apply" \
  test "$(rtctl order trace | grep -c 'send apply')" = 1

note "stale and unknown audio-set change nothing"
rev=$(rt_store_revision)
check "stale storeRevision: stale-revision" \
  ipc audio-set "{\"storeRevision\":$((rev - 1)),\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":0.1}]}" --expect-error stale-revision
check "unknown send: unknown-endpoint" \
  ipc audio-set "{\"storeRevision\":$rev,\"sends\":[{\"source\":\"a\",\"mix\":\"nope\",\"gain\":0.1}]}" --expect-error unknown-endpoint
check "store unchanged by the rejected sets" test "$(rt_store_revision)" = "$rev"
check "still applied, same worker" rt_wait_applied
check "same worker after the rejected sets" test "$(rt_worker_pid)" = "$wpid"
rtctl order trace > protocol-order.txt
rt_shutdown
