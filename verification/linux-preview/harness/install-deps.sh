#!/bin/bash
# Installs the distribution's PipeWire, WirePlumber, tools and a C toolchain
# with libpipewire headers (for the session worker). For CI runners and
# throwaway containers only; never run it on a machine whose audio you use.
set -euo pipefail

SUDO=""
[ "$(id -u)" = 0 ] || SUDO=sudo
if command -v apt-get > /dev/null; then
  $SUDO apt-get -o Acquire::Retries=5 update
  $SUDO env DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
    pipewire pipewire-bin pipewire-pulse wireplumber dbus-daemon python3 procps \
    gcc libc6-dev pkg-config libpipewire-0.3-dev libspa-0.2-dev
elif command -v dnf > /dev/null; then
  dnf install -y pipewire pipewire-utils pipewire-pulseaudio wireplumber dbus-daemon python3 procps-ng \
    gcc pkgconf-pkg-config pipewire-devel
elif command -v pacman > /dev/null; then
  pacman -Syu --noconfirm --needed pipewire pipewire-audio pipewire-pulse wireplumber dbus python procps-ng \
    gcc pkgconf
else
  echo "no supported package manager (apt-get, dnf, pacman)" >&2
  exit 1
fi
