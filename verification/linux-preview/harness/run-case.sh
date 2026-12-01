#!/bin/bash
# Runs one case on a fresh isolated headless PipeWire session with fake hardware.
#
# usage: run-case.sh CASE_SCRIPT OUT_DIR
#
# Per case: start session -> fake hardware -> run the case (bounded) -> fail if
# the case left processes running -> fail if Mixyard-owned objects or links
# remain -> kill leftovers -> collect pw-dump, links and logs into OUT_DIR -> stop.
# Exit status: 0 pass, anything else fail.
#
# A case may set its session in header lines (keys: rate, quantum,
# quantum-limit, pulse, timeout seconds; default timeout 300, plus
# MIXYARD_SOAK_SECONDS when set):
#   # harness: quantum=256 quantum-limit=1024
set -euo pipefail

CASE=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
OUT=$2
rm -rf "$OUT"
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
source "$(dirname "$0")/session.sh"

timeout_s=300
while read -r line; do
  case $line in
    '# harness: '*)
      for kv in ${line#'# harness: '}; do
        case ${kv#*=} in
          '' | *[!0-9]* | 0) echo "harness value in $CASE must be a positive integer: $kv" >&2; exit 2 ;;
        esac
        case $kv in
          rate=*) export MIXYARD_PW_RATE=${kv#*=} ;;
          quantum=*) export MIXYARD_PW_QUANTUM=${kv#*=} ;;
          quantum-limit=*) export MIXYARD_PW_QUANTUM_LIMIT=${kv#*=} ;;
          pulse=1) export MIXYARD_PW_PULSE=1 ;;
          timeout=*) timeout_s=${kv#*=} ;;
          *) echo "unknown harness key in $CASE: $kv" >&2; exit 2 ;;
        esac
      done ;;
  esac
done < "$CASE"
timeout_s=$((timeout_s + ${MIXYARD_SOAK_SECONDS:-0}))

trap 'session_collect; session_stop' EXIT
session_start "$OUT"
fake_hw_start

# Every process the case starts inherits this token; leftovers are found by it.
token=$(od -An -N8 -tx8 /dev/urandom | tr -d ' ')
leftovers() {
  local env pid
  for env in /proc/[0-9]*/environ; do
    pid=${env#/proc/}
    pid=${pid%/environ}
    if grep -qzx "MIXYARD_CASE_TOKEN=$token" "$env" 2> /dev/null; then echo "$pid"; fi
  done
}

echo "== case $(basename "$CASE") (timeout ${timeout_s}s)"
set +e
MIXYARD_CASE_TOKEN=$token CASE_OUT=$OUT MIXYARD_HARNESS=$HARNESS_DIR \
  timeout --kill-after=10 "$timeout_s" bash "$CASE" > "$OUT/case.log" 2>&1
rc=$?
set -e
# Not piped through tee: a background process the case leaks would keep the
# pipe open and hang the runner.
cat "$OUT/case.log"
[ "$rc" = 124 ] && echo "FAIL: case timed out after ${timeout_s}s" | tee -a "$OUT/case.log"

left=$(leftovers | tr '\n' ' ')
left=${left% }
if [ -n "$left" ]; then
  echo "FAIL: case left processes running: $(ps -o pid=,args= -p "${left// /,}" 2> /dev/null | tr '\n' ';')" |
    tee -a "$OUT/case.log"
  [ "$rc" = 0 ] && rc=1
fi
# Checked while any leftover is still alive, so its objects count as leaks too.
if ! pwh assert-no-owned --wait 2 > "$OUT/no-owned.json"; then
  echo "FAIL: Mixyard-owned objects remain: $(cat "$OUT/no-owned.json")" | tee -a "$OUT/case.log"
  [ "$rc" = 0 ] && rc=1
fi
if [ -n "$left" ]; then kill -9 $left 2> /dev/null || true; fi
echo "== case $(basename "$CASE") rc=$rc"
exit "$rc"
