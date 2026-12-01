#!/bin/bash
# Acceptance 1 and 5 for the session worker, driven directly over stdin: two
# app sources played into their Mixyard sinks reach two virtual mics bit for
# bit with no excluded send leaking in, an unconsented mic stays silent, owned
# nodes never become the defaults, and stop removes every owned node and link.
source "$MIXYARD_HARNESS/lib.sh"
source "$MIXYARD_HARNESS/../../../adapters/linux/session-worker/tests/worker-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

worker_start
apply 1 1 1

note "owned nodes and their properties"
check "filter node" pwh nodes --prop node.name=mixyard.ci.filter --prop mixyard.owner=ci --expect-count 1
for s in a b; do
  check "virtual sink $s" pwh nodes --prop node.name=mixyard.ci.sink.$s --prop media.class=Audio/Sink \
    --prop priority.session=-1000 --prop mixyard.owner=ci --expect-count 1
done
for m in v1 v2 v3; do
  check "virtual mic $m" pwh nodes --prop node.name=mixyard.ci.mic.$m --prop media.class=Audio/Source/Virtual \
    --prop priority.session=-1000 --prop mixyard.owner=ci --expect-count 1
done
check "no Mixyard sink or mic became a default" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
check "nothing owned plays into the real sink without a links op" pwh assert-not-linked ci_hw_sink
check "no capture link from the real mic without a links op" pwh links --from ci_hw_source --expect-count 0

note "route: a -> m1 -> v1, b -> m2 -> v2 (sends a->m2 and b->m1 do not exist)"
# Recordings stop while both players still run: pw-play's teardown can end one
# channel a quantum before the other, which is not the worker's doing.
pwh gen a.wav --signal ramp --seconds 8 --rate "$R" > /dev/null
pwh gen b.wav --signal mic --seconds 8 --rate "$R" > /dev/null
record_start mixyard.ci.mic.v1 v1.wav --monitor
REC1=$REC_PID W1=$REC_WAV
record_start mixyard.ci.mic.v2 v2.wav --monitor
REC2=$REC_PID W2=$REC_WAV
record_start mixyard.ci.mic.v3 v3.wav --monitor
REC3=$REC_PID W3=$REC_WAV
play_into mixyard.ci.sink.a a.wav
PA=$PLAY_PID
play_into mixyard.ci.sink.b b.wav
PB=$PLAY_PID
for r in 1 2 3; do
  eval "REC_PID=\$REC$r REC_WAV=\$W$r"
  record_stop $((R * 5))
done
kill "$PA" "$PB" 2> /dev/null || true
wait "$PA" "$PB" 2> /dev/null || true
check "v1 == a, bit-exact (b absent)" pwh compare --expected a.wav --captured v1.wav --min-frames $((R * 3))
check "v2 == b, bit-exact (a absent)" pwh compare --expected b.wav --captured v2.wav --min-frames $((R * 3))
check "v3 (mic not consented) is exact silence" pwh silence --captured v3.wav --min-frames $((R * 5))
expect_fail "negative control: v1 is not b" pwh compare --expected b.wav --captured v1.wav --max-offset 32768

worker_stop 2
check "the defaults are still the fake hardware" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
