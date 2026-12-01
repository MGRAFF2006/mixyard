#!/bin/bash
# Build plumbing: the workflow's engine static library reaches cases and links
# with the lane's C toolchain (what the session worker, W1, builds on).
source "$MIXYARD_HARNESS/lib.sh"
cd "$CASE_OUT"

[ -f "${MIXYARD_ENGINE_LIB:-}" ] || fail "MIXYARD_ENGINE_LIB is not set; run with run-cases.sh --build DIR"
cat > abi.c <<'EOF'
#include <stdio.h>
#include "mixyard_host.h"
int main(void) { printf("mx_host_abi_version=%u\n", mx_host_abi_version()); return 0; }
EOF
cc -std=gnu11 -O2 -Wall -Wextra -Werror -I"$MIXYARD_ENGINE_INCLUDE" abi.c "$MIXYARD_ENGINE_LIB" \
  -lpthread -ldl -lm -lrt -o abi
check "engine ABI version is non-zero" sh -c './abi | tee abi.txt | grep -Eq "=[1-9][0-9]*$"'
cat abi.txt
