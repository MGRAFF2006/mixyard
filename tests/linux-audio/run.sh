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
TONE_SECONDS=$((SECONDS_PER_CAPTURE + 4))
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

daemon_start() {
  "$BIN/mixyard-daemon" --background > "$CASE_OUT/daemon-$1.log" 2>&1 &
  DAEMON_PID=$!
  local _
  for _ in $(seq 150); do
    curl -sf -o /dev/null "$API/api/get-devices" && break
    kill -0 "$DAEMON_PID" 2> /dev/null || fail "daemon exited during start: $(tail -5 "$CASE_OUT/daemon-$1.log")"
    sleep 0.2
  done
  curl -sf -o /dev/null "$API/api/get-devices" || fail "daemon API did not come up"
  for node in mixyard_system mixyard_browser mixyard_chat_mic; do
    pwh wait-node "$node" > /dev/null || fail "$node did not appear"
  done
  sleep 1 # let the daemon finish linking its filters
}

# daemon_stop: SIGTERM, then the graph must be free of Mixyard objects.
daemon_stop() {
  kill -TERM "$DAEMON_PID"
  local _
  for _ in $(seq 100); do kill -0 "$DAEMON_PID" 2> /dev/null || break; sleep 0.1; done
  kill -0 "$DAEMON_PID" 2> /dev/null && fail "daemon still running 10 s after SIGTERM"
  wait "$DAEMON_PID" || true
  DAEMON_PID=""
}

hw_untouched() {
  pwh_ok defaults-$1 defaults --expect-sink ci_hw_sink --expect-source ci_hw_source &&
    pwh_ok links-into-hw-sink-$1 links --to ci_hw_sink --expect-count 0 &&
    pwh_ok links-from-hw-source-$1 links --from ci_hw_source --expect-count 0
}

session_start "$CASE_OUT" || fail "PipeWire session did not start"
fake_hw_start || fail "fake hardware did not start"
pwh versions | tee "$CASE_OUT/versions.json"
pw-dump | python3 -c 'import json,sys; print("\n".join(sorted(str((o.get("info") or {}).get("props",{}).get("node.name")) for o in json.load(sys.stdin) if o.get("type")=="PipeWire:Interface:Node")))' > "$CASE_OUT/baseline-nodes.txt"

pwh tone "$CASE_OUT/low.wav" --tone "$LOW=$AMP" --seconds 60 > /dev/null
pwh tone "$CASE_OUT/high.wav" --tone "$HIGH=$AMP" --seconds 60 > /dev/null

# ------------------------------------------------------------------------------
note "== 1. first start: Mixyard identity, no real devices, defaults untouched"
daemon_start first
pw-dump > "$CASE_OUT/first-start.pw-dump.json"
check "no node is named or described as Pipeweaver" \
  bash -c "! grep -qi pipeweaver '$CASE_OUT/first-start.pw-dump.json'"
check "virtual devices are described as Mixyard" \
  pwh_ok system-node nodes --prop node.name=mixyard_system --prop "node.description=Mixyard System" --expect-count 1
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
check "loopback request without Origin is served" test "$(http_code -X POST -H 'Content-Type: application/json' --data '"Ping"' "$API/api/command")" = 200
check "DNS-rebinding Host is rejected" test "$(http_code -H 'Host: rebind.example:6498' "$API/api/get-devices")" = 403
check "cross-origin command is rejected" \
  test "$(http_code -X POST -H 'Origin: http://evil.example' -H 'Content-Type: application/json' --data '"Ping"' "$API/api/command")" = 403
ws_code() {
  http_code -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' \
    -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' -H "Origin: $1" "$API$2"
}
for path in /api/websocket /api/websocket/meter; do
  check "cross-origin WebSocket upgrade on $path is rejected" test "$(ws_code http://evil.example "$path")" = 403
  check "same-origin WebSocket upgrade on $path is accepted" test "$(ws_code "$API" "$path")" = 101
done

# ------------------------------------------------------------------------------
note "== 3. known signals at the expected gain, and mix-minus"
cli node create virtual-source Music
cli node create virtual-source Call
cli node create virtual-target Stream
cli node create virtual-target CallSend
for n in mixyard_music mixyard_call mixyard_stream mixyard_callsend; do pwh wait-node "$n" > /dev/null || fail "$n did not appear"; done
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
record_start mixyard_stream "$CASE_OUT/stream.wav" --monitor
STREAM_REC=$REC_PID STREAM_WAV=$REC_WAV
record_start mixyard_callsend "$CASE_OUT/callsend.wav" --monitor
REC_PID_2=$REC_PID REC_WAV_2=$REC_WAV
REC_PID=$STREAM_REC REC_WAV=$STREAM_WAV
record_stop "$CAPTURE_FRAMES"
REC_PID=$REC_PID_2 REC_WAV=$REC_WAV_2
record_stop "$CAPTURE_FRAMES"
check "Stream carries Music at volume 80 and Call at 100" \
  pwh_ok levels-stream levels --captured "$CASE_OUT/stream.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=$(gain 100)" --min-seconds "$SECONDS_PER_CAPTURE"
check "CallSend carries Music and not Call (mix-minus)" \
  pwh_ok levels-callsend levels --captured "$CASE_OUT/callsend.wav" --expect "$LOW=$(gain 80)" --expect "$HIGH=0" --min-seconds "$SECONDS_PER_CAPTURE"
expect_fail "levels detects a wrong gain" \
  pwh_quiet negative-wrong-gain levels --captured "$CASE_OUT/stream.wav" --expect "$LOW=$(gain 81)"
expect_fail "levels detects a tone that should be absent" \
  pwh_quiet negative-absent-tone levels --captured "$CASE_OUT/stream.wav" --expect "$HIGH=0"
kill "$CALL_PLAY"; wait "$CALL_PLAY" 2> /dev/null || true

# ------------------------------------------------------------------------------
note "== 4. live gain change and mute (exact zeros)"
cli node edit Music set-volume 50 a
sleep 0.3
record_frames mixyard_stream "$CASE_OUT/stream-50.wav" "$CAPTURE_FRAMES" --monitor
check "volume change to 50 takes effect" \
  pwh_ok levels-stream-50 levels --captured "$CASE_OUT/stream-50.wav" --expect "$LOW=$(gain 50)" --min-seconds "$SECONDS_PER_CAPTURE"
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
record_frames mixyard_stream "$CASE_OUT/stream-unmuted.wav" "$CAPTURE_FRAMES" --monitor
check "unmute restores the level" \
  pwh_ok levels-stream-unmuted levels --captured "$CASE_OUT/stream-unmuted.wav" --expect "$LOW=$(gain 50)" --min-seconds "$SECONDS_PER_CAPTURE"
expect_fail "silence detects sound" pwh_quiet negative-silence silence --captured "$CASE_OUT/stream-unmuted.wav"

# ------------------------------------------------------------------------------
note "== 5. real devices only on explicit attach; defaults never written"
check "defaults unchanged and nothing linked to the fake hardware" hw_untouched before-attach
cli node create physical-target Speakers
cli node edit Speakers attach-physical-node "$(pw_id ci_hw_sink)"
cli route set Music Speakers true
sleep 0.5
hw_sink_linked() { ! pwh links --to ci_hw_sink --expect-count 0 > /dev/null; }
check "explicit attach links Speakers into ci_hw_sink" hw_sink_linked
record_frames ci_hw_sink "$CASE_OUT/hw-sink.wav" "$CAPTURE_FRAMES" --monitor
check "attached ci_hw_sink plays Music at volume 50" \
  pwh_ok levels-hw-sink levels --captured "$CASE_OUT/hw-sink.wav" --expect "$LOW=$(gain 50)" --min-seconds "$SECONDS_PER_CAPTURE"
MUSIC_ID=$(node_id Music)
curl -s -X POST -H 'Content-Type: application/json' \
  --data "{\"Pipewire\":{\"SetDefaultOutput\":\"$MUSIC_ID\"}}" "$API/api/command" > "$CASE_OUT/set-default-output.json"
check "setting the default output is refused" grep -q '"Err"' "$CASE_OUT/set-default-output.json"
sleep 0.5
check "default sink and source unchanged" pwh_ok defaults-after-set-default defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
kill "$MUSIC_PLAY"; wait "$MUSIC_PLAY" 2> /dev/null || true

# ------------------------------------------------------------------------------
note "== 6. SIGTERM teardown; restart does not re-attach real devices"
daemon_stop
check "no Mixyard nodes or links after SIGTERM" pwh_ok no-owned-after-stop assert-no-owned --wait 5
check "fake hardware unlinked after stop" hw_untouched after-stop
daemon_start restart
for n in mixyard_music mixyard_stream; do pwh wait-node "$n" > /dev/null || fail "$n not restored"; done
status_json > "$CASE_OUT/restart.status.json"
check "Speakers kept in the profile without its attachment" python3 -c '
import json, sys
t = json.load(open(sys.argv[1]))["audio"]["profile"]["devices"]["targets"]["physical_devices"]
sys.exit(not (len(t) == 1 and t[0]["description"]["name"] == "Speakers" and t[0]["attached_devices"] == []))' "$CASE_OUT/restart.status.json"
sleep 1
check "restart leaves the fake hardware unlinked and defaults unchanged" hw_untouched after-restart
daemon_stop
check "no Mixyard nodes or links after the second SIGTERM" pwh_ok no-owned-final assert-no-owned --wait 5
pw-dump | python3 -c 'import json,sys; print("\n".join(sorted(str((o.get("info") or {}).get("props",{}).get("node.name")) for o in json.load(sys.stdin) if o.get("type")=="PipeWire:Interface:Node")))' > "$CASE_OUT/final-nodes.txt"
check "graph nodes back to the baseline" diff "$CASE_OUT/baseline-nodes.txt" "$CASE_OUT/final-nodes.txt"
