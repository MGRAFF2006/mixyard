#!/bin/bash
# Acceptance 2 and 3 for the session worker: live `control` changes an output
# gain without a rebuild, the change settles within the 5 ms ramp (bounded
# frames) with no non-finite sample, mute reaches exact zeros, unmute restores
# the stored gain exactly; invalid batches are rejected and change nothing;
# `levels` reports what was heard since the last call.
source "$MIXYARD_HARNESS/lib.sh"
source "$MIXYARD_HARNESS/../../../adapters/linux/session-worker/tests/worker-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

worker_start
apply 1 1 1
filter_serial=$(serial mixyard.ci.filter)

pwh gen a.wav --signal ramp --seconds 30 --rate "$R" > /dev/null
record_start mixyard.ci.mic.v1 v1.wav --monitor
play_into mixyard.ci.sink.a a.wav

control() { # ID GAIN MUTE: output o1
  wsend "{\"op\":\"control\",\"id\":$1,\"revision\":1,\"outputs\":[{\"output\":\"o1\",\"gain\":$2,\"mute\":$3}]}"
}
levels_peak() { # ID: peak of output:o1 from a levels reply
  wsend "{\"op\":\"levels\",\"id\":$1}"
  wreply "$1" | python3 -c '
import json, sys
r = json.loads(sys.stdin.readline())
print([l for l in r["levels"] if l["key"] == "output:o1"][0]["peak"])'
}

sleep 1.5
control 2 0.5 false
check "gain 0.5 acknowledged after the audio thread used it" wreply 2
sleep 0.1
levels_peak 12 > /dev/null # levels cover the time since the last call: start a fresh window
sleep 1.5
peak=$(levels_peak 3)
check "levels: o1 was heard at gain 0.5 (peak $peak)" python3 -c "import sys; p=float('$peak'); sys.exit(0 if 0 < p <= 0.25 else 1)"
control 4 0.5 true
check "mute acknowledged" wreply 4
sleep 0.5
levels_peak 5 > /dev/null
sleep 1
peak=$(levels_peak 6)
check "levels: muted o1 has peak exactly 0 (got $peak)" test "$peak" = 0
note "invalid batches change nothing"
control 7 1.5 false
check "gain above 1 is rejected by the engine policy" wreply 7 --expect-error control-policy
control 8 -0.25 false
check "negative gain is rejected by the worker" wreply 8 --expect-error control-invalid
wsend '{"op":"control","id":9,"revision":1,"outputs":[{"output":"nope","gain":0.5,"mute":false}]}'
check "unknown output is rejected" wreply 9 --expect-error control-invalid
sleep 1
control 10 0.5 false
check "unmute acknowledged" wreply 10
sleep 1.5
record_stop $((R * 7))
kill "$PLAY_PID" 2> /dev/null || true
wait "$PLAY_PID" 2> /dev/null || true

check "gain 1 -> 0.5 -> mute -> unmute, each within 480 frames, exact between" \
  wctl gainstep --captured v1.wav --gains 1,0.5,0,0.5 --max-ramp 480 --min-segment 24000
expect_fail "negative control: a different gain sequence is detected" \
  wctl gainstep --captured v1.wav --gains 1,0.25,0,0.5 --max-ramp 480 --min-segment 24000
check "control did not rebuild the filter" test "$(serial mixyard.ci.filter)" = "$filter_serial"
worker_stop 11
