# Case 27, for run.sh: the user's devices come back after a start, and nothing else does.
#
# The devices are simulated with the PipeWire properties real ones have: Bluetooth headphones and
# two USB microphones. Voice is to be allowed at every start, Room is not. A tone of its own tells
# each microphone. Booth plays nothing but Room, so it is exact silence while Room is not allowed.
#
# Expects from run.sh and lib.sh: BIN, CASE_OUT, RATE, AMP, MACHINE_ID, record_start, record_stop,
# record_count, DAEMON_PID, cli, engine_up, daemon_start, daemon_stop, status_json, pw_id,
# wait_node, capture_level, check, level_check, expect_fail, pwh_ok, pwh, fail, note; from matrix.sh:
# db_gain, M_TOL, M_FLOOR; from consent.sh: c_silent, c_listed; from apps.sh: mixyard_json; from
# keys.sh: within; from session.sh: fake_hw_start, fake_hw_source_unplug, wireplumber_start; from
# nested.sh: n_json; from effects.sh: fx_refused.

R_VOICE=200 R_ROOM=1300 R_MUSIC=2100
R_ADDRESS=80:C3:BA:00:00:0A
declare -A R_MIC

# r_tone FREQ: an endless tone for RAW_PW_CAT.
r_tone() {
  python3 -c '
import array, math, sys
freq, amp, rate = int(sys.argv[1]), float(sys.argv[2]), int(sys.argv[3])
second = array.array("f", (amp * math.sin(2 * math.pi * freq * (i // 2) / rate) for i in range(2 * rate))).tobytes()
try:
    while True:
        sys.stdout.buffer.write(second)
except BrokenPipeError:
    pass' "$1" "$AMP" "$RATE" 2> /dev/null
}

# All devices are in one node.group, so on one clock: between two, a microphone's bridge corrects the
# drift (case 21), which changes its tone by up to 0.1 %.
# r_mic NAME FREQ PORT SERIAL: a USB microphone at that port of the computer.
r_mic() {
  local at=/devices/pci0000:00/0000:00:14.0/usb1/1-$3/1-$3:1.0/sound/card$((RANDOM % 9))
  r_tone "$2" | "${RAW_PW_CAT[@]}" --playback --target 0 -P "{ node.name=$1 node.description=\"USB ${1#r_}\"
    media.class=Audio/Source node.group=ci.resume priority.session=1 device.sysfs.path=\"$at\" device.vendor.id=\"0x0d8c\"
    device.product.id=\"0x0014\" device.serial=\"$4\" }" - > "$CASE_OUT/$1.log" 2>&1 &
  R_MIC[$1]=$!
  wait_node "$1" > /dev/null || fail "$1 did not appear"
}
r_mic_gone() {
  kill "${R_MIC[$1]}" 2> /dev/null || true
  wait "${R_MIC[$1]}" 2> /dev/null || true
  unset "R_MIC[$1]"
}
r_unplug() { pw-cli destroy "$(pw_id "$1")" > /dev/null; }
# r_plug_phones [ADDRESS]: Bluetooth headphones.
r_plug_phones() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=r_phones
    node.description=\"Phones\" media.class=Audio/Sink priority.session=1 node.group=ci.resume
    audio.position=[FL FR] api.bluez5.address=\"${1:-$R_ADDRESS}\" object.linger=true }" > /dev/null
  wait_node r_phones > /dev/null || fail "r_phones did not appear"
}

# r_layout: everything the user set up, without the devices.
r_layout() {
  status_json | python3 -c '
import json, sys
p = json.load(sys.stdin)["audio"]["profile"]
del p["known_devices"]
for side in p["devices"].values():
    for kind in ("physical_devices", "virtual_devices"):
        for strip in side.get(kind, []) if isinstance(side, dict) else []:
            strip.pop("attached_devices", None)
print(json.dumps(p, sort_keys=True))'
}
r_same_layout() { [ "$(r_layout)" = "$R_LAYOUT" ]; }

# r_linked: how many of the devices named are linked (Mixyard links both channels), as "a b c".
r_linked() { # r_linked VOICE ROOM PHONES
  pwh_ok "resume-links-voice" links --from r_voice --expect-count "$1" &&
    pwh_ok "resume-links-room" links --from r_room --expect-count "$2" &&
    pwh_ok "resume-links-phones" links --to r_phones --expect-count "$3"
}
R_STATUS='{k["device"]: k for k in r["resume"]}'
# r_status PYTHON: an expression about `r`, the report of `mixyard status`, and `waits`, its devices
# that are not in use by name, and `used`, those attached.
r_status() {
  mixyard_json status || return 1
  n_json "(lambda waits, used: $1)($R_STATUS, {d['device']: d for d in r['devices']})"
}

# r_levels LABEL NODE VOICE ROOM MUSIC: the level of each in dB, "-" for none at all.
r_levels() {
  local db expect=() freq=("$R_VOICE" "$R_ROOM" "$R_MUSIC") i=0
  for db in "${@:3}"; do
    if [ "$db" = - ]; then expect+=(--expect "${freq[$i]}=0"); else expect+=(--expect "${freq[$i]}=$(db_gain "$db")"); fi
    i=$((i + 1))
  done
  capture_level "$2" "resume-$1" --rel-tol "$M_TOL" --floor "$M_FLOOR" "${expect[@]}"
}
r_music() {
  r_player "harness.play.resume$RANDOM"
  pwh link "$R_NAME" mixyard_music > "$CASE_OUT/resume-music.json" || fail "the music could not be linked"
}
r_player() {
  R_NAME=$1
  r_tone "$R_MUSIC" | "${RAW_PW_CAT[@]}" --playback --target 0 -P "{ node.name=$1 node.autoconnect=false }" - \
    > "$CASE_OUT/resume-music.log" 2>&1 &
  R_PLAY=$!
  wait_node "$1" > /dev/null || fail "the music did not start"
}
r_music_stop() { kill "$R_PLAY" 2> /dev/null || true; wait "$R_PLAY" 2> /dev/null || true; }

r_stop() { r_music_stop; daemon_stop "resume-$1"; }
r_start() { daemon_start apps; for n in music reel booth; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not come back"; done; r_music; sleep 0.5; }
# r_quiet_start: from before the daemon starts until after the headphones are back they never play
# louder than what they should: Voice at -12 dB, and Music, which plays from the first moment, at
# -18 dB and with its input trim at 40 % (0.4^3).
r_quiet_start() {
  local file=$CASE_OUT/resume-quiet.wav
  record_start r_phones "$file" --monitor
  r_player harness.play.quiet
  (until pwh link harness.play.quiet mixyard_music; do sleep 0.05; done) > "$CASE_OUT/resume-quiet.link.json" 2>&1 &
  daemon_start apps
  within 5 r_linked 2 0 2 || return 1
  record_stop $(($(record_count) + RATE))
  pwh_ok resume-quiet stats --captured "$file" && python3 -c '
import json, sys
peak, want = json.load(open(sys.argv[1]))["peak"], float(sys.argv[2])
print(f"peak {peak}, expected {want}", file=sys.stderr)
sys.exit(not 0.9 * want < peak < 1.02 * want)' "$CASE_OUT/resume-quiet.json" \
    "$(python3 -c "print($(db_gain -12) + $(db_gain -18) * 0.4 ** 3)")"
}
r_crash() {
  r_music_stop
  kill -9 "$DAEMON_PID"
  wait "$DAEMON_PID" 2> /dev/null || true
  pwh_ok resume-crashed assert-no-owned --wait 5 || fail "nodes of the killed daemon stayed"
}

# r_pipewire_restarts: the sound server ends and starts again, with everything that was in it.
r_pipewire_restarts() {
  r_music_stop
  kill "$MIXYARD_PIPEWIRE_PID" "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
  wait "$MIXYARD_PIPEWIRE_PID" "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
  for n in r_voice r_room; do r_mic_gone "$n"; done
  fake_hw_source_unplug
  pipewire >> "$SESSION_OUT/pipewire.log" 2>&1 &
  export MIXYARD_PIPEWIRE_PID=$!
  SESSION_PIDS+=($!)
  within 10 pw-cli info 0 > /dev/null || fail "PipeWire did not start again"
  wireplumber_start
  pwh wait-ready --timeout 30 > "$SESSION_OUT/ready.json" || fail "WirePlumber did not start again"
  fake_hw_start || fail "the fake hardware did not come back"
  app_sink_create
  r_plug_phones
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_1
  r_mic r_room "$R_ROOM" 5 Maker_Room_1
  engine_up || fail "the engine did not come back"
  for n in music reel booth; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not come back"; done
  r_music
  sleep 0.5
}

# r_only_remembered LABEL: Voice and the headphones are back by themselves, Room is not.
r_only_remembered() {
  check "$1: the remembered devices are linked, the other microphone is not" within 5 r_linked 2 0 2
  check "$1: mixyard status says which came back by themselves, and which waits" \
    within 5 r_status 'used["r_voice"]["byItself"] and used["r_phones"]["byItself"] and list(waits) == ["r_room"] and waits["r_room"]["state"] == "waiting"'
  check "$1: exact silence from the microphone that was not allowed" c_silent mixyard_booth "resume-room-$1"
  level_check "$1: the voice and the music are in the headphones, as loud as before" r_levels "phones-$1" r_phones -12 - -18
  check "$1: levels, sends and volumes are as they were" r_same_layout
}

resume_cases() {
  note "== 27. the user's devices come back after a start, and nothing else"
  local n id
  raw_pw_cat_cmd
  r_plug_phones
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_1
  r_mic r_room "$R_ROOM" 5 Maker_Room_1
  for n in Voice Room; do cli node create physical-source "$n"; done
  cli node create virtual-source Music
  for n in Reel Booth; do cli node create virtual-target "$n"; done
  cli node create physical-target Phones
  cli mix add-send Voice Reel -6
  cli mix add-send Room Reel -9
  cli mix add-send Music Reel -12
  cli mix add-send Room Booth 0
  cli mix add-mix-send Reel Phones -6
  for n in voice room; do c_listed Source "r_$n" || fail "r_$n is not listed"; done
  c_listed Target r_phones || fail "r_phones is not listed"
  cli node edit Voice attach-physical-node "$(pw_id r_voice)"
  cli node edit Room attach-physical-node "$(pw_id r_room)"
  cli node edit Phones attach-physical-node "$(pw_id r_phones)"
  check "a device that was only attached is nothing to bring back" within 5 r_status 'waits == {}'
  check "one that was never allowed cannot be allowed at every start" \
    fx_refused "knows no device" "$BIN/mixyard" at-start r_voice on
  for n in voice room; do mixyard_json consent grant "r_$n" || fail "r_$n was not allowed"; done
  mixyard_json arm r_phones || fail "r_phones was not armed"
  check "an output comes back by itself from the first time on, a microphone does not" \
    within 5 r_status 'used["r_phones"]["atStart"] and not used["r_voice"]["atStart"] and not used["r_room"]["atStart"] and not any(d["byItself"] for d in used.values())'
  mixyard_json at-start r_voice on || fail "at-start on was refused"
  check "it says that the microphone listens from every start on" grep -q listens "$CASE_OUT/mixyard.json"
  r_music
  sleep 0.5
  R_LAYOUT=$(r_layout)
  level_check "all three play" r_levels all mixyard_reel -6 -9 -12

  r_stop first
  r_start
  r_only_remembered restart
  mixyard_json resume || fail "resume failed"
  check "mixyard resume brings the other microphone back" n_json '[d["device"] for d in r["resumed"]] == ["r_room"] and r["notResumed"] == []'
  sleep 0.3
  level_check "and it is heard at its level" r_levels resumed mixyard_reel -6 -9 -12
  check "resume changed nothing else" r_same_layout
  check "it is in use because the user said so" within 5 r_status 'waits == {} and not used["r_room"]["byItself"]'

  cli node edit Music set-volume 40
  r_stop quiet
  check "while everything comes back, nothing is louder than it should be" r_quiet_start
  cli node edit Music set-volume 100
  sleep 0.3
  check "the trim was the only difference" r_same_layout

  r_music_stop
  cli daemon reset-audio
  sleep 3
  engine_up || fail "the engine did not come back"
  r_music
  sleep 0.5
  r_only_remembered reset
  r_crash
  r_start
  r_only_remembered crash

  # Missing at the start, back later; and unplugged while Mixyard runs.
  r_stop missing
  r_unplug r_phones
  r_mic_gone r_room
  r_start
  check "Mixyard starts without them and says so" \
    within 5 r_status 'waits["r_phones"]["state"] == waits["r_room"]["state"] == "missing" and "as soon as" in waits["r_phones"]["message"] and used["r_voice"]["byItself"]'
  r_plug_phones
  r_mic r_room "$R_ROOM" 5 Maker_Room_1
  r_only_remembered appeared
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_1
  r_only_remembered replugged

  r_pipewire_restarts
  r_only_remembered pipewire

  # Other hardware under the same names.
  r_stop impostors
  r_unplug r_phones
  r_mic_gone r_voice
  r_plug_phones 80:C3:BA:00:00:0B
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_2
  r_start
  sleep 1
  check "other devices under the names of the remembered ones are not taken" r_linked 0 0 0
  level_check "only the music is recorded" r_levels impostors mixyard_reel - - -12
  check "mixyard status says that they are others" \
    within 5 r_status 'waits["r_phones"]["state"] == waits["r_voice"]["state"] == "different"'
  mixyard_json resume || fail "resume failed"
  check "mixyard resume leaves them too" n_json '[d["device"] for d in r["resumed"]] == ["r_room"] and len(r["notResumed"]) == 2'
  check "and nothing links them" r_linked 0 2 0
  # The right headphones join: with two of the name none is taken, until the other one has gone.
  id=$(pw_id r_phones)
  r_plug_phones
  sleep 1
  check "two devices of one name: none is taken" pwh_ok resume-twins links --from-owned --to r_phones --expect-count 0
  check "mixyard status says so" within 5 r_status 'waits["r_phones"]["state"] == "ambiguous"'
  pw-cli destroy "$id" > /dev/null
  check "once the other one has gone, the right one plays" within 5 r_linked 0 2 2
  mixyard_json resume r_voice || fail "resume r_voice failed"
  check "a microphone taken by its name is used" r_linked 2 2 2
  check "but the yes to every start was for the one before" within 5 r_status 'not used["r_voice"]["atStart"]'
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_1
  sleep 1
  check "which is the other one now, and not taken" r_linked 0 2 2
  mixyard_json resume r_voice || fail "resume r_voice failed"
  mixyard_json at-start r_voice on || fail "at-start on was refused"
  check "all that changed nothing in the layout" r_same_layout

  # A microphone at another port: it may be a second one of its kind.
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 7 Maker_Voice_1
  sleep 1
  check "at another USB port it is not taken by itself" r_linked 0 2 2
  check "mixyard status says that it is not certain" within 5 r_status 'waits["r_voice"]["state"] == "unsure"'
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Maker_Voice_1
  check "back at its port it is" within 5 r_linked 2 2 2

  # Another computer with this profile.
  r_stop computer
  cp "$XDG_CONFIG_HOME/mixyard-daemon/mixyard-profile.json" "$SESSION_DIR/profile-here.json"
  echo fedcba9876543210fedcba9876543210 > "$MACHINE_ID"
  r_start
  sleep 1
  check "on another computer the profile brings no device" r_linked 0 0 0
  check "and offers none" within 5 r_status 'waits == {}'
  r_stop back
  echo 0123456789abcdef0123456789abcdef > "$MACHINE_ID"
  cp "$SESSION_DIR/profile-here.json" "$XDG_CONFIG_HOME/mixyard-daemon/mixyard-profile.json"
  r_start
  check "back on its own computer they come back" within 5 r_linked 2 0 2

  # What the user takes back stays away: revoked, disarmed, detached, or not wanted at the start.
  mixyard_json resume || fail "resume failed"
  mixyard_json consent revoke r_voice || fail "revoke failed"
  r_crash # nothing but the answer to the revoke lies between
  r_start
  check "a revoked microphone stays away, also after a crash" within 5 r_linked 0 0 2
  check "and is not offered" within 5 r_status 'list(waits) == ["r_room"]'
  cli node edit Room attach-physical-node "$(pw_id r_room)"
  cli node edit Room remove-physical-node 0
  mixyard_json at-start r_phones off || fail "at-start off was refused"
  check "that takes nothing away now" r_linked 0 0 2
  r_stop taken-back
  r_start
  sleep 1
  check "nothing comes back by itself any more" r_linked 0 0 0
  check "a detached device is not offered, the headphones are" within 5 r_status 'list(waits) == ["r_phones"]'
  mixyard_json resume || fail "resume failed"
  check "they play again after resume" r_linked 0 0 2
  mixyard_json disarm r_phones || fail "disarm failed"
  mixyard_json arm r_phones || fail "arm failed"
  check "the no to every start outlasts disarming" within 5 r_status 'not used["r_phones"]["atStart"]'
  mixyard_json at-start r_phones on || fail "at-start on was refused"
  r_unplug r_phones
  sleep 1
  mixyard_json disarm r_phones || fail "headphones that are not connected could not be disarmed"
  r_plug_phones
  sleep 1
  check "disarmed while they were away, they stay silent" r_linked 0 0 0
  r_stop nothing
  r_start
  sleep 1
  check "after the last restart no device is used" r_linked 0 0 0
  check "and none is offered" within 5 r_status 'waits == {}'
  mixyard_json resume || fail "resume with nothing to do failed"

  r_music_stop
  for n in Voice Room Music Reel Booth Phones; do cli node edit "$n" remove; done
  r_unplug r_phones
  for n in r_voice r_room; do r_mic_gone "$n"; done
}
