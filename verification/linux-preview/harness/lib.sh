# Helpers for case scripts: `source "$MIXYARD_HARNESS/lib.sh"` at the top.
#
# run-case.sh provides the session and these variables:
#   CASE_OUT                 this case's artifact directory (write evidence here)
#   MIXYARD_HARNESS          this directory
#   MIXYARD_PW_RATE          graph rate
#   MIXYARD_PIPEWIRE_PID, MIXYARD_WIREPLUMBER_PID
#   MIXYARD_ENGINE_LIB, MIXYARD_ENGINE_INCLUDE, MIXYARD_BUILD_BIN (with --build)
#   MIXYARD_SOAK_SECONDS     soak duration (soak cases only)
# Fake hardware: ci_hw_sink (Audio/Sink, default sink), ci_hw_source (Audio/Source, "mic" signal).
set -euo pipefail

pwh() { python3 -I "$MIXYARD_HARNESS/pwh.py" "$@"; }
# "${RAW_PW_CAT[@]}" --playback|--record ... -: pw-cat with raw Float32 stereo
# on stdin/stdout on every PipeWire version (1.0 has no --raw; 1.4 needs it).
RAW_PW_CAT=(pw-cat)
case "$(pw-cat --help 2>&1)" in *--raw*) RAW_PW_CAT+=(--raw) ;; esac
RAW_PW_CAT+=(--format f32 --rate "$MIXYARD_PW_RATE" --channels 2)
# Background use: `pwh_bg ... &` so that $! is Python itself (killing a
# backgrounded shell function would orphan its child).
pwh_bg() { exec python3 -I "$MIXYARD_HARNESS/pwh.py" "$@"; }
note() { echo "[$(date +%T)] $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }

# check DESCRIPTION CMD...: CMD must succeed. CMD runs in a condition, so if
# it is a shell function, `set -e` does not apply inside it: let such
# functions return their own status explicitly.
check() {
  local desc=$1
  shift
  if "$@"; then note "ok: $desc"; else fail "$desc"; fi
}

# expect_fail DESCRIPTION CMD...: negative control. CMD must report a failed
# check (exit 1). Passing (0) or erroring (2, crash) both fail the case, so a
# broken helper cannot look like a detected problem.
expect_fail() {
  local desc=$1 rc=0
  shift
  "$@" || rc=$?
  case $rc in
    1) note "ok: negative control detected: $desc" ;;
    0) fail "negative control passed, helper did not detect: $desc" ;;
    *) fail "negative control errored (rc=$rc) instead of detecting: $desc" ;;
  esac
}

# require_bin NAME: prints the path of a built binary from --build DIR/bin, or fails.
require_bin() {
  local path=${MIXYARD_BUILD_BIN:-/nonexistent}/$1
  [ -x "$path" ] || fail "required binary $1 not built (expected $path; see README: case API)"
  echo "$path"
}

# play_into NODE WAV: plays WAV into NODE's inputs (explicit links, no
# WirePlumber policy). Sets PLAY_PID; the stream ends at end of file.
play_into() {
  local name=harness.play.$RANDOM
  pw-play --target 0 -P "{ node.name=$name }" "$2" > "$CASE_OUT/$name.log" 2>&1 &
  PLAY_PID=$!
  pwh wait-node "$name" > /dev/null || fail "player $name did not appear"
  pwh link "$name" "$1" > "$CASE_OUT/$name.link.json" || fail "linking $name -> $1: $(cat "$CASE_OUT/$name.link.json")"
}

# record_start NODE OUT_WAV [--monitor]: records NODE's outputs (a sink's
# monitor with --monitor) as Float32 stereo in the background. Sets REC_PID, REC_WAV.
record_start() {
  local node=$1 monitor=${3:-} name=harness.rec.$RANDOM
  REC_WAV=$2
  pw-record --target 0 -P "{ node.name=$name }" --format f32 --rate "$MIXYARD_PW_RATE" --channels 2 \
    "$REC_WAV" > "$CASE_OUT/$name.log" 2>&1 &
  REC_PID=$!
  pwh wait-node "$name" > /dev/null || fail "recorder $name did not appear"
  pwh link "$node" "$name" $monitor > "$CASE_OUT/$name.link.json" ||
    { kill "$REC_PID"; fail "linking $node -> $name: $(cat "$CASE_OUT/$name.link.json")"; }
}

# record_stop FRAMES: waits (at most 60 s) until at least FRAMES frames are on
# disk, then stops the recorder started by record_start.
record_stop() {
  local frames=$1 i
  # 4096 bytes of slack covers the WAV header.
  for i in $(seq 600); do
    [ "$(stat -c %s "$REC_WAV" 2> /dev/null || echo 0)" -ge $((frames * 8 + 4096)) ] && break
    sleep 0.1
  done
  kill -INT "$REC_PID"
  wait "$REC_PID" || true
  [ "$(stat -c %s "$REC_WAV")" -ge $((frames * 8)) ] || fail "recording $REC_WAV is shorter than $frames frames"
}

# record_frames NODE OUT_WAV FRAMES [--monitor]: record_start + record_stop.
record_frames() {
  record_start "$1" "$2" "${4:-}"
  record_stop "$3"
}

# json_get PATH: prints one field of a pwh JSON line on stdin; PATH is dotted
# keys and list indexes, e.g. `sink.default` or `nodes.0.id`.
json_get() {
  python3 -c '
import json, sys
v = json.loads(sys.stdin.readline())
for k in sys.argv[1].split("."):
    v = v[int(k)] if isinstance(v, list) else v[k]
print(v)' "$1"
}
