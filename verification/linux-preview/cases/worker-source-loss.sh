#!/bin/bash
# Acceptance 4 for the session worker: a source whose player goes away is
# exact silence without revoking the engine host, and the same sink carries
# audio again when a player returns (no re-admission). An apply that changes
# the port layout rebuilds the filter but keeps the surviving virtual sink, so
# an app linked into it stays linked; removed endpoints leave no nodes or links.
source "$MIXYARD_HARNESS/lib.sh"
source "$MIXYARD_HARNESS/../../../adapters/linux/session-worker/tests/worker-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

worker_start
apply 1 1 1
pwh gen a.wav --signal ramp --seconds 20 --rate "$R" > /dev/null

note "player gone: silence, host stays"
play_into mixyard.ci.sink.a a.wav
sleep 1
kill "$PLAY_PID"
wait "$PLAY_PID" 2> /dev/null || true
sleep 0.5
record_frames mixyard.ci.mic.v1 gone.wav "$R" --monitor
check "v1 is exact silence while sink a has no player" pwh silence --captured gone.wav --min-frames "$R"
check "no fatal event (host not revoked)" bash -c "! grep -q '\"fatal\"' '$WORKER_OUT'"

note "player back: same sink, same host"
record_start mixyard.ci.mic.v1 back.wav --monitor
play_into mixyard.ci.sink.a a.wav
record_stop $((R * 3))
check "v1 == a again, bit-exact" pwh compare --expected a.wav --captured back.wav --min-frames $((R * 3 / 2))

note "apply without source b: filter rebuilt, sink a kept and still linked"
sink_a=$(serial mixyard.ci.sink.a)
filter_before=$(serial mixyard.ci.filter)
apply 2 2 2 --drop-source b
check "sink a survived the apply (same serial)" test "$(serial mixyard.ci.sink.a)" = "$sink_a"
check "the filter was rebuilt (port layout changed)" test "$(serial mixyard.ci.filter)" != "$filter_before"
check "exactly one filter node" pwh nodes --prop node.name=mixyard.ci.filter --expect-count 1
check "sink b is gone" pwh nodes --prop node.name=mixyard.ci.sink.b --expect-count 0
check "mic v2 is gone" pwh nodes --prop node.name=mixyard.ci.mic.v2 --expect-count 0
check "the player is still linked into sink a" pwh links --to mixyard.ci.sink.a --expect-count 2
record_frames mixyard.ci.mic.v1 after.wav $((R * 2)) --monitor
check "v1 == a after the rebuild, bit-exact" pwh compare --expected a.wav --captured after.wav --min-frames "$R" \
  --max-offset $((R * 20))
kill "$PLAY_PID" 2> /dev/null || true
wait "$PLAY_PID" 2> /dev/null || true
worker_stop 3
