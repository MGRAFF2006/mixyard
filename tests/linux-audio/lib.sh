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

# stall_watch_start DIR: compiles stall-watch.c into DIR and lets it log every standstill of the
# machine of STALL_MS or more to STALL_LOG, if this user may have its real-time priority.
STALL_MS=5
STALL_LOG=""
stall_watch_start() {
  local log=$CASE_OUT/stalls.log pid
  cc -O2 -Wall -Werror -o "$1/stall-watch" "$MIXYARD_HARNESS/stall-watch.c" -lpthread || return 1
  : > "$log"
  "$1/stall-watch" "$STALL_MS" >> "$log" 2>&1 & # appends, as the log is emptied below
  pid=$!
  sleep 0.2
  if ! kill -0 "$pid" 2> /dev/null; then
    note "not watched: whether the machine stands still ($(cat "$log"))"
    return 0
  fi
  # Positive control: stopped for a moment, it wakes up late.
  kill -STOP "$pid"
  sleep 0.1
  kill -CONT "$pid"
  sleep 0.1
  grep -Eq '^[0-9.]+ [0-9]{2,}[.][0-9] [0-9]+$' "$log" || return 1
  : > "$log"
  STALL_LOG=$log
}

# stalls_during_recording: when the machine stood still during the last recording, in seconds from its
# start, the time scale of the checks. For the log of a failed run.
stalls_during_recording() {
  local started
  [ -n "$STALL_LOG" ] && [ -n "${REC_WAV:-}" ] || { echo "not known"; return 0; }
  started=$(sed -n 's/^started at //p' "${REC_WAV%.wav}.rec.log" 2> /dev/null)
  [ -n "$started" ] || { echo "not known"; return 0; }
  sort -n "$STALL_LOG" | awk -v start="$started" '
    { at = $1 - start / 1e9 } at < 0 { next }
    ++n <= 20 { printf "%s%.3f s (%s ms, CPU %s)", (n > 1 ? ", " : ""), at, $2, $3 }
    END { print (n > 20 ? ", ... " n " in all" : (n ? "" : "never")) }'
}

# rt_record_build DIR: compiles the recorder into DIR. Sets RT_RECORD, and REC_SHM, the directory of
# the recorders' frame counters (run.sh removes it).
rt_record_build() {
  REC_SHM=$(mktemp -d /dev/shm/mixyard-suite.XXXXXX) || return 1
  RT_RECORD=$1/rt-record
  # shellcheck disable=SC2046
  cc -O2 -Wall -Werror -o "$RT_RECORD" "$MIXYARD_HARNESS/rt-record.c" $(pkg-config --cflags --libs libpipewire-0.3) -lpthread
}

# rt_record_selftest: the recorder loses nothing while its file cannot be written for two seconds,
# and it says so when the graph ran without it.
rt_record_selftest() {
  local pipe=$SESSION_DIR/slow-disk go=$SESSION_DIR/slow-disk-go reader rc=0 at
  mkfifo "$pipe"
  # It opens the pipe, but reads nothing before the file `go` is there.
  (exec < "$pipe"; until [ -e "$go" ]; do sleep 0.1; done; exec cat) > "$CASE_OUT/recorder-slow.wav" &
  reader=$!
  record_start ci_hw_source "$pipe" "" "$CASE_OUT/recorder-slow.rec.log"
  record_reach $((2 * MIXYARD_PW_RATE)) || return 1
  touch "$go"
  record_reach $((3 * MIXYARD_PW_RATE)) || return 1
  kill -INT "$REC_PID" && wait "$REC_PID" && wait "$reader" || return 1
  pwh gen "$CASE_OUT/recorder-expected.wav" --signal mic --seconds 6 --rate "$MIXYARD_PW_RATE" > /dev/null
  pwh_ok recorder-slow compare --expected "$CASE_OUT/recorder-expected.wav" \
    --captured "$CASE_OUT/recorder-slow.wav" --from-frame 4096 --max-offset 32768 \
    --min-frames $((3 * MIXYARD_PW_RATE - 4096)) || return 1

  record_start ci_hw_source "$CASE_OUT/recorder-stopped.wav"
  record_reach $((MIXYARD_PW_RATE / 2)) && kill -STOP "$REC_PID" || return 1
  at=$(record_count)
  sleep 0.5
  kill -CONT "$REC_PID" && record_reach $((at + MIXYARD_PW_RATE / 4)) && kill -INT "$REC_PID" || return 1
  wait "$REC_PID" || rc=$?
  [ "$rc" = 3 ] && grep -q '^missed [0-9]* at [0-9]*$' "$CASE_OUT/recorder-stopped.rec.log"
}

# record_start NODE OUT_WAV [--monitor [LOG]]: records NODE's outputs (a sink's
# monitor with --monitor) as Float32 stereo in the background. Sets REC_PID,
# REC_WAV and REC_FRAMES. The recorder's messages go to OUT.rec.log.
record_start() {
  local node=$1 monitor=${3:-} name=harness.rec.$RANDOM
  REC_WAV=$2
  record_run "$name" "${4:-${REC_WAV%.wav}.rec.log}"
  pwh link "$node" "$name" $monitor > "$CASE_OUT/$name.link.json" ||
    { kill "$REC_PID" 2> /dev/null || true; fail "linking $node -> $name: $(cat "$CASE_OUT/$name.link.json") $(record_log)"; }
}

# record_run NAME LOG: starts a recorder into REC_WAV that is linked to nothing yet.
record_run() {
  REC_FRAMES=$REC_SHM/$1
  "$RT_RECORD" "$1" "$MIXYARD_PW_RATE" "$REC_WAV" "$REC_FRAMES" > "$2" 2>&1 &
  REC_PID=$!
  wait_node "$1" > /dev/null || fail "recorder $1 did not appear: $(cat "$2")"
}

# record_count: the frames recorded so far, up to the graph's last cycle.
record_count() { od -An -N8 -tu8 "$REC_FRAMES" | tr -d ' '; }

# record_reach FRAMES: waits (at most 60 s) until that many are recorded. Fails at once if the
# recorder has ended.
record_reach() {
  local i
  for i in $(seq 1200); do
    [ "$(record_count)" -ge "$1" ] && return 0
    kill -0 "$REC_PID" 2> /dev/null || return 1
    sleep 0.05
  done
  return 1
}

# record_log: what the recorder said, on one line.
record_log() { tr '\n' ';' < "${REC_WAV%.wav}.rec.log"; }

# record_wait FRAMES: record_reach, or fail with what the recorder said.
record_wait() { record_reach "$1" || fail "$REC_WAV has $(record_count) frames, not $1: $(record_log)"; }

# record_stop FRAMES: waits until at least FRAMES frames are recorded, then stops the
# recorder started by record_start. A recorder that missed a cycle of the graph fails the run, also
# where the check on the capture would not notice (silence, say).
record_stop() {
  local frames=$1 rc=0
  record_wait "$frames"
  kill -INT "$REC_PID" 2> /dev/null || true # it may have ended; its status says why
  wait "$REC_PID" || rc=$?
  [ "$rc" = 0 ] || fail "the recorder of $REC_WAV ended with status $rc: $(record_log)"
  ! grep -q "^driver changed" "${REC_WAV%.wav}.rec.log" || note "the recorder of $REC_WAV says: $(record_log)"
  [ "$(stat -c %s "$REC_WAV")" -ge $((frames * 8)) ] || fail "$REC_WAV is shorter than $frames frames"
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
