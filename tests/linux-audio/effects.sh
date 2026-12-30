# Case 23, for run.sh: the live effects, measured in what a mix plays.
#
# Expects from run.sh and lib.sh: API, BIN, PORT, CASE_OUT, RATE, AMP, SECONDS_PER_CAPTURE,
# CAPTURE_FRAMES, cli, node_id, engine_up, play_into, capture_level, record_start, record_stop,
# wait_node, check, level_check, pwh_ok, pwh; from matrix.sh: db_gain, M_TOL, M_FLOOR; from rt.sh:
# rt_add_filter, rt_audit_check, rt_command.

FX_LOW=200     # the tone that must stay smooth
FX_SMOOTH=12   # see pwh smooth: a step of 1 % reads about 15
FX_TONES="100 300 1000 5000 12000"

# fx ARGS...: `mixyard effects`, its report in FX_JSON.
fx() {
  FX_JSON=$("$BIN/mixyard" effects "$@" 2> "$CASE_OUT/effects.err") ||
    { echo "mixyard effects $*: $(cat "$CASE_OUT/effects.err")" >&2; return 1; }
}
fx_do() { fx "$@" || fail "mixyard effects $*"; }

# fx_refused TEXT CMD...: the daemon answers CMD with an error that has TEXT in it.
fx_refused() {
  local text=$1
  shift
  ! "$@" 2> "$CASE_OUT/refused.err" && grep -q "$text" "$CASE_OUT/refused.err"
}

# fx_id NODE: the filter id of its effects. fx_param SYMBOL: a parameter's number.
fx_id() {
  status_json | python3 -c '
import json, sys
devs = json.load(sys.stdin)["audio"]["profile"]["devices"]
for side in (devs["sources"], devs["targets"]):
    for kind in ("physical_devices", "virtual_devices"):
        for d in side[kind]:
            if d["description"]["name"] == sys.argv[1]:
                print(next(f["id"] for f in d["filters"] if f["filter"].get("PWV", {}).get("plugin_type") == "Effects"))' "$1"
}
fx_param() {
  "$BIN/mixyard" effects presets | python3 -c '
import json, sys
print([p["symbol"] for p in json.load(sys.stdin)["parameters"]].index(sys.argv[1]))' "$1"
}

# fx_play WAV: plays it into Voice, instead of what plays there.
fx_play() {
  fx_stop
  play_into mixyard_voice "$1"
  FX_PLAY=$PLAY_PID
}
fx_stop() {
  [ -z "${FX_PLAY:-}" ] || { kill "$FX_PLAY"; wait "$FX_PLAY" 2> /dev/null || true; }
  FX_PLAY=
}

# fx_tone FREQ DB: plays a tone at DB below full scale into Voice.
fx_tone() {
  local wav=$CASE_OUT/tone-fx-$1-$2.wav
  [ -f "$wav" ] || pwh tone "$wav" --tone "$1=$(fx_amplitude "$2")" --seconds $((8 * SECONDS_PER_CAPTURE + 60)) \
    --rate "$RATE" > /dev/null
  fx_play "$wav"
  sleep 1
}
fx_amplitude() { python3 -c "import sys; print(10 ** (float(sys.argv[1]) / 20))" "$1"; }

# fx_level NAME FREQ DB [TOLERANCE]: VoiceOut plays the tone at DB below full scale.
fx_level() {
  capture_level mixyard_voiceout "$1" --rel-tol "${4:-0.005}" --floor "$M_FLOOR" --expect "$2=$(fx_amplitude "$3")"
}

# fx_smooth NAME AMPLITUDE CMD...: VoiceOut's low tone stays smooth while CMD runs.
fx_smooth() {
  local name=$1 amplitude=$2 rc=0
  shift 2
  record_start mixyard_voiceout "$CASE_OUT/$name.wav" --monitor
  record_wait $((RATE / 2))
  "$@" || rc=$?
  record_stop $(($(record_count) + RATE / 2))
  [ "$rc" = 0 ] || return "$rc"
  pwh_ok "smooth-$name" smooth --captured "$CASE_OUT/$name.wav" --freq "$FX_LOW" --amplitude "$amplitude" \
    --max "$FX_SMOOTH"
}

# fx_turn_everything: every parameter from end to end and back, in steps a hand could make, then
# the way it was; every stage off and on.
fx_turn_everything() {
  python3 - "$BIN/mixyard" << 'EOF_PY'
import json, subprocess, sys, time
def fx(*args):
    return json.loads(subprocess.run([sys.argv[1], "effects", *args], check=True, stdout=subprocess.PIPE).stdout)
before = fx("show", "Voice")["effects"]
for p in fx("presets")["parameters"]:
    name = p["symbol"]
    values = ["off", "on"] if "values" in p else [p["min"], p["max"], (p["min"] + p["max"]) / 2]
    # Not much louder than the tone is taken for (pwh smooth): the core's own test has the rest.
    if name in ("input_gain", "comp_makeup"):
        values = [min(v, 12) for v in values]
    for value in values:
        fx("set", "Voice", name, str(value))
        time.sleep(0.03)
    old = before[name]
    fx("set", "Voice", name, {True: "on", False: "off"}.get(old, str(old)) if isinstance(old, bool) else str(old))
assert fx("show", "Voice")["effects"] == before
EOF_PY
}

effects_cases() {
  note "== 23. live effects: what a mix plays through them"
  local n f voice expect=() since eq cut id
  cli node create virtual-source Voice
  cli node create virtual-target VoiceOut
  for n in mixyard_voice mixyard_voiceout; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
  cli mix add-send Voice VoiceOut 0
  voice=$(node_id Voice)

  # The low tone goes on, without a click, while the first effects are put into its path.
  fx_tone "$FX_LOW" -20
  level_check "adding effects to a source that plays makes no click" \
    fx_smooth effects-add "$(fx_amplitude -20)" fx on Voice
  sleep 0.5
  level_check "effects with every stage off change nothing" \
    capture_level mixyard_voiceout effects-empty --rel-tol "$M_TOL" --floor "$M_FLOOR" --expect "$FX_LOW=$(fx_amplitude -20)"

  # The equalizer's curve, against the published formulas.
  for f in $FX_TONES; do expect+=(--tone "$f=0.02"); done
  pwh tone "$CASE_OUT/tone-fx-many.wav" "${expect[@]}" --seconds $((2 * SECONDS_PER_CAPTURE + 20)) --rate "$RATE" > /dev/null
  fx_do set Voice eq_on on eq_low_freq 150 eq_low_gain 6 eq_1_freq 300 eq_1_gain -9 eq_1_q 2 \
    eq_2_freq 1000 eq_2_gain 12 eq_2_q 0.7 eq_3_freq 5000 eq_3_gain 4 eq_3_q 1 eq_high_freq 8000 eq_high_gain -6 \
    lowcut_on on lowcut_freq 60
  eq=(--filter low:150:6:0.70710678 --filter bell:300:-9:2 --filter bell:1000:12:0.7 --filter bell:5000:4:1
    --filter high:8000:-6:0.70710678)
  cut=(--filter cut:60:0:0.54119610 --filter cut:60:0:1.30656296)
  fx_play "$CASE_OUT/tone-fx-many.wav"
  sleep 1
  expect=()
  for f in $FX_TONES; do
    expect+=(--expect "$f=$(pwh eq-gain --amplitude 0.02 --at "$f" --rate "$RATE" "${eq[@]}" "${cut[@]}")")
  done
  level_check "five bands and the low cut give the textbook's levels at $FX_TONES Hz, within 0.03 dB" \
    capture_level mixyard_voiceout effects-eq --rel-tol 0.0035 --floor "$M_FLOOR" "${expect[@]}"

  # Dynamics, on their static curves.
  fx_do set Voice eq_on off lowcut_on off comp_on on comp_threshold -30 comp_ratio 4 comp_knee 0 comp_release 500 comp_makeup 6
  fx_tone 1000 -10
  level_check "the compressor (4:1 above -30 dB, +6 dB) plays a -10 dB tone at -19 dB" fx_level effects-comp-loud 1000 -19 0.02
  fx_tone 1000 -40
  sleep 4 # the release after the loud tone, eight times its 500 ms
  level_check "and a -40 dB tone at -34 dB" fx_level effects-comp-soft 1000 -34 0.005
  fx_do set Voice comp_on off gate_on on gate_threshold -35 gate_ratio 10 gate_range 30
  sleep 2.5 # it starts open, and closes with a time constant of 200 ms
  level_check "the gate (opens at -35 dB) turns the -40 dB tone down by its range, 30 dB" fx_level effects-gate-shut 1000 -70 0.02
  fx_tone 1000 -30
  level_check "and lets a -30 dB tone through" fx_level effects-gate-open 1000 -30 0.005
  fx_do set Voice gate_on off input_gain 30 limiter_on on limiter_ceiling -6
  sleep 0.5
  fx_tone 1000 -10
  record_frames mixyard_voiceout "$CASE_OUT/effects-limiter.wav" "$CAPTURE_FRAMES" --monitor
  pwh_ok effects-limiter stats --captured "$CASE_OUT/effects-limiter.wav" || fail "limiter capture"
  check "a tone 26 dB over the limiter's ceiling peaks at the ceiling, -6 dB: $(json_get peak < "$CASE_OUT/effects-limiter.json")" \
    python3 -c "import json, sys; p = json.load(open(sys.argv[1]))['peak']; sys.exit(not 0.495 < p <= 0.50120)" "$CASE_OUT/effects-limiter.json"

  # What the effects measured, for whoever sets them without a screen.
  fx_do levels Voice 1
  echo "$FX_JSON" > "$CASE_OUT/effects-levels.json"
  check "mixyard effects levels reports the +20 dB input, the -6 dB output and 26 dB of limiting" python3 -c '
import json, sys
r = json.load(open(sys.argv[1]))
near = lambda a, b: abs(a - b) <= 0.3
sys.exit(not (near(r["highestDbfs"]["input"], 20) and near(r["highestDbfs"]["output"], -6)
              and near(r["mostReductionDb"]["limiter"], 26)))' "$CASE_OUT/effects-levels.json"
  check "a value outside its range is refused, and says the range" \
    sh -c '! "$1" effects set Voice comp_ratio 90 2> "$2" && grep -q "1 to 20" "$2"' - "$BIN/mixyard" "$CASE_OUT/effects-range.err"
  id=$(fx_id Voice)
  check "the daemon refuses it too" \
    fx_refused "1 to 20" rt_set "$id" "$(fx_param comp_ratio)" '{"Float32":90.0}'
  check "and leaves the level as it was" python3 -c 'import json, sys; sys.exit(json.loads(sys.argv[1])["effects"]["comp_ratio"] != 4)' "$(fx show Voice && echo "$FX_JSON")"

  # Every knob turned from end to end, every stage switched, while the tone plays.
  fx_do preset Voice podcast
  fx_do set Voice input_gain 0
  fx_tone "$FX_LOW" -26
  # The preset plays the tone at about -18 dB.
  since=$(pwh now)
  level_check "turning every knob and switch from end to end makes no click" \
    fx_smooth effects-knobs "$(fx_amplitude -18)" fx_turn_everything
  level_check "nor does going through the presets" fx_smooth effects-presets "$(fx_amplitude -18)" \
    sh -c 'for p in clear-voice quiet-room podcast night clear-speech loudness-guard clear-voice; do "$1" effects preset Voice $p > "$2" || exit 1; sleep 0.1; done' \
    - "$BIN/mixyard" "$CASE_OUT/effects-presets.log"
  level_check "nor does taking the effects out" fx_smooth effects-remove "$(fx_amplitude -26)" fx remove Voice
  check "no allocation, lock wait, wake or sleep on the data thread meanwhile" rt_audit_check effects-rack --since "$since" --min-alive 3
  sleep 0.5
  level_check "without them the source is as before" \
    capture_level mixyard_voiceout effects-removed --rel-tol "$M_TOL" --floor "$M_FLOOR" --expect "$FX_LOW=$(fx_amplitude -26)"

  # Nothing of one mix is heard in another, not even as a repeat in an output's delay.
  cli mix create Hush
  fx_do on VoiceOut
  fx_do set VoiceOut delay_on on delay_time 700 delay_feedback 90 eq_on on eq_1_freq "$FX_LOW" eq_1_gain 18 eq_1_q 10
  sleep 2
  cli node edit VoiceOut set-target-mix Hush
  record_frames mixyard_voiceout "$CASE_OUT/effects-switched.wav" $((2 * RATE)) --monitor
  check "an output switched to a silent mix repeats nothing of the old one" \
    pwh_ok effects-switched sound-frames --captured "$CASE_OUT/effects-switched.wav" --max-frames 0
  cli node edit VoiceOut set-target-mix VoiceOut
  fx_do remove VoiceOut
  cli mix delete Hush
  # On an output, next to another filter, in either order, and across an engine reset.
  fx_do on VoiceOut
  fx_do set VoiceOut input_gain -6
  id=$(rt_add_filter "$(node_id VoiceOut)" Gain) || fail "could not add a Gain filter to VoiceOut"
  rt_set "$id" 1 '{"Float32":-4.0}' || fail "could not set the Gain filter"
  sleep 0.5
  level_check "effects and a gain on an output both count: -26 - 6 - 4 dB" fx_level effects-output "$FX_LOW" -36 0.002
  rt_command "{\"Pipewire\":{\"MoveFilter\":[\"$id\",0]}}" || fail "could not move the Gain filter"
  sleep 0.5
  level_check "also the other way round" fx_level effects-moved "$FX_LOW" -36 0.002
  check "a second set of effects on one channel is refused" \
    fx_refused "already has effects" rt_add_filter "$(node_id VoiceOut)" Effects
  rt_command '{"Daemon":"ResetAudio"}' || fail "could not reset the audio engine"
  sleep 3
  engine_up || fail "the engine did not come back"
  for n in mixyard_voice mixyard_voiceout; do wait_node "$n" > /dev/null || fail "$n did not come back"; done
  fx_stop
  fx_tone "$FX_LOW" -26
  level_check "an engine reset keeps them, their values and their order" fx_level effects-reset "$FX_LOW" -36 0.002
  rt_command "{\"Pipewire\":{\"RemoveFilter\":\"$id\"}}" || fail "could not remove the Gain filter"
  fx_do off VoiceOut
  sleep 0.5
  level_check "switched off, the effects leave the output as it is" fx_level effects-off "$FX_LOW" -26 "$M_TOL"

  fx_stop
  cli node edit VoiceOut remove
  cli node edit Voice remove
  sleep 1
  check "and from the status" sh -c '"$1/mixyard-client" --status | python3 -c "
import json, sys
audio = json.load(sys.stdin)[\"audio\"]
strips = [d for side in (\"sources\", \"targets\") for kind in (\"physical_devices\", \"virtual_devices\")
          for d in audio[\"profile\"][\"devices\"][side][kind]]
sys.exit(set(audio[\"filter_config\"]) != {f[\"id\"] for d in strips for f in d[\"filters\"]})"' - "$BIN"
  check "removing the channels removes their effects from the graph" \
    sh -c '! python3 -I "$1/pwh.py" node-names | grep -qi "voice\|effects"' - "$MIXYARD_HARNESS"
}
