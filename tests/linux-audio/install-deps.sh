#!/usr/bin/env bash
# Installs PipeWire, WirePlumber and the tools run.sh needs, from the
# distribution (Debian/Ubuntu). For CI runners and throwaway containers only;
# never run it on a machine whose audio you use.
set -euo pipefail

SUDO=""
[ "$(id -u)" = 0 ] || SUDO=sudo
$SUDO apt-get -o Acquire::Retries=5 update
$SUDO env DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
  pipewire pipewire-bin wireplumber dbus-daemon python3 procps iproute2 curl ca-certificates \
  gcc libc6-dev binutils pkg-config libpipewire-0.3-dev
