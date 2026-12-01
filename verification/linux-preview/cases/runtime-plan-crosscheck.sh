#!/bin/bash
# Cross-check: the PLAN the runtime's session plan builder sends for W1's test
# scenario config equals what W1's `wctl.py plan` sends for it (after filling
# serde default fields; the runtime's tight engine limits and its mix-name
# descriptions are reported, not compared), and the real worker accepts it:
# every owned node has the contract name.
source "$MIXYARD_HARNESS/lib.sh"
source "$(dirname "$0")/lib/runtime-case.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

wctl plan --revision 1 | python3 -c 'import json, sys; json.dump(json.load(sys.stdin)["plan"]["host"]["config"], sys.stdout)' > config.json
rt_start plan
rt_apply config.json
rt_wait_applied "$ACCEPTED"
limit=$(ipc audio-status | json_get result.graph.quantumLimit)
frames=$((limit < 8192 ? limit : 8192))
rtctl plan trace > runtime-apply.json
wctl plan --id "$(json_get id < runtime-apply.json)" --revision "$ACCEPTED" --generation 1 --rate "$R" \
  --max-frames "$frames" > wctl-apply.json
rtctl plan-diff runtime-apply.json wctl-apply.json > plan-diff-all.txt || true
note "all differences (informational):"
cat plan-diff-all.txt
check "runtime PLAN == wctl PLAN except engine limits and descriptions" \
  rtctl plan-diff runtime-apply.json wctl-apply.json --ignore limits,descriptions
for n in filter sink.a sink.b mic.v1 mic.v2 mic.v3; do
  check "owned node mixyard.plan.$n exists" pwh nodes --prop node.name=mixyard.plan.$n --expect-count 1
done
check "exactly 6 owned nodes" pwh nodes --prop mixyard.owner=plan --expect-count 6
rt_shutdown
