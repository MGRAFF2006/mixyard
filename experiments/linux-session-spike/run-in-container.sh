#!/bin/bash
# Runs inside a throwaway debian:trixie container. Private PipeWire session, no host audio.
set -u
QUANTUM=${1:-0}
export XDG_RUNTIME_DIR=/run/spike; mkdir -p $XDG_RUNTIME_DIR; chmod 700 $XDG_RUNTIME_DIR
export SPIKE_ENDPOINTS=/spike/endpoints.json SPIKE_LIMITS=/spike/limits.json SPIKE_SWAP_AT=4
out=/spike/out-q$QUANTUM; rm -rf $out; mkdir -p $out
dbus-daemon --session --address=unix:path=$XDG_RUNTIME_DIR/bus --fork --nopidfile
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
pipewire > $out/pipewire.log 2>&1 &
sleep 1
wireplumber > $out/wireplumber.log 2>&1 &
sleep 2
pw-cli info 0 | grep -E 'version|name' | head -3
if [ "$QUANTUM" != 0 ]; then pw-metadata -n settings 0 clock.force-quantum $QUANTUM; fi
mk() { pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 media.class=$2 audio.position=[FL FR] audio.rate=48000 object.linger=true monitor.channel-volumes=true }" >/dev/null; }
mk in-a Audio/Sink; mk in-b Audio/Sink
mk out-1 Audio/Source/Virtual; mk out-2 Audio/Source/Virtual
sleep 1
/spike/spike > $out/spike.log 2>&1 &
SPIKE=$!
sleep 1
for s in a b; do for c in FL FR; do pw-link in-$s:monitor_$c mixyard-spike:in_${s}_$c; done; done
for o in 1 2; do for c in FL FR; do pw-link mixyard-spike:out_${o}_$c out-$o:input_$c; done; done
pw-record --target out-1 -P '{ node.name=rec-1 }' --format f32 --rate 48000 --channels 2 $out/o1.wav &
R1=$!
pw-record --target out-2 -P '{ node.name=rec-2 }' --format f32 --rate 48000 --channels 2 $out/o2.wav &
R2=$!
sleep 1
pw-play --target in-a /spike/a.wav & P1=$!
pw-play --target in-b /spike/b.wav & P2=$!
sleep 9
pw-link -l > $out/links.txt
pw-dump > $out/dump.json 2>/dev/null
kill -INT $R1 $R2; wait $R1; echo "rec1 exit $?"; wait $R2; echo "rec2 exit $?"
kill $P1 $P2 2>/dev/null
kill -INT $SPIKE; wait $SPIKE; echo "spike exit $?"
grep -ciE 'error|warn' $out/pipewire.log $out/wireplumber.log
cat $out/spike.log | tail -8
