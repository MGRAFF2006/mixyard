# Isolated headless PipeWire session with fake hardware. Sourced by run.sh.
#
# Never touches the caller's audio session or devices: private XDG_RUNTIME_DIR,
# config, state and data directories, a private D-Bus session bus, no system
# bus, every PIPEWIRE_/PULSE_/WIREPLUMBER_/SPA_/JACK_ variable unset, and
# WirePlumber's ALSA, Bluetooth, V4L2 and libcamera monitors disabled. It
# refuses to start outside GitHub Actions or a container unless
# MIXYARD_HARNESS_ALLOW_HOST=1.
#
# Inputs (environment, all optional):
#   MIXYARD_PW_RATE           graph rate (default 48000)
#   MIXYARD_PW_QUANTUM        forced quantum (default: PipeWire's default)
#   MIXYARD_PW_QUANTUM_LIMIT  quantum-limit for server and clients (default: PipeWire's 8192)
#   MIXYARD_PW_PULSE=1        also start pipewire-pulse
#
# Fake hardware (non-Mixyard, looks like a device to Mixyard and WirePlumber):
#   ci_hw_sink    Audio/Sink (null sink), the default sink; record its monitor
#   ci_hw_source  Audio/Source, the default source: a never-ending stream of
#                 the "mic" ramp signal (pwh.py stream | pw-cat)
# Both exist from the start of every case, so "no Mixyard node becomes a
# default while non-Mixyard hardware exists" is testable; case 7 removes the
# sink on purpose and creates it again.

HARNESS_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SESSION_PIDS=()

pwh() { python3 -I "$HARNESS_DIR/pwh.py" "$@"; }

# raw_pw_cat_cmd: sets RAW_PW_CAT to a pw-cat command line that reads or
# writes raw Float32 stereo on stdin/stdout ("-"). PipeWire 1.0 treats "-" as a
# raw pipe; 1.4 needs --raw for it. An array, not a function, so that a
# backgrounded "${RAW_PW_CAT[@]}" ... & leaves pw-cat itself in $!.
raw_pw_cat_cmd() {
  RAW_PW_CAT=(pw-cat)
  case "$(pw-cat --help 2>&1)" in *--raw*) RAW_PW_CAT+=(--raw) ;; esac
  RAW_PW_CAT+=(--format f32 --rate "$MIXYARD_PW_RATE" --channels 2)
}

session_conf() {
  local props=""
  [ -n "${MIXYARD_PW_RATE:-}" ] && props+="    default.clock.rate = $MIXYARD_PW_RATE"$'\n'
  if [ -n "${MIXYARD_PW_QUANTUM:-}" ]; then
    props+="    default.clock.quantum = $MIXYARD_PW_QUANTUM"$'\n'
    props+="    default.clock.min-quantum = $MIXYARD_PW_QUANTUM"$'\n'
    props+="    default.clock.max-quantum = $MIXYARD_PW_QUANTUM"$'\n'
  fi
  [ -n "${MIXYARD_PW_QUANTUM_LIMIT:-}" ] && props+="    default.clock.quantum-limit = $MIXYARD_PW_QUANTUM_LIMIT"$'\n'
  # No hardware monitors (WirePlumber 0.4 reads Lua fragments, 0.5 the profile).
  case "$(wireplumber --version 2>&1)" in
    *"libwireplumber 0.4"*)
      mkdir -p "$XDG_CONFIG_HOME/wireplumber/main.lua.d" "$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d"
      printf '%s\n' 'alsa_monitor.enabled = false' 'v4l2_monitor.enabled = false' \
        'libcamera_monitor.enabled = false' > "$XDG_CONFIG_HOME/wireplumber/main.lua.d/60-harness.lua"
      printf '%s\n' 'bluez_monitor.enabled = false' > "$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d/60-harness.lua"
      ;;
  esac
  mkdir -p "$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d"
  printf '%s\n' 'wireplumber.profiles = {' '  main = {' '    monitor.alsa = disabled' \
    '    monitor.alsa-midi = disabled' '    monitor.bluez = disabled' '    monitor.bluez-midi = disabled' \
    '    monitor.v4l2 = disabled' '    monitor.libcamera = disabled' '  }' '}' \
    > "$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/60-harness.conf"
  [ -n "$props" ] || return 0
  # Server and every client context: pw_filter sizes its port buffers from its
  # own context's quantum-limit (finding R2).
  local conf
  for conf in pipewire client client-rt; do
    mkdir -p "$XDG_CONFIG_HOME/pipewire/$conf.conf.d"
    printf 'context.properties = {\n%s}\n' "$props" > "$XDG_CONFIG_HOME/pipewire/$conf.conf.d/50-harness.conf"
  done
}

wireplumber_start() {
  wireplumber >> "$SESSION_OUT/wireplumber.log" 2>&1 &
  export MIXYARD_WIREPLUMBER_PID=$!
  SESSION_PIDS+=($!)
}

# session_start OUT_DIR: start dbus, pipewire, wireplumber; wait until ready.
session_start() {
  SESSION_OUT=$1
  if [ -z "${GITHUB_ACTIONS:-}" ] && [ ! -e /.dockerenv ] && [ ! -e /run/.containerenv ] &&
    [ "${MIXYARD_HARNESS_ALLOW_HOST:-0}" != 1 ]; then
    echo "refusing to start outside GitHub Actions or a container (MIXYARD_HARNESS_ALLOW_HOST=1 overrides)" >&2
    return 1
  fi
  SESSION_DIR=$(mktemp -d "${TMPDIR:-/tmp}/mixyard-pw.XXXXXX")
  export XDG_RUNTIME_DIR=$SESSION_DIR/run XDG_CONFIG_HOME=$SESSION_DIR/config
  export XDG_STATE_HOME=$SESSION_DIR/state XDG_DATA_HOME=$SESSION_DIR/data
  mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_DATA_HOME"
  chmod 700 "$XDG_RUNTIME_DIR"
  local var
  for var in $(compgen -e); do
    case $var in PIPEWIRE_* | PULSE_* | WIREPLUMBER_* | SPA_* | JACK_*) unset "$var" ;; esac
  done
  export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$SESSION_DIR/no-system-bus"
  export MIXYARD_PW_RATE=${MIXYARD_PW_RATE:-48000}
  session_conf

  export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
  dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile \
    > "$SESSION_OUT/dbus.log" 2>&1 &
  SESSION_PIDS+=($!)
  pipewire > "$SESSION_OUT/pipewire.log" 2>&1 &
  export MIXYARD_PIPEWIRE_PID=$!
  SESSION_PIDS+=($!)
  local _
  for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break; sleep 0.1; done
  [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] || { echo "pipewire socket did not appear" >&2; return 1; }
  wireplumber_start
  if [ "${MIXYARD_PW_PULSE:-0}" = 1 ]; then
    pipewire-pulse > "$SESSION_OUT/pipewire-pulse.log" 2>&1 &
    SESSION_PIDS+=($!)
    for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/pulse/native" ] && break; sleep 0.1; done
    [ -S "$XDG_RUNTIME_DIR/pulse/native" ] || { echo "pipewire-pulse socket did not appear" >&2; return 1; }
  fi
  # Now and then WirePlumber does not get to PipeWire on a hosted runner (#222). Nothing of Mixyard
  # runs yet, so a second start hides nothing.
  if ! pwh wait-ready --timeout 15 > "$SESSION_OUT/ready.json"; then
    echo "WirePlumber is started again: $(cat "$SESSION_OUT/ready.json") $(tail -n 5 "$SESSION_OUT/wireplumber.log")" >&2
    kill -9 "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
    wait "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
    wireplumber_start
    pwh wait-ready --timeout 30 > "$SESSION_OUT/ready.json" || { cat "$SESSION_OUT/ready.json" >&2; return 1; }
  fi
  pwh versions > "$SESSION_OUT/versions.json" || { cat "$SESSION_OUT/versions.json" >&2; return 1; }
  if [ -n "${MIXYARD_PW_QUANTUM:-}" ]; then
    pw-metadata -n settings 0 clock.force-quantum "$MIXYARD_PW_QUANTUM" > /dev/null
  fi
}

# fake_hw_sink_create: the fake speakers (also used to plug them back in).
fake_hw_sink_create() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_sink
    node.description=\"CI Hardware Speakers\" media.class=Audio/Sink priority.session=1000
    priority.driver=1000 audio.position=[FL FR] audio.rate=$MIXYARD_PW_RATE object.linger=true }" > /dev/null
}

# fake_hw_source_create: the fake microphone (also used to plug it in again).
# The microphone is a never-ending stream node that presents itself as an
# Audio/Source (a null-audio-sink source has no inputs to feed). --target 0:
# WirePlumber never links it anywhere by itself. WirePlumber also counts sink
# monitors as default-source candidates, so the mic needs the higher priority
# (as ALSA capture devices have). Sets MIC_PID (the pw-cat end of the pipe).
fake_hw_source_create() {
  raw_pw_cat_cmd
  pwh stream --signal mic 2>> "$SESSION_OUT/mic-gen.log" |
    "${RAW_PW_CAT[@]}" --playback --target 0 \
      -P '{ node.name=ci_hw_source node.description="CI Hardware Microphone" media.class=Audio/Source
            priority.session=2000 }' - >> "$SESSION_OUT/mic.log" 2>&1 &
  MIC_PID=$!
  SESSION_PIDS+=($MIC_PID)
}

# fake_hw_source_unplug: the fake microphone goes away (its generator ends on the closed pipe).
fake_hw_source_unplug() {
  kill "$MIC_PID" 2> /dev/null || true
  wait "$MIC_PID" 2> /dev/null || true
}

# fake_hw_start: create ci_hw_sink and ci_hw_source.
fake_hw_start() {
  fake_hw_sink_create
  fake_hw_source_create
  pwh wait-node ci_hw_sink > /dev/null && pwh wait-node ci_hw_source > /dev/null ||
    { echo "fake hardware nodes did not appear" >&2; return 1; }
  # Known starting state: the fake devices are the defaults, nothing plays into the sink.
  local _ expect=(--expect-sink ci_hw_sink --expect-source ci_hw_source)
  for _ in $(seq 50); do pwh defaults "${expect[@]}" > /dev/null && break; sleep 0.2; done
  pwh defaults "${expect[@]}" > "$SESSION_OUT/defaults.json" || { cat "$SESSION_OUT/defaults.json" >&2; return 1; }
  pwh links --to ci_hw_sink --expect-count 0 > /dev/null ||
    { echo "something is linked into ci_hw_sink at start" >&2; pwh links --to ci_hw_sink >&2; return 1; }
}

# session_collect: final graph state for the artifacts.
session_collect() {
  pw-dump > "$SESSION_OUT/pw-dump.json" 2> /dev/null || true
  pw-link -l > "$SESSION_OUT/links.txt" 2>&1 || true
  pw-metadata -n default 0 > "$SESSION_OUT/default-metadata.txt" 2>&1 || true
}

session_stop() {
  local pid
  for pid in "${SESSION_PIDS[@]}"; do kill "$pid" 2> /dev/null || true; done
  for _ in $(seq 30); do
    local alive=0
    for pid in "${SESSION_PIDS[@]}"; do kill -0 "$pid" 2> /dev/null && alive=1; done
    [ $alive = 0 ] && break
    sleep 0.1
  done
  for pid in "${SESSION_PIDS[@]}"; do kill -9 "$pid" 2> /dev/null || true; done
  wait 2> /dev/null || true
  SESSION_PIDS=()
  [ -n "${SESSION_DIR:-}" ] && rm -rf "$SESSION_DIR"
  SESSION_DIR=
}
