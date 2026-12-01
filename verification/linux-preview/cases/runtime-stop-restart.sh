#!/bin/bash
# Acceptance 5 through the runtime: a worker killed with SIGKILL while the
# mic is consented and an output armed comes back (restart and re-apply of the
# accepted config) disarmed and without consent: no capture link, no link to
# ci_hw_sink, micCaptureActive false, audio-status needs-consent/disarmed.
# `audio-stop` leaves no owned node or link and status is truthful (stopped);
# where an app playing into a Mixyard sink went is recorded. `shutdown`
# removes everything.
source "$MIXYARD_HARNESS/lib.sh"
source "$(dirname "$0")/lib/runtime-case.sh"
source "$(dirname "$0")/lib/device-config.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

device_config config.json
rt_start stop
rt_apply config.json
rt_wait_applied "$ACCEPTED"
check "mic needs consent before a grant" endpoint_is source:mic state needs-consent
check "spk is disarmed before arming" endpoint_is output:spk state disarmed
check "no capture link without consent" pwh links --from ci_hw_source --expect-count 0
check "nothing owned feeds ci_hw_sink unarmed" pwh assert-not-linked ci_hw_sink

note "grant and arm, then SIGKILL the worker"
grant mic true > grant.json || fail "grant: $(cat grant.json)"
arm spk true > arm.json || fail "arm: $(cat arm.json)"
check "grant reply: consent true" reply_is grant.json result.consent True
check "arm reply: armed true" reply_is arm.json result.armed True
check "capture link exists" pwh links --from ci_hw_source --expect-count 2
check "filter -> ci_hw_sink linked (FL, FR)" pwh links --from mixyard.stop.filter --to ci_hw_sink --expect-count 2
check "micCaptureActive while consented" status_is micCaptureActive True
old=$(rt_worker_pid)
kill -KILL "$old"
t0=$(date +%s%N)
# The links die with the worker's connection; the restart re-applies the accepted config.
for _ in $(seq 200); do
  new=$(rt_worker_pids)
  [ -n "$new" ] && [ "$new" != "$old" ] && break
  sleep 0.05
done
[ -n "$new" ] && [ "$new" != "$old" ] || fail "no new worker after SIGKILL"
rt_wait_applied "$ACCEPTED"
note "restarted (pid $old -> $new) and re-applied after $(ms_since "$t0") ms: $(cat status.json)"
check "after restart: micCaptureActive false" status_is micCaptureActive False
check "after restart: no capture link from ci_hw_source" pwh links --from ci_hw_source --expect-count 0
check "after restart: nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
check "after restart: source:mic needs-consent" endpoint_is source:mic state needs-consent
check "after restart: source:mic consent false" endpoint_is source:mic consent False
check "after restart: output:spk disarmed" endpoint_is output:spk state disarmed
check "after restart: output:spk armed false" endpoint_is output:spk armed False
check "after restart: the accepted revision is applied" status_is audioApplied True
check "no Mixyard node became a default" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source

note "an app plays into the Mixyard sink through the session policy, then audio-stop"
pwh gen a.wav --signal ramp --seconds 60 --rate "$R" > /dev/null
pw-play -P '{ node.name=case.app target.object=mixyard.stop.sink.a }' a.wav > app.log 2>&1 &
APP=$!
RT_KILL_ON_EXIT+=("$APP")
pwh wait-node case.app > /dev/null || fail "app stream did not appear"
for _ in $(seq 50); do pwh links --from case.app --to mixyard.stop.sink.a --expect-count 2 > /dev/null && break; sleep 0.1; done
pwh links --from case.app > app-links-before-stop.json || true
note "app links before stop: $(cat app-links-before-stop.json)"
grant mic true > grant2.json || fail "grant: $(cat grant2.json)"
arm spk true > arm2.json || fail "arm: $(cat arm2.json)"
ipc audio-stop > stop.json || fail "audio-stop: $(cat stop.json)"
check "audio-stop reply: stopped" reply_is stop.json result.stopped True
if pwh assert-no-owned > owned-immediately.json; then note "right after the audio-stop reply: nothing owned"
else note "right after the audio-stop reply, still owned: $(cat owned-immediately.json)"; fi
check "after audio-stop: no Mixyard-owned node or link (pw-dump, re-checked up to 2 s)" pwh assert-no-owned --wait 2
check "worker exited" test -z "$(rt_worker_pids)"
ipc status > status-stopped.json
note "status after stop: $(cat status-stopped.json)"
check "stopped: backendAvailable false" reply_is status-stopped.json result.backendAvailable False
check "stopped: backendReason stopped" reply_is status-stopped.json result.backendReason stopped
check "stopped: appliedRevision null" reply_is status-stopped.json result.appliedRevision None
check "stopped: audioApplied false" reply_is status-stopped.json result.audioApplied False
check "stopped: micCaptureActive false" reply_is status-stopped.json result.micCaptureActive False
check "stopped: no capture link" pwh links --from ci_hw_source --expect-count 0
sleep 1
pwh links --from case.app > app-links-after-stop.json || true
note "RECORDED (acceptance 5): where the app went after stop: $(cat app-links-after-stop.json)"
kill "$APP" 2> /dev/null || true
wait "$APP" 2> /dev/null || true
check "stopped: grants are refused (backend-unavailable)" \
  ipc mic-consent '{"sourceId":"mic","grant":true}' --expect-error backend-unavailable
check "stopped: still nothing owned" pwh assert-no-owned

note "a new audio-apply starts again, disarmed and without consent; shutdown removes everything"
rt_apply config.json
rt_wait_applied "$ACCEPTED"
check "restart after stop: source:mic needs-consent" endpoint_is source:mic state needs-consent
check "restart after stop: output:spk disarmed" endpoint_is output:spk state disarmed
check "restart after stop: no capture link" pwh links --from ci_hw_source --expect-count 0
check "restart after stop: nothing owned feeds ci_hw_sink" pwh assert-not-linked ci_hw_sink
grant mic true > grant3.json || fail "grant: $(cat grant3.json)"
arm spk true > arm3.json || fail "arm: $(cat arm3.json)"
check "linked again before shutdown" pwh links --from mixyard.stop.filter --to ci_hw_sink --expect-count 2
rtctl order trace > protocol-order.txt
rt_shutdown
check "after shutdown: no capture link" pwh links --from ci_hw_source --expect-count 0
check "after shutdown: nothing linked into ci_hw_sink" pwh links --to ci_hw_sink --expect-count 0
