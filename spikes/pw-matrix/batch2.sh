#!/bin/bash
# Second batch: patched engine (bit-identical fast path), q256 comparison, live growth.
R=${1:-/home/user/out2}; mkdir -p "$R"; cd "$(dirname "$0")"
run() { local name=$1; shift; ./run.sh "$@" "$R/$name" > "$R/$name.out" 2>&1; grep -E '^(perf|click|lag|vanish|rate|grow|  )' "$R/$name.out" >> "$R/summary.txt" || echo "$name FAILED" >> "$R/summary.txt"; }
for q in 1024 256; do
  for size in "8 6" "16 8"; do
    set -- $size
    for mode in A B; do run "perf-$mode-$1x$2-q$q" perf $mode $1 $2 $q; done
  done
done
MAXF=1024 run perf-A-8x6-q1024-maxf1024 perf A 8 6 1024
run grow-A grow
for v in A10 A0; do run click-$v click $v; done
echo DONE >> "$R/summary.txt"
