#!/bin/bash
# Acceptance 6 through the runtime: the mic is silent without consent, a grant
# links it (bit-exact), a revoke unlinks it before the reply; an unarmed output
# never links to ci_hw_sink, arming links it, disarming unlinks it before the
# reply; retargeting an armed output via draft + audio-apply removes the old
# link before the apply is sent and links nothing on the new sink; an arm in
# flight with a retargeting apply leaves no link to the old device;
# audio-set on a draft with routing changes is review-required; grants and
# audio-set after a rejected apply are apply-pending (when a real rejection
# can be triggered); a worker that hangs during a revoke is killed within the
# runtime deadline, and a revoke queued behind a hung op answers busy
# (queued:true) and still runs; no Mixyard node becomes a default.
# harness: timeout=420
source "$MIXYARD_HARNESS/lib.sh"
source "$(dirname "$0")/lib/runtime-case.sh"
source "$(dirname "$0")/lib/device-config.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE
I=cons

defaults_ok() { pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source; }
applies_sent() { rtctl order trace | grep -c 'send apply' || true; }

device_config config.json
rt_start $I
rt_apply config.json
rt_wait_applied "$ACCEPTED"
check "no Mixyard node became a default (applied)" defaults_ok
pwh gen a.wav --signal ramp --seconds 120 --rate "$R" > /dev/null
pwh gen mic.wav --signal mic --seconds 2 --rate "$R" > /dev/null
play_into mixyard.$I.sink.a a.wav
PA=$PLAY_PID
RT_KILL_ON_EXIT+=("$PA")

note "== mic consent"
check "source:mic needs-consent" endpoint_is source:mic state needs-consent
check "no capture link without consent" pwh links --from ci_hw_source --expect-count 0
check "micCaptureActive false without consent" status_is micCaptureActive False
record_frames mixyard.$I.mic.v3 v3-before.wav "$R" --monitor
check "v3 is exact silence without consent" pwh silence --captured v3-before.wav --min-frames "$R"
grant mic true > grant.json || fail "grant: $(cat grant.json)"
check "grant reply: consent true, ready" reply_is grant.json result.state ready
check "capture link exists right after the grant reply" pwh links --from ci_hw_source --expect-count 2
check "micCaptureActive true" status_is micCaptureActive True
record_frames mixyard.$I.mic.v3 v3-granted.wav $((R * 3 / 2)) --monitor
check "v3 == mic signal, bit-exact" pwh compare --expected mic.wav --captured v3-granted.wav --max-offset 32768 --min-frames "$R"
grant mic false > revoke.json || fail "revoke: $(cat revoke.json)"
check "no capture link right after the revoke reply" pwh links --from ci_hw_source --expect-count 0
check "revoke reply: consent false, needs-consent" reply_is revoke.json result.state needs-consent
check "micCaptureActive false after revoke" status_is micCaptureActive False
record_frames mixyard.$I.mic.v3 v3-revoked.wav "$R" --monitor
check "v3 is exact silence after revoke" pwh silence --captured v3-revoked.wav --min-frames "$R"

note "== output arming"
check "output:spk disarmed" endpoint_is output:spk state disarmed
check "unarmed: nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
record_frames ci_hw_sink spk-unarmed.wav "$R" --monitor
check "unarmed: ci_hw_sink hears exact silence while m1 plays" pwh silence --captured spk-unarmed.wav --min-frames "$R"
arm spk true > arm.json || fail "arm: $(cat arm.json)"
check "arm reply: armed, ready" reply_is arm.json result.state ready
check "armed: filter -> ci_hw_sink (FL, FR) right after the reply" \
  pwh links --from mixyard.$I.filter --to ci_hw_sink --expect-count 2
record_frames ci_hw_sink spk-armed.wav $((R * 2)) --monitor
check "armed: ci_hw_sink == a (m1 via spk), bit-exact" pwh compare --expected a.wav --captured spk-armed.wav \
  --min-frames "$R" --max-offset $((R * 120))
check "no Mixyard node became a default (armed)" defaults_ok
arm spk false > disarm.json || fail "disarm: $(cat disarm.json)"
check "disarmed: nothing owned feeds ci_hw_sink right after the reply" pwh assert-not-linked ci_hw_sink
check "disarm reply: disarmed" reply_is disarm.json result.state disarmed

note "== audio-set on a draft with routing changes"
device_config routed.json
python3 -c '
import json, sys
c = json.load(open(sys.argv[1]))
c["outputs"][0]["target"]["endpointId"] = "v9"   # retarget o1 to another virtual mic
json.dump(c, open(sys.argv[1], "w"))' routed.json
rt_draft routed.json
check "audio-set with a routing change in the draft: review-required" \
  ipc audio-set "{\"storeRevision\":$STORE_REV,\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":0.5}]}" --expect-error review-required
check "audio-apply with a wrong review digest: review-required" \
  ipc audio-apply "{\"storeRevision\":$STORE_REV,\"reviewedSensitivePaths\":\"sha256:$(printf '0%.0s' $(seq 64))\"}" --expect-error review-required
check "the accepted revision is unchanged and applied" status_is desiredRevision "$ACCEPTED"
check "no v9 node was created" pwh nodes --prop node.name=mixyard.$I.mic.v9 --expect-count 0

note "== retarget an armed output to a second sink"
pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_sink2
  node.description=\"CI Second Speakers\" media.class=Audio/Sink priority.session=500 priority.driver=500
  audio.position=[FL FR] audio.rate=$R object.linger=true }" > /dev/null
pwh wait-node ci_hw_sink2 > /dev/null || fail "ci_hw_sink2 did not appear"
arm spk true > arm2.json || fail "arm: $(cat arm2.json)"
check "armed on ci_hw_sink" pwh links --from mixyard.$I.filter --to ci_hw_sink --expect-count 2
device_config retarget.json ci_hw_sink2
n=$(applies_sent)
rt_apply retarget.json
rt_wait_applied "$ACCEPTED"
check "retargeted: nothing owned feeds the old sink" pwh assert-not-linked ci_hw_sink
check "retargeted: nothing owned feeds the new sink (arming voided)" pwh assert-not-linked ci_hw_sink2
check "retargeted: output:spk disarmed" endpoint_is output:spk state disarmed
check "retargeted: output:spk armed false" endpoint_is output:spk armed False
check "the links op without output:spk was answered before the apply was sent" \
  rtctl links-before-apply trace --since-apply "$n" --playbacks-without output:spk
arm spk true > arm3.json || fail "arm: $(cat arm3.json)"
check "arming again links the new sink" pwh links --from mixyard.$I.filter --to ci_hw_sink2 --expect-count 2
check "and still nothing feeds the old sink" pwh assert-not-linked ci_hw_sink

note "== an arm in flight with an audio-apply that retargets back"
arm spk false > g.json || fail "disarm: $(cat g.json)"
rt_draft config.json # spk -> ci_hw_sink again
ipc arm-output '{"outputId":"spk","armed":true}' > arm-inflight.json &
ARM=$!
ipc audio-apply "{\"storeRevision\":$STORE_REV,\"reviewedSensitivePaths\":\"$DIGEST\"}" > apply-inflight.json ||
  fail "audio-apply: $(cat apply-inflight.json)"
wait "$ARM" || true
ACCEPTED=$(json_get result.accepted < apply-inflight.json)
rt_wait_applied "$ACCEPTED"
note "arm reply: $(cat arm-inflight.json)"
check "no link to the old device (ci_hw_sink2)" pwh assert-not-linked ci_hw_sink2
if pwh links --from mixyard.$I.filter --to ci_hw_sink --expect-count 2 > /dev/null; then
  note "the arm ran after the apply and armed the new target"
  check "a link to ci_hw_sink exists only with arming recorded" endpoint_is output:spk armed True
else
  check "otherwise nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
  check "and spk is disarmed" endpoint_is output:spk armed False
fi
arm spk false > g.json || fail "disarm: $(cat g.json)"
check "nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink

note "== grant while an apply is pending (best effort: mutations are serialized)"
rt_draft config.json
ipc mic-consent '{"sourceId":"mic","grant":true}' > grant-pending.json &
G=$!
sleep 0.01
ipc audio-apply "{\"storeRevision\":$STORE_REV,\"reviewedSensitivePaths\":\"$DIGEST\"}" > apply-pending.json || true
wait "$G" || true
note "observed: grant -> $(cat grant-pending.json); apply -> $(cat apply-pending.json)"
ACCEPTED=$(json_get result.accepted < apply-pending.json)
rt_wait_applied "$ACCEPTED"
grant mic false > g.json || fail "revoke: $(cat g.json)"

note "== grants and audio-set after a rejected apply: apply-pending"
python3 -c '
import json, sys
c = json.load(open(sys.argv[1]))
c["mixes"][1]["name"] = "V" * 600   # valid config; its 600-character description exceeds the worker limit
json.dump(c, open(sys.argv[2], "w"))' config.json longname.json
rt_draft longname.json
ipc audio-apply "{\"storeRevision\":$STORE_REV,\"reviewedSensitivePaths\":\"$DIGEST\"}" > apply-rejected.json || true
if json_get error.code < apply-rejected.json 2> /dev/null | grep -qx unsupported-config; then
  # session_plan::check now enforces the worker's text limits (`worker-limit`), and the real
  # chain has no other deterministic worker rejection; the fake-worker unit test
  # grants_wait_for_the_applied_config covers apply-pending after a rejection.
  check "the runtime refuses the over-long name itself: unsupported-config (worker-limit)" \
    grep -q '"code":"unsupported-config","message":"worker-limit' apply-rejected.json
  check "and nothing was accepted" status_is desiredRevision "$ACCEPTED"
  note "NOT CHECKED here: apply-pending after a rejected apply (no deterministic real-worker rejection left)"
else
  rejected=$(json_get result.accepted < apply-rejected.json)
  for _ in $(seq 100); do
    endpoint_is output:o3 state error 2> /dev/null && break
    sleep 0.05
  done
  check "the worker rejected the apply: endpoints error" endpoint_is output:o3 state error
  note "rejection: $(rtctl endpoint $I output:o3)"
  check "appliedRevision stays at the previous revision" status_is appliedRevision "$ACCEPTED"
  check "desiredRevision is the rejected one" status_is desiredRevision "$rejected"
  check "grant: apply-pending" ipc mic-consent '{"sourceId":"mic","grant":true}' --expect-error apply-pending
  check "arm: apply-pending" ipc arm-output '{"outputId":"spk","armed":true}' --expect-error apply-pending
  rev=$(rt_store_revision)
  check "audio-set: apply-pending" \
    ipc audio-set "{\"storeRevision\":$rev,\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":0.5}]}" --expect-error apply-pending
  check "no capture link" pwh links --from ci_hw_source --expect-count 0
  check "nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
fi
rt_apply config.json
rt_wait_applied "$ACCEPTED"

note "== a worker hung during a revoke is killed within the links deadline"
grant mic true > g.json || fail "grant: $(cat g.json)"
check "capture link exists" pwh links --from ci_hw_source --expect-count 2
wpid=$(rt_worker_pid)
kill -STOP "$wpid"
t0=$(date +%s%N)
grant mic false > revoke-hung.json || fail "revoke on a hung worker: $(cat revoke-hung.json)"
took=$(ms_since "$t0")
note "revoke reply after $took ms: $(cat revoke-hung.json)"
check "revoke answered within 1.5 s + 0.7 s slack ($took ms)" test "$took" -le 2200
check "revoke reply: consent false" reply_is revoke-hung.json result.consent False
gone=""
for i in $(seq 40); do
  pwh links --from ci_hw_source --expect-count 0 > /dev/null && { gone=$((i * 25)); break; }
  sleep 0.025
done
[ -n "$gone" ] || fail "capture link still there 1 s after the revoke reply"
note "capture link gone within ~$gone ms of the reply (kill closes the worker's connection)"
check "the hung worker was killed" bash -c "! kill -0 $wpid 2> /dev/null || [ \"\$(ps -o stat= -p $wpid)\" = Z ]"
for _ in $(seq 200); do
  new=$(rt_worker_pids)
  [ -n "$new" ] && [ "$new" != "$wpid" ] && break
  sleep 0.05
done
rt_wait_applied "$ACCEPTED"
check "restarted without consent" endpoint_is source:mic consent False

note "== a revoke behind a hung in-flight control: busy (queued:true), still runs; link gone at the 3 s op deadline"
grant mic true > g.json || fail "grant: $(cat g.json)"
wpid=$(rt_worker_pid)
kill -STOP "$wpid"
rev=$(rt_store_revision)
ipc audio-set "{\"storeRevision\":$rev,\"sends\":[{\"source\":\"a\",\"mix\":\"m1\",\"gain\":0.5}]}" > set-hung.json ||
  fail "audio-set: $(cat set-hung.json)"
t0=$(date +%s%N)
ipc mic-consent '{"sourceId":"mic","grant":false}' > revoke-inflight.json || true
took=$(ms_since "$t0")
note "revoke reply after $took ms: $(cat revoke-inflight.json)"
check "revoke answered within the 2 s IPC budget + slack ($took ms)" test "$took" -le 2700
check "revoke reply: busy" reply_is revoke-inflight.json error.code busy
check "revoke reply: queued true (it stays queued and still runs)" reply_is revoke-inflight.json error.queued True
gone=""
while [ "$(ms_since "$t0")" -le 3600 ]; do
  pwh links --from ci_hw_source --expect-count 0 > /dev/null && { gone=$(ms_since "$t0"); break; }
  sleep 0.025
done
[ -n "$gone" ] || fail "capture link still there 3.6 s after the revoke (3 s op deadline + slack)"
note "capture link gone $gone ms after the revoke was sent"
for _ in $(seq 200); do
  new=$(rt_worker_pids)
  [ -n "$new" ] && [ "$new" != "$wpid" ] && break
  sleep 0.05
done
rt_wait_applied
check "the queued revoke ran: source:mic needs-consent" endpoint_is source:mic state needs-consent
check "the queued revoke ran: consent false" endpoint_is source:mic consent False
check "the queued revoke ran: no capture link" pwh links --from ci_hw_source --expect-count 0
check "micCaptureActive false" status_is micCaptureActive False
check "the accepted audio-set survived the restart" status_is desiredRevision "$(json_get result.accepted < set-hung.json)"

check "no Mixyard node became a default (end)" defaults_ok
kill "$PA" 2> /dev/null || true
wait "$PA" 2> /dev/null || true
rtctl order trace > protocol-order.txt
rt_shutdown
pw-cli destroy "$(pwh nodes --prop node.name=ci_hw_sink2 --expect-count 1 | json_get nodes.0.id)" > /dev/null || true
