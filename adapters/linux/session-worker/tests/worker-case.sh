# Helpers for worker cases in verification/linux-preview/cases/worker-*.sh.
# Source after the harness lib.sh. The worker runs as instance "ci" with its
# stdin on fd 3 (closing fd 3 is stdin EOF) and its stdout in $CASE_OUT/worker.out.
WCTL="python3 -I $(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/wctl.py"
wctl() { $WCTL "$@"; }

# worker_start: starts the worker and waits for `ready`; sets WORKER_PID,
# WORKER_OUT and QUANTUM_LIMIT. WORKER_ENV (NAME=VALUE...) adds environment.
worker_start() {
  local bin
  bin=$(require_bin mixyard-pw-worker)
  WORKER_OUT=$CASE_OUT/worker.out
  rm -f "$CASE_OUT/worker.in"
  mkfifo "$CASE_OUT/worker.in"
  # shellcheck disable=SC2086 # WORKER_ENV is a list of NAME=VALUE words
  env ${WORKER_ENV:-} "$bin" --instance ci < "$CASE_OUT/worker.in" > "$WORKER_OUT" 2> "$CASE_OUT/worker.err" &
  WORKER_PID=$!
  exec 3> "$CASE_OUT/worker.in"
  wctl wait "$WORKER_OUT" --event ready --timeout 15 > "$CASE_OUT/ready.json" ||
    fail "worker not ready: $(cat "$CASE_OUT/ready.json") $(tail -5 "$CASE_OUT/worker.err")"
  QUANTUM_LIMIT=$(json_get quantumLimit < "$CASE_OUT/ready.json")
  note "worker ready: $(cat "$CASE_OUT/ready.json")"
}

# wsend LINE: one protocol line to the worker.
wsend() { printf '%s\n' "$1" >&3; }

# wreply ID [--expect-error CODE]: waits for the reply to request ID.
wreply() {
  local id=$1
  shift
  wctl wait "$WORKER_OUT" --reply "$id" "$@"
}

# apply ID REVISION GENERATION [plan options]: sends the scenario plan and
# requires an ok reply.
apply() {
  local id=$1 rev=$2 gen=$3
  shift 3
  wsend "$(wctl plan --id "$id" --revision "$rev" --generation "$gen" --max-frames "$QUANTUM_LIMIT" "$@")"
  check "apply $id acknowledged by the audio thread" wreply "$id"
}

# serial NODE_NAME: object.serial of a node.
serial() { pwh nodes --prop "node.name=$1" --expect-count 1 | json_get nodes.0.serial; }

# worker_stop ID: `stop` must remove everything, reply and exit 0.
worker_stop() {
  wsend "{\"op\":\"stop\",\"id\":$1}"
  check "stop acknowledged" wreply "$1"
  local rc=0
  wait "$WORKER_PID" || rc=$?
  exec 3>&-
  [ $rc = 0 ] || fail "worker exited with $rc after stop"
  # linger=false objects vanish asynchronously after the worker disconnects
  check "no Mixyard-owned node or link remains after stop" pwh assert-no-owned --wait 2
}

# link_exists OUT_PORT IN_PORT: a link between these two ports exists (exact names).
link_exists() {
  pw-link -l | awk -v o="$1" -v i="$2" '/^[^ \t]/ {cur = $0} $1 == "|->" && cur == o && $2 == i {found = 1}
    END {exit !found}'
}

# port_feeding NODE_PORT: the port linked into NODE_PORT from the filter
# (for example the filter output feeding a virtual mic).
filter_port_into() {
  pw-link -l | awk -v i="$1" '/^mixyard\.ci\.filter:/ {cur = $0} $1 == "|->" && $2 == i && cur != "" {print cur; exit}'
}

# filter_port_from SRC_PORT: the filter port SRC_PORT feeds.
filter_port_from() {
  pw-link -l | awk -v o="$1" '/^[^ \t]/ {cur = $0} $1 == "|->" && cur == o && $2 ~ /^mixyard\.ci\.filter:/ {print $2; exit}'
}
