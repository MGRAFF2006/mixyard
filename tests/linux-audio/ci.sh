#!/usr/bin/env bash
# run.sh for CI, with the same arguments. If a run ends with status 75, a recording is faulty
# because the machine itself stood still at that moment (stall-watch.c): that proves nothing, so the
# suite runs once more, and that result counts. Any other failure counts at once.
set -euo pipefail
suite=$(dirname "${BASH_SOURCE[0]}")/run.sh
rc=0
"$suite" "$@" || rc=$?
[ "$rc" = 75 ] || exit "$rc"
out=""
for ((i = 1; i < $#; i++)); do [ "${!i}" != --out ] || { next=$((i + 1)); out=${!next}; }; done
[ -n "$out" ] || { echo "ci.sh: no --out" >&2; exit 2; }
# The output directory can be a mount point: move what is in it. The other lanes' output stays.
mkdir "$out/stalled-run"
find "$out" -mindepth 1 -maxdepth 1 ! -name stalled-run ! -name 44100 -exec mv -t "$out/stalled-run" {} +
[ -z "${GITHUB_ACTIONS:-}" ] ||
  echo "::warning title=Audio suite ran twice::The runner stood still at the moment a recording failed (log: stalled-run)"
rc=0
"$suite" "$@" || rc=$?
exit "$rc"
