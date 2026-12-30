# Case 24, for run.sh: applications sent to a channel for good, and levels other programs cannot
# change. WirePlumber places the streams here, as on a desktop.
#
# Expects from run.sh and lib.sh: BIN, CASE_OUT, RATE, AMP, FAKE_APPS, cli, node_id, pw_id,
# wait_node, check, level_check, capture_level, record_start, record_stop, record_wait, pwh_ok, pwh,
# fail; from matrix.sh: db_gain, M_TOL, M_FLOOR.

APP_FREQ=700

mixyard_json() {
  "$BIN/mixyard" "$@" > "$CASE_OUT/mixyard.json" 2> "$CASE_OUT/mixyard.err" ||
    { echo "mixyard $*: $(cat "$CASE_OUT/mixyard.err")" >&2; return 1; }
}

# app_start BINARY NAME play|record: a program whose stream WirePlumber links. Sets APP_PID.
app_start() {
  [ -x "$FAKE_APPS/$1" ] || cp "$(command -v pw-cat)" "$FAKE_APPS/$1"
  if [ "$3" = play ]; then
    "$FAKE_APPS/$1" --playback -P "{ application.name=\"$2\" node.name=harness.$1 }" \
      "$CASE_OUT/tone-apps.wav" > "$CASE_OUT/app-$1.log" 2>&1 &
  else
    "$FAKE_APPS/$1" --record --rate "$RATE" --channels 2 --format f32 \
      -P "{ application.name=\"$2\" node.name=harness.$1 }" "$CASE_OUT/$1.wav" > "$CASE_OUT/app-$1.log" 2>&1 &
  fi
  APP_PID=$!
  wait_node "harness.$1" > /dev/null || fail "$2 did not appear"
}
app_stop() { kill -INT "$1"; wait "$1" 2> /dev/null || true; }

# app_linked FROM TO: within 5 s both channels of FROM go to TO and nowhere else.
app_linked() {
  local _
  for _ in $(seq 25); do
    pwh links --from "$1" --expect-count 2 > /dev/null &&
      pwh links --from "$1" --to "$2" --expect-count 2 > /dev/null && return 0
    sleep 0.2
  done
  pwh links --from "$1" >&2
  return 1
}

# set_level NODE LEVEL: as another program does it (a volume in PipeWire's cubic scale).
set_level() { wpctl set-volume "$(pw_id "$1")" "$2"; }
level_of() {
  status_json | python3 -c '
import json, sys
for d in json.load(sys.stdin)["audio"]["profile"]["devices"]["targets"]["virtual_devices"]:
    if d["description"]["name"] == sys.argv[1]:
        print(d["volume"], d["mute_state"])' "$1"
}
level_is() {
  local _
  for _ in $(seq 25); do
    [ "$(level_of "$1")" = "$2" ] && return 0
    sleep 0.1
  done
  echo "$1: $(level_of "$1"), not $2" >&2
  return 1
}

apps_cases() {
  note "== 24. applications go to their channel by themselves; other programs cannot change a level"
  local n player other recorder
  cli node create virtual-source Tunes
  cli node create virtual-target Taped
  for n in mixyard_tunes mixyard_taped; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
  cli mix add-send Tunes Taped 0
  pwh tone "$CASE_OUT/tone-apps.wav" --tone "$APP_FREQ=$AMP" --seconds 90 --rate "$RATE" > /dev/null

  app_start tunebox Tunebox play; player=$APP_PID
  app_start chatter Chatter play; other=$APP_PID
  check "an application nobody chose a channel for plays into the default device" app_linked harness.tunebox ci_hw_sink
  check "mixyard apps route moves it" mixyard_json apps route Tunebox Tunes
  check "its stream goes to the channel" app_linked harness.tunebox mixyard_tunes
  check "another application stays where it was" app_linked harness.chatter ci_hw_sink
  app_stop "$player"
  app_start tunebox Tunebox play; player=$APP_PID
  check "it goes there again the next time it runs" app_linked harness.tunebox mixyard_tunes

  # A recorder that never picked a device gets the recording mix.
  app_start tapedeck Tapedeck record; recorder=$APP_PID
  check "a recorder starts on the default microphone" app_linked ci_hw_source harness.tapedeck
  check "mixyard apps route gives it the mix" mixyard_json apps route tapedeck Taped
  check "the recorder records the mix" app_linked mixyard_taped harness.tapedeck
  app_stop "$recorder"
  app_start tapedeck Tapedeck record; recorder=$APP_PID
  check "and the next recording too, from its start" app_linked mixyard_taped harness.tapedeck
  sleep 3
  app_stop "$recorder"
  level_check "the recording holds what plays into the channel" \
    pwh_ok apps-recording levels --captured "$CASE_OUT/tapedeck.wav" --skip 1 --no-blocks --rel-tol "$M_TOL" \
    --floor "$M_FLOOR" --expect "$APP_FREQ=$AMP"

  # Taking it back, while the application runs and while it does not.
  check "mixyard apps release while it runs" mixyard_json apps release Tunebox
  check "it plays into the default device again" app_linked harness.tunebox ci_hw_sink
  check "mixyard apps release while it does not run" mixyard_json apps release Tapedeck
  app_start tapedeck Tapedeck record; recorder=$APP_PID
  check "the recorder is back on the default microphone" app_linked ci_hw_source harness.tapedeck
  app_stop "$recorder"
  check "a channel that does not exist is refused by name" \
    sh -c '! "$1" apps route Tunebox Nowhere 2> "$2" && grep -q Tunes "$2"' - "$BIN/mixyard" "$CASE_OUT/apps-nowhere.err"

  # The level of an output that programs record from.
  cli node edit Taped set-volume 80
  sleep 1
  for n in 0.2 1.0 0.35; do set_level mixyard_taped "$n"; sleep 0.3; done
  check "a level set by another program goes back to the user's" level_is Taped "80 Unmuted"
  mixyard_json status
  check "mixyard status says so" grep -q '"level-kept"' "$CASE_OUT/mixyard.json"
  wpctl set-mute "$(pw_id mixyard_taped)" 1
  check "muting it from outside still works, as a microphone key does" level_is Taped "80 Muted"
  wpctl set-mute "$(pw_id mixyard_taped)" 0
  check "and unmuting" level_is Taped "80 Unmuted"
  check "keep-level off" mixyard_json keep-level Taped off
  set_level mixyard_taped 0.5
  check "lets the program's level stand" level_is Taped "50 Unmuted"
  check "keep-level on" mixyard_json keep-level Taped on
  # Mixyard's own changes, as fast as a dragged fader, are not taken for another program's.
  for n in $(seq 0 5 100); do cli node edit Taped set-volume "$n"; done
  sleep 1
  check "the last of many quick changes stands" level_is Taped "100 Unmuted"
  mixyard_json status
  check "and none counts as another program's" sh -c '! grep -q "\"level-kept\"" "$1"' - "$CASE_OUT/mixyard.json"

  app_stop "$player"; app_stop "$other"
  cli node edit Taped remove
  cli node edit Tunes remove
}
