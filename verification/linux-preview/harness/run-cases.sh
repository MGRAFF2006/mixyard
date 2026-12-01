#!/bin/bash
# Runs every given case, each on its own fresh session, and summarizes.
#
# usage: run-cases.sh [--build DIR] OUT_DIR CASE_OR_DIR...
#
# A directory argument means every *.sh file directly inside it, in name order;
# each must be executable. Zero cases is a failure, never a silent pass.
#
# --build DIR exposes built binaries to cases:
#   DIR/lib/libmixyard_host.a  -> MIXYARD_ENGINE_LIB (+ MIXYARD_ENGINE_INCLUDE)
#   DIR/bin/*                  -> MIXYARD_BUILD_BIN, prepended to PATH
# Writes OUT_DIR/summary.md (cases, results, PipeWire versions). With
# MIXYARD_EXPECT_PIPEWIRE set (e.g. "1.0.5" or ">=1.4.8"), the run also fails
# if the session's PipeWire version differs.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
build=""
if [ "${1:-}" = --build ]; then build=$(cd "$2" && pwd); shift 2; fi
[ $# -ge 2 ] || { echo "usage: run-cases.sh [--build DIR] OUT_DIR CASE_OR_DIR..." >&2; exit 2; }
out=$1
shift
mkdir -p "$out"
out=$(cd "$out" && pwd)

export MIXYARD_ENGINE_INCLUDE=$REPO/adapters/engine/include
if [ -n "$build" ]; then
  [ -f "$build/lib/libmixyard_host.a" ] && export MIXYARD_ENGINE_LIB=$build/lib/libmixyard_host.a
  if [ -d "$build/bin" ]; then
    export MIXYARD_BUILD_BIN=$build/bin
    export PATH=$build/bin:$PATH
  fi
fi

cases=()
for arg in "$@"; do
  if [ -d "$arg" ]; then
    for f in "$arg"/*.sh; do
      [ -e "$f" ] || continue
      [ -x "$f" ] || { echo "FAIL: case $f is not executable (chmod +x it)" >&2; exit 1; }
      cases+=("$f")
    done
  else
    cases+=("$arg")
  fi
done
[ ${#cases[@]} -gt 0 ] || { echo "FAIL: no cases found in: $*" >&2; exit 1; }

failed=0
rows=""
for c in "${cases[@]}"; do
  name=$(basename "$c" .sh)
  start=$SECONDS
  if "$HERE/run-case.sh" "$c" "$out/$name"; then result=pass; else result=FAIL; failed=1; fi
  rows+="| \`$name\` | $result | $((SECONDS - start)) s |"$'\n'
done

versions=$(cat "$out/$(basename "${cases[0]}" .sh)/versions.json" 2> /dev/null || echo '{}')
{
  echo "PipeWire versions: \`$versions\`"
  echo
  echo "| Case | Result | Time |"
  echo "| --- | --- | --- |"
  printf '%s' "$rows"
} > "$out/summary.md"
cat "$out/summary.md"
if [ -n "${MIXYARD_EXPECT_PIPEWIRE:-}" ]; then
  if ! python3 - "$versions" "$MIXYARD_EXPECT_PIPEWIRE" <<'EOF'
import json, sys
found = json.loads(sys.argv[1]).get("server") or ""
want = sys.argv[2]
key = lambda v: tuple(int(x) for x in v.split("."))
ok = key(found) >= key(want[2:]) if want.startswith(">=") else found == want
print(f"PipeWire {found}, expected {want}: {'ok' if ok else 'MISMATCH'}")
sys.exit(0 if ok else 1)
EOF
  then
    failed=1
  fi
fi
exit $failed
