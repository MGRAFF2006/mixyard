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

# level_check DESCRIPTION CMD...: a check on captured audio. CMD adds each
# levels result it writes to LEVELS_JSON. Any deviation fails, including a
# dropout. On
# failure the measured errors go to the log and, in CI, to the job summary.
LEVELS_JSON=()
level_check() {
  local desc=$1 why
  shift
  LEVELS_JSON=()
  if "$@"; then note "ok: $desc"; return 0; fi
  why=$(level_errors "${LEVELS_JSON[@]}")
  summary "- **Failed:** $desc. ${why:-no levels result}"
  fail "$desc: ${why:-no levels result}"
}

# summary LINE: appended to the GitHub job summary when there is one.
summary() {
  [ -n "${GITHUB_STEP_SUMMARY:-}" ] || return 0
  [ -s "$GITHUB_STEP_SUMMARY" ] || echo "### Linux audio: failed level checks" >> "$GITHUB_STEP_SUMMARY"
  echo "$1" >> "$GITHUB_STEP_SUMMARY"
}

# level_errors FILE...: the error texts of the failed levels results.
level_errors() {
  [ $# -gt 0 ] || return 0
  python3 - "$@" << 'EOF_PY'
import json, sys
errors = []
for path in sys.argv[1:]:
    try:
        with open(path) as f:
            result = json.load(f)
    except (OSError, ValueError):
        errors.append(f"{path}: no result")
        continue
    if result.get("ok") is not True:
        errors.append(str(result.get("error", "no error text")))
print("; ".join(errors))
EOF_PY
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
# WirePlumber policy). Sets PLAY_PID and PLAY_NAME; the stream ends at end of file.
play_into() {
  local name=harness.play.$RANDOM
  PLAY_NAME=$name
  pw-play --target 0 -P "{ node.name=$name node.autoconnect=false }" "$2" > "$CASE_OUT/$name.log" 2>&1 &
  PLAY_PID=$!
  wait_node "$name" > /dev/null || fail "player $name did not appear"
  pwh link "$name" "$1" > "$CASE_OUT/$name.link.json" || fail "linking $name -> $1: $(cat "$CASE_OUT/$name.link.json")"
}

# rt_record_build DIR: compiles the recorder into DIR. Sets RT_RECORD.
rt_record_build() {
  RT_RECORD=$1/rt-record
  # shellcheck disable=SC2046
  cc -O2 -Wall -Werror -o "$RT_RECORD" "$MIXYARD_HARNESS/rt-record.c" $(pkg-config --cflags --libs libpipewire-0.3)
}

# rt_record_selftest: the recorder loses nothing while its file cannot be written for two seconds,
# and it says so when the graph ran without it.
rt_record_selftest() {
  local pipe=$SESSION_DIR/slow-disk pid log=$CASE_OUT/recorder-stopped.rec.log
  mkfifo "$pipe"
  (sleep 2; exec cat) < "$pipe" > "$CASE_OUT/recorder-slow.wav" &
  record_start ci_hw_source "$pipe"
  sleep 3.5
  kill -INT "$REC_PID"
  wait "$REC_PID" || return 1
  wait $! || return 1
  pwh gen "$CASE_OUT/recorder-expected.wav" --signal mic --seconds 6 --rate "$MIXYARD_PW_RATE" > /dev/null
  pwh_ok recorder-slow compare --expected "$CASE_OUT/recorder-expected.wav" \
    --captured "$CASE_OUT/recorder-slow.wav" --from-frame 4096 --max-offset 32768 \
    --min-frames $((3 * MIXYARD_PW_RATE - 4096)) || return 1
  record_start ci_hw_source "$CASE_OUT/recorder-stopped.wav"
  pid=$REC_PID
  sleep 1
  kill -STOP "$pid"
  sleep 0.5
  kill -CONT "$pid"
  sleep 0.5
  kill -INT "$pid"
  wait "$pid" && return 1
  grep -q '^missed [0-9]* at [0-9]*$' "$log"
}

# record_start NODE OUT_WAV [--monitor]: records NODE's outputs (a sink's
# monitor with --monitor) as Float32 stereo in the background. Sets REC_PID, REC_WAV.
record_start() {
  local node=$1 monitor=${3:-} name=harness.rec.$RANDOM
  REC_WAV=$2
  REC_LOG=${REC_WAV%.wav}.rec.log
  "$RT_RECORD" "$name" "$MIXYARD_PW_RATE" "$REC_WAV" > "$REC_LOG" 2>&1 &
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
  wait "$REC_PID" || note "the recorder of ${REC_WAV##*/} says: $(tr '\n' ';' < "${REC_WAV%.wav}.rec.log")"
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
