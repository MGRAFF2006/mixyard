#!/bin/bash
# The `pulse=1` session option: pipewire-pulse serves the private session (for
# cases that drive apps through the PulseAudio API).
# harness: pulse=1
source "$MIXYARD_HARNESS/lib.sh"
cd "$CASE_OUT"

sock=$XDG_RUNTIME_DIR/pulse/native
check "pulse socket in the private runtime directory" test -S "$sock"
check "pipewire-pulse accepts connections" \
  python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.settimeout(5); s.connect(sys.argv[1])' "$sock"
