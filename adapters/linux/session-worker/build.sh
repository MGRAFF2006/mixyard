#!/bin/bash
# Builds mixyard-pw-worker against the installed libpipewire-0.3 and the
# engine static library (cargo build --release --manifest-path adapters/engine/Cargo.toml).
#
#   build.sh [--engine-lib PATH] OUT_DIR    -> OUT_DIR/mixyard-pw-worker
#   build.sh --check OUT_DIR                -> unit tests with ASan/UBSan (no PipeWire needed)
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
CC=${CC:-cc}
FLAGS=(-std=gnu11 -O2 -g -Wall -Wextra -Wshadow -Wvla -Werror)
SRC=("$HERE/src/json.c" "$HERE/src/protocol.c")
engine=$ROOT/adapters/engine/target/release/libmixyard_host.a
check=0
while [ $# -gt 1 ]; do
  case $1 in
    --engine-lib) engine=$2; shift 2 ;;
    --check) check=1; shift ;;
    *) break ;;
  esac
done
[ $# = 1 ] || { echo "usage: build.sh [--engine-lib PATH | --check] OUT_DIR" >&2; exit 2; }
mkdir -p "$1"
out=$(cd "$1" && pwd)

if [ $check = 1 ]; then
  "$CC" "${FLAGS[@]}" -fsanitize=address,undefined -fno-sanitize-recover=all \
    "$HERE/tests/unit.c" "${SRC[@]}" -lm -o "$out/mixyard-pw-worker-unit"
  "$out/mixyard-pw-worker-unit"
  exit
fi
[ -f "$engine" ] || { echo "engine library not found: $engine" >&2; exit 1; }
# shellcheck disable=SC2046 # pkg-config output is a flag list
"$CC" "${FLAGS[@]}" $(pkg-config --cflags libpipewire-0.3) -I"$ROOT/adapters/engine/include" \
  "$HERE/src/worker.c" "${SRC[@]}" "$engine" $(pkg-config --libs libpipewire-0.3) -lpthread -ldl -lm -lrt \
  -o "$out/mixyard-pw-worker"
echo "built $out/mixyard-pw-worker against libpipewire $(pkg-config --modversion libpipewire-0.3)"
