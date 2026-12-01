# Helpers for runtime cases (cases/runtime-*.sh): the full chain
# mixyard-runtime serve -> mixyard-pw-worker -> this private session.
# Source after the harness lib.sh. The worker runs behind a traced wrapper
# that logs every protocol line with a monotonic timestamp in
# $CASE_OUT/trace/{to,from}-worker.log (same process, same pid: the wrapper
# execs the worker).
RT_LIB=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
WCTL_PY=$RT_LIB/../../../../adapters/linux/session-worker/tests/wctl.py
DEV=pipewire:node.name:

# ipc COMMAND [ARGS_JSON] [--expect-error CODE]: one runtime request; prints the reply line.
ipc() { python3 -I "$RT_LIB/ipc.py" "$RT_INSTANCE" "$@"; }
rtctl() { python3 -I "$RT_LIB/rtctl.py" "$@"; }
wctl() { python3 -I "$WCTL_PY" "$@"; }

# rt_start INSTANCE: starts mixyard-runtime serve with its own store and the
# traced worker; sets RT_INSTANCE, RT_PID, RT_STORE. Stops it on exit.
rt_start() {
  RT_INSTANCE=$1
  RT_STORE=$CASE_OUT/store
  local runtime worker
  runtime=$(require_bin mixyard-runtime)
  worker=$(require_bin mixyard-pw-worker)
  MIXYARD=$(require_bin mixyard)
  mkdir -p "$CASE_OUT/trace"
  cat > "$CASE_OUT/traced-worker" << WRAP
#!/bin/bash
# Same pid as the worker (exec); the two relays are its children and end with its pipes.
exec "$worker" "\$@" < <(exec python3 -I "$RT_LIB/trace.py" "$CASE_OUT/trace/to-worker.log") \\
  > >(exec python3 -I "$RT_LIB/trace.py" "$CASE_OUT/trace/from-worker.log")
WRAP
  chmod +x "$CASE_OUT/traced-worker"
  "$runtime" serve --instance "$RT_INSTANCE" --worker "$CASE_OUT/traced-worker" --store "$RT_STORE" \
    > "$CASE_OUT/runtime.out" 2> "$CASE_OUT/runtime.err" &
  RT_PID=$!
  trap rt_cleanup EXIT
  for _ in $(seq 100); do ipc status > /dev/null 2>&1 && break; sleep 0.05; done
  ipc status > "$CASE_OUT/status-initial.json" || fail "runtime did not serve: $(cat "$CASE_OUT/runtime.err")"
  note "runtime $RT_INSTANCE up (pid $RT_PID)"
}

# On any exit: processes in RT_KILL_ON_EXIT (players) are stopped, a still
# running runtime is shut down (which stops audio), then killed.
RT_KILL_ON_EXIT=()
rt_cleanup() {
  local rc=$? pid
  for pid in "${RT_KILL_ON_EXIT[@]}"; do kill "$pid" 2> /dev/null || true; wait "$pid" 2> /dev/null || true; done
  if [ -n "${RT_PID:-}" ] && kill -0 "$RT_PID" 2> /dev/null; then
    kill -CONT $(rt_worker_pids) 2> /dev/null || true
    ipc shutdown > /dev/null 2>&1 || true
    for _ in $(seq 50); do kill -0 "$RT_PID" 2> /dev/null || break; sleep 0.1; done
    kill -9 "$RT_PID" 2> /dev/null || true
    wait "$RT_PID" 2> /dev/null || true
  fi
  [ $rc = 0 ] || { echo "--- runtime.err (tail)"; tail -n 30 "$CASE_OUT/runtime.err" 2> /dev/null; } >&2
  exit $rc
}

# rt_worker_pids: pids of the runtime's mixyard-pw-worker children (normally one).
# (comm is cut to 15 characters, so match the executable path.)
rt_worker_pids() { pgrep -P "$RT_PID" -f '/mixyard-pw-worker( |$)' || true; }
# rt_worker_pid: exactly one worker, or fail.
rt_worker_pid() {
  local pids
  pids=$(rt_worker_pids)
  [ "$(echo "$pids" | grep -c .)" = 1 ] || fail "expected one worker, found: '$pids'"
  echo "$pids"
}

# jget PATH: like json_get, for a whole (possibly pretty-printed) JSON document on stdin.
jget() {
  python3 -c '
import json, sys
v = json.load(sys.stdin)
for k in sys.argv[1].split("."):
    v = v[int(k)] if isinstance(v, list) else v[k]
print(v)' "$1"
}

# rt_store_revision: the store's current revision.
rt_store_revision() { "$MIXYARD" profiles --store "$RT_STORE" list | jget storeRevision; }

# rt_draft CONFIG_JSON_FILE: writes CONFIG as the draft; sets STORE_REV and DIGEST
# (preview's sensitivePathsDigest for that config).
rt_draft() {
  local config=$1 rev
  rev=$(rt_store_revision)
  "$MIXYARD" profiles --store "$RT_STORE" draft "$rev" "$config" > "$CASE_OUT/draft.json" ||
    fail "draft $config: $(cat "$CASE_OUT/draft.json")"
  STORE_REV=$(jget storeRevision < "$CASE_OUT/draft.json")
  echo '{"schemaVersion":2,"revision":1,"platform":"linux","evidence":"simulated","sources":[],"outputs":[]}' \
    > "$CASE_OUT/empty-inventory.json"
  "$MIXYARD" profiles --store "$RT_STORE" preview "$config" "$CASE_OUT/empty-inventory.json" > "$CASE_OUT/preview.json" ||
    fail "preview $config: $(cat "$CASE_OUT/preview.json")"
  DIGEST=$(jget result.sensitivePathsDigest < "$CASE_OUT/preview.json")
}

# rt_apply CONFIG_JSON_FILE: draft + reviewed audio-apply; sets ACCEPTED (config revision).
rt_apply() {
  rt_draft "$1"
  ipc audio-apply "{\"storeRevision\":$STORE_REV,\"reviewedSensitivePaths\":\"$DIGEST\"}" > "$CASE_OUT/apply.json" ||
    fail "audio-apply $1: $(cat "$CASE_OUT/apply.json")"
  ACCEPTED=$(json_get result.accepted < "$CASE_OUT/apply.json")
  note "audio-apply $1: accepted config revision $ACCEPTED"
}

# rt_wait_applied [REVISION]: status shows the accepted revision applied (10 s).
rt_wait_applied() {
  local args=()
  [ -n "${1:-}" ] && args=(--revision "$1")
  rtctl wait-applied "$RT_INSTANCE" "${args[@]}" > "$CASE_OUT/status.json" ||
    fail "not applied: $(cat "$CASE_OUT/status.json")"
}

# status_is FIELD VALUE: `status` result field (json_get rendering: True/False/None).
status_is() {
  local got
  got=$(ipc status | json_get "result.$1")
  [ "$got" = "$2" ] || { echo "status $1 is $got, expected $2" >&2; return 1; }
}

# endpoint_is KEY FIELD VALUE: audio-status endpoint field.
endpoint_is() {
  local got
  got=$(rtctl endpoint "$RT_INSTANCE" "$1" | json_get "$2") || return 1
  [ "$got" = "$3" ] || { echo "endpoint $1 $2 is $got, expected $3" >&2; return 1; }
}

# reply_ok REPLY_FILE FIELD VALUE: a result field of a saved reply.
reply_is() {
  local got
  got=$(json_get "$2" < "$1")
  [ "$got" = "$3" ] || { echo "$2 is $got, expected $3: $(cat "$1")" >&2; return 1; }
}

# rt_shutdown: `shutdown` stops audio first; the runtime and worker exit, nothing owned remains.
rt_shutdown() {
  ipc shutdown > "$CASE_OUT/shutdown.json" || fail "shutdown: $(cat "$CASE_OUT/shutdown.json")"
  local rc=0
  for _ in $(seq 100); do kill -0 "$RT_PID" 2> /dev/null || break; sleep 0.05; done
  kill -0 "$RT_PID" 2> /dev/null && fail "runtime still running 5 s after shutdown"
  wait "$RT_PID" || rc=$?
  [ $rc = 0 ] || fail "runtime exited with $rc after shutdown"
  pgrep -f '/mixyard-pw-worker( |$)' > /dev/null && fail "a worker survived the runtime shutdown"
  check "no Mixyard-owned node or link remains after shutdown" pwh assert-no-owned --wait 2
}

# ms_since START_NS: milliseconds since START_NS (date +%s%N).
ms_since() { echo $((($(date +%s%N) - $1) / 1000000)); }
