# Case 27, for run.sh: the user's devices come back after a start, and nothing else does.
#
# The devices are simulated with the PipeWire properties real ones have: Bluetooth headphones and
# two USB microphones. Voice is to be allowed at every start, Room is not. A tone of its own tells
# each microphone. Booth plays nothing but Room, so it is exact silence while Room is not allowed.
#
# Nothing here waits for a fixed time: a hosted runner stalls now and then. The daemon lists a device
# only once it has decided whether to take it, so what is not linked then was not taken.
#
# Expects from run.sh and lib.sh: BIN, CASE_OUT, RATE, AMP, MACHINE_ID, FAKE_SYSFS, record_start, record_wait,
# record_log, record_count, DAEMON_PID, cli, engine_up, daemon_start, daemon_stop, status_json, pw_id,
# wait_node, check, level_check, expect_fail, pwh_ok, pwh, fail, note; from matrix.sh:
# db_gain, M_TOL, M_FLOOR; from consent.sh: C_FRAMES, c_listed; from apps.sh: mixyard_json; from
# keys.sh: within; from session.sh: fake_hw_start, fake_hw_source_unplug, wireplumber_start; from
# nested.sh: n_json; from effects.sh: fx_refused.

R_VOICE=200 R_ROOM=1300 R_MUSIC=2100 R_PLAIN=2900
R_LIVE=1 # whether the daemon runs, so that it lists what is plugged in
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
# r_usb PORT SERIAL: what the kernel tells of the USB device there. Sets R_AT to its sound card. SERIAL
# "" is none; udev makes a device.serial all the same.
r_usb() {
  local at=/devices/pci0000:00/0000:00:14.0/usb1/1-$1
  R_AT=$at/1-$1:1.0/sound/card$((RANDOM % 9))
  mkdir -p "$FAKE_SYSFS$at"
  rm -f "$FAKE_SYSFS$at/serial"
  echo 0d8c > "$FAKE_SYSFS$at/idVendor"
  echo 0014 > "$FAKE_SYSFS$at/idProduct"
  [ -z "$2" ] || echo "$2" > "$FAKE_SYSFS$at/serial"
}
# r_mic NAME FREQ PORT SERIAL: a USB microphone at that port of the computer.
r_mic() {
  r_usb "$3" "$4"
  r_tone "$2" | "${RAW_PW_CAT[@]}" --playback --target 0 -P "{ node.name=$1 node.description=\"USB ${1#r_}\"
    media.class=Audio/Source node.group=ci.resume priority.session=1 device.sysfs.path=\"$R_AT\" device.vendor.id=\"0x0d8c\"
    device.product.id=\"0x0014\" device.serial=\"USB_Audio${4:+_$4}\" }" - > "$CASE_OUT/$1.log" 2>&1 &
  R_MIC[$1]=$!
  wait_node "$1" > /dev/null || fail "$1 did not appear"
  r_seen Source "$1"
}
# r_seen KIND NAME: the daemon, if it runs, lists the device.
r_seen() { [ "$R_LIVE" = 0 ] || c_listed "$1" "$2" || fail "the daemon does not list $2"; }
r_absent() {
  pwh_quiet "resume-gone-$1" nodes --prop "node.name=$1" --expect-count 0 || return 1
  [ "$R_LIVE" = 0 ] || status_json | python3 -c '
import json, sys
devices = json.load(sys.stdin)["audio"]["devices"]
sys.exit(any(d["name"] == sys.argv[1] for kind in devices.values() for d in kind))' "$1"
}
r_gone() { within 10 r_absent "$1" || fail "$1 did not go"; }
# r_mic_pulled NAME: as r_mic_gone, but nothing has noticed yet.
r_mic_pulled() {
  kill "${R_MIC[$1]}" 2> /dev/null || true
  wait "${R_MIC[$1]}" 2> /dev/null || true
  unset "R_MIC[$1]"
}
r_mic_gone() { r_mic_pulled "$1"; r_gone "$1"; }
r_unplug() { pw-cli destroy "$(pw_id "$1")" > /dev/null; r_gone "$1"; }
# r_plug_phones [ADDRESS]: Bluetooth headphones.
r_plug_phones() {
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=r_phones
    node.description=\"Phones\" media.class=Audio/Sink priority.session=1 node.group=ci.resume
    audio.position=[FL FR] api.bluez5.address=\"${1:-$R_ADDRESS}\" object.linger=true }" > /dev/null
  wait_node r_phones > /dev/null || fail "r_phones did not appear"
  r_seen Target r_phones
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
# Both stay among the results, to compare.
r_keep_layout() { r_layout > "$CASE_OUT/resume-layout.json"; }
r_same_layout() { r_layout > "$CASE_OUT/resume-layout-now.json" && cmp -s "$CASE_OUT/resume-layout.json" "$CASE_OUT/resume-layout-now.json"; }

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

# r_record_end FRAMES: ends the recording once it has that many. 3: the recorder missed a cycle of the
# graph, as on a machine that stalls, so the recording says nothing and is to be made again. What this
# case asks is who plays and how loud; that nothing drops out is asked elsewhere, without a second try.
r_record_end() {
  local rc=0
  record_wait "$1"
  kill -INT "$REC_PID" 2> /dev/null || true
  wait "$REC_PID" || rc=$?
  [ "$rc" = 0 ] && return 0
  [ "$rc" = 3 ] && grep -q '^missed' "${REC_WAV%.wav}.rec.log" || fail "the recorder of $REC_WAV ended with status $rc: $(record_log)"
  note "the recorder of $REC_WAV missed a cycle: $(grep '^missed' "${REC_WAV%.wav}.rec.log" | tr '\n' ';')"
  return 3
}
# r_record NODE OUT_WAV FRAMES: a recording of the node's monitor without a missed cycle.
r_record() {
  local _
  for _ in 1 2 3 4 5; do
    record_start "$1" "$2" --monitor
    r_record_end "$3" && return 0
  done
  echo "the recorder missed a cycle five times" >&2
  return 1
}
r_silent() { # r_silent NODE LABEL: exact zeros
  r_record "$1" "$CASE_OUT/$2.wav" "$CAPTURE_FRAMES" || return 1
  pwh_ok "silence-$2" silence --captured "$CASE_OUT/$2.wav" --min-frames "$C_FRAMES"
}

# r_levels LABEL NODE VOICE ROOM MUSIC: the level of each in dB, "-" for none at all. The first second
# is left out: what changed just before has settled by then, in the graph's own time.
r_levels() {
  local db expect=() freq=("$R_VOICE" "$R_ROOM" "$R_MUSIC") i=0
  for db in "${@:3}"; do
    if [ "$db" = - ]; then expect+=(--expect "${freq[$i]}=0"); else expect+=(--expect "${freq[$i]}=$(db_gain "$db")"); fi
    i=$((i + 1))
  done
  r_record "$2" "$CASE_OUT/resume-$1.wav" $((CAPTURE_FRAMES + RATE)) || return 1
  LEVELS_JSON+=("$CASE_OUT/levels-resume-$1.json")
  pwh_ok "levels-resume-$1" levels --captured "$CASE_OUT/resume-$1.wav" --skip 1 --min-seconds "$SECONDS_PER_CAPTURE" \
    --rel-tol "$M_TOL" --floor "$M_FLOOR" "${expect[@]}"
}
r_music() {
  r_player "harness.play.resume$RANDOM"
  pwh link "$R_NAME" mixyard_music > "$CASE_OUT/resume-music.json" || fail "the music could not be linked"
  r_music_linked
}
r_music_linked() {
  within 10 pwh_quiet resume-music-links links --from "$R_NAME" --to mixyard_music --expect-count 2 ||
    fail "the music is not linked"
}
r_player() {
  R_NAME=$1
  r_tone "$R_MUSIC" | "${RAW_PW_CAT[@]}" --playback --target 0 -P "{ node.name=$1 node.autoconnect=false }" - \
    > "$CASE_OUT/resume-music.log" 2>&1 &
  R_PLAY=$!
  wait_node "$1" > /dev/null || fail "the music did not start"
}
r_music_stop() { kill "$R_PLAY" 2> /dev/null || true; wait "$R_PLAY" 2> /dev/null || true; }

r_stop() { r_music_stop; daemon_stop "resume-$1"; R_LIVE=0; }
r_back() { local n; for n in music reel booth; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not come back"; done; r_music; }
r_start() { daemon_start apps; R_LIVE=1; r_back; }
# r_quiet_start: from before the daemon starts until after the headphones are back they never play
# louder than what they should: Voice at -12 dB, and Music, which plays from the first moment, at
# -18 dB and with its input trim at 40 % (0.4^3). 3: to be done again (r_record_end).
r_quiet_start() {
  local file=$CASE_OUT/resume-quiet.wav at
  record_start r_phones "$file" --monitor
  r_player harness.play.quiet
  (until pwh link harness.play.quiet mixyard_music; do sleep 0.05; done) > "$CASE_OUT/resume-quiet.link.json" 2>&1 &
  daemon_start apps
  R_LIVE=1
  within 10 r_linked 2 0 2 || return 1
  r_music_linked
  # From the next whole second but one on, all of it plays.
  at=$(($(record_count) / RATE + 2))
  r_record_end $(((at + 2) * RATE)) || return 3
  LEVELS_JSON+=("$CASE_OUT/levels-resume-quiet.json")
  pwh_ok levels-resume-quiet levels --captured "$file" --skip "$at" --min-seconds 1 --rel-tol "$M_TOL" --floor "$M_FLOOR" \
    --expect "$R_VOICE=$(db_gain -12)" --expect "$R_ROOM=0" \
    --expect "$R_MUSIC=$(python3 -c "print($(db_gain -18) * 0.4 ** 3)")" || return 1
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
  R_LIVE=0
  pwh_ok resume-crashed assert-no-owned --wait 10 || fail "nodes of the killed daemon stayed"
}

# r_pipewire_restarts: the sound server ends and starts again, with everything that was in it.
r_pipewire_restarts() {
  r_music_stop
  R_LIVE=0
  kill "$MIXYARD_PIPEWIRE_PID" "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
  wait "$MIXYARD_PIPEWIRE_PID" "$MIXYARD_WIREPLUMBER_PID" 2> /dev/null || true
  for n in r_voice r_room; do r_mic_pulled "$n"; done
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
  r_mic r_voice "$R_VOICE" 4 Voice_1
  r_mic r_room "$R_ROOM" 5 Room_1
  engine_up || fail "the engine did not come back"
  R_LIVE=1
  r_back
}
# r_reset: the audio engine starts again within the daemon.
r_reset() {
  local before
  before=$(pw_serial mixyard_music)
  r_music_stop
  cli daemon reset-audio
  within 30 r_new_music "$before" || fail "the engine was not made anew"
  engine_up || fail "the engine did not come back"
  r_back
}
# r_reset_revoke DELAY: the same, and that long after it began the user revokes Voice.
r_reset_revoke() {
  local before
  before=$(pw_serial mixyard_music)
  r_music_stop
  cli daemon reset-audio
  sleep "$1"
  mixyard_json consent revoke r_voice || fail "the revoke $1 s into a restart of the audio engine failed"
  within 30 r_new_music "$before" || fail "the engine was not made anew"
  engine_up || fail "the engine did not come back"
  r_back
}
r_new_music() {
  local serial
  serial=$(pw_serial mixyard_music) || return 1
  [ -n "$serial" ] && [ "$serial" != "$1" ]
}
r_settings() { echo "$XDG_CONFIG_HOME/mixyard-daemon"; }
# r_profile PYTHON: a statement about `phones`, that strip in the saved profile, while no daemon runs.
r_profile() {
  python3 -c '
import json, sys
p = json.load(open(sys.argv[1]))
phones, = (x for x in p["devices"]["targets"]["physical_devices"] if x["description"]["name"] == "Phones")
exec(sys.argv[2])
json.dump(p, open(sys.argv[1], "w"))' "$(r_settings)/mixyard-profile.json" "$1"
}
# r_forgotten NAME: the saved profile does not hold the device any more.
r_forgotten() { ! grep -q "\"$1\"" <(python3 -c '
import json, sys
print(json.dumps(json.load(open(sys.argv[1]))["known_devices"]))' "$(r_settings)/mixyard-profile.json"); }
# r_node KIND NAME: the node id under which the daemon lists the device.
r_node() {
  status_json | python3 -c '
import json, sys
print(next(d["node_id"] for d in json.load(sys.stdin)["audio"]["devices"][sys.argv[1]] if d["name"] == sys.argv[2]))' "$1" "$2"
}
# r_twin NODE: the node id of the output r_phones that is not this one.
r_twin() {
  status_json | python3 -c '
import json, sys
twins = [d["node_id"] for d in json.load(sys.stdin)["audio"]["devices"]["Target"] if d["name"] == "r_phones" and d["node_id"] != int(sys.argv[1])]
print(*twins)
sys.exit(not twins)' "$1"
}
r_no_twin() { ! r_twin "$1" > /dev/null; }
r_strip_muted() {
  status_json | python3 -c '
import json, sys
targets = json.load(sys.stdin)["audio"]["profile"]["devices"]["targets"]["physical_devices"]
print(next(x["mute_state"] for x in targets if x["description"]["name"] == "Phones"))' | grep -qx "$1"
}
r_controls() { pwh_ok "resume-controls-$1" controls r_phones --expect-volume "$2" --expect-mute "$3"; }

# r_only_remembered LABEL: Voice and the headphones are back by themselves, Room is not.
r_only_remembered() {
  check "$1: the remembered devices are linked, the other microphone is not" within 10 r_linked 2 0 2
  check "$1: mixyard status says which came back by themselves, and which waits" \
    within 10 r_status 'used["r_voice"]["byItself"] and used["r_phones"]["byItself"] and list(waits) == ["r_room"] and waits["r_room"]["state"] == "waiting"'
  check "$1: exact silence from the microphone that was not allowed" r_silent mixyard_booth "resume-room-$1"
  level_check "$1: the voice and the music are in the headphones, as loud as before" r_levels "phones-$1" r_phones -12 - -18
  check "$1: levels, sends and volumes are as they were" r_same_layout
}

resume_cases() {
  note "== 27. the user's devices come back after a start, and nothing else"
  local n id
  raw_pw_cat_cmd
  r_plug_phones
  r_mic r_voice "$R_VOICE" 4 Voice_1
  r_mic r_room "$R_ROOM" 5 Room_1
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
  check "a device that was only attached is nothing to bring back" within 10 r_status 'waits == {}'
  check "one that was never allowed cannot be allowed at every start" \
    fx_refused "knows no device" "$BIN/mixyard" at-start r_voice on
  for n in voice room; do mixyard_json consent grant "r_$n" || fail "r_$n was not allowed"; done
  mixyard_json arm r_phones || fail "r_phones was not armed"
  check "an output comes back by itself from the first time on, a microphone does not" \
    within 10 r_status 'used["r_phones"]["atStart"] and not used["r_voice"]["atStart"] and not used["r_room"]["atStart"] and not any(d["byItself"] for d in used.values())'
  mixyard_json at-start r_voice on || fail "at-start on was refused"
  check "it says that the microphone listens from every start on" grep -q listens "$CASE_OUT/mixyard.json"
  r_music
  r_keep_layout
  level_check "all three play" r_levels all mixyard_reel -6 -9 -12

  r_stop first
  r_start
  r_only_remembered restart
  mixyard_json resume || fail "resume failed"
  check "mixyard resume brings the other microphone back" n_json '[d["device"] for d in r["resumed"]] == ["r_room"] and r["notResumed"] == []'
  level_check "and it is heard at its level" r_levels resumed mixyard_reel -6 -9 -12
  check "resume changed nothing else" r_same_layout
  check "it is in use because the user said so" within 10 r_status 'waits == {} and not used["r_room"]["byItself"]'

  cli node edit Music set-volume 40
  for n in 1 2 3 4 5; do
    id=0
    r_stop "quiet-$n"
    r_quiet_start || id=$?
    [ "$id" = 3 ] || break
  done
  check "while everything comes back nothing is too loud, and then the voice and the music play, each at its level" test "$id" = 0
  cli node edit Music set-volume 100
  check "the trim was the only difference" within 10 r_same_layout

  r_reset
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
    within 10 r_status 'waits["r_phones"]["state"] == waits["r_room"]["state"] == "missing" and "as soon as" in waits["r_phones"]["message"] and used["r_voice"]["byItself"]'
  r_plug_phones
  r_mic r_room "$R_ROOM" 5 Room_1
  r_only_remembered appeared
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Voice_1
  r_only_remembered replugged

  r_pipewire_restarts
  r_only_remembered pipewire

  # Other hardware under the same names.
  r_stop impostors
  r_unplug r_phones
  r_mic_gone r_voice
  r_plug_phones 80:C3:BA:00:00:0B
  r_mic r_voice "$R_VOICE" 4 Voice_2
  r_start
  check "other devices under the names of the remembered ones are not taken" r_linked 0 0 0
  level_check "only the music is recorded" r_levels impostors mixyard_reel - - -12
  check "mixyard status says that they are others" \
    within 10 r_status 'waits["r_phones"]["state"] == waits["r_voice"]["state"] == "different"'
  mixyard_json resume || fail "resume failed"
  check "mixyard resume leaves them too" n_json '[d["device"] for d in r["resumed"]] == ["r_room"] and len(r["notResumed"]) == 2'
  check "and nothing links them" r_linked 0 2 0
  # The right headphones join: with two of the name none is taken, until the other one has gone.
  id=$(pw_id r_phones)
  r_plug_phones
  check "two devices of one name: mixyard status says so" within 10 r_status 'waits["r_phones"]["state"] == "ambiguous"'
  check "and none is taken" pwh_ok resume-twins links --from-owned --to r_phones --expect-count 0
  pw-cli destroy "$id" > /dev/null
  check "once the other one has gone, the right one plays" within 10 r_linked 0 2 2
  # The other way round: a second one appears while the right one plays.
  id=$(pw_id r_phones)
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=r_phones media.class=Audio/Sink
    priority.session=1 node.group=ci.resume audio.position=[FL FR] api.bluez5.address=\"80:C3:BA:00:00:0B\"
    object.linger=true }" > /dev/null
  within 10 r_twin "$id" || fail "the second r_phones is not listed"
  check "the number of another device of the name does not change the remembered one" \
    fx_refused "knows no device" "$BIN/mixyard" at-start "$(r_twin "$id")" off
  pw-cli destroy "$(r_twin "$id")" > /dev/null
  within 10 r_no_twin "$id" || fail "the second r_phones did not go"
  check "it still comes back by itself" within 10 r_status 'used["r_phones"]["atStart"]'
  mixyard_json resume r_voice || fail "resume r_voice failed"
  check "a microphone taken by its name is used" r_linked 2 2 2
  check "but the yes to every start was for the one before" within 10 r_status 'not used["r_voice"]["atStart"]'
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Voice_1
  check "which is the other one now, and not taken" r_linked 0 2 2
  mixyard_json resume r_voice || fail "resume r_voice failed"
  mixyard_json at-start r_voice on || fail "at-start on was refused"
  check "all that changed nothing in the layout" r_same_layout

  # A microphone at another port: it may be a second one of its kind.
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 7 Voice_1
  check "at another USB port it is not taken by itself" r_linked 0 2 2
  check "mixyard status says that it is not certain" within 10 r_status 'waits["r_voice"]["state"] == "unsure"'
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Voice_1
  check "back at its port it is" within 10 r_linked 2 2 2

  # Allowed without a strip, or under the name of another, the remembered one is not in use.
  r_stop bare
  r_mic_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Voice_2
  r_start
  mixyard_json consent grant r_voice || fail "consent grant was refused"
  check "a yes to another microphone of the name does not switch on 'at every start' for the remembered one" \
    fx_refused "Allow the device first" "$BIN/mixyard" at-start r_voice on
  r_stop bare-own
  r_mic_gone r_voice
  r_profile 'next(k for k in p["known_devices"]["list"] if k["name"] == "r_voice")["at_start"] = False'
  r_mic r_voice "$R_VOICE" 4 Voice_1
  r_start
  mixyard_json consent grant r_voice || fail "consent grant was refused"
  check "allowed without a strip, a remembered microphone is still offered" \
    within 10 r_status 'waits["r_voice"]["state"] == "waiting"'
  mixyard_json resume r_voice || fail "resume r_voice failed"
  check "and resume links it" within 10 r_linked 2 0 2
  mixyard_json at-start r_voice on || fail "at-start on was refused"

  # Without a serial number in the hardware a microphone cannot be told from its twin, whatever udev
  # says. An output of that kind comes back at its port.
  r_mic r_plain "$R_PLAIN" 8 ""
  r_usb 9 ""
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=r_dac media.class=Audio/Sink
    priority.session=1 node.group=ci.resume audio.position=[FL FR] device.sysfs.path=\"$R_AT\" device.vendor.id=\"0x0d8c\"
    device.product.id=\"0x0014\" device.serial=\"Maker_USB_Audio\" object.linger=true }" > /dev/null
  r_seen Target r_dac
  cli node create physical-source Plain
  cli node create physical-target Dac
  cli node edit Plain attach-physical-node "$(pw_id r_plain)"
  cli node edit Dac attach-physical-node "$(pw_id r_dac)"
  mixyard_json consent grant r_plain || fail "r_plain was not allowed"
  mixyard_json arm r_dac || fail "r_dac was not armed"
  check "a microphone without a serial number cannot be allowed at every start" \
    fx_refused "no serial number, so it cannot be told from another of its kind" "$BIN/mixyard" at-start r_plain on
  r_stop twins
  r_mic_gone r_plain
  r_mic r_plain "$R_PLAIN" 8 "" # its twin, in the same port
  r_start
  check "after a start it, or its twin, is not taken" pwh_ok resume-plain links --from r_plain --expect-count 0
  check "mixyard status says why" within 10 r_status \
    'waits["r_plain"]["state"] == "unsure" and "no serial number" in waits["r_plain"]["asksBecause"]'
  check "an output without one comes back at its port" pwh_ok resume-dac links --to r_dac --from-owned --expect-count 2
  mixyard_json resume r_plain || fail "resume r_plain failed"
  check "the user can take the microphone all the same" pwh_ok resume-plain-taken links --from r_plain --expect-count 2
  for n in Plain Dac; do cli node edit "$n" remove; done
  r_mic_gone r_plain
  r_unplug r_dac

  # A microphone and an output of one name.
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=r_both media.class=Audio/Sink
    priority.session=1 node.group=ci.resume audio.position=[FL FR] object.linger=true }" > /dev/null
  r_seen Target r_both
  id=$(pw_id r_both)
  cli node create physical-target BothOut
  cli node edit BothOut attach-physical-node "$id"
  mixyard_json arm r_both || fail "r_both was not armed"
  r_mic r_both "$R_PLAIN" 8 Both_1
  cli node create physical-source BothIn
  cli node edit BothIn attach-physical-node "$(r_node Source r_both)"
  mixyard_json consent grant r_both || fail "r_both was not allowed"
  r_stop both
  r_start
  check "resume with a name of two devices is refused" fx_refused "ambiguous-device" "$BIN/mixyard" resume r_both
  check "and names both" sh -c 'grep -q "microphone .*node" "$1" && grep -q "output .*node" "$1"' - "$CASE_OUT/refused.err"
  check "and takes none" pwh_ok resume-both links --from r_both --expect-count 0
  mixyard_json resume "$(r_node Source r_both)" || fail "resume by node id failed"
  check "by its node id the microphone comes back, and only that" n_json '[d["kind"] for d in r["resumed"]] == ["microphone"]'
  for n in BothIn BothOut; do cli node edit "$n" remove; done
  r_mic_pulled r_both
  pw-cli destroy "$id" > /dev/null
  r_gone r_both

  # A strip that shares its volume and mute with the headphones.
  r_keep_layout # the mixes of the two outputs that were removed are still there
  r_stop synced
  cp "$(r_settings)/mixyard-profile.json" "$SESSION_DIR/profile-unsynced.json"
  r_profile 'phones["sync_with_devices"] = True; phones["volume"] = 40'
  r_unplug r_phones
  r_plug_phones 80:C3:BA:00:00:0B
  r_start
  check "it leaves the volume of other headphones alone" r_controls other 1.0 false
  check "and does not play there" r_linked 2 0 0
  r_unplug r_phones
  r_plug_phones
  check "the right ones get its volume, and play" r_linked 2 0 2
  check "their volume is the strip's" r_controls own 0.064 false
  r_stop synced-muted
  pw-cli set-param "$(pw_id r_phones)" Props '{ mute: true }' > /dev/null
  within 10 pwh_quiet resume-muted controls r_phones --expect-mute true || fail "r_phones was not muted"
  r_start
  check "muted on the desktop meanwhile, they come back" r_linked 2 0 2
  check "and stay muted" r_controls muted 0.064 true
  check "and so is the strip" within 10 r_strip_muted Muted
  cli node edit Phones set-target-mute-state unmuted
  check "until the user unmutes it" within 10 r_controls unmuted 0.064 false
  # Turned up on the desktop while Mixyard does not play there.
  mixyard_json disarm r_phones || fail "disarm failed"
  pw-cli set-param "$(pw_id r_phones)" Props '{ channelVolumes: [ 1.0, 1.0 ] }' > /dev/null
  within 10 pwh_quiet resume-loud controls r_phones --expect-volume 1.0 || fail "r_phones was not turned up"
  mixyard_json arm r_phones || fail "arm failed"
  check "allowed again, they play at the strip's volume and not at the one set meanwhile" r_linked 2 0 2
  check "which is set before the answer" r_controls rearmed 0.064 false
  r_stop unsynced
  cp "$SESSION_DIR/profile-unsynced.json" "$(r_settings)/mixyard-profile.json"
  r_unplug r_phones
  r_plug_phones
  r_start
  check "all that changed nothing in the layout either" within 10 r_same_layout

  # Another computer with this profile.
  r_stop computer
  cp "$(r_settings)/mixyard-profile.json" "$SESSION_DIR/profile-here.json"
  echo fedcba9876543210fedcba9876543210 > "$MACHINE_ID"
  r_start
  check "on another computer the profile brings no device" r_linked 0 0 0
  check "and offers none" within 10 r_status 'waits == {}'
  r_stop back
  echo 0123456789abcdef0123456789abcdef > "$MACHINE_ID"
  cp "$SESSION_DIR/profile-here.json" "$(r_settings)/mixyard-profile.json"
  r_start
  check "back on its own computer they come back" within 10 r_linked 2 0 2

  # What the user takes back stays away: revoked, disarmed, detached, or not wanted at the start.
  mixyard_json resume || fail "resume failed"
  # Not saved: its directory is a file. (Without write permission root could write all the same.)
  mv "$(r_settings)" "$SESSION_DIR/settings-away"
  : > "$(r_settings)"
  for n in "is reported" "is reported again"; do
    check "a revoke that cannot be saved $n" fx_refused "could not be saved" "$BIN/mixyard" consent revoke r_room
  done
  check "it has silenced the microphone all the same" r_linked 2 0 2
  rm "$(r_settings)"
  mv "$SESSION_DIR/settings-away" "$(r_settings)"
  check "as soon as it can be saved it is, without another word" within 15 r_forgotten r_room
  r_crash
  r_start
  check "and holds after a crash" within 10 r_status '"r_room" not in waits'
  cli node edit Room attach-physical-node "$(pw_id r_room)"
  mixyard_json consent grant r_room || fail "r_room was not allowed"
  # Pulled out in the same moment.
  r_mic_pulled r_voice
  mixyard_json consent revoke r_voice || fail "the revoke of a microphone that has just gone failed"
  r_gone r_voice
  r_mic r_voice "$R_VOICE" 4 Voice_1
  check "a microphone revoked as it went does not come back" r_linked 0 2 2
  mixyard_json consent grant r_voice || fail "r_voice was not allowed"
  mixyard_json at-start r_voice on || fail "at-start on was refused"
  # While the audio engine stops, while there is none, and while the next one starts.
  for n in 0 1 2.1; do
    r_reset_revoke "$n"
    check "revoked $n s into a restart of the audio engine, the microphone stays away" within 10 r_linked 0 0 2
    check "and is forgotten" r_forgotten r_voice
    mixyard_json consent grant r_voice || fail "r_voice was not allowed"
    mixyard_json at-start r_voice on || fail "at-start on was refused"
  done
  mixyard_json consent revoke r_voice || fail "revoke failed"
  r_crash # nothing but the answer to the revoke lies between
  r_start
  check "a revoked microphone stays away, also after a crash" within 10 r_linked 0 0 2
  check "and is not offered" within 10 r_status 'list(waits) == ["r_room"]'
  cli node edit Room attach-physical-node "$(pw_id r_room)"
  cli node edit Room remove-physical-node 0
  mixyard_json at-start r_phones off || fail "at-start off was refused"
  check "that takes nothing away now" r_linked 0 0 2
  r_stop taken-back
  r_start
  check "nothing comes back by itself any more" r_linked 0 0 0
  check "a detached device is not offered, the headphones are" within 10 r_status 'list(waits) == ["r_phones"]'
  mixyard_json resume || fail "resume failed"
  check "they play again after resume" r_linked 0 0 2
  mixyard_json disarm r_phones || fail "disarm failed"
  mixyard_json arm r_phones || fail "arm failed"
  check "the no to every start outlasts disarming" within 10 r_status 'not used["r_phones"]["atStart"]'
  mixyard_json at-start r_phones on || fail "at-start on was refused"
  r_unplug r_phones
  mixyard_json disarm r_phones || fail "headphones that are not connected could not be disarmed"
  r_plug_phones
  check "disarmed while they were away, they stay silent" r_linked 0 0 0
  r_stop nothing
  r_start
  check "after the last restart no device is used" r_linked 0 0 0
  check "and none is offered" within 10 r_status 'waits == {}'
  mixyard_json resume || fail "resume with nothing to do failed"

  r_music_stop
  for n in Voice Room Music Reel Booth Phones; do cli node edit "$n" remove; done
  r_unplug r_phones
  for n in r_voice r_room; do r_mic_gone "$n"; done
}
