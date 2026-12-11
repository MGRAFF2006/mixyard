#!/bin/bash
# Scenario runner for the pw-matrix spike. Runs inside a disposable sandbox or
# container: an isolated PipeWire session (harness/session.sh), never the host's.
#
#   run.sh perf    MODE S M QUANTUM OUT   correctness + CPU (MODE = A | B)
#   run.sh click   VARIANT OUT            A0 | A10 | Bunlink | Bramp
#   run.sh lag     MODE OUT
#   run.sh vanish  MODE OUT               source killed / restarted / stalled
#   run.sh rate    RATE OUT               A at another graph rate
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/target/release/pw-matrix-spike
export MIXYARD_HARNESS_ALLOW_HOST=1
# shellcheck source=/dev/null
source "$HERE/harness/session.sh"
an() { python3 -I "$HERE/analyze.py" "$@"; }
PIDS=()

wait_node() { for _ in $(seq 100); do pw-link -o -i 2>/dev/null | grep -q "^$1:" && return 0; sleep 0.05; done; echo "node $1 missing" >&2; return 1; }
# port NODE DIR(i|o) SUFFIX -> full port name of NODE whose name ends with SUFFIX
port() { pw-link -"$2" | grep "^$1:" | grep -- "$3\$" | head -1; }
lnk() { pw-link "$1" "$2" || echo "link failed: $1 -> $2" >&2; }
link_lr() { # SRC_NODE SRC_FL_SUFFIX SRC_FR_SUFFIX DST_NODE DST_FL_SUFFIX DST_FR_SUFFIX
  lnk "$(port "$1" o "$2")" "$(port "$4" i "$5")"
  lnk "$(port "$1" o "$3")" "$(port "$4" i "$6")"
}
unlink_lr() {
  pw-link -d "$(port "$1" o "$2")" "$(port "$4" i "$5")"
  pw-link -d "$(port "$1" o "$3")" "$(port "$4" i "$6")"
}

pw_cat() { # CHANNELS NODE_NAME FILE
  local cmd=(pw-cat)
  case "$(pw-cat --help 2>&1)" in *--raw*) cmd+=(--raw) ;; esac
  "${cmd[@]}" --record --format f32 --rate "$MIXYARD_PW_RATE" --channels "$1" --target 0 \
    -P "{ node.name=$2 }" - > "$3" 2> "$OUT/$2.log" &
  PIDS+=($!)
}
target() { # create Pipeweaver-style virtual target tgt$1
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=tgt$1
    media.class=Audio/Source/Virtual audio.position=[FL FR] audio.rate=$MIXYARD_PW_RATE
    object.linger=true monitor.channel-volumes=false }" > /dev/null
}
ctl_open() { rm -f "$OUT/ctl"; mkfifo "$OUT/ctl"; exec 9<> "$OUT/ctl"; }
ctl() { echo "$*" >&9; }

ticks() { awk '{print $14+$15}' "/proc/$1/stat" 2>/dev/null || echo 0; }
cpu_window() { # SECONDS NAME=PID... -> "NAME=pct" lines
  local secs=$1; shift
  local -A t0
  local kv
  for kv in "$@"; do t0[$kv]=$(ticks "${kv#*=}"); done
  local st0 tot0; read -r st0 tot0 < <(awk '/^cpu /{print $9, $2+$3+$4+$5+$6+$7+$8+$9}' /proc/stat)
  sleep "$secs"
  local st1 tot1; read -r st1 tot1 < <(awk '/^cpu /{print $9, $2+$3+$4+$5+$6+$7+$8+$9}' /proc/stat)
  echo "steal% $(echo "scale=2; ($st1 - $st0) * 100 / ($tot1 - $tot0)" | bc)"
  for kv in "$@"; do
    echo "${kv%%=*} $(echo "scale=2; ($(ticks "${kv#*=}") - ${t0[$kv]}) * 100 / ($(getconf CLK_TCK) * $secs)" | bc)"
  done
}
graph_counts() {
  pw-dump 2>/dev/null | jq -r '"nodes=" + ([.[]|select(.type=="PipeWire:Interface:Node")]|length|tostring)
    + " links=" + ([.[]|select(.type=="PipeWire:Interface:Link")]|length|tostring)
    + " ports=" + ([.[]|select(.type=="PipeWire:Interface:Port")]|length|tostring)'
}
begin() {
  OUT=$1; mkdir -p "$OUT"
  session_start "$OUT" || exit 1
  ctl_open
}
finish() {
  for pid in "${PIDS[@]}"; do kill "$pid" 2> /dev/null; done
  wait "${PIDS[@]}" 2> /dev/null
  session_stop
}
trap finish EXIT

start_gen() { # NAME FIRST COUNT EXTRA...
  local name=$1 first=$2 count=$3; shift 3
  "$BIN" gen --name "$name" --first "$first" --sources "$count" "$@" > /dev/null 2> "$OUT/$name.log" &
  PIDS+=($!); eval "PID_$name=$!"
  wait_node "$name"
}
start_mixer() { # MODE S M GAINS [RATE]
  if [ "$1" = A ]; then
    "$BIN" matrix --sources "$2" --mixes "$3" --gains "$4" --rate "${5:-$MIXYARD_PW_RATE}" --max-frames "${MAXF:-8192}" <&9 2> "$OUT/mixer.log" &
    MIXER_PID=$!; PIDS+=($!); wait_node mxmatrix
  else
    "$BIN" sends --gains "$4" <&9 2> "$OUT/mixer.log" &
    MIXER_PID=$!; PIDS+=($!)
    local last; last=$(tail -1 "$4" | awk '{print "mxsend_"$1"_"$2}'); wait_node "$last"
  fi
}
wire_source() { # MODE GEN_NODE SOURCE GAINS : source k into the mixer (A: matrix inputs; B: every send filter of k)
  if [ "$1" = A ]; then
    link_lr "$2" "src$3_FL" "src$3_FR" mxmatrix "in$3_FL" "in$3_FR"
  else
    awk -v s="$3" '$1==s {print $2}' "$4" | while read -r m; do
      link_lr "$2" "src$3_FL" "src$3_FR" "mxsend_$3_$m" in_FL in_FR
    done
  fi
}
wire_mixes() { # MODE M GAINS : mixer outputs -> targets (B: muted sends stay unlinked, as Pipeweaver)
  local m
  for m in $(seq 0 $(($2 - 1))); do
    if [ "$1" = A ]; then
      link_lr mxmatrix "mix${m}_FL" "mix${m}_FR" "tgt$m" _FL _FR
    fi
  done
  if [ "$1" = B ]; then
    awk '$4=="0" {print $1, $2}' "$3" | while read -r s m; do
      link_lr "mxsend_${s}_$m" out_FL out_FR "tgt$m" _FL _FR
    done
  fi
}
stats_last() { grep '^stats' "$OUT/mixer.log" | tail -1; }

case "$1" in
perf)
  MODE=$2 S=$3 M=$4 Q=$5
  export MIXYARD_PW_QUANTUM=$Q
  begin "$6"
  an gains --sources "$S" --mixes "$M" --out "$OUT/gains.txt"
  start_gen mxgen 0 "$S"
  start_mixer "$MODE" "$S" "$M" "$OUT/gains.txt"
  for m in $(seq 0 $((M - 1))); do target "$m"; wait_node "tgt$m"; pw_cat 2 "rec$m" "$OUT/rec$m.raw"; wait_node "rec$m"; done
  for k in $(seq 0 $((S - 1))); do wire_source "$MODE" mxgen "$k" "$OUT/gains.txt"; done
  wire_mixes "$MODE" "$M" "$OUT/gains.txt"
  for m in $(seq 0 $((M - 1))); do link_lr "tgt$m" _FL _FR "rec$m" _FL _FR; done
  sleep 2
  graph_counts > "$OUT/graph.txt"
  pw-top -b -n 6 > "$OUT/pwtop.txt" 2>&1 &
  cpu_window 10 pipewire="$MIXYARD_PIPEWIRE_PID" mixer="$MIXER_PID" gen="$PID_mxgen" > "$OUT/cpu.txt"
  wait $! 2> /dev/null
  sleep 2
  stats_last > "$OUT/stats.txt"
  an amps --sources "$S" --mixes "$M" --dir "$OUT" --gains "$OUT/gains.txt" --rate "$MIXYARD_PW_RATE" --verbose > "$OUT/amps.json"
  echo "perf $MODE ${S}x$M q$Q | $(cat "$OUT/graph.txt") | cpu $(tr '\n' ' ' < "$OUT/cpu.txt")| $(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print("ok=%s err_db=%s absent_db=%s" % (d["ok"], d["worst_send_err_db"], d["loudest_absent_db"]))' "$OUT/amps.json") | $(stats_last | cut -d' ' -f3-)"
  ;;
click)
  V=$2
  begin "$3"
  echo "0 0 1.0 0" > "$OUT/gains.txt"
  MODE=${V:0:1}
  start_gen mxgen 0 1 --amp 0.5 --base 1000
  start_mixer "$MODE" 1 1 "$OUT/gains.txt"
  target 0; wait_node tgt0; pw_cat 2 rec0 "$OUT/rec0.raw"; wait_node rec0
  wire_source "$MODE" mxgen 0 "$OUT/gains.txt"; wire_mixes "$MODE" 1 "$OUT/gains.txt"
  link_lr tgt0 _FL _FR rec0 _FL _FR
  sleep 1.5
  case $V in
    A0) ctl g 0 0 0 0; sleep 1; ctl g 0 0 1 0 ;;
    A10 | Bramp) ctl g 0 0 0 480; sleep 1; ctl g 0 0 1 480 ;;
    Bunlink) unlink_lr mxsend_0_0 out_FL out_FR tgt0 _FL _FR; sleep 1; link_lr mxsend_0_0 out_FL out_FR tgt0 _FL _FR ;;
  esac
  sleep 1.5
  kill "${PIDS[-1]}" 2> /dev/null; sleep 0.3
  echo "click $V | $(an clicks --raw "$OUT/rec0.raw" --rate "$MIXYARD_PW_RATE") | $(stats_last | cut -d' ' -f3-)"
  ;;
lag)
  MODE=$2
  begin "$3"
  echo "0 0 1.0 0" > "$OUT/gains.txt"
  start_gen mxgen 0 1 --signal noise --amp 0.25
  start_mixer "$MODE" 1 1 "$OUT/gains.txt"
  pw_cat 4 rec4 "$OUT/rec4.raw"; wait_node rec4
  mapfile -t RP < <(pw-link -i | grep '^rec4:')
  wire_source "$MODE" mxgen 0 "$OUT/gains.txt"
  lnk "$(port mxgen o src0_FL)" "${RP[0]}"
  if [ "$MODE" = A ]; then lnk "$(port mxmatrix o mix0_FL)" "${RP[2]}"; else lnk "$(port mxsend_0_0 o out_FL)" "${RP[2]}"; fi
  sleep 3
  kill "${PIDS[-1]}" 2> /dev/null; sleep 0.3
  echo "lag $MODE | ports ${RP[*]} | $(an lag --raw "$OUT/rec4.raw" --rate "$MIXYARD_PW_RATE")"
  ;;
vanish)
  MODE=$2
  begin "$3"
  # 8 sources into mix 0 (no mix-minus here); source 7 lives in its own process.
  for s in $(seq 0 7); do echo "$s 0 0.5 0"; done > "$OUT/gains.txt"
  start_gen mxgen 0 7
  start_gen mxgen7 7 1
  start_mixer "$MODE" 8 1 "$OUT/gains.txt"
  target 0; wait_node tgt0; pw_cat 2 rec0 "$OUT/rec0.raw"; wait_node rec0
  for k in $(seq 0 6); do wire_source "$MODE" mxgen "$k" "$OUT/gains.txt"; done
  wire_source "$MODE" mxgen7 7 "$OUT/gains.txt"
  wire_mixes "$MODE" 1 "$OUT/gains.txt"; link_lr tgt0 _FL _FR rec0 _FL _FR
  sleep 2; echo "t=kill" >> "$OUT/events"; kill -9 "$PID_mxgen7"
  sleep 2; echo "t=restart" >> "$OUT/events"; start_gen mxgen7 7 1; wire_source "$MODE" mxgen7 7 "$OUT/gains.txt"
  sleep 2; echo "t=stop" >> "$OUT/events"; kill -STOP "$PID_mxgen7"
  sleep 1; echo "t=cont" >> "$OUT/events"; kill -CONT "$PID_mxgen7"
  sleep 2
  kill "$(pgrep -f 'node.name=rec0')" 2> /dev/null; sleep 0.3
  F=$(python3 -c 'print(",".join(str(300+100*s) for s in range(8)))')
  an track --raw "$OUT/rec0.raw" --freqs "$F" --amp 0.025 --win 0.1 > "$OUT/track.json"
  echo "vanish $MODE | mixer alive=$(kill -0 "$MIXER_PID" 2> /dev/null && echo yes || echo no) | $(stats_last | cut -d' ' -f3-)"
  python3 - "$OUT/track.json" << 'EOF'
import json, sys
d = json.load(open(sys.argv[1]))
rows = d["rows"]
def runs(col):
    out, cur = [], None
    for r in rows:
        state = "on" if r[col] > -10 else ("off" if r[col] < -60 else "partial")
        if cur and cur[0] == state: cur[2] = r[0]
        else:
            cur = [state, r[0], r[0]]; out.append(cur)
    return " ".join(f"{s}[{a:.1f}-{b:.1f}]" for s, a, b in out)
stable = [r for r in rows if r[0] >= 0.5]
dev = max(max(abs(r[c] - stable[0][c]) for r in stable) for c in range(1, 8))
print(f"  sources 0-6 max deviation over {len(stable)} windows: {dev:.3f} dB; source0 {runs(1)}")
print(f"  source 7 (killed/restarted/stopped): {runs(8)}")
EOF
  ;;
rate)
  export MIXYARD_PW_RATE=$2
  begin "$3"
  an gains --sources 8 --mixes 6 --out "$OUT/gains.txt"
  start_gen mxgen 0 8
  start_mixer A 8 6 "$OUT/gains.txt" "$2"
  for m in $(seq 0 5); do target "$m"; wait_node "tgt$m"; pw_cat 2 "rec$m" "$OUT/rec$m.raw"; wait_node "rec$m"; done
  for k in $(seq 0 7); do wire_source A mxgen "$k" "$OUT/gains.txt"; done
  wire_mixes A 6 "$OUT/gains.txt"
  for m in $(seq 0 5); do link_lr "tgt$m" _FL _FR "rec$m" _FL _FR; done
  sleep 5
  pw-top -b -n 2 2>&1 | grep -E 'mxmatrix|QUANT' | tail -2 > "$OUT/pwtop.txt"
  echo "rate $2 | $(an amps --sources 8 --mixes 6 --dir "$OUT" --gains "$OUT/gains.txt" --rate "$2") | $(stats_last | cut -d' ' -f3-) | $(tail -1 "$OUT/pwtop.txt")"
  ;;
grow)
  # A only: live topology change. 7 sources into mix 0 and 1; add source 7 and mix 2 while playing.
  begin "$2"
  for s in $(seq 0 6); do echo "$s 0 0.5 0"; echo "$s 1 0.5 0"; done > "$OUT/gains.txt"
  start_gen mxgen 0 7
  start_mixer A 7 2 "$OUT/gains.txt"
  for m in 0 1 2; do target "$m"; wait_node "tgt$m"; done
  pw_cat 2 rec0 "$OUT/rec0.raw"; wait_node rec0; pw_cat 2 rec2 "$OUT/rec2.raw"; wait_node rec2
  for k in $(seq 0 6); do wire_source A mxgen "$k" "$OUT/gains.txt"; done
  wire_mixes A 2 "$OUT/gains.txt"; link_lr tgt0 _FL _FR rec0 _FL _FR; link_lr tgt2 _FL _FR rec2 _FL _FR
  sleep 2; ctl addsrc 7 0 0.5
  for _ in $(seq 50); do port mxmatrix i in7_FR | grep -q . && break; sleep 0.05; done
  start_gen mxgen7 7 1; link_lr mxgen7 src7_FL src7_FR mxmatrix in7_FL in7_FR
  sleep 2; ctl addmix 2 0.25
  for _ in $(seq 50); do port mxmatrix o mix2_FR | grep -q . && break; sleep 0.05; done
  link_lr mxmatrix mix2_FL mix2_FR tgt2 _FL _FR
  sleep 2
  kill "$(pgrep -f 'node.name=rec0')" "$(pgrep -f 'node.name=rec2')" 2> /dev/null; sleep 0.3
  F=$(python3 -c 'print(",".join(str(300+100*s) for s in range(8)))')
  an track --raw "$OUT/rec0.raw" --freqs "$F" --amp 0.025 --win 0.1 > "$OUT/track0.json"
  an track --raw "$OUT/rec2.raw" --freqs "$F" --amp 0.0125 --win 0.1 > "$OUT/track2.json"
  echo "grow A | $(grep '^topology' "$OUT/mixer.log" | tr '\n' ' ')| $(stats_last | cut -d' ' -f3-)"
  python3 - "$OUT" << 'PYEOF'
import json, sys, numpy as np
out = sys.argv[1]
for name in ("rec0", "rec2"):
    x = np.fromfile(f"{out}/{name}.raw", dtype="<f4")[0::2]
    nz = np.flatnonzero(x)
    if len(nz) == 0:
        print(f"  {name}: all zero"); continue
    y = x[nz[0]:nz[-1] + 1]
    z = (y == 0).astype(np.int8)
    runs, cur = 0, 0
    for v in z:
        cur = cur + 1 if v else 0; runs = max(runs, cur)
    print(f"  {name}: longest exact-zero run after first sound = {runs} frames")
d = json.load(open(f"{out}/track0.json"))
rows = [r for r in d["rows"] if r[0] >= 0.5]
dev = max(max(abs(r[c] - rows[0][c]) for r in rows) for c in range(1, 8))
s7 = " ".join(f"{r[0]:.1f}:{r[8]:.0f}" for r in d["rows"][::5])
print(f"  mix0 sources 0-6 max deviation across {len(rows)} windows: {dev:.3f} dB; source7 dB over time: {s7}")
d2 = json.load(open(f"{out}/track2.json"))
last = d2["rows"][-3]
print(f"  mix2 (added live, all sends -12 dB) last windows per source dB: {last[1:]}")
PYEOF
  ;;
*) sed -n 2,10p "$0"; exit 2 ;;
esac
