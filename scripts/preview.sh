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
# In a release archive this script is `install.sh`, next to the programs: it then checks, runs,
# installs and uninstalls those and builds nothing.
#
# Guide: docs/install-linux.md. Nothing here needs root, and nothing touches your
# PipeWire or WirePlumber configuration.
set -euo pipefail

SELF=scripts/preview.sh
say() { printf '%s\n' "$*"; }
die() {
  printf '%s: %s\n' "${SELF##*/}" "$*" >&2
  exit 1
}

# plain_chars NAME PATH: refuse, before anything changes, a path with anything but
# printable ASCII. Control characters (newlines among them) do not survive command
# output, and systemd's rules for other bytes in unit files are its own.
plain_chars() {
  local LC_ALL=C
  [[ $2 == *[![:print:]]* ]] &&
    die "$1 has characters other than printable ASCII; this script supports only such paths"
  return 0
}
# plain_path NAME PATH: plain_chars, and no "." or ".." components, whose meaning
# through symbolic links differs from their spelling, and not /.
plain_path() {
  plain_chars "$1" "$2"
  case /$2/ in
    */./* | */../*) die "$1=$2 has '.' or '..' components; give the path without them" ;;
  esac
  [[ $2 == *[!/]* ]] || die "$1=$2 is not supported"
}

# The directory this script is in, through symbolic links, also one to the script itself.
unset CDPATH
# The trailing "." keeps a final newline that command substitution would drop.
HERE=$(readlink -f -- "${BASH_SOURCE[0]}" && echo .)
HERE=${HERE%$'\n.'}
if [ "${HERE##*/}" = install.sh ]; then
  # In a release archive. Its path ends up in no file, so it may be any.
  HERE=${HERE%/*}
  SELF=./install.sh
  ENGINE=""
  BUILD_DIR=$HERE
else
  HERE=${HERE%/*}
  plain_path "the checkout's path" "${HERE%/*}"
  ENGINE=${HERE%/*}/engine/pipeweaver
  BUILD_DIR=$ENGINE/target/release
fi
BINARIES=(mixyard-daemon mixyard mixyard-client)
# The UI's port. Another: MIXYARD_PORT=6598 scripts/preview.sh run (or install)
DEFAULT_PORT=6498
# use_port PORT: refuse, before anything changes, what is not a port Mixyard can use.
use_port() {
  UI_PORT=$1
  UI_URL=http://127.0.0.1:$UI_PORT
  { [[ $UI_PORT =~ ^[1-9][0-9]{3,4}$ ]] && [ "$UI_PORT" -ge 1024 ] && [ "$UI_PORT" -le 65535 ]; } ||
    die "MIXYARD_PORT=$UI_PORT is not a port from 1024 to 65535"
}
use_port "${MIXYARD_PORT:-$DEFAULT_PORT}"

UNIT_NAME="mixyard-daemon.service"
UNIT_MARK="# Installed by Mixyard's scripts/preview.sh"

# Minimum versions. PipeWire 1.0.5 is Ubuntu 24.04's and the oldest the audio suite
# tests. Rust: the newest `rust-version` among the locked dependencies (CI builds
# with 1.97.1). Node.js: what the web UI's Vite needs.
MIN_PIPEWIRE=1.0.5
MIN_RUST=1.95.0
MIN_NODE_20=20.19.0
MIN_NODE_22=22.12.0

# The XDG base directories, as Mixyard resolves them. A relative value is invalid
# (XDG spec); refuse it rather than guess which directory it means.
[[ ${HOME:-} == /* ]] || die "HOME must be set to an absolute path"
plain_path HOME "$HOME"
for var in XDG_CONFIG_HOME XDG_DATA_HOME XDG_RUNTIME_DIR; do
  value=${!var:-}
  [ -z "$value" ] || [[ $value == /* ]] ||
    die "$var=$value is not an absolute path; set it to one or unset it"
  [ -z "$value" ] || plain_path "$var" "$value"
done
INSTALL_DIR=$HOME/.local/bin
# simplify_path VAR PATH: set VAR to PATH as systemd spells unit paths, without
# duplicate or trailing slashes (plain_path refused "." and ".." components).
simplify_path() {
  local p=$2
  while [[ $p == *//* ]]; do p=${p//\/\//\/}; done
  printf -v "$1" '%s' "${p%/}"
}
simplify_path CONFIG_HOME "${XDG_CONFIG_HOME:-$HOME/.config}"
simplify_path DATA_HOME "${XDG_DATA_HOME:-$HOME/.local/share}"
STORE=$DATA_HOME/mixyard/profiles
AUTOSTART_FILES=("$CONFIG_HOME/autostart/io.mixyard.daemon.desktop"
  "$CONFIG_HOME/autostart/io.mixyard.daemon.mixyard.desktop")

# version_ge A B: A (MAJOR.MINOR.PATCH, also with a suffix) is at least the release B. A
# prerelease (1.95.0-beta) is older than its release; anything else is not a version.
version_ge() {
  local least i
  [[ $1 =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)([-+].*)?$ ]] || return 1
  IFS=. read -r -a least <<< "$2"
  for i in 0 1 2; do
    ((10#${BASH_REMATCH[i + 1]} == least[i])) && continue
    ((10#${BASH_REMATCH[i + 1]} > least[i]))
    return
  done
  [[ ${BASH_REMATCH[4]} != -* ]]
}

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
    *" arch "*) echo arch ;;
    *) echo other ;;
  esac
}

# pkg_hint DEBIAN_PACKAGES FEDORA_PACKAGES ARCH_PACKAGES: the install command for this distribution.
pkg_hint() {
  case $(distro_id) in
    debian) echo "sudo apt install $1" ;;
    fedora) echo "sudo dnf install $2" ;;
    arch) echo "sudo pacman -S --needed $3" ;;
    *) echo "install $1 (Debian/Ubuntu names) with your package manager" ;;
  esac
}

PROBLEMS=()
problem() { PROBLEMS+=("$*"); }

# check_programs: the archive's programs start on this system (its processor, C library and
# PipeWire library).
check_programs() {
  local bin error
  for bin in "${BINARIES[@]}"; do
    if ! error=$("$BUILD_DIR/$bin" --help 2>&1 > /dev/null); then
      problem "$bin does not run on this system: ${error:-no error message}"
    fi
  done
}

check_build_tools() {
  if [ -z "$ENGINE" ]; then
    check_programs
    return
  fi
  local v
  if ! command -v cargo > /dev/null || ! command -v rustc > /dev/null; then
    problem "Rust is missing. Install it with rustup: https://rustup.rs (then open a new terminal)"
  else
    v=$(rustc --version 2> /dev/null | awk '{print $2}') || v=""
    version_ge "$v" "$MIN_RUST" ||
      problem "Rust ${v:-(rustc --version fails)} is too old (need $MIN_RUST or newer). With rustup: rustup update stable"
  fi
  command -v clang > /dev/null || problem "clang is missing: $(pkg_hint clang clang clang)"
  if ! command -v pkg-config > /dev/null; then
    problem "pkg-config is missing: $(pkg_hint pkg-config pkgconf-pkg-config pkgconf)"
  elif ! pkg-config --exists libpipewire-0.3; then
    problem "PipeWire's development files are missing: $(pkg_hint libpipewire-0.3-dev pipewire-devel libpipewire)"
  else
    v=$(pkg-config --modversion libpipewire-0.3) || v=""
    version_ge "$v" "$MIN_PIPEWIRE" ||
      problem "libpipewire-0.3 ${v:-(version unknown)} is too old (need $MIN_PIPEWIRE or newer); Mixyard does not support this distribution release"
  fi
  if ! command -v node > /dev/null || ! command -v npm > /dev/null; then
    if [ "$(distro_id)" = arch ]; then
      problem "Node.js and npm are missing: $(pkg_hint "" "" "nodejs npm")"
    else
      problem "Node.js and npm are missing. Install Node.js 24 (see docs/install-linux.md)"
    fi
  else
    v=$(node --version 2> /dev/null) || v=""
    v=${v#v}
    if ! { version_ge "$v" "$MIN_NODE_22" || { version_ge "$v" "$MIN_NODE_20" && [ "${v%%.*}" = 20 ]; }; }; then
      problem "Node.js ${v:-(node --version fails)} is too old (need $MIN_NODE_20 or newer in the 20 series, or $MIN_NODE_22 or newer; 24 recommended, see docs/install-linux.md)"
    fi
  fi
}

check_session() {
  local v
  if ! command -v pipewire > /dev/null || ! command -v pw-cli > /dev/null; then
    problem "PipeWire is not installed: $(pkg_hint 'pipewire pipewire-bin wireplumber' 'pipewire pipewire-utils wireplumber' 'pipewire wireplumber')"
    return 0
  fi
  v=$(pipewire --version 2> /dev/null | sed -n 's/^Linked with libpipewire //p') || v=""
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
    problem "WirePlumber is not installed: $(pkg_hint wireplumber wireplumber wireplumber), then systemctl --user enable --now wireplumber.service"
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
  report "$NEEDS and a PipeWire session with WirePlumber"
}

NEEDS="build tools"
[ -n "$ENGINE" ] || NEEDS="the programs in this directory"

cmd_build() {
  check_build_tools
  report "$NEEDS"
  [ -n "$ENGINE" ] || return 0
  say "Building in $ENGINE (the first build takes a few minutes)..."
  # The target directory is fixed so the binaries used below are the ones just built,
  # whatever CARGO_TARGET_DIR or a cross-compile target in the environment says.
  # Binaries of an earlier build go first: with a [build] target in a Cargo configuration file the
  # new ones land elsewhere, and the old ones must not pass for them.
  local bin
  for bin in "${BINARIES[@]}"; do rm -f -- "$BUILD_DIR/$bin"; done
  (cd "$ENGINE" && env -u CARGO_BUILD_TARGET cargo build --locked --release \
    --target-dir "$ENGINE/target" --bin mixyard-daemon --bin mixyard --bin mixyard-client)
  for bin in "${BINARIES[@]}"; do
    [ -x "$BUILD_DIR/$bin" ] ||
      die "build did not produce $BUILD_DIR/$bin (does a Cargo configuration set build.target?)"
  done
  say "Built: ${BINARIES[*]} in $BUILD_DIR"
}

# daemon_running MIXYARD_BIN: the daemon answers on its local socket with its audio
# engine up. An empty store keeps the answer independent of the user's profiles. The
# output is read whole: `grep -q` on a pipe would close it early and fail `mixyard`
# (pipefail).
daemon_running() {
  local status store rc=0
  store=$(mktemp -d) || return 1
  status=$(timeout 5 "$1" status --store "$store" 2> /dev/null) || rc=1
  rm -rf -- "$store"
  # A daemon whose engine is not ready runs too, and says so.
  [ $rc = 0 ] && [[ $status == *'"running": true'* && $status != *'"engine-not-ready"'* ]]
}

# daemon_alive: a mixyard-daemon process of this user exists, whether or not its
# audio engine is up or it answers. A failing pgrep stops the script.
daemon_alive() {
  local rc=0
  pgrep -u "$(id -u)" -x mixyard-daemon > /dev/null 2>&1 || rc=$?
  case $rc in
    0) return 0 ;;
    1) return 1 ;;
    *) die "pgrep failed (exit $rc); cannot tell whether a Mixyard daemon runs" ;;
  esac
}

# port_in_use: something accepts connections on the UI's address, which the daemon
# needs to bind.
# No answer in time counts as in use: only a refused connection shows a free port.
port_in_use() {
  local rc=0
  timeout 2 bash -c "exec 3<> /dev/tcp/127.0.0.1/$UI_PORT" 2> /dev/null || rc=$?
  [ $rc = 0 ] || [ $rc = 124 ]
}

# port_owner: who listens on the UI's port, as "NAME (process ID)"; empty if it is another user's
# program or `ss` is missing.
port_owner() {
  command -v ss > /dev/null || return 0
  ss -Hltnp "src 127.0.0.1:$UI_PORT or src 0.0.0.0:$UI_PORT or src [::]:$UI_PORT" 2> /dev/null |
    sed -n 's/.*users:(("\([^"]*\)",pid=\([0-9]*\).*/\1 (process \2)/p' | sort -u | head -n 1
}

refuse_taken_port() {
  local owner
  port_in_use || return 0
  owner=$(port_owner) || owner=""
  die "port $UI_PORT is taken by ${owner:-another program}. Stop that, or give Mixyard another port: MIXYARD_PORT=$((UI_PORT < 65435 ? UI_PORT + 100 : 6498)) $SELF $command"
}

refuse_if_running() {
  if daemon_alive; then
    die "a Mixyard daemon is already running ($(pgrep -u "$(id -u)" -x mixyard-daemon | tr '\n' ' ')). Stop it first: 'mixyard stop', or 'systemctl --user stop $UNIT_NAME' if you installed the service"
  fi
  refuse_taken_port
}

# The service unit goes to $CONFIG_HOME/systemd/user. Install checks that systemd's
# user manager loads it from there (it does when XDG_CONFIG_HOME is the same in this
# shell and the session, or unset in both).
UNIT_FILE=$CONFIG_HOME/systemd/user/$UNIT_NAME

# loaded_unit: the file systemd loads mixyard-daemon.service from (empty if none).
# A path the script cannot use as is (systemctl prints "[unprintable]" for some) fails.
loaded_unit() {
  local path LC_ALL=C
  path=$(systemctl --user show -p FragmentPath --value "$UNIT_NAME") ||
    die "cannot ask systemd about $UNIT_NAME"
  [ -n "$path" ] || return 0
  if [[ $path != /* || $path == *[![:print:]]* ]] || [ ! -f "$path" ]; then
    die "systemd loads $UNIT_NAME from a path this script cannot use ($path); remove that unit yourself"
  fi
  printf '%s\n' "$path"
}

# check_unit_ours PATH: refuse to touch a unit this script did not write.
check_unit_ours() {
  [ ! -e "$1" ] || grep -qF "$UNIT_MARK" "$1" ||
    die "$1 was not written by this script; remove it yourself first"
}

# purge_store: delete the mixyard profile store. Like the mixyard command, which
# refuses such a store, it leaves one alone that has a symbolic link in its path or
# holds anything but its own regular files; it never deletes recursively.
purge_store() {
  # The layouts `mixyard apply` saved before replacing them, next to the store.
  local replaced=$STORE-replaced
  if [ -d "$replaced" ] && ! symlink_in_path "$replaced"; then
    # Only names that apply gives: engine-layout-<unix time>[-<n>].json.
    find "$replaced" -mindepth 1 -maxdepth 1 -type f -regextype posix-extended \
      -regex '.*/engine-layout-(0|[1-9][0-9]*)(-[1-9][0-9]*)?\.json(\.tmp)?' -delete
    rmdir -- "$replaced" 2> /dev/null && say "Deleted $replaced" ||
      say "Kept $replaced: it holds files that are not Mixyard's; delete it yourself"
  fi
  [ -e "$STORE" ] || [ -L "$STORE" ] || return 0
  local foreign
  if symlink_in_path "$STORE"; then
    say "Skipped $STORE: a symbolic link is in its path, so Mixyard does not use it"
    return 0
  fi
  foreign=$(find "$STORE" -mindepth 1 -maxdepth 1 \
    ! \( -type f \( -name profiles.json -o -name pending.json -o -name write.lock \) \) -print -quit)
  if [ -n "$foreign" ] || [ ! -d "$STORE" ]; then
    say "Skipped $STORE: it holds files that are not Mixyard's; delete it yourself"
    return 0
  fi
  rm -f -- "$STORE/profiles.json" "$STORE/pending.json" "$STORE/write.lock"
  rmdir -- "$STORE"
  say "Deleted $STORE"
}

# purge_runtime: delete the daemon's runtime directory, which holds its socket and
# the daemon's and the mixyard command's lock files. It leaves one alone behind a symbolic link (the
# daemon does not use it then) or holding anything else; never deletes recursively.
purge_runtime() {
  [[ ${XDG_RUNTIME_DIR:-} == /* ]] || return 0
  local dir=$XDG_RUNTIME_DIR/mixyard-daemon foreign
  [ -e "$dir" ] || [ -L "$dir" ] || return 0
  if symlink_in_path "$dir"; then
    say "Skipped $dir: a symbolic link is in its path, so Mixyard does not use it"
    return 0
  fi
  foreign=$(find "$dir" -mindepth 1 -maxdepth 1 \
    ! \( -type s -name daemon.socket \) ! \( -type f -name cli.lock \) \
    ! \( -type f -name daemon.lock \) -print -quit)
  if [ -n "$foreign" ] || [ ! -d "$dir" ]; then
    say "Skipped $dir: it holds files that are not Mixyard's; delete it yourself"
    return 0
  fi
  rm -f -- "$dir/daemon.socket" "$dir/cli.lock" "$dir/daemon.lock"
  rmdir -- "$dir"
  say "Deleted $dir"
}

# symlink_in_path PATH: absolute PATH or one of its ancestors is a symbolic link.
# String operations walk up, so a name ending in a newline keeps it.
symlink_in_path() {
  local p=$1
  while [ -n "$p" ]; do
    [ -L "$p" ] && return 0
    p=${p%/*}
  done
  return 1
}

# remove_autostart: delete the login autostart entry the UI's "start on login" writes.
remove_autostart() {
  local path
  for path in "${AUTOSTART_FILES[@]}"; do
    if [ -e "$path" ]; then
      rm -f -- "$path"
      say "Removed $path"
    fi
  done
}

cmd_run() {
  cmd_build
  check_session
  report "PipeWire session"
  refuse_if_running
  say ""
  say "Mixyard is starting. In a few seconds it is at  $UI_URL/"
  say "Commands: $BUILD_DIR/mixyard --help    Stop: Ctrl-C here, or 'mixyard stop'"
  say ""
  # Below the daemon's first messages, once it answers. The daemon keeps this script's process id.
  # In a subshell of its own, so that the daemon is not left with a child to wait for.
  ( (
    for _ in $(seq 60); do
      sleep 0.5
      kill -0 $$ 2> /dev/null || exit 0
      if port_in_use; then
        say ""
        say "Mixyard runs. Open this address in your browser:  $UI_URL/"
        say ""
        exit 0
      fi
    done
  ) & )
  exec "$BUILD_DIR/mixyard-daemon" --background --port "$UI_PORT"
}

# is_program PATH: a program of Mixyard's, and not one of the user's with its name. The names of
# the engine's crates are in each of the three.
is_program() {
  [ -f "$1" ] && [ ! -L "$1" ] && [ "$(head -c 4 -- "$1" | tr -d '\0')" = $'\x7fELF' ] && grep -q mixyard_engine_ -- "$1"
}

# service_up: the daemon answers with its engine up, and the service's process is this user's only
# daemon, so the answer is its own and not that of another one that was started meanwhile.
service_up() {
  local pid
  daemon_running "$INSTALL_DIR/mixyard" || return 1
  pid=$(systemctl --user show -p MainPID --value "$UNIT_NAME")
  [ "${pid:-0}" != 0 ] && [ "$(pgrep -u "$(id -u)" -x mixyard-daemon)" = "$pid" ]
}

wait_for_service() {
  local _
  for _ in $(seq 60); do
    service_up && return 0 # with the number: end_install calls this from a trap
    sleep 0.5
  done
  return 1
}

# activate DIR: put the programs in DIR in place of the installed ones and start the service.
activate() {
  local bin
  for bin in "${BINARIES[@]}"; do
    [ ! -e "$1/$bin" ] || mv -f -- "$1/$bin" "$INSTALL_DIR/$bin" || return 1
  done
  systemctl --user reset-failed "$UNIT_NAME" 2> /dev/null || true
  systemctl --user restart "$UNIT_NAME" && wait_for_service
}

# end_install: at the script's end, also after an error or Ctrl-C. An update that did not get to
# a daemon that answers is undone.
STAGE=""
ACTIVATING=0
INSTALLED=0
end_install() {
  # Nothing may stop this: not a second Ctrl-C, and not a terminal that is gone, for which each
  # message has its `|| true`.
  trap '' HUP INT PIPE
  # The old programs may not know an option in the new unit.
  if [ $INSTALLED = 0 ] && [ -e "$STAGE/old/$UNIT_NAME" ]; then
    mv -f -- "$STAGE/old/$UNIT_NAME" "$UNIT_FILE" && systemctl --user daemon-reload || true
  fi
  if [ $ACTIVATING = 1 ] && [ -e "$STAGE/old/mixyard-daemon" ]; then
    say "Going back to the programs before the update..." >&2 || true
    if activate "$STAGE/old"; then
      say "They run again." >&2 || true
    else
      say "They are back in $INSTALL_DIR, but the service does not come up with them either." >&2 || true
    fi
  fi
  rm -rf -- "$STAGE"
}

cmd_install() {
  if ! command -v systemctl > /dev/null || ! systemctl --user show-environment > /dev/null 2>&1; then
    die "no systemd user manager here; use '$SELF run' instead"
  fi
  cmd_build
  check_session
  report "PipeWire session"
  # An update keeps the port of the service, unless MIXYARD_PORT says otherwise.
  local old_port=""
  if [ -f "$UNIT_FILE" ]; then
    old_port=$(sed -n 's/^ExecStart=.* --port \([0-9]*\)$/\1/p' "$UNIT_FILE")
    old_port=${old_port:-6498} # one from before there was a choice
    [ -n "${MIXYARD_PORT:-}" ] || use_port "$old_port"
  fi
  if ! systemctl --user is-active --quiet "$UNIT_NAME"; then
    refuse_if_running
  elif [ "$UI_PORT" != "$old_port" ]; then
    refuse_taken_port
  fi
  local unit=$UNIT_FILE loaded
  loaded=$(loaded_unit)
  if [ -n "$loaded" ] && [ "$loaded" != "$unit" ]; then
    die "systemd already has $UNIT_NAME from $loaded; remove it first"
  fi
  check_unit_ours "$unit"
  # systemd reads ExecStart with its own quoting and specifiers.
  case $INSTALL_DIR in *[\"\\\$%]* | *$'\n'*)
    die "cannot write a service for $INSTALL_DIR: the path contains a quote, backslash, \$ or %" ;;
  esac

  local bin
  for bin in "${BINARIES[@]}"; do
    if [ -e "$INSTALL_DIR/$bin" ] || [ -L "$INSTALL_DIR/$bin" ]; then
      is_program "$INSTALL_DIR/$bin" ||
        die "$INSTALL_DIR/$bin exists and is not a program of Mixyard's; move it away first"
    fi
  done
  # An update keeps "start on login" switched off if the user did that in the UI.
  # (A unit without programs is from an install that did not get far.)
  local enable=1
  if [ -f "$unit" ] && [ -e "$INSTALL_DIR/mixyard-daemon" ] && ! systemctl --user is-enabled --quiet "$UNIT_NAME"; then enable=0; fi

  # Everything is ready before the first program is replaced.
  mkdir -p "$INSTALL_DIR" "${unit%/*}"
  STAGE=$(mktemp -d "$INSTALL_DIR/.mixyard.XXXXXX")
  trap end_install EXIT
  mkdir "$STAGE/old"
  for bin in "${BINARIES[@]}"; do
    install -m 0755 "$BUILD_DIR/$bin" "$STAGE/$bin"
    [ ! -e "$INSTALL_DIR/$bin" ] || cp -p -- "$INSTALL_DIR/$bin" "$STAGE/old/$bin"
  done
  if [ -f "$unit" ]; then
    # Under its name only once it is whole: end_install puts that one back.
    cp -p -- "$unit" "$STAGE/unit"
    mv -- "$STAGE/unit" "$STAGE/old/$UNIT_NAME"
  fi
  cat > "$STAGE/$UNIT_NAME" << EOF
$UNIT_MARK; '$SELF uninstall' removes it.
[Unit]
Description=Mixyard audio routing daemon (Linux preview)
Documentation=https://github.com/MGRAFF2006/mixyard/blob/main/docs/install-linux.md
After=pipewire.service wireplumber.service
# A daemon that keeps failing at start stops being restarted after 5 tries.
StartLimitIntervalSec=120
StartLimitBurst=5

[Service]
ExecStart="$INSTALL_DIR/mixyard-daemon" --background --port $UI_PORT
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
EOF
  install -m 0644 "$STAGE/$UNIT_NAME" "$unit"
  systemctl --user daemon-reload
  # A failed query stops here and keeps the unit; only a different answer rolls back.
  loaded=$(loaded_unit)
  if [ "$loaded" != "$unit" ]; then
    rm -f -- "$unit"
    systemctl --user daemon-reload
    die "systemd's user manager does not load units from ${unit%/*} (is XDG_CONFIG_HOME different in your session?); use '$SELF run' instead"
  fi
  # The service replaces the UI's "start on login" entry; both would race at login.
  remove_autostart
  [ $enable = 0 ] || systemctl --user enable "$UNIT_NAME"
  # A reinstall replaces the programs of the running service.
  ACTIVATING=1
  activate "$STAGE" || die "the service did not come up. See: journalctl --user -u $UNIT_NAME -n 100"
  ACTIVATING=0
  INSTALLED=1
  say ""
  say "Installed ${BINARIES[*]} in $INSTALL_DIR and started $UNIT_NAME."
  [ $enable = 0 ] || say "It starts with your session."
  case ":$PATH:" in *":$INSTALL_DIR:"*) ;; *) say "Add $INSTALL_DIR to your PATH to run 'mixyard' directly." ;; esac
  say "Open this address in your browser:  $UI_URL/"
  printf 'Next, choose your microphone and headphones: %q setup\n' "$INSTALL_DIR/mixyard"
}

cmd_uninstall() {
  local purge=0
  case "$#:${1:-}" in
    0:) ;;
    1:--purge) purge=1 ;;
    *) die "usage: $SELF uninstall [--purge]" ;;
  esac

  # First stop everything that runs Mixyard; nothing is removed before it has exited.
  local unit=""
  if command -v systemctl > /dev/null && systemctl --user show-environment > /dev/null 2>&1; then
    unit=$(loaded_unit)
    [ -n "$unit" ] || unit=$UNIT_FILE
    if [ -f "$unit" ]; then
      check_unit_ours "$unit"
      systemctl --user stop "$UNIT_NAME" || die "could not stop $UNIT_NAME; see systemctl --user status $UNIT_NAME"
    fi
  elif [ -f "$UNIT_FILE" ]; then
    die "$UNIT_FILE exists but no systemd user manager answers; run this from your desktop session"
  fi
  # A daemon started by hand (scripts/preview.sh run) is stopped too. `mixyard stop` is
  # a no-op when nothing listens.
  local bin mixyard=""
  for bin in "$INSTALL_DIR/mixyard" "$BUILD_DIR/mixyard"; do
    is_program "$bin" && { mixyard=$bin; break; }
  done
  if daemon_alive; then
    [ -n "$mixyard" ] || die "a mixyard-daemon runs, but no mixyard command is here to stop it; stop it yourself and run this again"
    "$mixyard" stop > /dev/null || true
  fi
  # `mixyard stop` returns once the socket is gone; the daemon may still be saving its
  # profile then. Nothing is deleted while it lives.
  local _
  for _ in $(seq 80); do
    daemon_alive || break
    sleep 0.5
  done
  if daemon_alive; then
    die "mixyard-daemon ($(pgrep -u "$(id -u)" -x mixyard-daemon | tr '\n' ' ')) is still running; nothing was deleted. Stop it ('mixyard stop', or kill it) and run this again"
  fi
  if [ -n "$unit" ] && [ -f "$unit" ]; then
    systemctl --user disable "$UNIT_NAME"
    rm -f -- "$unit"
    systemctl --user daemon-reload
    say "Removed $unit"
  fi
  say "No Mixyard daemon is running"
  # Everything that starts Mixyard goes: the binaries, and the login autostart entry
  # that the UI's "start on login" setting writes.
  local path
  for path in "$INSTALL_DIR/mixyard-daemon" "$INSTALL_DIR/mixyard" "$INSTALL_DIR/mixyard-client"; do
    if is_program "$path"; then
      rm -f -- "$path"
      say "Removed $path"
    elif [ -e "$path" ] || [ -L "$path" ]; then
      say "Kept $path: it is not a program of Mixyard's"
    fi
  done
  remove_autostart

  # Mixyard's own directories only: the daemon's settings and profile, its logs and
  # the mixyard profile store. The runtime directory is handled below.
  local dirs=("$CONFIG_HOME/mixyard-daemon" "$DATA_HOME/mixyard-daemon" "$STORE")
  if [ $purge = 1 ]; then
    for path in "${dirs[@]}"; do
      if [ "$path" = "$STORE" ]; then
        purge_store
        continue
      fi
      if [ -e "$path" ] || [ -L "$path" ]; then
        rm -rf -- "$path"
        say "Deleted $path"
      fi
    done
    purge_runtime
    # The store's parent goes only if nothing else is in it and no link is in its path.
    symlink_in_path "$DATA_HOME/mixyard" || rmdir -- "$DATA_HOME/mixyard" 2> /dev/null || true
  else
    for path in "${dirs[@]}"; do
      if [ -e "$path" ]; then say "Kept $path"; fi
    done
    say "Settings, profiles and logs are kept. '$SELF uninstall --purge' deletes them."
  fi
  [ -z "$ENGINE" ] || say "The build stays: $ENGINE/target ('cargo clean' there removes it), $ENGINE/web/node_modules and $ENGINE/daemon/web-content."
}

usage() {
  if [ -n "$ENGINE" ]; then
    sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    return
  fi
  cat << 'EOF'
Run or install the Mixyard Linux preview from this directory.

  ./install.sh check              check what running needs
  ./install.sh run                run the daemon in this terminal (Ctrl-C stops it)
  ./install.sh install            copy the programs to ~/.local/bin and start a systemd user
                                  service that starts with your session; also updates one
  ./install.sh uninstall          stop Mixyard; remove the service, the programs in
                                  ~/.local/bin and the login autostart entry
  ./install.sh uninstall --purge  also delete Mixyard's settings, profiles and logs

Another port for the UI: MIXYARD_PORT=6598 ./install.sh run (or install, which keeps it)
EOF
}

command=${1:-}
[ $# -gt 0 ] && shift
case "$command" in
  check | build | run | install) [ $# -eq 0 ] || die "'$command' takes no options" ;;
esac
case "$command" in
  check) cmd_check ;;
  build)
    [ -n "$ENGINE" ] || die "there is nothing to build here: use './install.sh install'"
    cmd_build
    ;;
  run) cmd_run ;;
  install) cmd_install ;;
  uninstall) cmd_uninstall "$@" ;;
  -h | --help | help) usage ;;
  *)
    usage >&2
    exit 2
    ;;
esac
