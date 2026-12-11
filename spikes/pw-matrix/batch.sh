#!/bin/bash
# Full spike batch; one summary line per scenario in $1/summary.txt
R=${1:-/home/user/out}; mkdir -p "$R"; cd "$(dirname "$0")"
run() { local name=$1; shift; ./run.sh "$@" "$R/$name" > "$R/$name.out" 2>&1; grep -E '^(perf|click|lag|vanish|rate|  )' "$R/$name.out" >> "$R/summary.txt" || echo "$name FAILED" >> "$R/summary.txt"; }
for q in 1024 128; do
  for size in "3 3" "8 6" "16 8"; do
    set -- $size
    for mode in A B; do run "perf-$mode-$1x$2-q$q" perf $mode $1 $2 $q; done
  done
done
MAXF=1024 run perf-A-8x6-q1024-maxf1024 perf A 8 6 1024
MAXF=256 run perf-A-8x6-q128-maxf256 perf A 8 6 128
for v in A0 A10 Bunlink Bramp; do run click-$v click $v; done
for m in A B; do run lag-$m lag $m; done
for m in A B; do run vanish-$m vanish $m; done
run rate-44100 rate 44100
echo DONE >> "$R/summary.txt"
