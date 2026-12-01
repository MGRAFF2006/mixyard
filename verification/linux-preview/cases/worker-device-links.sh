#!/bin/bash
# Acceptance 6 (worker part): real-device links exist only as the latest
# `links` op says and only for a node whose serial, name and class still
# match; removal is confirmed before the reply; a consented mic reaches its
# mix bit for bit; foreign links touching Mixyard (into the filter or a
# virtual mic, out of the filter, virtual mic to a sink, Mixyard feedback)
# are destroyed on sight, a port group re-linked 3 times in 10 s is silenced
# until it stays clean for 1 s, and app links into a virtual sink are left
# alone. No Mixyard node becomes a default.
source "$MIXYARD_HARNESS/lib.sh"
source "$MIXYARD_HARNESS/../../../adapters/linux/session-worker/tests/worker-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

worker_start
apply 1 1 1
spk=$(serial ci_hw_sink)
mic=$(serial ci_hw_source)
pwh gen a.wav --signal ramp --seconds 60 --rate "$R" > /dev/null
pwh gen mic.wav --signal mic --seconds 2 --rate "$R" > /dev/null
play_into mixyard.ci.sink.a a.wav
PA=$PLAY_PID

links() { # ID CAPTURES PLAYBACKS (JSON arrays)
  wsend "{\"op\":\"links\",\"id\":$1,\"captures\":$2,\"playbacks\":$3}"
}
failed_is() { # ID EXPECTED_FAILED_JSON
  wreply "$1" | python3 -c '
import json, sys
r = json.loads(sys.stdin.readline())
want = json.loads(sys.argv[1])
print(json.dumps(r))
sys.exit(0 if r.get("ok") is True and r.get("failed") == want else 1)' "$2"
}

note "armed sink: linked, plays m1 exactly; disarm removes the link before the reply"
links 2 '[]' "[{\"key\":\"output:spk\",\"nodeSerial\":$spk,\"nodeName\":\"ci_hw_sink\"}]"
check "links 2: nothing failed" failed_is 2 '[]'
check "filter -> ci_hw_sink: FL and FR" pwh links --from mixyard.ci.filter --to ci_hw_sink --expect-count 2
record_frames ci_hw_sink spk.wav $((R * 2)) --monitor
check "ci_hw_sink monitor == a (m1 via spk), bit-exact" pwh compare --expected a.wav --captured spk.wav \
  --min-frames "$R" --max-offset $((R * 60))
links 3 '[]' '[]'
check "links 3: nothing failed" failed_is 3 '[]'
check "disarmed: nothing owned feeds ci_hw_sink right after the reply" pwh assert-not-linked ci_hw_sink

note "identity checks: wrong name or a gone serial links nothing"
links 4 '[]' "[{\"key\":\"output:spk\",\"nodeSerial\":$spk,\"nodeName\":\"not_ci_hw_sink\"}]"
check "wrong name: binding-mismatch" failed_is 4 '[{"key":"output:spk","code":"binding-mismatch"}]'
links 5 '[]' "[{\"key\":\"output:spk\",\"nodeSerial\":$((spk + 100000)),\"nodeName\":\"ci_hw_sink\"}]"
check "unknown serial: missing" failed_is 5 '[{"key":"output:spk","code":"missing"}]'
links 6 '[]' "[{\"key\":\"output:spk\",\"nodeSerial\":$mic,\"nodeName\":\"ci_hw_source\"}]"
check "a source as playback target: binding-mismatch" failed_is 6 '[{"key":"output:spk","code":"binding-mismatch"}]'
links 7 "[{\"key\":\"source:a\",\"nodeSerial\":$mic,\"nodeName\":\"ci_hw_source\"}]" '[]'
check "capture into a virtual-sink source is dropped by the plan check" failed_is 7 '[{"key":"source:a","code":"error"}]'
check "still nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
check "no capture link from ci_hw_source" pwh links --from ci_hw_source --expect-count 0

note "consented mic reaches v3 exactly; revoke unlinks before the reply"
links 8 "[{\"key\":\"source:mic\",\"nodeSerial\":$mic,\"nodeName\":\"ci_hw_source\"}]" '[]'
check "links 8: nothing failed" failed_is 8 '[]'
record_frames mixyard.ci.mic.v3 v3.wav $((R * 3 / 2)) --monitor
check "v3 == mic signal, bit-exact" pwh compare --expected mic.wav --captured v3.wav --max-offset 32768 --min-frames "$R"
links 9 '[]' '[]'
check "links 9: nothing failed" failed_is 9 '[]'
check "revoked: no capture link right after the reply" pwh links --from ci_hw_source --expect-count 0
record_frames mixyard.ci.mic.v3 v3-off.wav "$R" --monitor
check "v3 is silence after revoke" pwh silence --captured v3-off.wav --min-frames "$R"

note "foreign links are destroyed on sight"
o1_port=$(filter_port_into mixyard.ci.mic.v1:input_FL)
a_port=$(filter_port_from mixyard.ci.sink.a:monitor_FL)
[ -n "$o1_port" ] && [ -n "$a_port" ] || fail "filter ports for o1/a not found: '$o1_port' '$a_port'"
foreign() { # DESC KEY SIDE OUT IN
  local mark
  mark=$(wctl lines "$WORKER_OUT")
  # pw-link may report failure when the worker removes the link before
  # pw-link confirmed it; the foreign-link event below is the evidence
  pw-link "$4" "$5" 2> /dev/null || true
  wctl wait "$WORKER_OUT" --event foreign-link --key "$2" --since "$mark" > ev.json ||
    fail "$1: no foreign-link event: $(cat ev.json)"
  [ "$(json_get side < ev.json)" = "$3" ] || fail "$1: side is not $3: $(cat ev.json)"
  for _ in $(seq 50); do link_exists "$4" "$5" || break; sleep 0.05; done
  link_exists "$4" "$5" && fail "$1: link $4 -> $5 still exists"
  note "ok: $1 removed ($(cat ev.json))"
}
foreign "filter output -> real sink" output:o1 output "$o1_port" ci_hw_sink:playback_FL
foreign "real mic -> virtual mic input" output:o2 input ci_hw_source:capture_FL mixyard.ci.mic.v2:input_FL
foreign "virtual mic -> real sink" output:o2 output mixyard.ci.mic.v2:capture_FL ci_hw_sink:playback_FR
foreign "Mixyard feedback into a virtual sink" source:b input mixyard.ci.mic.v2:capture_FL mixyard.ci.sink.b:playback_FL
foreign "real mic -> filter input" source:a input ci_hw_source:capture_FL "$a_port"
pw-link ci_hw_source:capture_FR mixyard.ci.sink.b:playback_FR
sleep 1
check "an app-side link into a virtual sink is left alone" link_exists ci_hw_source:capture_FR mixyard.ci.sink.b:playback_FR
pw-link -d ci_hw_source:capture_FR mixyard.ci.sink.b:playback_FR

note "a patchbay fighting Mixyard: 3 removals in 10 s silence the output until quiet for 1 s"
sleep 10.5 # let earlier removals leave the 10 s window
mark=$(wctl lines "$WORKER_OUT")
foreign "filter output -> real sink (1)" output:o1 output "$o1_port" ci_hw_sink:playback_FL
foreign "filter output -> real sink (2)" output:o1 output "$o1_port" ci_hw_sink:playback_FL
[ "$(json_get silenced < ev.json)" = False ] || fail "silenced after only 2 removals: $(cat ev.json)"
foreign "filter output -> real sink (3)" output:o1 output "$o1_port" ci_hw_sink:playback_FL
[ "$(json_get silenced < ev.json)" = True ] || fail "third removal not reported as silenced: $(cat ev.json)"
check "output:o1 reports error/foreign-link" wctl wait "$WORKER_OUT" --event endpoint --key output:o1 --state error \
  --since "$mark" --timeout 2
# keep fighting while recording so the latch cannot expire mid-recording
record_start mixyard.ci.mic.v1 latched.wav --monitor
for _ in $(seq 6); do
  pw-link "$o1_port" ci_hw_sink:playback_FL 2> /dev/null || true
  sleep 0.3
done
record_stop $((R / 2))
check "o1 (and so v1) is silent while latched" pwh silence --captured latched.wav --min-frames $((R / 2))
check "output:o1 back to ready after 1 s without foreign links" wctl wait "$WORKER_OUT" --event endpoint \
  --key output:o1 --state ready --since "$mark" --timeout 5
record_frames mixyard.ci.mic.v1 unlatched.wav "$R" --monitor
check "v1 carries a again" pwh compare --expected a.wav --captured unlatched.wav --min-frames $((R / 2)) \
  --max-offset $((R * 60))

note "links runs ahead of a pending apply (worker backstop; a compliant runtime never sends this order)"
reply_line() { python3 -c '
import json, sys
for i, raw in enumerate(open(sys.argv[1])):
    if json.loads(raw).get("reply") == int(sys.argv[2]):
        print(i)
        break' "$WORKER_OUT" "$1"; }
arm="[{\"key\":\"output:spk\",\"nodeSerial\":$spk,\"nodeName\":\"ci_hw_sink\"}]"
links 11 '[]' "$arm"
check "links 11: armed" failed_is 11 '[]'
wsend "$(wctl plan --id 12 --revision 2 --generation 2 --max-frames "$QUANTUM_LIMIT" --drop-source b)"
links 13 '[]' '[]'
check "links 13 (disarm behind a rebuilding apply): nothing failed" failed_is 13 '[]'
check "apply 12 acknowledged" wreply 12
check "links 13 was answered before apply 12" test "$(reply_line 13)" -lt "$(reply_line 12)"
check "the apply did not re-create the disarmed link" pwh assert-not-linked ci_hw_sink
wsend "$(wctl plan --id 14 --revision 3 --generation 3 --max-frames "$QUANTUM_LIMIT")"
links 15 '[]' "$arm"
check "links 15 (arm behind a rebuilding apply): nothing failed" failed_is 15 '[]'
check "apply 14 acknowledged" wreply 14
check "the arm is linked on the rebuilt filter" pwh links --from mixyard.ci.filter --to ci_hw_sink --expect-count 2
links 16 '[]' '[]'
check "links 16: disarmed" failed_is 16 '[]'
check "nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink

check "no Mixyard node became a default" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
kill "$PA" 2> /dev/null || true
wait "$PA" 2> /dev/null || true
worker_stop 17
