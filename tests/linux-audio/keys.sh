# Case 25, for run.sh: the play and skip buttons of a device act on the players heard there.
#
# There is no headset here and no uinput, so a daemon built with `fault-injection` finds its input
# devices in INPUT_DIR (daemon/src/media/buttons.rs): the files sysfs would have, a pipe that gives
# the key events, and a lock on it in place of the grab.
#
# Expects from run.sh, lib.sh and apps.sh: BIN, CASE_OUT, RATE, AMP, FAKE_APPS, INPUT_DIR, DAEMON_PID,
# cli, pw_id, wait_node, check, pwh, fail, note, mixyard_json, app_route, app_linked, daemon_stop,
# daemon_start.

KEY_NEXT=163 KEY_PLAYPAUSE=164 KEY_PLAY=200 KEY_PAUSE=201 KEY_VOLUMEUP=115

# headset NODE NAME ADDRESS: a sink with the properties PipeWire gives a Bluetooth device.
headset() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1
    node.description=\"$2\" media.class=Audio/Sink priority.session=1 audio.position=[FL FR]
    device.alias=\"$2\" api.bluez5.address=\"$3\" object.linger=true }" > /dev/null
  wait_node "$1" > /dev/null || fail "$1 did not appear"
}

# buttons NUMBER NAME: the input device BlueZ makes for the headset NAME.
buttons() {
  local at=$INPUT_DIR/sys/devices/virtual/input/input$1
  mkdir -p "$at/event$1" "$at/id" "$at/capabilities" "$INPUT_DIR/sys/class/input" "$INPUT_DIR/dev/input"
  ln -s .. "$at/event$1/device"
  echo "$2 (AVRCP)" > "$at/name"
  echo 0c:9a:3c:11:22:33 > "$at/phys"
  : > "$at/uniq"
  echo 0005 > "$at/id/bustype"
  echo 100003 > "$at/capabilities/ev"
  echo "300 6800000000 e000000000000 10000ffc" > "$at/capabilities/key"
  ln -s "../../devices/virtual/input/input$1/event$1" "$INPUT_DIR/sys/class/input/event$1"
  mkfifo "$INPUT_DIR/dev/input/event$1"
}
buttons_gone() {
  rm -r "$INPUT_DIR/sys/class/input/event$1" "$INPUT_DIR/sys/devices/virtual/input/input$1" "$INPUT_DIR/dev/input/event$1"
}

# press NUMBER KEY: down and up, as the kernel reports them.
press() {
  timeout 5 python3 -c '
import struct, sys
key = int(sys.argv[2])
events = [(1, key, 1), (0, 0, 0), (1, key, 0), (0, 0, 0)]
with open(sys.argv[1], "wb", 0) as pipe:
    pipe.write(b"".join(struct.pack("llHHi", 0, 0, *e) for e in events))' \
    "$INPUT_DIR/dev/input/event$1" "$2" || fail "nobody reads the buttons $1"
}

# held NUMBER: the daemon has these buttons for itself.
held() {
  grep -qE "FLOCK +ADVISORY +WRITE +$DAEMON_PID [^ ]*:$(stat -c %i "$INPUT_DIR/dev/input/event$1") " /proc/locks
}
opened() { find "/proc/$DAEMON_PID/fd" -lname "$INPUT_DIR/*" 2> /dev/null | grep -q .; }
within() { # within SECONDS CMD...
  local _ limit=$(($1 * 10))
  shift
  for _ in $(seq "$limit"); do
    "$@" && return 0
    sleep 0.1
  done
  return 1
}
free() { ! held "$1"; }

# media_player NAME: plays, and is sent to the channel NAME. Its process starts another that plays.
media_player() {
  cp -n "$(command -v pw-cat)" "$FAKE_APPS/$1"
  : > "$CASE_OUT/player-$1.log"
  python3 "$MIXYARD_HARNESS/player.py" "org.mpris.MediaPlayer2.$1" "$1" "$CASE_OUT/player-$1.log" \
    "$FAKE_APPS/$1" --playback -P "{ application.name=\"$1\" node.name=harness.$1 }" "$CASE_OUT/tone-apps.wav" \
    > "$CASE_OUT/player-$1.out" 2>&1 &
  PLAYER_PIDS+=($!)
  wait_node "harness.$1" > /dev/null || fail "the player $1 did not appear"
}
by_hand() { python3 "$MIXYARD_HARNESS/player.py" --ask "org.mpris.MediaPlayer2.$1" "$2" || fail "$1 did not take $2"; }
# asked PLAYER REQUEST...: all it was asked since the last look.
asked() {
  local name=$1
  shift
  [ "$(tr '\n' ' ' < "$CASE_OUT/player-$name.log")" = "${*:+$* }" ]
}
# after_press NUMBER KEY DESCRIPTION PLAYER=REQUEST...: a press, and what each player is asked for it.
# Players not named are asked nothing.
after_press() {
  local number=$1 key=$2 what=$3 name pair
  shift 3
  for name in "${PLAYERS[@]}"; do : > "$CASE_OUT/player-$name.log"; done
  press "$number" "$key"
  for pair in "$@"; do
    check "$what: ${pair/=/ is asked to }" within 5 asked "${pair%%=*}" "${pair#*=}"
  done
  sleep 0.7
  for name in "${PLAYERS[@]}"; do
    case " $* " in *" $name="*) continue ;; esac
    check "$what: $name is asked nothing" asked "$name"
  done
  for pair in "$@"; do
    check "$what: ${pair%%=*} is asked once" asked "${pair%%=*}" "${pair#*=}"
  done
}

# keys_status OUTPUT PYTHON: an expression about the output's entry `k` in `mixyard status`.
keys_status() {
  mixyard_json status || return 1
  python3 -c '
import json, sys
k = next((k for k in json.load(open(sys.argv[1]))["mediaKeys"] if k["output"] == sys.argv[2]), None)
sys.exit(not eval(sys.argv[3]))' "$CASE_OUT/mixyard.json" "$1" "$2"
}
playing() { # playing OUTPUT NAME...: exactly these play among those its buttons act on
  local output=$1
  shift
  keys_status "$output" "sorted(p['name'] for p in k['players'] if p['playing']) == sorted('$*'.split())"
}

keys_cases() {
  note "== 25. the play and skip buttons of a device act on the players heard there"
  local name
  PLAYERS=(music radio film old playerctld)
  PLAYER_PIDS=()
  headset ci_left "Left Phones" 80:C3:BA:00:00:01
  headset ci_right "Right Phones" 80:C3:BA:00:00:02
  buttons 5 "Left Phones"
  buttons 6 "Right Phones"
  # Something has the pipes open for writing, or a reader would see their end.
  exec 7<> "$INPUT_DIR/dev/input/event5" 8<> "$INPUT_DIR/dev/input/event6"
  pwh tone "$CASE_OUT/tone-apps.wav" --tone "$APP_FREQ=$AMP" --seconds 300 --rate "$RATE" > /dev/null
  for name in Left Right; do
    cli node create physical-target "$name"
    cli node create virtual-source "For $name"
    cli mix add-send "For $name" "$name" 0
    cli node edit "$name" attach-physical-node "$(pw_id "ci_${name,,}")"
    mixyard_json arm "ci_${name,,}" || fail "ci_${name,,} was not armed"
  done
  for name in music radio film old; do media_player "$name"; done
  for name in music radio old; do app_route "$name" "For Left" || fail "$name was not routed"; done
  app_route film "For Right" || fail "film was not routed"
  # It says it plays, as playerctld repeats what others say.
  : > "$CASE_OUT/player-playerctld.log"
  python3 "$MIXYARD_HARNESS/player.py" org.mpris.MediaPlayer2.playerctld playerctld \
    "$CASE_OUT/player-playerctld.log" sleep 1000 > "$CASE_OUT/player-playerctld.out" 2>&1 &
  PLAYER_PIDS+=($!)
  check "music plays into its channel" app_linked harness.music mixyard_for_left

  check "while it is off everywhere the daemon opens no input device" sh -c '! "$@"' - test -n "$(opened && echo open)"
  check "and has no buttons" free 5
  mixyard_json media-keys Left heard || fail "media-keys Left heard was refused"
  check "switched on, it takes the buttons of that headset" within 3 held 5
  check "and not those of the other" free 6
  check "mixyard status lists the players heard there" within 5 playing Left music radio old
  by_hand old Pause
  check "one is paused by hand" within 5 playing Left music radio

  after_press 5 $KEY_PLAYPAUSE "play/pause on the left" music=Pause radio=Pause
  check "nothing plays there now" within 5 playing Left
  after_press 5 $KEY_PLAYPAUSE "a second press" music=Play radio=Play
  check "the same two play again" within 5 playing Left music radio
  after_press 5 $KEY_PAUSE "pause, as when it is taken off" music=Pause radio=Pause
  after_press 5 $KEY_PAUSE "pause once more"
  after_press 5 $KEY_PLAY "play" music=Play radio=Play
  check "both play once more" within 5 playing Left music radio
  by_hand radio Pause
  within 5 playing Left music || fail "radio did not pause"
  after_press 5 $KEY_NEXT "next" music=Next

  mixyard_json media-keys Right heard || fail "media-keys Right heard was refused"
  check "the other headset's buttons are taken too" within 3 held 6
  check "with its own player" within 5 playing Right film
  after_press 6 $KEY_PLAYPAUSE "play/pause on the right" film=Pause
  after_press 6 $KEY_PLAYPAUSE "and again" film=Play
  by_hand radio Play
  within 5 playing Left music radio || fail "radio did not play again"
  mixyard_json media-keys Left primary music || fail "media-keys Left primary music was refused"
  check "with a primary application only that one is listed" within 5 playing Left music
  after_press 5 $KEY_PLAYPAUSE "play/pause with a primary application" music=Pause
  after_press 5 $KEY_PLAYPAUSE "again with a primary application" music=Play
  mixyard_json media-keys Left primary nobody/Nobody || fail "a primary that does not run was refused"
  after_press 5 $KEY_PLAYPAUSE "with a primary application that does not run"
  check "mixyard status says that there is no player" keys_status Left "k['missing'] == ['no-player']"
  mixyard_json media-keys Left heard

  # A send that is muted: the player is not heard there any more.
  cli mix set-send-mute "For Left" Left true
  after_press 5 $KEY_PLAYPAUSE "with its send muted"
  cli mix set-send-mute "For Left" Left false

  # Keys Mixyard does not handle must reach the desktop.
  press 5 $KEY_VOLUMEUP
  check "after a volume key the desktop gets the buttons back" within 3 free 5
  check "mixyard status says why" within 3 keys_status Left "k['buttons'][0]['state'] == 'other-keys'"
  buttons_gone 5
  buttons 7 "Left Phones"
  exec 7<> "$INPUT_DIR/dev/input/event7"
  check "the headset connected again, its new buttons are taken" within 3 held 7
  after_press 7 $KEY_PLAYPAUSE "play/pause after that" music=Pause radio=Pause

  # Given back at once: detached, unplugged, switched off, stopped.
  cli node edit Left remove-physical-node 0
  check "detached, its buttons are given back" within 2 free 7
  cli node edit Left attach-physical-node "$(pw_id ci_left)"
  check "attached again, they are taken" within 3 held 7
  pw-cli destroy "$(pw_id ci_left)" > /dev/null
  check "without the sound device they are given back" within 3 free 7
  headset ci_left "Left Phones" 80:C3:BA:00:00:01
  check "and taken when it is back" within 5 held 7
  check "the other headset kept its own all the time" held 6
  mixyard_json media-keys Left off
  check "switched off, they are given back" within 2 free 7
  mixyard_json media-keys Left heard
  check "switched on again, taken" within 3 held 7
  # An engine that starts again: the desktop has them meanwhile.
  cli daemon reset-audio
  sleep 1
  engine_up || fail "the engine did not come back"
  check "after the engine started again they are taken" within 10 held 7
  local pid=$DAEMON_PID
  daemon_stop keys-held
  check "stopped, the daemon has none" sh -c '! grep -q " $1 " /proc/locks' - "$pid"
  daemon_start apps
  check "after a restart the setting is still there" keys_status Left "k is not None"
  check "the headset came back by itself, and Mixyard has its buttons again" within 10 held 7
  cli node edit Left remove-physical-node 0
  check "without a device it has none" within 2 free 7

  for name in "${PLAYER_PIDS[@]}"; do kill "$name" 2> /dev/null || true; done
  for name in "${PLAYER_PIDS[@]}"; do wait "$name" 2> /dev/null || true; done
  exec 7>&- 8>&-
  for name in Left Right "For Left" "For Right"; do cli node edit "$name" remove; done
  pw-cli destroy "$(pw_id ci_left)" > /dev/null
  pw-cli destroy "$(pw_id ci_right)" > /dev/null
}
