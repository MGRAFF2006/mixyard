#!/bin/bash
# A session quantum above the engine's maxFrames (16384 vs 8192) still routes
# bit for bit: the worker sizes its own ports from the server's quantum-limit
# (it is started here without the harness client config, so its client
# default is 8192) and runs each cycle as two engine blocks.
# harness: quantum=16384 quantum-limit=16384
source "$MIXYARD_HARNESS/lib.sh"
source "$MIXYARD_HARNESS/../../../adapters/linux/session-worker/tests/worker-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

mkdir -p worker-config
WORKER_ENV="XDG_CONFIG_HOME=$CASE_OUT/worker-config"
worker_start
check "ready reports the server's quantum-limit" test "$QUANTUM_LIMIT" = 16384
check "the graph is forced to 16384-frame cycles" bash -c "pw-metadata -n settings 0 clock.force-quantum | grep -q \"value:'16384'\""
wsend "$(wctl plan --id 1 --max-frames 8192)"
check "apply with maxFrames 8192 acknowledged" wreply 1

pwh gen a.wav --signal ramp --seconds 10 --rate "$R" > /dev/null
pwh gen b.wav --signal mic --seconds 10 --rate "$R" > /dev/null
record_start mixyard.ci.mic.v1 v1.wav --monitor
REC1=$REC_PID W1=$REC_WAV
record_start mixyard.ci.mic.v2 v2.wav --monitor
REC2=$REC_PID W2=$REC_WAV
play_into mixyard.ci.sink.a a.wav
PA=$PLAY_PID
play_into mixyard.ci.sink.b b.wav
PB=$PLAY_PID
for r in 1 2; do
  eval "REC_PID=\$REC$r REC_WAV=\$W$r"
  record_stop $((R * 6))
done
kill "$PA" "$PB" 2> /dev/null || true
wait "$PA" "$PB" 2> /dev/null || true
check "v1 == a across 2-block cycles, bit-exact" pwh compare --expected a.wav --captured v1.wav --min-frames $((R * 3)) \
  --max-settle 65536
check "v2 == b across 2-block cycles, bit-exact" pwh compare --expected b.wav --captured v2.wav --min-frames $((R * 3)) \
  --max-settle 65536
check "no fatal event" bash -c "! grep -q '\"fatal\"' '$WORKER_OUT'"
worker_stop 2
