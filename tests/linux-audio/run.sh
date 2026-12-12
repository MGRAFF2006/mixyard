#!/usr/bin/env bash
# Headless audio acceptance suite for the Mixyard engine daemon (engine/pipeweaver).
#
# Usage: tests/linux-audio/run.sh --bin DIR [--out DIR] [--seconds N]
#   --bin DIR      directory with mixyard-daemon and mixyard-client (e.g. target/release)
#   --out DIR      artifact directory (default: ./linux-audio-out)
#   --seconds N    length of each audio capture (default 3; the nightly run uses more)
#
# Runs in a private PipeWire session with fake hardware (session.sh), never in
# the caller's audio session. The oracles are independent of the daemon: tone
# amplitudes measured in captured audio, exact zeros, pw-dump graph state, the
# default metadata, socket modes and `ss` listeners. See README.md.
set -euo pipefail

MIXYARD_HARNESS=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=""
CASE_OUT=$PWD/linux-audio-out
SECONDS_PER_CAPTURE=3
while [ $# -gt 0 ]; do
  case $1 in
    --bin) BIN=$(cd "$2" && pwd); shift 2 ;;
    --out) CASE_OUT=$2; shift 2 ;;
    --seconds) SECONDS_PER_CAPTURE=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -x "$BIN/mixyard-daemon" ] && [ -x "$BIN/mixyard-client" ] ||
  { echo "--bin must name a directory with mixyard-daemon and mixyard-client" >&2; exit 2; }
mkdir -p "$CASE_OUT"
CASE_OUT=$(cd "$CASE_OUT" && pwd)

source "$MIXYARD_HARNESS/session.sh"
source "$MIXYARD_HARNESS/lib.sh"

PORT=6498
API=http://127.0.0.1:$PORT
DAEMON_PID=""
RATE=48000
CAPTURE_FRAMES=$((SECONDS_PER_CAPTURE * RATE + RATE / 4))
# Long enough for every capture the players feed plus pauses.
TONE_SECONDS=$((10 * SECONDS_PER_CAPTURE + 40))
LOW=300  # Music
HIGH=1300 # Call
AMP=0.25

cleanup() {
  local rc=$?
  [ -n "$DAEMON_PID" ] && kill -9 "$DAEMON_PID" 2> /dev/null || true
  jobs -p | xargs -r kill 2> /dev/null || true
  [ -n "${SESSION_DIR:-}" ] && { session_collect; session_stop; }
  if [ $rc = 0 ]; then note "PASS: all cases"; else note "FAILED (rc=$rc); artifacts in $CASE_OUT"; fi
}
trap cleanup EXIT

cli() { "$BIN/mixyard-client" "$@" >> "$CASE_OUT/client.log" 2>&1 || fail "mixyard-client $*: $(tail -3 "$CASE_OUT/client.log")"; }
status_json() { curl -sf "$API/api/get-devices"; }
# Expected linear gain of a 0-100 volume. Upstream's curve, (v/100)^3.8; this
# changes when Mixyard's dB gain model lands.
gain() { python3 -c "print($AMP * ($1 / 100) ** 3.8)"; }
# node_id NAME: the daemon's ULID for a device created with that name.
node_id() {
  status_json | python3 -c '
import json, sys
devs = json.load(sys.stdin)["audio"]["profile"]["devices"]
for side in ("sources", "targets"):
    for kind in ("physical_devices", "virtual_devices"):
        for d in devs[side][kind]:
            if d["description"]["name"] == sys.argv[1]:
                print(d["description"]["id"])' "$1"
}
pw_id() { pwh nodes --prop "node.name=$1" | json_get nodes.0.id; }
# object.serial never repeats in a PipeWire session, so a new serial means a new node.
pw_serial() { pwh nodes --prop "node.name=$1" 2> /dev/null | json_get nodes.0.serial 2> /dev/null; }

daemon_start() {
  DAEMON_LOG=$CASE_OUT/daemon-$1.log
  "$BIN/mixyard-daemon" --background > "$DAEMON_LOG" 2>&1 &
  DAEMON_PID=$!
  local _
  for _ in $(seq 150); do
    curl -sf -o /dev/null "$API/api/get-devices" && break
    kill -0 "$DAEMON_PID" 2> /dev/null || fail "daemon exited during start: $(tail -5 "$CASE_OUT/daemon-$1.log")"
    sleep 0.2
  done
  curl -sf -o /dev/null "$API/api/get-devices" || fail "daemon API did not come up"
  for node in mixyard_system mixyard_browser mixyard_chat_mic; do
    wait_node "$node" > /dev/null || fail "$node did not appear"
  done
  sleep 1 # let the daemon finish linking its filters
}

# daemon_stop LABEL: SIGTERM; the daemon must exit by itself with status 0 and
# remove its IPC socket ($SOCK, set and checked in case 2). A crash would also
# free its graph objects, so the graph checks after a stop cannot tell a clean
# shutdown from one. The daemon exits nonzero when its worker, its IPC server
# or the audio engine (including its PipeWire threads) fails to stop cleanly.
# A panic in any other thread fails the stop too: log-panics logs every panic
# as "panicked at". grep must report "no match" (status 1); a log it cannot
# read (status 2) fails the check.
daemon_stop() {
  kill -TERM "$DAEMON_PID"
  local _ rc=0
  for _ in $(seq 100); do kill -0 "$DAEMON_PID" 2> /dev/null || break; sleep 0.1; done
  kill -0 "$DAEMON_PID" 2> /dev/null && fail "daemon still running 10 s after SIGTERM"
  wait "$DAEMON_PID" || rc=$?
  DAEMON_PID=""
  [ "$rc" -eq 0 ] || fail "daemon exited with status $rc after SIGTERM ($1): $(tail -5 "$DAEMON_LOG")"
  note "ok: daemon exited with status 0 after SIGTERM ($1)"
  check "daemon removed its IPC socket after SIGTERM ($1)" test ! -e "$SOCK"
  check "daemon logged no panic ($1)" sh -c 'grep -q "panicked at" "$1"; [ "$?" -eq 1 ]' _ "$DAEMON_LOG"
}

hw_untouched() {
  pwh_ok defaults-$1 defaults --expect-sink ci_hw_sink --expect-source ci_hw_source &&
    pwh_ok links-into-hw-sink-$1 links --to ci_hw_sink --expect-count 0 &&
    pwh_ok links-from-hw-source-$1 links --from ci_hw_source --expect-count 0
}

session_start "$CASE_OUT" || fail "PipeWire session did not start"
fake_hw_start || fail "fake hardware did not start"
pwh versions | tee "$CASE_OUT/versions.json"
# Where the fake applications below play: a sink that is neither the default
# nor Mixyard's. (The daemon ignores application streams that are not linked.)
app_sink_create() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=harness.app.sink
    media.class=Audio/Sink priority.session=1 audio.position=[FL FR] object.linger=true }" > /dev/null
}
app_sink_create
wait_node harness.app.sink > /dev/null || fail "harness.app.sink did not appear"
pwh node-names > "$CASE_OUT/baseline-nodes.txt" || fail "no baseline node list"

pwh tone "$CASE_OUT/low.wav" --tone "$LOW=$AMP" --seconds "$TONE_SECONDS" > /dev/null
pwh tone "$CASE_OUT/high.wav" --tone "$HIGH=$AMP" --seconds "$TONE_SECONDS" > /dev/null
pwh_ok metadata-baseline metadata --save "$CASE_OUT/default-metadata-before.json"

# fake_app BINARY NAME: a playback stream into harness.app.sink whose client
# reports application.process.binary=BINARY and application.name=NAME, the
# keys the daemon uses to recognise applications. PipeWire takes the binary name from
# the executable's real path, so this is a copy of pw-cat, not a symlink. The
# copies stay in the session directory, out of the uploaded artifacts.
FAKE_APPS=$SESSION_DIR/fake-apps
mkdir -p "$FAKE_APPS"
fake_app() {
  cp "$(command -v pw-cat)" "$FAKE_APPS/$1"
  "$FAKE_APPS/$1" --playback -P "{ application.name=\"$2\" node.name=harness.app.$1 node.autoconnect=false }" \
    "$CASE_OUT/low.wav" > "$CASE_OUT/app-$1.log" 2>&1 &
  wait_node "harness.app.$1" > /dev/null || fail "fake $2 stream did not appear"
  pwh link "harness.app.$1" harness.app.sink > "$CASE_OUT/app-$1.link.json" ||
    fail "linking fake $2: $(cat "$CASE_OUT/app-$1.link.json")"
}

# ------------------------------------------------------------------------------
note "== 1. first start: Mixyard identity, no real devices, defaults untouched"
# One browser stream exists before the daemon starts, one appears afterwards.
fake_app firefox Firefox
FIREFOX_PID=$!
daemon_start first
fake_app chromium Chromium
CHROMIUM_PID=$!
sleep 1
app_unmoved() {
  pwh_ok app-$1-links links --from "harness.app.$1" --expect-count 2 &&
    pwh_ok app-$1-links-sink links --from "harness.app.$1" --to harness.app.sink --expect-count 2
}
for app in firefox:Firefox chromium:Chromium; do
  name=${app#*:} app=${app%%:*}
  check "fake $app stream carries the keys the daemon matches ($app, $name)" \
    pwh_ok app-$app app-identity harness.app.$app --binary "$app" --name "$name"
  # Mixyard links nothing to the stream itself. (A move through stream-target
  # metadata is caught by the metadata comparison below.)
  check "fake $app stream is linked only into harness.app.sink" app_unmoved "$app"
done
BROWSER_ID=$(node_id Browser)
curl -s -X POST -H 'Content-Type: application/json' \
  --data "{\"Pipewire\":{\"SetApplicationRoute\":[{\"device_type\":\"Source\",\"process\":\"firefox\",\"name\":\"Firefox\"},\"$BROWSER_ID\"]}}" \
  "$API/api/command" > "$CASE_OUT/set-app-route.json"
check "assigning an application is refused by the gate" grep -q 'Moving applications is disabled' "$CASE_OUT/set-app-route.json"
check "default metadata unchanged: no stream targets or defaults written" \
  pwh_ok metadata-first-start metadata --expect "$CASE_OUT/default-metadata-before.json"
kill "$FIREFOX_PID" "$CHROMIUM_PID"; wait "$FIREFOX_PID" "$CHROMIUM_PID" 2> /dev/null || true
pwh dump > "$CASE_OUT/first-start.pw-dump.json" || fail "pw-dump failed"
# The dump must show Mixyard's nodes, so an empty dump cannot pass the negative check.
check "no node is named or described as Pipeweaver" \
  bash -c "grep -q mixyard_system '$CASE_OUT/first-start.pw-dump.json' && ! grep -qi pipeweaver '$CASE_OUT/first-start.pw-dump.json'"
check "every node the daemon made has a Mixyard name" \
  pwh_ok owned-names-first owned-names --dump "$CASE_OUT/first-start.pw-dump.json"
check "virtual devices are described as Mixyard" \
  pwh_ok system-node nodes --prop node.name=mixyard_system --prop "node.description=Mixyard System" --expect-count 1
check "Mixyard devices have the lowest default-selection priority" \
  pwh_ok low-priority nodes --prop "priority.session=-1000" --prop "node.group=mixyard-nodes" --expect-count 3
status_json > "$CASE_OUT/first-start.status.json"
check "first-start layout has no physical devices" python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["audio"]["profile"]["devices"]
sys.exit(len(d["sources"]["physical_devices"]) + len(d["targets"]["physical_devices"]))' "$CASE_OUT/first-start.status.json"
check "defaults unchanged and nothing linked to the fake hardware" hw_untouched first-start

# ------------------------------------------------------------------------------
note "== 2. control surface: private socket, loopback-only API, Host and Origin checks"
SOCK=$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket
check "socket directory is 0700 and ours" test "$(stat -c '%a %u' "$(dirname "$SOCK")")" = "700 $(id -u)"
check "socket is 0600 and ours" test "$(stat -c '%a %u %F' "$SOCK")" = "600 $(id -u) socket"
check "client reaches the daemon over the private socket" bash -c '"$1/mixyard-client" --status > /dev/null' _ "$BIN"
# A runtime directory others can write, with a path through to the real socket:
# the client must refuse it rather than connect.
mkdir -p "$CASE_OUT/shared-run" && chmod 1777 "$CASE_OUT/shared-run"
ln -sfn "$(dirname "$SOCK")" "$CASE_OUT/shared-run/mixyard-daemon"
rc=0
XDG_RUNTIME_DIR=$CASE_OUT/shared-run "$BIN/mixyard-client" --status > "$CASE_OUT/shared-run.log" 2>&1 || rc=$?
check "client refuses a runtime directory other users can write (rc $rc)" \
  bash -c '[ "$1" != 0 ] && grep -q "accessible to other users" "$2"' _ "$rc" "$CASE_OUT/shared-run.log"
ss -Hltnup > "$CASE_OUT/listeners.txt"
grep "pid=$DAEMON_PID," "$CASE_OUT/listeners.txt" > "$CASE_OUT/daemon-listeners.txt" || true
check "daemon listens on 127.0.0.1:$PORT only" \
  test "$(awk '{print $1, $5}' "$CASE_OUT/daemon-listeners.txt" | sort -u)" = "tcp 127.0.0.1:$PORT"
OTHER_ADDR=$(ip -o addr show scope global | awk '{print $4}' | cut -d/ -f1 | head -1)
[ -n "$OTHER_ADDR" ] || fail "no non-loopback address to test against"
case $OTHER_ADDR in *:*) OTHER_URL="http://[$OTHER_ADDR]:$PORT" ;; *) OTHER_URL="http://$OTHER_ADDR:$PORT" ;; esac
rc=0
curl -s -o /dev/null --max-time 3 "$OTHER_URL/api/get-devices" || rc=$?
check "request to non-loopback $OTHER_ADDR is refused (curl rc $rc)" test "$rc" = 7
http_code() { curl -s -o /dev/null -w '%{http_code}' --max-time 3 "$@" || true; }
check "UI page forbids framing" bash -c \
  'curl -s -D - -o /dev/null "$1/" | tr -d "\r" | grep -qi "^content-security-policy: frame-ancestors '"'"'none'"'"'$"' _ "$API"
check "API responses forbid framing" bash -c \
  'curl -s -D - -o /dev/null "$1/api/get-devices" | tr -d "\r" | grep -qi "^x-frame-options: deny$"' _ "$API"
check "loopback request without Origin is served" test "$(http_code -X POST -H 'Content-Type: application/json' --data '"Ping"' "$API/api/command")" = 200
check "DNS-rebinding Host is rejected" test "$(http_code -H 'Host: rebind.example:6498' "$API/api/get-devices")" = 403
check "Host localhost is rejected (it can name another program on ::1)" \
  test "$(http_code -H "Host: localhost:$PORT" -H "Origin: http://localhost:$PORT" "$API/api/get-devices")" = 403
check "cross-origin command is rejected" \
  test "$(http_code -X POST -H 'Origin: http://evil.example' -H 'Content-Type: application/json' --data '"Ping"' "$API/api/command")" = 403
# A page from another program on a different loopback address is a different origin.
check "command from another loopback origin is rejected" \
  test "$(http_code -X POST -H "Origin: http://[::1]:$PORT" -H 'Content-Type: application/json' --data '"Ping"' "$API/api/command")" = 403
ws_code() {
  http_code -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' \
    -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' -H "Origin: $1" "$API$2"
}
for path in /api/websocket /api/websocket/meter; do
  check "cross-origin WebSocket upgrade on $path is rejected" test "$(ws_code http://evil.example "$path")" = 403
  check "WebSocket upgrade from another loopback origin on $path is rejected" \
    test "$(ws_code "http://[::1]:$PORT" "$path")" = 403
  check "same-origin WebSocket upgrade on $path is accepted" test "$(ws_code "$API" "$path")" = 101
done

# ------------------------------------------------------------------------------
note "== 3. known signals at the expected gain, and mix-minus"
cli node create virtual-source Music
cli node create virtual-source Call
cli node create virtual-target Stream
cli node create virtual-target CallSend
for n in mixyard_music mixyard_call mixyard_stream mixyard_callsend; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
# New targets listen to mix A; the CLI rejects setting the mix they already have.
cli node edit Music set-volume 80 a
cli node edit Call set-volume 100 a
cli route set Music Stream true
cli route set Call Stream true
cli route set Music CallSend true
# No Call -> CallSend route (new nodes start unrouted): mix-minus, the call never hears itself.
sleep 0.5
# Virtual targets present their output as capture ports flagged port.monitor (hence --monitor).
play_into mixyard_music "$CASE_OUT/low.wav"
MUSIC_PLAY=$PLAY_PID
play_into mixyard_call "$CASE_OUT/high.wav"
CALL_PLAY=$PLAY_PID
sleep 0.5
# capture_mixes: Stream and CallSend recorded at the same time, then measured.
capture_mixes() {
  record_start mixyard_stream "$CASE_OUT/stream.wav" --monitor
  local stream_rec=$REC_PID stream_wav=$REC_WAV
  record_start mixyard_callsend "$CASE_OUT/callsend.wav" --monitor
  local callsend_rec=$REC_PID callsend_wav=$REC_WAV
  REC_PID=$stream_rec REC_WAV=$stream_wav
  record_stop "$CAPTURE_FRAMES"
  REC_PID=$callsend_rec REC_WAV=$callsend_wav
  record_stop "$CAPTURE_FRAMES"
  # Both captures are analysed, so a mix-minus leak is seen even if Stream fails.
  local rc=0
  LEVELS_JSON+=("$CASE_OUT/levels-stream.json")
  pwh_ok levels-stream levels --captured "$CASE_OUT/stream.wav" \
    --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)" --min-seconds "$SECONDS_PER_CAPTURE" || rc=1
  LEVELS_JSON+=("$CASE_OUT/levels-callsend.json")
  pwh_ok levels-callsend levels --captured "$CASE_OUT/callsend.wav" \
    --expect "$LOW=$(gain 80)" --expect "$HIGH=0" --min-seconds "$SECONDS_PER_CAPTURE" || rc=1
  return $rc
}
level_check "Stream carries Music at volume 80 and Call at 100; CallSend carries Music and not Call (mix-minus)" capture_mixes
expect_fail "levels detects a wrong gain" \
  pwh_quiet negative-wrong-gain levels --captured "$CASE_OUT/stream.wav" --expect "$LOW=$(gain 81)"
expect_fail "levels detects a tone that should be absent" \
  pwh_quiet negative-absent-tone levels --captured "$CASE_OUT/stream.wav" --expect "$HIGH=0"
# Continuity and short faults: a 24-frame gap, a skipped 1024-frame buffer,
# one second at half gain, another tone mixed in, and 10 ms at 95 % gain all
# fail.
pwh_ok gap-wav mutate --captured "$CASE_OUT/stream.wav" --out "$CASE_OUT/stream-gap.wav" \
  --frame $((RATE + RATE / 2)) --frames 24 --all-channels --value 0
expect_fail "levels detects a 24-frame silent gap" pwh_quiet negative-gap levels \
  --captured "$CASE_OUT/stream-gap.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)"
pwh_ok skip-wav mutate --captured "$CASE_OUT/stream.wav" --out "$CASE_OUT/stream-skip.wav" \
  --frame $((RATE + RATE / 2)) --frames 1024 --skip
expect_fail "levels detects a skipped buffer" pwh_quiet negative-skip levels \
  --captured "$CASE_OUT/stream-skip.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)"
pwh_ok half-wav mutate --captured "$CASE_OUT/stream.wav" --out "$CASE_OUT/stream-half.wav" \
  --frame $((RATE / 2)) --frames "$RATE" --all-channels --gain 0.5
expect_fail "levels detects one second at half gain" pwh_quiet negative-half levels \
  --captured "$CASE_OUT/stream-half.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)"
pwh_ok leak-wav mutate --captured "$CASE_OUT/stream.wav" --out "$CASE_OUT/stream-leak.wav" \
  --frame 0 --frames $((RATE * 1000)) --all-channels --add-tone "700=$(gain 60)"
expect_fail "levels detects another signal mixed in" pwh_quiet negative-leak levels \
  --captured "$CASE_OUT/stream-leak.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)"
pwh_ok short-wav mutate --captured "$CASE_OUT/stream.wav" --out "$CASE_OUT/stream-short.wav" \
  --frame $((RATE + RATE / 2)) --frames $((RATE / 100)) --all-channels --gain 0.95
expect_fail "levels detects 10 ms at 95 % gain" pwh_quiet negative-short levels \
  --captured "$CASE_OUT/stream-short.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)"
kill "$CALL_PLAY"; wait "$CALL_PLAY" 2> /dev/null || true

# capture_level NODE NAME --expect ...: record NODE's monitor and measure it.
capture_level() {
  local node=$1 name=$2
  shift 2
  record_frames "$node" "$CASE_OUT/$name.wav" "$CAPTURE_FRAMES" --monitor || return 1
  LEVELS_JSON+=("$CASE_OUT/levels-$name.json")
  pwh_ok levels-$name levels --captured "$CASE_OUT/$name.wav" "$@" --min-seconds "$SECONDS_PER_CAPTURE"
}

# ------------------------------------------------------------------------------
note "== 4. live gain change and mute (exact zeros)"
cli node edit Music set-volume 50 a
sleep 0.3
level_check "volume change to 50 takes effect" capture_level mixyard_stream stream-50 --expect "$LOW=$(gain 50)"
cli node edit Music add-source-mute-target target-a
sleep 0.3
record_frames mixyard_stream "$CASE_OUT/stream-source-muted.wav" "$CAPTURE_FRAMES" --monitor
check "source mute gives exact zeros" pwh_ok silence-source-mute silence --captured "$CASE_OUT/stream-source-muted.wav" --min-frames $((SECONDS_PER_CAPTURE * RATE))
cli node edit Music del-source-mute-target target-a
cli node edit Stream set-target-mute-state muted
sleep 0.3
record_frames mixyard_stream "$CASE_OUT/stream-target-muted.wav" "$CAPTURE_FRAMES" --monitor
check "target mute gives exact zeros" pwh_ok silence-target-mute silence --captured "$CASE_OUT/stream-target-muted.wav" --min-frames $((SECONDS_PER_CAPTURE * RATE))
cli node edit Stream set-target-mute-state unmuted
sleep 0.3
level_check "unmute restores the level" capture_level mixyard_stream stream-unmuted --expect "$LOW=$(gain 50)"
expect_fail "silence detects sound" pwh_quiet negative-silence silence --captured "$CASE_OUT/stream-unmuted.wav"

# ------------------------------------------------------------------------------
note "== 5. real devices only on explicit attach; defaults never written"
check "defaults unchanged and nothing linked to the fake hardware" hw_untouched before-attach
cli node create physical-target Speakers
cli node edit Speakers attach-physical-node "$(pw_id ci_hw_sink)"
cli route set Music Speakers true
sleep 0.5
# Both channels of a Mixyard node linked into ci_hw_sink (a probe error fails).
hw_sink_linked() { pwh_ok hw-sink-linked-$1 links --to ci_hw_sink --from-owned --min-count 2; }
check "explicit attach links Speakers into ci_hw_sink" hw_sink_linked attach
level_check "attached ci_hw_sink plays Music at volume 50" capture_level ci_hw_sink hw-sink --expect "$LOW=$(gain 50)"
# An engine reset (as from a buffer-size change) stays in the same session:
# the attachment must come back.
MUSIC_SERIAL=$(pw_serial mixyard_music)
[ -n "$MUSIC_SERIAL" ] || fail "no object.serial for mixyard_music before the reset"
curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' "$API/api/command" > "$CASE_OUT/reset-audio.json"
check "engine reset accepted" grep -q '"Ok"' "$CASE_OUT/reset-audio.json"
# The daemon waits 2 s before restarting the engine; allow up to 15 s.
recreated() {
  local serial
  for _ in $(seq 60); do
    serial=$(pw_serial mixyard_music)
    [ -n "$serial" ] && [ "$serial" != "$MUSIC_SERIAL" ] && return 0
    sleep 0.25
  done
  echo "mixyard_music serial before $MUSIC_SERIAL, now ${serial:-none}" >&2
  return 1
}
check "engine reset recreates mixyard_music" recreated
wait_node mixyard_music > /dev/null || fail "mixyard_music not back after the reset"
sleep 1
check "attachment survives an engine reset" hw_sink_linked reset
# A second device of the same model (same description, another node name) is
# not linked under the first one's attachment.
pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_sink_twin
  node.description=\"CI Hardware Speakers\" media.class=Audio/Sink priority.session=0
  audio.position=[FL FR] object.linger=true }" > /dev/null
wait_node ci_hw_sink_twin > /dev/null || fail "ci_hw_sink_twin did not appear"
sleep 1
check "a same-model device is not attached in its twin's place" \
  pwh_ok twin-unlinked links --to ci_hw_sink_twin --expect-count 0
check "the attached device stays linked" hw_sink_linked twin
pw-cli destroy "$(pw_id ci_hw_sink_twin)" > /dev/null
# One attachment of each kind the profile stores: physical target (Speakers),
# physical source and virtual target.
# A microphone feeds its strips through one capture bridge (mixyard.bridge-put/-get).
# Deleting the only strip that uses it releases the microphone.
cli node create physical-source MicTmp
cli node edit MicTmp attach-physical-node "$(pw_id ci_hw_source)"
sleep 0.5
check "the microphone is captured for MicTmp" pwh_ok mic-linked-tmp links --from ci_hw_source --min-count 2
cli node edit MicTmp remove
sleep 0.5
check "deleting the last strip that uses the microphone unlinks it" \
  pwh_ok mic-released links --from ci_hw_source --expect-count 0
check "and removes its capture bridge" \
  pwh_ok bridge-gone nodes --prop node.name=mixyard.bridge-get.ci_hw_source --expect-count 0
# The same microphone on two strips: removing it from Mic2 keeps Mic's input.
cli node create physical-source Mic
cli node edit Mic attach-physical-node "$(pw_id ci_hw_source)"
cli node create physical-source Mic2
cli node edit Mic2 attach-physical-node "$(pw_id ci_hw_source)"
sleep 0.5
check "the microphone is captured" pwh_ok mic-linked-two links --from ci_hw_source --min-count 2
check "the bridge feeds both strips" pwh_ok bridge-two links --from mixyard.bridge-get.ci_hw_source --expect-count 4
check "every node the daemon made has a Mixyard name (filters and bridges too)" pwh_ok owned-names-attached owned-names
# A device on two strips of each kind: every strip gets it back after an
# engine reset (two physical outputs, two virtual outputs, two microphones).
cli node create physical-target Speakers2
cli node edit Speakers2 attach-physical-node "$(pw_id ci_hw_sink)"
cli node create virtual-target Vout1
cli node edit Vout1 attach-physical-node "$(pw_id ci_hw_sink)"
cli node create virtual-target Vout2
cli node edit Vout2 attach-physical-node "$(pw_id ci_hw_sink)"
sleep 0.5
check "two physical and two virtual output strips linked into ci_hw_sink" \
  pwh_ok hw-sink-four links --to ci_hw_sink --from-owned --expect-count 8
vout_linked() {
  pwh_ok "vout1-$1" links --from mixyard_vout1 --to ci_hw_sink --expect-count 2 &&
    pwh_ok "vout2-$1" links --from mixyard_vout2 --to ci_hw_sink --expect-count 2
}
check "each virtual output strip is linked into ci_hw_sink" vout_linked attached
MUSIC_SERIAL=$(pw_serial mixyard_music)
[ -n "$MUSIC_SERIAL" ] || fail "no object.serial for mixyard_music before the shared-device reset"
curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' "$API/api/command" > "$CASE_OUT/reset-audio-shared.json"
check "engine reset with shared devices recreates mixyard_music" recreated
wait_node mixyard_music > /dev/null || fail "mixyard_music not back after the shared-device reset"
sleep 1
check "after the reset the bridge feeds both microphone strips" \
  pwh_ok bridge-two-reset links --from mixyard.bridge-get.ci_hw_source --expect-count 4
check "after the reset all four output strips are linked into ci_hw_sink" \
  pwh_ok hw-sink-four-reset links --to ci_hw_sink --from-owned --expect-count 8
check "after the reset each virtual output strip is linked into ci_hw_sink" vout_linked reset
cli node edit Vout1 remove
cli node edit Vout2 remove
cli node edit Speakers2 remove
sleep 0.5
check "deleting Speakers2, Vout1 and Vout2 leaves Speakers linked" pwh_ok hw-sink-one links --to ci_hw_sink --from-owned --expect-count 2
cli node edit Mic2 remove-physical-node 0
sleep 0.5
check "removing it from Mic2 keeps the microphone captured" \
  pwh_ok mic-linked-after-remove links --from ci_hw_source --min-count 2
check "and the bridge feeds only Mic" pwh_ok bridge-one links --from mixyard.bridge-get.ci_hw_source --expect-count 2
# An engine reset continues from the session's state in memory: once Mic's
# attachment is saved, block further saves, detach, reset, and the microphone
# stays released although the file on disk still holds the attachment. Saves
# are blocked by taking every temporary name the daemon may use
# (<profile>.tmp-<pid>-<0..99>, see profile_file.rs); this works as root too.
PROFILE_FILE="$XDG_CONFIG_HOME/mixyard-daemon/mixyard-profile.json"
mic_saved() {
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["devices"]["sources"]["physical_devices"]
sys.exit(not any(x["description"]["name"] == "Mic" and x.get("attached_devices") for x in d))' "$PROFILE_FILE"
}
for _ in $(seq 40); do mic_saved 2> /dev/null && break; sleep 0.25; done
check "the saved profile holds Mic's attachment" mic_saved
for n in $(seq 0 99); do mkdir "$PROFILE_FILE.tmp-$DAEMON_PID-$n"; done
cli node edit Mic remove-physical-node 0
sleep 0.5
check "detaching Mic releases the microphone" pwh_ok mic-detached links --from ci_hw_source --expect-count 0
MUSIC_SERIAL=$(pw_serial mixyard_music)
[ -n "$MUSIC_SERIAL" ] || fail "no object.serial for mixyard_music before the second reset"
curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' "$API/api/command" > "$CASE_OUT/reset-audio-2.json"
check "second engine reset recreates mixyard_music" recreated
wait_node mixyard_music > /dev/null || fail "mixyard_music not back after the second reset"
sleep 1
check "a reset while saving fails does not bring the detached microphone back" \
  pwh_ok mic-detached-after-reset links --from ci_hw_source --expect-count 0
check "the daemon's saves failed meanwhile (the profile still holds Mic's attachment)" mic_saved
# A restart that reloaded the file and cleared it again would also keep Mic
# released; the session's other attachment shows it continued from memory.
check "the second reset keeps Speakers attached" hw_sink_linked reset-2
for n in $(seq 0 99); do rmdir "$PROFILE_FILE.tmp-$DAEMON_PID-$n"; done
cli node edit Mic attach-physical-node "$(pw_id ci_hw_source)"
cli node edit CallSend attach-physical-node "$(pw_id ci_hw_sink)"
MUSIC_ID=$(node_id Music)
curl -s -X POST -H 'Content-Type: application/json' \
  --data "{\"Pipewire\":{\"SetDefaultOutput\":\"$MUSIC_ID\"}}" "$API/api/command" > "$CASE_OUT/set-default-output.json"
check "setting the default output is refused by the gate" grep -q 'disabled in this Mixyard version' "$CASE_OUT/set-default-output.json"
STREAM_ID=$(node_id Stream)
curl -s -X POST -H 'Content-Type: application/json' \
  --data "{\"Pipewire\":{\"SetDefaultInput\":\"$STREAM_ID\"}}" "$API/api/command" > "$CASE_OUT/set-default-input.json"
check "setting the default input is refused by the gate" grep -q 'disabled in this Mixyard version' "$CASE_OUT/set-default-input.json"
curl -s -X POST -H 'Content-Type: application/json' \
  --data '{"Daemon":{"SetUseBrowser":false}}' "$API/api/command" > "$CASE_OUT/set-use-browser.json"
check "a setting with no effect is refused" grep -q 'has no effect' "$CASE_OUT/set-use-browser.json"
sleep 0.5
check "default sink and source unchanged" pwh_ok defaults-after-set-default defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
check "default metadata unchanged after the refused requests" \
  pwh_ok metadata-after-set-default metadata --expect "$CASE_OUT/default-metadata-before.json"
status_json > "$CASE_OUT/attached.status.json"
check "status lists the three attachments before the restart" python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["audio"]["profile"]["devices"]
att = [x["description"]["name"] for side in ("sources", "targets") for kind in ("physical_devices", "virtual_devices")
       for x in d[side][kind] if x.get("attached_devices")]
sys.exit(sorted(att) != ["CallSend", "Mic", "Speakers"])' "$CASE_OUT/attached.status.json"
kill "$MUSIC_PLAY"; wait "$MUSIC_PLAY" 2> /dev/null || true

# ------------------------------------------------------------------------------
note "== 6. SIGTERM teardown; restart does not re-attach real devices"
daemon_stop first
check "no Mixyard nodes or links after SIGTERM" pwh_ok no-owned-after-stop assert-no-owned --wait 5
check "fake hardware unlinked after stop" hw_untouched after-stop
# Seed an application assignment, as upstream's default profile had, so that
# the restart checks below must actually clear one. Also make Speakers sync
# volume and mute with its devices (a profile-only setting) for the detach
# check after the restart.
python3 - "$PROFILE_FILE" "$MUSIC_ID" << 'EOF_PY' || fail "could not seed the profile"
import json, sys
path, target = sys.argv[1], sys.argv[2]
with open(path) as f:
    profile = json.load(f)
profile["application_mapping"]["Source"] = {"firefox": {"Firefox": target}}
speakers = [x for x in profile["devices"]["targets"]["physical_devices"] if x["description"]["name"] == "Speakers"]
assert len(speakers) == 1
speakers[0]["sync_with_devices"] = True
with open(path, "w") as f:
    json.dump(profile, f)
EOF_PY
check "the profile holds the seeded assignment before the restart" python3 -c '
import json, sys
sys.exit(not json.load(open(sys.argv[1]))["application_mapping"]["Source"].get("firefox"))' "$PROFILE_FILE"
daemon_start restart
for n in mixyard_music mixyard_stream; do wait_node "$n" > /dev/null || fail "$n not restored"; done
status_json > "$CASE_OUT/restart.status.json"
# The profile on disk must already be cleaned, so that no later reload in
# this session (an engine retry before PipeWire is ready) can bring the
# previous session's attachments back.
check "saved profile holds no attachments or application assignments after the restart" python3 -c '
import json, sys
p = json.load(open(sys.argv[1]))
d = p["devices"]
att = [x for side in ("sources", "targets") for kind in ("physical_devices", "virtual_devices")
       for x in d[side][kind] if x.get("attached_devices") or x.get("attached_port_maps")]
sys.exit(bool(att) or any(p["application_mapping"].values()))' "$PROFILE_FILE"
check "Speakers, Mic and CallSend kept in the profile without attachments" python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["audio"]["profile"]["devices"]
names = {x["description"]["name"]: x.get("attached_devices") for side in ("sources", "targets")
         for kind in ("physical_devices", "virtual_devices") for x in d[side][kind]}
sys.exit(not all(n in names and names[n] == [] for n in ("Speakers", "Mic", "CallSend"))
         or any(names.values()))' "$CASE_OUT/restart.status.json"
sleep 1
check "restart leaves the fake hardware unlinked and defaults unchanged" hw_untouched after-restart
check "default metadata unchanged after the restart" pwh_ok metadata-restart metadata --expect "$CASE_OUT/default-metadata-before.json"
# A strip that syncs volume and mute with its devices controls an attached
# device only while attached: after an engine reset (which replays the
# attachment onto both strips) and a detach, it no longer changes the
# device's volume or mute, and the other strip stays linked.
check "Speakers syncs with its devices after the restart" python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["audio"]["profile"]["devices"]["targets"]["physical_devices"]
sys.exit(not any(x["description"]["name"] == "Speakers" and x["sync_with_devices"] for x in d))' "$CASE_OUT/restart.status.json"
cli node create physical-target Speakers2
cli node edit Speakers attach-physical-node "$(pw_id ci_hw_sink)"
cli node edit Speakers2 attach-physical-node "$(pw_id ci_hw_sink)"
MUSIC_SERIAL=$(pw_serial mixyard_music)
[ -n "$MUSIC_SERIAL" ] || fail "no object.serial for mixyard_music before the sync reset"
curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' "$API/api/command" > "$CASE_OUT/reset-audio-sync.json"
check "engine reset with a synced strip recreates mixyard_music" recreated
wait_node mixyard_music > /dev/null || fail "mixyard_music not back after the sync reset"
sleep 1
check "after the reset Speakers and Speakers2 are linked into ci_hw_sink" \
  pwh_ok hw-sink-sync-reset links --to ci_hw_sink --from-owned --expect-count 4
# Positive control: while attached, the synced strip sets the device's controls.
cli node edit Speakers set-volume 40
for _ in $(seq 30); do pwh_ok sync-volume-40 controls ci_hw_sink --expect-volume 0.064 2> /dev/null && break; sleep 0.1; done
check "the attached synced strip sets ci_hw_sink's volume" pwh_ok sync-volume-40 controls ci_hw_sink --expect-volume 0.064
cli node edit Speakers set-target-mute-state muted
for _ in $(seq 30); do pwh_ok sync-muted controls ci_hw_sink --expect-mute true 2> /dev/null && break; sleep 0.1; done
check "the attached synced strip mutes ci_hw_sink" pwh_ok sync-muted controls ci_hw_sink --expect-mute true
cli node edit Speakers set-target-mute-state unmuted
for _ in $(seq 30); do pwh_ok sync-unmuted controls ci_hw_sink --expect-mute false 2> /dev/null && break; sleep 0.1; done
check "the attached synced strip unmutes ci_hw_sink" pwh_ok sync-unmuted controls ci_hw_sink --expect-mute false
cli node edit Speakers remove-physical-node 0
sleep 0.5
check "detaching ci_hw_sink from Speakers leaves Speakers2 linked" \
  pwh_ok hw-sink-speakers2 links --to ci_hw_sink --from-owned --expect-count 2
cli node edit Speakers set-volume 90
cli node edit Speakers set-target-mute-state muted
sleep 1
check "the detached strip no longer changes ci_hw_sink's volume or mute" \
  pwh_ok sync-detached controls ci_hw_sink --expect-volume 0.064 --expect-mute false
cli node edit Speakers set-target-mute-state unmuted
cli node edit Speakers2 remove
sleep 0.5
check "deleting Speakers2 leaves ci_hw_sink unlinked" pwh_ok hw-sink-none links --to ci_hw_sink --expect-count 0

# ------------------------------------------------------------------------------
note "== 7. no other output: the desktop's fallback ends when a real one returns"
# WirePlumber makes the highest-priority sink the default. Mixyard's sinks have
# the lowest priority, so with no other sink it may pick one of them (as when
# the only headphones are unplugged). This case checks what can be observed:
# the default does not move while another output exists, no default entry is
# removed or configured, and the real sink wins back when it reappears.
# It does NOT attribute the writer: PipeWire metadata records none, so a
# fallback to a Mixyard sink during the no-sink window is accepted whoever
# wrote it. That Mixyard writes no default is enforced by its compiled-in gates
# (ALLOW_DEFAULT_DEVICE_WRITES in pipewire/src/manager.rs,
# ALLOW_DEFAULT_DEVICE_CHANGES in components/defaults.rs) and checked by the
# refusal and metadata-unchanged checks in cases 1, 5 and 6; a protocol-level
# check is follow-up #154.
# Every change to the default metadata from here until the real sink is back.
stdbuf -oL pw-metadata -n default -m > "$CASE_OUT/metadata-monitor.log" 2>&1 &
METADATA_MONITOR=$!
for _ in $(seq 50); do grep -q "key:'default.audio.sink'" "$CASE_OUT/metadata-monitor.log" && break; sleep 0.1; done
check "the metadata monitor listed the current default sink" grep -q "key:'default.audio.sink'" "$CASE_OUT/metadata-monitor.log"
# Remove the application sink first; the default must not move (ci_hw_sink
# is still there). The window for the fallback opens only once ci_hw_sink,
# the last other output, is about to go.
pw-cli destroy "$(pw_id harness.app.sink)" > /dev/null
for _ in $(seq 50); do pwh_ok gone-app-sink-first nodes --prop node.name=harness.app.sink --expect-count 0 2> /dev/null && break; sleep 0.1; done
check "the application sink is gone first" pwh_ok gone-app-sink-first nodes --prop node.name=harness.app.sink --expect-count 0
sleep 0.5
WINDOW_START=$(stat -c %s "$CASE_OUT/metadata-monitor.log")
pw-cli destroy "$(pw_id ci_hw_sink)" > /dev/null
# A probe error fails here too (--expect-count 0 needs a successful dump).
other_sinks_gone() {
  pwh_ok gone-ci-hw-sink nodes --prop node.name=ci_hw_sink --expect-count 0 &&
    pwh_ok gone-app-sink nodes --prop node.name=harness.app.sink --expect-count 0
}
for _ in $(seq 50); do other_sinks_gone 2> /dev/null && break; sleep 0.1; done
check "the other sinks are gone" other_sinks_gone
sleep 1
pwh defaults > "$CASE_OUT/defaults-no-other-sink.json" || true # evidence: may name a Mixyard sink
check "graph readable while no other sink exists" pwh_ok no-other-sink.pw-dump dump
# The metadata must be read in this window (a failed read fails the case), and
# its configured defaults must be exactly those from the start.
check "default metadata readable while no other sink exists" \
  pwh_ok metadata-no-other-sink metadata --save "$CASE_OUT/default-metadata-no-other-sink.json"
check "configured defaults unchanged while no other sink exists" python3 -c '
import json, sys
configured = lambda path: sorted(e for e in json.load(open(path)) if e[1].startswith("default.configured."))
sys.exit(configured(sys.argv[1]) != configured(sys.argv[2]))' \
  "$CASE_OUT/default-metadata-before.json" "$CASE_OUT/default-metadata-no-other-sink.json"
note "fallback default sink: $(json_get sink.default < "$CASE_OUT/defaults-no-other-sink.json" 2> /dev/null || echo unknown)"
# Changes logged up to here happened while no other sink existed.
WINDOW_END=$(stat -c %s "$CASE_OUT/metadata-monitor.log")
fake_hw_sink_create
app_sink_create
wait_node ci_hw_sink > /dev/null || fail "ci_hw_sink did not come back"
wait_node harness.app.sink > /dev/null || fail "harness.app.sink did not come back"
for _ in $(seq 50); do hw_untouched sink-back > /dev/null 2>&1 && break; sleep 0.2; done
check "the real sink is the default again" hw_untouched sink-back
# The monitor may print the change a little after the graph shows it; give it
# time to log the restore. Its log is not required to show it (one 1.0.5 run
# logged the fallback but not the restore that the fresh reads above and below
# showed): the restore is asserted by those reads.
monitor_restored() {
  grep "key:'default.audio.sink'" "$CASE_OUT/metadata-monitor.log" | tail -1 | grep -q '"ci_hw_sink"'
}
for _ in $(seq 50); do monitor_restored && break; sleep 0.1; done
sleep 0.5
check "the metadata monitor ran until the real sink was back" kill -0 "$METADATA_MONITOR"
kill "$METADATA_MONITOR"; wait "$METADATA_MONITOR" 2> /dev/null || true
check "default metadata: no change while another output existed, at most a fallback to a live Mixyard sink while none did (writer not attributed), nothing configured or removed" \
  pwh_ok metadata-changes metadata-changes "$CASE_OUT/metadata-monitor.log" --baseline "$CASE_OUT/default-metadata-before.json" \
  --window-dump "$CASE_OUT/no-other-sink.pw-dump.json" --window-start "$WINDOW_START" --window-end "$WINDOW_END"
check "default metadata as before" pwh_ok metadata-sink-back metadata --expect "$CASE_OUT/default-metadata-before.json"
daemon_stop final
check "no Mixyard nodes or links after the second SIGTERM" pwh_ok no-owned-final assert-no-owned --wait 5
pwh node-names > "$CASE_OUT/final-nodes.txt" || fail "no final node list"
check "graph nodes back to the baseline" diff "$CASE_OUT/baseline-nodes.txt" "$CASE_OUT/final-nodes.txt"
