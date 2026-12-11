#!/bin/bash
# CPU repeatability: interleaved A/B pairs, patched engine, steal recorded.
R=${1:-/home/user/out3}; mkdir -p "$R"; cd "$(dirname "$0")"
run() { local name=$1; shift; ./run.sh "$@" "$R/$name" > "$R/$name.out" 2>&1; grep -E '^perf' "$R/$name.out" >> "$R/summary.txt" || echo "$name FAILED" >> "$R/summary.txt"; }
for i in 1 2 3; do
  for q in 1024 512; do
    for mode in A B; do run "perf-$mode-8x6-q$q-$i" perf $mode 8 6 $q; done
  done
  for mode in A B; do run "perf-$mode-16x8-q1024-$i" perf $mode 16 8 1024; done
done
echo DONE >> "$R/summary.txt"
