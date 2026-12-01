#!/bin/bash
# One spike case on a fresh, isolated, headless PipeWire + WirePlumber session.
# No real devices: null sinks only, private XDG_RUNTIME_DIR/XDG_CONFIG_HOME.
#
# usage: run-case.sh <build-dir> <out-dir> <case>
#   case: default      default quantum, default buffer sizes
#         q128         clock.force-quantum=128, default buffer sizes
#         qlimit-N     quantum-limit=N on server and clients, forced quantum N. Port buffers
#                      are sized by quantum-limit (not the quantum): N*4 bytes per mono port,
#                      so N=128..1024 sweeps buffers from 512 B to one page (#4884 trigger zone)
#         qlimit-N-4buf  as qlimit-N, and the spike ports request 4 (2..8) buffers + header
#                      meta like PR #90 (positive control: >=3 packed small buffers)
#         null-missing default quantum, missing inputs passed to the engine as NULL/0
set -u
BUILD=$(cd "$1" && pwd); OUT=$2; CASE=$3
HERE=$(cd "$(dirname "$0")" && pwd)
rm -rf "$OUT"; mkdir -p "$OUT"; OUT=$(cd "$OUT" && pwd)

SESSION=$(mktemp -d)
export XDG_RUNTIME_DIR=$SESSION/run XDG_CONFIG_HOME=$SESSION/config XDG_STATE_HOME=$SESSION/state
mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME/pipewire/pipewire.conf.d" "$XDG_STATE_HOME"
chmod 700 "$XDG_RUNTIME_DIR"
unset PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR
export SPIKE_ENDPOINTS=$HERE/endpoints.json SPIKE_LIMITS=$HERE/limits.json SPIKE_SWAP_AT=6
export SPIKE_NULL_MISSING=0
QUANTUM=0
case $CASE in
  default) ;;
  q128) QUANTUM=128 ;;
  qlimit-*)
    QUANTUM=${CASE#qlimit-}
    case $QUANTUM in *-4buf) QUANTUM=${QUANTUM%-4buf}; export SPIKE_BUFFER_BYTES=$((QUANTUM * 4)) ;; esac
    # Server and every client context: pw_filter sizes its port buffers from its
    # own context's quantum-limit, and 1.0.5/1.4.2 otherwise negotiate 32 KiB.
    for conf in pipewire client client-rt; do
      mkdir -p "$XDG_CONFIG_HOME/pipewire/$conf.conf.d"
      cat > "$XDG_CONFIG_HOME/pipewire/$conf.conf.d/50-spike-limit.conf" <<EOF
context.properties = {
    default.clock.quantum = $QUANTUM
    default.clock.min-quantum = $QUANTUM
    default.clock.max-quantum = $QUANTUM
    default.clock.quantum-limit = $QUANTUM
}
EOF
    done
    ;;
  null-missing) export SPIKE_NULL_MISSING=1 ;;
  *) echo "unknown case $CASE"; exit 2 ;;
esac

PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  sleep 0.5
  for p in "${PIDS[@]}"; do kill -9 "$p" 2>/dev/null; done
  rm -rf "$SESSION"
}
trap cleanup EXIT

if command -v dbus-daemon >/dev/null; then
  dbus-daemon --session --address="unix:path=$XDG_RUNTIME_DIR/bus" --fork --print-pid > "$OUT/dbus.pid" 2>/dev/null \
    && PIDS+=("$(cat "$OUT/dbus.pid")")
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
fi
pipewire > "$OUT/pipewire.log" 2>&1 & PIDS+=($!)
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break; sleep 0.1; done
wireplumber > "$OUT/wireplumber.log" 2>&1 & PIDS+=($!)
sleep 2
{
  echo "case=$CASE"
  pipewire --version | tr '\n' ' '; echo
  pw-cli info 0 | grep -E 'version|core.name' | head -3
} > "$OUT/info.txt" 2>&1
cat "$OUT/info.txt"
if [ "$QUANTUM" != 0 ]; then pw-metadata -n settings 0 clock.force-quantum "$QUANTUM" > /dev/null; fi

mk() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 media.class=$2 audio.position=[FL FR] audio.rate=48000 object.linger=true monitor.channel-volumes=true }" > /dev/null
}
mk in-a Audio/Sink; mk in-b Audio/Sink
mk out-1 Audio/Source/Virtual; mk out-2 Audio/Source/Virtual
sleep 1

"$BUILD/spike" > "$OUT/spike.log" 2>&1 & SPIKE=$!; PIDS+=($SPIKE)
sleep 1.5
pw-link -io > "$OUT/ports.txt" 2>&1
link() { pw-link "$1" "$2" || echo "LINK FAILED $1 -> $2"; }
for s in a b; do for c in FL FR; do link "in-$s:monitor_$c" "mixyard-spike:in_${s}_$c"; done; done
for o in 1 2; do for c in FL FR; do link "mixyard-spike:out_${o}_$c" "out-$o:input_$c"; done; done
pw-record --target out-1 -P '{ node.name=rec-1 }' --format f32 --rate 48000 --channels 2 "$OUT/o1.wav" & R1=$!; PIDS+=($R1)
pw-record --target out-2 -P '{ node.name=rec-2 }' --format f32 --rate 48000 --channels 2 "$OUT/o2.wav" & R2=$!; PIDS+=($R2)
sleep 1
pw-play --target in-a "$BUILD/a.wav" & P1=$!; PIDS+=($P1)
pw-play --target in-b "$BUILD/b.wav" & P2=$!; PIDS+=($P2)
# swap to revision 2 happens at spike t=6s (about 3.5 s into playback); record ~6 s more
sleep 9
pw-link -l > "$OUT/links.txt" 2>&1
pw-metadata -n settings 0 > "$OUT/settings.txt" 2>&1
pw-dump > "$OUT/dump.json" 2>/dev/null
# Stop recorders first so the recording tail is steady state.
kill -INT $R1 $R2; wait $R1; echo "rec1 exit $?"; wait $R2; echo "rec2 exit $?"
kill -INT $SPIKE; wait $SPIKE; echo "spike exit $?"
kill $P1 $P2 2>/dev/null; wait $P1 $P2 2>/dev/null
grep -iE 'error|warn|corrupt|invalid' "$OUT/pipewire.log" | head -20 > "$OUT/pipewire-problems.txt"
echo "pipewire.log problem lines: $(grep -ciE 'error|warn' "$OUT/pipewire.log")"
tail -4 "$OUT/spike.log"
python3 "$HERE/analyze.py" "$OUT" "$CASE"
