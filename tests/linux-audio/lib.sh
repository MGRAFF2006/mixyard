# Helpers for run.sh (adapted from the Linux preview harness of PR #144).
#
# Expects: CASE_OUT (artifact directory), MIXYARD_HARNESS (this directory),
# MIXYARD_PW_RATE, and pwh() from session.sh.
# Fake hardware: ci_hw_sink (Audio/Sink, default sink), ci_hw_source (Audio/Source, "mic" signal).

note() { echo "[$(date +%T)] $*"; }
fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# check DESCRIPTION CMD...: CMD must succeed. CMD runs in a condition, so if
# it is a shell function, `set -e` does not apply inside it: let such
# functions return their own status explicitly.
check() {
  local desc=$1
  shift
  if "$@"; then note "ok: $desc"; else fail "$desc"; fi
}

# retry_once DESCRIPTION CMD...: for level checks on captured audio only. The
# engine's audio callback is not yet real-time safe, so a capture can contain
# a dropout. A failure is retried once with ATTEMPT=.retry (CMD uses it in its
# file names, so the first attempt's evidence stays) and reported as a warning;
# a second failure fails the run. Gain, mute and mix-minus errors are
# deterministic and fail both attempts.
RETRIES=0
ATTEMPT=""
retry_once() {
  local desc=$1
  shift
  ATTEMPT=""
  if "$@"; then note "ok: $desc"; return 0; fi
  RETRIES=$((RETRIES + 1))
  note "WARN: $desc failed once; retrying (dropouts are a known engine issue)"
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "::warning title=Linux audio retry::$desc failed once and was retried"
  fi
  ATTEMPT=.retry
  if "$@"; then note "ok: $desc (on retry)"; else fail "$desc (also on retry)"; fi
}

# expect_fail DESCRIPTION CMD...: negative control. CMD must report a failed
# check (exit 1). Passing (0) or erroring (2, crash) both fail the run, so a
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

# wait_node NAME [ARGS...]: pwh wait-node; on failure its JSON (with any probe
# error) goes to stderr instead of being lost.
wait_node() {
  local result
  result=$(pwh wait-node "$@") && return 0
  echo "$result" >&2
  return 1
}

# pwh_ok LABEL ARGS...: run a pwh check, keep its JSON line as evidence, pass its status on.
pwh_ok() {
  local label=$1
  shift
  pwh "$@" > "$CASE_OUT/$label.json" || { cat "$CASE_OUT/$label.json" >&2; return 1; }
}

# pwh_quiet LABEL ARGS...: like pwh_ok without echoing a failure (for expect_fail).
pwh_quiet() {
  local label=$1
  shift
  pwh "$@" > "$CASE_OUT/$label.json"
}

# play_into NODE WAV: plays WAV into NODE's inputs (explicit links, no
# WirePlumber policy). Sets PLAY_PID; the stream ends at end of file.
play_into() {
  local name=harness.play.$RANDOM
  pw-play --target 0 -P "{ node.name=$name node.autoconnect=false }" "$2" > "$CASE_OUT/$name.log" 2>&1 &
  PLAY_PID=$!
  wait_node "$name" > /dev/null || fail "player $name did not appear"
  pwh link "$name" "$1" > "$CASE_OUT/$name.link.json" || fail "linking $name -> $1: $(cat "$CASE_OUT/$name.link.json")"
}

# record_start NODE OUT_WAV [--monitor]: records NODE's outputs (a sink's
# monitor with --monitor) as Float32 stereo in the background. Sets REC_PID, REC_WAV.
record_start() {
  local node=$1 monitor=${3:-} name=harness.rec.$RANDOM
  REC_WAV=$2
  pw-record --target 0 -P "{ node.name=$name node.autoconnect=false }" --format f32 \
    --rate "$MIXYARD_PW_RATE" --channels 2 "$REC_WAV" > "$CASE_OUT/$name.log" 2>&1 &
  REC_PID=$!
  wait_node "$name" > /dev/null || fail "recorder $name did not appear"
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

# json_get PATH: prints one field of a JSON document on stdin; PATH is dotted
# keys and list indexes, e.g. `sink.default` or `nodes.0.id`.
json_get() {
  python3 -c '
import json, sys
v = json.load(sys.stdin)
for k in sys.argv[1].split("."):
    v = v[int(k)] if isinstance(v, list) else v[k]
print(json.dumps(v) if isinstance(v, (dict, list)) else v)' "$1"
}
