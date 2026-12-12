#!/usr/bin/env bash
# Build and run the Mixyard Linux preview from this source checkout.
#
#   scripts/preview.sh check              check what building and running need
#   scripts/preview.sh build              build mixyard-daemon, mixyard and mixyard-client (--locked)
#   scripts/preview.sh run                build, then run the daemon in this terminal (Ctrl-C stops it)
#   scripts/preview.sh install            build, copy the binaries to ~/.local/bin and start a
#                                         systemd user service that starts with your session
#   scripts/preview.sh uninstall          stop Mixyard; remove the service, the binaries in
#                                         ~/.local/bin and the login autostart entry
#   scripts/preview.sh uninstall --purge  also delete Mixyard's settings, profiles and logs
#
# Guide: docs/install-linux.md. Nothing here needs root, and nothing touches your
# PipeWire or WirePlumber configuration.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ENGINE=$ROOT/engine/pipeweaver
BUILD_DIR=$ENGINE/target/release
BINARIES=(mixyard-daemon mixyard mixyard-client)
UI_URL=http://127.0.0.1:6498
UI_PORT=6498

INSTALL_DIR=$HOME/.local/bin
CONFIG_HOME=${XDG_CONFIG_HOME:-$HOME/.config}
DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
UNIT_NAME="mixyard-daemon.service"
UNIT_FILE=$CONFIG_HOME/systemd/user/$UNIT_NAME

# Minimum versions. PipeWire 1.0.5 is Ubuntu 24.04's and the oldest the audio suite
# tests. Rust: the newest `rust-version` among the locked dependencies (CI builds
# with 1.97.1). Node.js: what the web UI's Vite needs.
MIN_PIPEWIRE=1.0.5
MIN_RUST=1.95.0
MIN_NODE_20=20.19.0
MIN_NODE_22=22.12.0

say() { printf '%s\n' "$*"; }
die() {
  printf 'preview.sh: %s\n' "$*" >&2
  exit 1
}

# version_ge A B: version A is at least B (numeric dotted versions).
version_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n1)" = "$2" ]; }

distro_id() {
  local id="" id_like=""
  if [ -r /etc/os-release ]; then
    # shellcheck disable=SC1091
    id=$(. /etc/os-release && printf '%s' "${ID:-}")
    # shellcheck disable=SC1091
    id_like=$(. /etc/os-release && printf '%s' "${ID_LIKE:-}")
  fi
  case " $id $id_like " in
    *" fedora "*) echo fedora ;;
    *" debian "* | *" ubuntu "*) echo debian ;;
    *) echo other ;;
  esac
}

# pkg_hint DEBIAN_PACKAGES FEDORA_PACKAGES: the install command for this distribution.
pkg_hint() {
  case $(distro_id) in
    debian) echo "sudo apt install $1" ;;
    fedora) echo "sudo dnf install $2" ;;
    *) echo "install $1 (Debian/Ubuntu names) with your package manager" ;;
  esac
}

PROBLEMS=()
problem() { PROBLEMS+=("$*"); }

check_build_tools() {
  local v
  if ! command -v cargo > /dev/null || ! command -v rustc > /dev/null; then
    problem "Rust is missing. Install it with rustup: https://rustup.rs (then open a new terminal)"
  else
    v=$(rustc --version | awk '{print $2}')
    version_ge "${v%%-*}" "$MIN_RUST" ||
      problem "Rust $v is too old (need $MIN_RUST or newer). With rustup: rustup update stable"
  fi
  command -v clang > /dev/null || problem "clang is missing: $(pkg_hint clang clang)"
  if ! command -v pkg-config > /dev/null; then
    problem "pkg-config is missing: $(pkg_hint pkg-config pkgconf-pkg-config)"
  elif ! pkg-config --exists libpipewire-0.3; then
    problem "PipeWire's development files are missing: $(pkg_hint libpipewire-0.3-dev pipewire-devel)"
  else
    v=$(pkg-config --modversion libpipewire-0.3)
    version_ge "$v" "$MIN_PIPEWIRE" ||
      problem "libpipewire-0.3 $v is too old (need $MIN_PIPEWIRE or newer); Mixyard does not support this distribution release"
  fi
  if ! command -v node > /dev/null || ! command -v npm > /dev/null; then
    problem "Node.js and npm are missing. Install Node.js 24 (see docs/install-linux.md)"
  else
    v=$(node --version)
    v=${v#v}
    if ! { version_ge "$v" "$MIN_NODE_22" || { version_ge "$v" "$MIN_NODE_20" && [ "${v%%.*}" = 20 ]; }; }; then
      problem "Node.js $v is too old (need $MIN_NODE_20 or newer in the 20 series, or $MIN_NODE_22 or newer; 24 recommended, see docs/install-linux.md)"
    fi
  fi
}

check_session() {
  local v
  if ! command -v pipewire > /dev/null || ! command -v pw-cli > /dev/null; then
    problem "PipeWire is not installed: $(pkg_hint 'pipewire pipewire-bin wireplumber' 'pipewire pipewire-utils wireplumber')"
    return 0
  fi
  v=$(pipewire --version | sed -n 's/^Linked with libpipewire //p')
  if [ -z "$v" ]; then
    problem "could not read the PipeWire version from 'pipewire --version'"
  elif ! version_ge "$v" "$MIN_PIPEWIRE"; then
    problem "PipeWire $v is too old (need $MIN_PIPEWIRE or newer)"
  fi
  if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
    problem "XDG_RUNTIME_DIR is not set: run this from your desktop session, not from sudo or su"
  elif ! timeout 5 pw-cli info 0 > /dev/null 2>&1; then
    problem "no PipeWire session answers. On a desktop: systemctl --user start pipewire.socket pipewire.service wireplumber.service"
  fi
  # WirePlumber is a client of the session; other session managers are not supported.
  if ! command -v wireplumber > /dev/null; then
    problem "WirePlumber is not installed: $(pkg_hint wireplumber wireplumber), then systemctl --user enable --now wireplumber.service"
  elif ! pgrep -u "$(id -u)" -x wireplumber > /dev/null 2>&1; then
    problem "WirePlumber is not running in your session: systemctl --user enable --now wireplumber.service"
  fi
}

report() {
  local what=$1
  if [ ${#PROBLEMS[@]} -eq 0 ]; then
    say "ok: $what"
    return 0
  fi
  say "Not ready ($what):" >&2
  local p
  for p in "${PROBLEMS[@]}"; do say "  - $p" >&2; done
  exit 1
}

cmd_check() {
  [ "$(uname -s)" = Linux ] || die "the preview runs on Linux only"
  check_build_tools
  check_session
  report "build tools and a PipeWire session with WirePlumber"
}

cmd_build() {
  check_build_tools
  report "build tools"
  say "Building in $ENGINE (the first build takes a few minutes)..."
  (cd "$ENGINE" && cargo build --locked --release --bin mixyard-daemon --bin mixyard --bin mixyard-client)
  local bin
  for bin in "${BINARIES[@]}"; do [ -x "$BUILD_DIR/$bin" ] || die "build did not produce $BUILD_DIR/$bin"; done
  say "Built: ${BINARIES[*]} in $BUILD_DIR"
}

# daemon_running MIXYARD_BIN: the daemon answers on its local socket. The output is
# read whole: `grep -q` on a pipe would close it early and fail `mixyard` (pipefail).
daemon_running() {
  local status
  status=$("$1" status 2> /dev/null) || return 1
  [[ $status == *'"running": true'* ]]
}

port_in_use() {
  command -v ss > /dev/null || return 1
  [ -n "$(ss -Hltn "sport = :$UI_PORT" 2> /dev/null)" ]
}

refuse_if_running() {
  if daemon_running "$BUILD_DIR/mixyard"; then
    die "a Mixyard daemon is already running. Stop it first: 'mixyard stop', or 'systemctl --user stop $UNIT_NAME' if you installed the service"
  fi
  if port_in_use; then
    die "another program listens on port $UI_PORT. Find it with: ss -ltnp 'sport = :$UI_PORT'"
  fi
}

cmd_run() {
  cmd_build
  check_session
  report "PipeWire session"
  refuse_if_running
  say ""
  say "Mixyard is starting. Open its UI at $UI_URL"
  say "Commands: $BUILD_DIR/mixyard --help    Stop: Ctrl-C here, or 'mixyard stop'"
  say ""
  exec "$BUILD_DIR/mixyard-daemon" --background
}

cmd_install() {
  if ! command -v systemctl > /dev/null || ! systemctl --user show-environment > /dev/null 2>&1; then
    die "no systemd user manager here; use 'scripts/preview.sh run' instead"
  fi
  cmd_build
  check_session
  report "PipeWire session"
  if ! systemctl --user is-active --quiet "$UNIT_NAME"; then
    refuse_if_running
  fi

  mkdir -p "$INSTALL_DIR" "$(dirname "$UNIT_FILE")"
  local bin
  for bin in "${BINARIES[@]}"; do
    install -m 0755 "$BUILD_DIR/$bin" "$INSTALL_DIR/$bin"
  done
  cat > "$UNIT_FILE" << EOF
# Installed by Mixyard's scripts/preview.sh; 'scripts/preview.sh uninstall' removes it.
[Unit]
Description=Mixyard audio routing daemon (Linux preview)
Documentation=https://github.com/MGRAFF2006/mixyard/blob/main/docs/install-linux.md
After=pipewire.service wireplumber.service

[Service]
ExecStart=$INSTALL_DIR/mixyard-daemon --background
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
EOF
  systemctl --user daemon-reload
  systemctl --user enable "$UNIT_NAME"
  # A reinstall replaces the binary the running service uses.
  systemctl --user restart "$UNIT_NAME"

  local _
  for _ in $(seq 60); do
    daemon_running "$INSTALL_DIR/mixyard" && break
    sleep 0.5
  done
  daemon_running "$INSTALL_DIR/mixyard" ||
    die "the service did not come up. See: journalctl --user -u $UNIT_NAME -n 50"
  say ""
  say "Installed ${BINARIES[*]} in $INSTALL_DIR and started $UNIT_NAME (it starts with your session)."
  case ":$PATH:" in *":$INSTALL_DIR:"*) ;; *) say "Add $INSTALL_DIR to your PATH to run 'mixyard' directly." ;; esac
  say "Mixyard UI: $UI_URL"
}

cmd_uninstall() {
  local purge=0
  case "${1:-}" in
    "") ;;
    --purge) purge=1 ;;
    *) die "unknown option for uninstall: $1 (only --purge)" ;;
  esac

  if [ -f "$UNIT_FILE" ]; then
    systemctl --user disable --now "$UNIT_NAME" 2> /dev/null || true
    rm -f "$UNIT_FILE"
    systemctl --user daemon-reload 2> /dev/null || true
    say "Removed $UNIT_NAME"
  fi
  # A daemon started by hand (scripts/preview.sh run) is stopped too.
  local bin mixyard=""
  for bin in "$INSTALL_DIR/mixyard" "$BUILD_DIR/mixyard"; do
    [ -x "$bin" ] && { mixyard=$bin; break; }
  done
  if [ -n "$mixyard" ] && daemon_running "$mixyard"; then
    "$mixyard" stop > /dev/null && say "Stopped the running Mixyard daemon"
  fi
  # `mixyard stop` returns once the socket is gone; the daemon may still be saving its
  # profile then, which would recreate a directory that --purge deletes.
  local _
  for _ in $(seq 80); do
    pgrep -u "$(id -u)" -x mixyard-daemon > /dev/null 2>&1 || break
    sleep 0.5
  done
  # Everything that starts Mixyard goes: the binaries, and the login autostart entry
  # that the UI's "start on login" setting writes.
  local path
  for path in "$INSTALL_DIR/mixyard-daemon" "$INSTALL_DIR/mixyard" "$INSTALL_DIR/mixyard-client" \
    "$CONFIG_HOME/autostart/io.mixyard.daemon.desktop" "$CONFIG_HOME/autostart/io.mixyard.daemon.mixyard.desktop"; do
    if [ -e "$path" ]; then
      rm -f -- "$path"
      say "Removed $path"
    fi
  done

  # Mixyard's own directories only: the daemon's settings and profile, its logs, the
  # mixyard profile store and the runtime directory.
  local dirs=("$CONFIG_HOME/mixyard-daemon" "$DATA_HOME/mixyard-daemon" "$DATA_HOME/mixyard")
  [ -n "${XDG_RUNTIME_DIR:-}" ] && dirs+=("$XDG_RUNTIME_DIR/mixyard-daemon")
  if [ $purge = 1 ]; then
    for path in "${dirs[@]}"; do
      if [ -e "$path" ]; then
        rm -rf -- "$path"
        say "Deleted $path"
      fi
    done
  else
    for path in "${dirs[@]}"; do
      if [ -e "$path" ]; then say "Kept $path"; fi
    done
    say "Settings, profiles and logs are kept. 'scripts/preview.sh uninstall --purge' deletes them."
  fi
  say "The build in $ENGINE/target stays; 'cargo clean' in $ENGINE removes it."
}

usage() { sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

case "${1:-}" in
  check) cmd_check ;;
  build) cmd_build ;;
  run) cmd_run ;;
  install) cmd_install ;;
  uninstall) cmd_uninstall "${2:-}" ;;
  -h | --help | help) usage ;;
  *)
    usage >&2
    exit 2
    ;;
esac
