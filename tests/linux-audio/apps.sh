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

# app_start BINARY NAME play|record [PROPERTY]: a program whose stream WirePlumber links. Sets APP_PID.
app_start() {
  [ -x "$FAKE_APPS/$1" ] || cp "$(command -v pw-cat)" "$FAKE_APPS/$1"
  if [ "$3" = play ]; then
    "$FAKE_APPS/$1" --playback -P "{ application.name=\"$2\" node.name=harness.$1 }" \
      "$CASE_OUT/tone-apps.wav" > "$CASE_OUT/app-$1.log" 2>&1 &
  else
    "$FAKE_APPS/$1" --record --rate "$RATE" --channels 2 --format f32 \
      -P "{ application.name=\"$2\" node.name=harness.$1 ${4:-} }" "$CASE_OUT/$1.wav" > "$CASE_OUT/app-$1.log" 2>&1 &
  fi
  APP_PID=$!
  wait_node "harness.$1" > /dev/null || fail "$2 did not appear"
}
app_stop() { kill -INT "$1"; wait "$1" 2> /dev/null || true; }

# app_route APPLICATION CHANNEL: once Mixyard lists it, a moment after its start.
app_route() {
  local _
  for _ in $(seq 25); do
    mixyard_json apps route "$@" 2> /dev/null && return 0
    sleep 0.2
  done
  mixyard_json apps route "$@"
}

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

# move_stream STREAM DEVICE: as a system mixer moves it, by the device's serial.
move_stream() {
  local serial
  serial=$(pw-dump | python3 -c '
import json, sys
for o in json.load(sys.stdin):
    props = (o.get("info") or {}).get("props") or {}
    if props.get("node.name") == sys.argv[1]: print(props["object.serial"])' "$2")
  pw-metadata "$(pw_id "$1")" target.object "$serial" Spa:Id > /dev/null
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

# studio_stays WHEN: Mixyard says that the recorder Studio, which forbids to be moved, does not get
# its mix.
studio_stays() {
  mixyard_json apps
  check "$1 mixyard apps does not claim the mix for it" python3 -c '
import json, sys
apps = json.load(open(sys.argv[1]))["applications"]
app = next(a for a in apps if a["application"] == "Studio")
sys.exit(app["streams"] != [{"channel": None}] or not app["refusesToMove"])' "$CASE_OUT/mixyard.json"
  mixyard_json status
  check "$1 mixyard status says so" grep -q '"application-not-moved"' "$CASE_OUT/mixyard.json"
}

apps_cases() {
  note "== 24. applications go to their channel by themselves; other programs cannot change a level"
  local n player other recorder
  cli node create virtual-source Tunes
  cli node create virtual-target Taped
  for n in mixyard_tunes mixyard_taped; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
  cli mix add-send Tunes Taped 0
  pwh tone "$CASE_OUT/tone-apps.wav" --tone "$APP_FREQ=$AMP" --seconds 300 --rate "$RATE" > /dev/null

  app_start tunebox Tunebox play; player=$APP_PID
  app_start chatter Chatter play; other=$APP_PID
  check "an application nobody chose a channel for plays into the default device" app_linked harness.tunebox ci_hw_sink
  check "mixyard apps route moves it" app_route Tunebox Tunes
  check "its stream goes to the channel" app_linked harness.tunebox mixyard_tunes
  check "another application stays where it was" app_linked harness.chatter ci_hw_sink
  # Both play with the role "Music", under which WirePlumber keeps one target for all of them.
  app_stop "$other"
  app_start chatter Chatter play; other=$APP_PID
  sleep 1
  check "and also the next time it runs" app_linked harness.chatter ci_hw_sink
  app_stop "$player"
  app_start tunebox Tunebox play; player=$APP_PID
  check "it goes there again the next time it runs" app_linked harness.tunebox mixyard_tunes
  sleep 1 # what moves a stream in its first second is WirePlumber, not a person
  move_stream harness.tunebox ci_hw_sink
  check "a stream moved by hand goes there" app_linked harness.tunebox ci_hw_sink
  cli node edit Tunes rename Melodies
  wait_node mixyard_melodies > /dev/null || fail "the renamed channel did not appear"
  sleep 1
  check "and stays there when its channel is renamed" app_linked harness.tunebox ci_hw_sink
  app_stop "$player"
  app_start tunebox Tunebox play; player=$APP_PID
  check "its next stream goes to the renamed channel" app_linked harness.tunebox mixyard_melodies
  cli node edit Melodies rename Tunes
  check "and follows it when it gets another name" app_linked harness.tunebox mixyard_tunes

  # A recorder that never picked a device gets the recording mix.
  app_start tapedeck Tapedeck record; recorder=$APP_PID
  check "a recorder starts on the default microphone" app_linked ci_hw_source harness.tapedeck
  check "mixyard apps route gives it the mix" app_route tapedeck Taped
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

  # A channel that is removed takes its applications' choice with it.
  app_route Tunebox Tunes || fail "the second route was refused"
  check "routed again" app_linked harness.tunebox mixyard_tunes
  cli node edit Tunes remove
  check "without its channel it plays into the default device" app_linked harness.tunebox ci_hw_sink
  cli node create virtual-source Tunes
  wait_node mixyard_tunes > /dev/null || fail "Tunes did not come back"
  app_stop "$player"
  app_start tunebox Tunebox play; player=$APP_PID
  sleep 1
  check "a new channel of the same name does not get it" app_linked harness.tunebox ci_hw_sink
  check "mixyard apps release while it does not run" mixyard_json apps release Tapedeck
  app_start tapedeck Tapedeck record; recorder=$APP_PID
  sleep 1
  check "the recorder is back on the default microphone" app_linked ci_hw_source harness.tapedeck
  app_stop "$recorder"
  # A recorder that forbids to be moved: Mixyard must not say that it records the mix.
  app_start studio Studio record "node.dont-move=True"; recorder=$APP_PID
  app_route Studio Taped || fail "the route of Studio was refused"
  sleep 1
  check "a recorder that forbids to be moved stays on its microphone" app_linked ci_hw_source harness.studio
  studio_stays "and"
  daemon_stop apps-studio
  daemon_start apps
  sleep 1
  check "after a restart too it stays there" app_linked ci_hw_source harness.studio
  studio_stays "after a restart too"
  app_stop "$recorder"
  mixyard_json apps release Studio
  check "a channel that does not exist is refused by name" \
    sh -c '! "$1" apps route Tunebox Nowhere 2> "$2" && grep -q Tunes "$2"' - "$BIN/mixyard" "$CASE_OUT/apps-nowhere.err"

  # A player the user had sent to other speakers with a system mixer: WirePlumber remembers that
  # for everything with its role. A route goes before it, and does not make it forget.
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_other_sink
    media.class=Audio/Sink priority.session=1 audio.position=[FL FR] object.linger=true }" > /dev/null
  wait_node ci_other_sink > /dev/null || fail "ci_other_sink did not appear"
  move_stream harness.chatter ci_other_sink
  check "a player is moved to other speakers by hand" app_linked harness.chatter ci_other_sink
  app_route Tunebox Tunes || fail "the third route was refused"
  app_stop "$player"
  for n in 1 2 3 4 5; do
    app_start tunebox Tunebox play; player=$APP_PID
    sleep 0.7
    check "start $n: the routed player goes to its channel, not to those speakers" \
      app_linked harness.tunebox mixyard_tunes
    app_stop "$other"
    app_start chatter Chatter play; other=$APP_PID
    sleep 0.7
    check "start $n: the other one still goes to those speakers" app_linked harness.chatter ci_other_sink
    [ "$n" = 5 ] || app_stop "$player"
  done

  # The daemon starts again while they play.
  daemon_stop apps-restart
  daemon_start apps
  check "after a restart the player goes to its channel again" app_linked harness.tunebox mixyard_tunes
  cli node edit Tunes rename Melodies
  check "and follows its new name" app_linked harness.tunebox mixyard_melodies
  mixyard_json apps
  check "mixyard apps shows it there" python3 -c '
import json, sys
apps = json.load(open(sys.argv[1]))["applications"]
sys.exit([a["streams"] for a in apps if a["application"] == "Tunebox"] != [[{"channel": "Melodies"}]])' \
    "$CASE_OUT/mixyard.json"
  check "a name PipeWire cannot tell from it is refused" \
    sh -c '! "$1" node create virtual-source melodies > "$2" 2>&1' - "$BIN/mixyard-client" "$CASE_OUT/apps-name.err"
  mixyard_json apps release Tunebox
  # Before 0.5.15 WirePlumber remembers the speakers for all music players, since then for each.
  local own=ci_other_sink
  case "$(wireplumber --version 2>&1)" in *"libwireplumber 0.5."1[5-9]* | *"libwireplumber 0.5."[2-9][0-9]*) own=ci_hw_sink ;; esac
  check "released, it goes where the desktop sends it ($own)" app_linked harness.tunebox "$own"

  # The user takes the speakers back in the desktop: nothing brings them again.
  pw-metadata -d "$(pw_id harness.chatter)" target.object > /dev/null
  pw-metadata -d "$(pw_id harness.chatter)" target.node > /dev/null
  check "the other player is back on the default device" app_linked harness.chatter ci_hw_sink
  # Tunebox still runs and carries the speakers from its release.
  sleep 0.5
  daemon_stop apps-released
  daemon_start apps
  app_route Tunebox Melodies || fail "the fourth route was refused"
  check "a player from before the restart can be routed" app_linked harness.tunebox mixyard_melodies
  app_stop "$other"
  app_start chatter Chatter play; other=$APP_PID
  sleep 1
  check "and starts there after another one was routed" app_linked harness.chatter ci_hw_sink
  # The routed player still runs, and the daemon that starts finds only what that one carries.
  move_stream harness.chatter ci_other_sink
  sleep 0.5
  pw-metadata -d "$(pw_id harness.chatter)" target.object > /dev/null
  sleep 0.5
  daemon_stop apps-reset
  daemon_start apps
  app_route Tunebox Melodies || fail "the fifth route was refused"
  app_stop "$other"
  app_start chatter Chatter play; other=$APP_PID
  sleep 1
  check "nor does a restart bring the speakers again" app_linked harness.chatter ci_hw_sink

  # WirePlumber starts again, as after an update. (0.4 links nothing at all after that, also
  # without Mixyard.)
  check "routed again before WirePlumber restarts" app_linked harness.tunebox mixyard_melodies
  if ! wireplumber --version 2>&1 | grep -q "libwireplumber 0\.4"; then
    kill "$MIXYARD_WIREPLUMBER_PID"; wait "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
    sleep 1
    wireplumber_start
    sleep 2
    check "after WirePlumber restarted the route still holds" app_linked harness.tunebox mixyard_melodies
    check "and the other player is on the default device" app_linked harness.chatter ci_hw_sink
  fi
  mixyard_json apps release Tunebox
  check "the route is taken back" app_linked harness.tunebox ci_hw_sink
  cli node edit Melodies rename Tunes

  # The level of an output that programs record from.
  cli node edit Taped set-volume 80
  sleep 1
  for n in 0.2 1.0 1.5 0.35; do
    set_level mixyard_taped "$n"
    sleep 0.3
    # 80 % is 0.8³ in PipeWire's own scale
    check "a level of $n set by another program goes back to the user's" \
      pwh_ok "kept-$n" controls mixyard_taped --expect-volume 0.512
  done
  pw-cli set-param "$(pw_id mixyard_taped)" Props '{ channelVolumes: [ 0.0, 0.512 ] }' > /dev/null
  sleep 0.3
  check "so does one side alone" pwh_ok kept-side controls mixyard_taped --expect-volume 0.512
  check "and the user's level is unchanged" level_is Taped "80 Unmuted"
  mixyard_json status
  check "mixyard status says so" grep -q '"level-kept"' "$CASE_OUT/mixyard.json"
  wpctl set-mute "$(pw_id mixyard_taped)" 1
  check "muting it from outside still works, as a microphone key does" level_is Taped "80 Muted"
  wpctl set-mute "$(pw_id mixyard_taped)" 0
  check "and unmuting" level_is Taped "80 Unmuted"
  check "keep-level off" mixyard_json keep-level Taped off
  set_level mixyard_taped 0.5
  check "lets the program's level stand" level_is Taped "50 Unmuted"
  check "in PipeWire too" pwh_ok allowed controls mixyard_taped --expect-volume 0.125
  set_level mixyard_taped 1.5
  sleep 0.5
  check "keep-level on" mixyard_json keep-level Taped on
  sleep 0.5
  check "ends a boost from before" pwh_ok no-old-boost controls mixyard_taped --expect-volume 1.0
  # Mixyard's own changes, as fast as a dragged fader, are not taken for another program's.
  for n in $(seq 0 5 100); do cli node edit Taped set-volume "$n"; done
  sleep 1
  check "the last of many quick changes stands" level_is Taped "100 Unmuted"
  mixyard_json status
  check "and none counts as another program's" sh -c '! grep -q "\"level-kept\"" "$1"' - "$CASE_OUT/mixyard.json"
  cli node edit Taped set-volume 60
  set_level mixyard_taped 0.3
  sleep 1
  check "another program right after the user is held back" pwh_ok kept-soon controls mixyard_taped --expect-volume 0.216
  set_level mixyard_taped 1.5
  sleep 0.5
  mixyard_json status
  check "and counted" grep -q '"level-kept"' "$CASE_OUT/mixyard.json"
  cli node edit Taped set-volume 100
  sleep 0.5
  set_level mixyard_taped 1.5
  sleep 0.5
  check "a boost over full level is taken back" pwh_ok kept-boost controls mixyard_taped --expect-volume 1.0

  app_stop "$player"; app_stop "$other"
  cli node edit Taped remove
  cli node edit Tunes remove
}
