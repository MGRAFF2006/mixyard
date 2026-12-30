# Case 26, for run.sh: mixes that go into other mixes, measured in what the outer ones play.
#
# Expects from run.sh and lib.sh: BIN, CASE_OUT, RATE, AMP, CAPTURE_FRAMES, cli, engine_up,
# play_into, capture_level, record_start, record_stop, record_wait, record_count, record_frames,
# wait_node, check, level_check, pwh_ok, pwh, fail, note, json_get; from matrix.sh: db_gain, M_TOL,
# M_FLOOR; from effects.sh: fx_refused, FX_SMOOTH; from apps.sh: mixyard_json.
#
# Band is a mix no output plays: Pipes at -6 dB and Drums at 0 dB. It goes into Ear at -3 dB, and
# Ear into Tape at +2 dB. Caller goes into Tape directly. Outputs Ear and Tape play the mixes of
# their name.

N_PIPES=200 N_DRUMS=1300 N_CALLER=2100

n_play() { # n_play NODE FREQ
  play_into "mixyard_$1" "$CASE_OUT/tone-nested-$2.wav"
  N_PLAYERS+=("$PLAY_PID")
}
n_stop() {
  local pid
  for pid in "${N_PLAYERS[@]}"; do kill "$pid" 2> /dev/null || true; wait "$pid" 2> /dev/null || true; done
  N_PLAYERS=()
}

# n_levels LABEL MIX PIPES DRUMS CALLER: the level of each tone in dB, "-" for none at all.
n_levels() {
  local db expect=() freq=("$N_PIPES" "$N_DRUMS" "$N_CALLER") i=0
  for db in "${@:3}"; do
    if [ "$db" = - ]; then expect+=(--expect "${freq[$i]}=0"); else expect+=(--expect "${freq[$i]}=$(db_gain "$db")"); fi
    i=$((i + 1))
  done
  capture_level "mixyard_$2" "nested-$1" --rel-tol "$M_TOL" --floor "$M_FLOOR" "${expect[@]}"
}

# n_moves: what a hand does to nested mixes, while the low tone alone plays.
n_moves() {
  cli mix set-send-gain Pipes Band -20
  sleep 0.2
  cli mix set-send-gain Pipes Band -6
  sleep 0.2
  cli mix set-mix-send-gain Band Ear -30
  sleep 0.2
  cli mix set-mix-send-gain Band Ear -3
  sleep 0.2
  cli mix set-mix-send-mute Ear Tape true
  sleep 0.2
  cli mix set-mix-send-mute Ear Tape false
  sleep 0.2
  cli mix add-mix-send Band Tape -10 # new sends in the engine, and a second way
  sleep 0.2
  cli mix remove-mix-send Band Tape
  sleep 0.2
  cli mix add-mix-send Band Side -10 # the first of its sources in that mix
  sleep 0.2
  cli mix remove-mix-send Band Side
  sleep 0.2
  cli node edit Pipes add-source-mute-target target-a
  sleep 0.2
  cli node edit Pipes del-source-mute-target target-a
}

# n_smooth: Tape's low tone has no sharp corner while n_moves runs.
n_smooth() {
  record_start mixyard_tape "$CASE_OUT/nested-moves.wav" --monitor
  record_wait $((RATE / 2))
  n_moves
  record_stop $(($(record_count) + RATE / 2))
  # At its loudest it gets there both ways.
  pwh_ok smooth-nested-moves smooth --captured "$CASE_OUT/nested-moves.wav" --freq "$N_PIPES" \
    --amplitude "$(python3 -c "print($AMP * (10 ** (-7 / 20) + 10 ** (-16 / 20)))")" --max "$FX_SMOOTH"
}

# n_fades LABEL COMMAND...: Tape plays Pipes at -7 dB; COMMAND ends that with one 10 ms ramp, and
# then there are exact zeros.
n_fades() {
  local label=$1 at
  shift
  record_start mixyard_tape "$CASE_OUT/nested-$label.wav" --monitor
  record_wait $((RATE * 3 / 2))
  at=$(record_count)
  "$@"
  record_stop "$CAPTURE_FRAMES"
  pwh_ok "click-nested-$label" click --captured "$CASE_OUT/nested-$label.wav" --freq "$N_PIPES" \
    --amplitude "$(db_gain -7)" --ramp-ms 10 --max-ratio 2 --min-zero-frames "$RATE" --min-full-ms 800 \
    --command-frame "$at" --command-max-ms 500
}

# n_opened COMMAND...: Tape is silent, its delay full of what a mix brought. That mix is taken out and
# COMMAND lets Tape be heard again, both at once: nothing of it may be heard.
n_opened() {
  local file=$CASE_OUT/nested-opened.wav
  record_start mixyard_tape "$file" --monitor
  record_wait $((RATE / 2))
  "$BIN/mixyard-client" mix remove-mix-send Ear Tape >> "$CASE_OUT/client.log" 2>&1 &
  wait $!
  "$@"
  record_stop $(($(record_count) + RATE * 2))
  pwh_ok nested-opened silence --captured "$file" --min-frames "$RATE"
}

# n_said TEXT: the last command of mixyard-client said so.
n_said() { tail -3 "$CASE_OUT/client.log" | grep -qF "$1"; }

# n_json PYTHON: an expression about `r`, the last report of `mixyard`.
n_json() { python3 -c 'import json, sys; r = json.load(open(sys.argv[1])); sys.exit(not eval(sys.argv[2]))' "$CASE_OUT/mixyard.json" "$1"; }

nested_cases() {
  note "== 26. mixes that go into other mixes"
  local n freq store=$SESSION_DIR/nested-store
  N_PLAYERS=()
  for n in Pipes Drums Caller; do cli node create virtual-source "$n"; done
  for n in Ear Tape; do cli node create virtual-target "$n"; done
  for n in pipes drums caller ear tape; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not appear"; done
  cli mix create Band
  cli mix create Side
  cli mix add-send Pipes Band -6
  cli mix add-send Drums Band 0
  cli mix add-send Caller Tape -12
  cli mix add-mix-send Band Ear -3
  cli mix add-mix-send Ear Tape 2
  check "mixyard-client says what a mix brings into another" n_said "Tape now also has: Pipes, Drums"
  for freq in "$N_PIPES" "$N_DRUMS" "$N_CALLER"; do
    pwh tone "$CASE_OUT/tone-nested-$freq.wav" --tone "$freq=$AMP" --seconds 600 --rate "$RATE" > /dev/null
  done

  n_play pipes "$N_PIPES"
  sleep 0.5
  level_check "levels, mutes and sends of nested mixes change without a click" n_smooth
  check "muting a mix in another fades like any mute, then exact zeros" n_fades mute cli mix set-mix-send-mute Band Ear true
  cli mix set-mix-send-mute Band Ear false
  sleep 0.3
  cli node edit Pipes add-mute-target-mix target-b Band
  check "so does the source's mute button for the inner mix" n_fades button cli node edit Pipes add-source-mute-target target-b
  cli node edit Pipes del-source-mute-target target-b
  cli node edit Pipes clear-mute-target-nodes target-b
  sleep 0.3
  check "and taking the mix out" n_fades remove cli mix remove-mix-send Band Ear
  cli mix add-mix-send Band Ear -3

  mixyard_json effects on Tape || fail "Tape got no effects"
  mixyard_json effects set Tape delay_on on delay_time 700 delay_feedback 90 || fail "Tape got no delay"
  sleep 2
  cli node edit Tape set-target-mute-state muted
  check "a mix taken out of a muted output is not heard when that is unmuted" \
    n_opened cli node edit Tape set-target-mute-state unmuted
  cli mix add-mix-send Ear Tape 2
  sleep 2
  cli node edit Tape set-volume 0
  check "nor when it is turned up from zero" n_opened cli node edit Tape set-volume 100
  cli mix add-mix-send Ear Tape 2
  mixyard_json effects remove Tape || fail "the delay stayed"
  sleep 0.5

  n_play drums "$N_DRUMS"
  n_play caller "$N_CALLER"
  sleep 0.5
  level_check "one mix deep: -6 and 0 dB in Band, -3 dB into Ear; Caller is not in it" n_levels ear ear -9 -3 -
  level_check "two mixes deep: +2 dB more in Tape, beside its own Caller" n_levels tape tape -7 -1 -12
  cli mix set-send-gain Drums Band -10
  sleep 0.3
  level_check "the balance in Band changes in Ear" n_levels balance-ear ear -9 -13 -
  level_check "and in Tape" n_levels balance-tape tape -7 -11 -12
  cli mix add-send Pipes Tape -7
  check "mixyard-client says that a source gets there in two ways" n_said "adds up and is louder: Pipes"
  sleep 0.3
  level_check "which adds up: -7 dB twice" n_levels twice tape "$(python3 -c 'import math; print(-7 + 20 * math.log10(2))')" -11 -12
  cli mix remove-send Pipes Tape
  check "a loop is refused, and the way it takes named" \
    fx_refused "Band -> Ear -> Tape" "$BIN/mixyard-client" mix add-mix-send Tape Band
  check "so is a mix in itself" fx_refused "cannot go into itself" "$BIN/mixyard-client" mix add-mix-send Ear Ear
  sleep 0.3
  level_check "a refused loop changes nothing" n_levels refused tape -7 -11 -12

  # A call that must not hear itself: the draft keeps Caller out of Ear.
  cat > "$CASE_OUT/nested-config.json" << 'EOF_JSON'
{"schemaVersion": 2, "revision": 1,
 "sources": [
  {"id": "Pipes", "selector": {"kind": "app", "applicationId": "app:pipes"}},
  {"id": "Caller", "selector": {"kind": "call-return", "applicationId": "app:call", "group": "call"}}],
 "mixes": [
  {"id": "Ear", "name": "Ear", "channels": 2, "excludeGroups": ["call"]},
  {"id": "Tape", "name": "Tape", "channels": 2}],
 "sends": [
  {"source": "Pipes", "mix": "Ear", "gain": 0.5},
  {"source": "Caller", "mix": "Tape", "gain": 1}],
 "outputs": [
  {"id": "Ear", "mix": "Ear", "target": {"kind": "virtual-input", "endpointId": "e:ear"}, "gain": 1},
  {"id": "Tape", "mix": "Tape", "target": {"kind": "virtual-input", "endpointId": "e:tape"}, "gain": 1}]}
EOF_JSON
  mixyard_json profiles --store "$store" draft 0 "$CASE_OUT/nested-config.json" || fail "the draft was refused"
  mixyard_json status --store "$store"
  check "mix-minus holds: mixyard status has no warning about the call" \
    n_json 'not any(w["code"] == "call-in-its-own-mix" for w in r["warnings"])'
  cli mix add-send Caller Band 0
  check "mixyard-client says where else a source goes with it" n_said "Ear now also has: Caller"
  sleep 0.3
  level_check "a source put into Band is heard in Ear" n_levels caller-in ear -9 -13 -3
  mixyard_json status --store "$store"
  check "mixyard status warns that the call gets into its own mix through Band" \
    n_json 'any(w["code"] == "call-in-its-own-mix" and "through Band" in w["message"] for w in r["warnings"])'
  cli mix remove-send Caller Band
  sleep 0.3
  level_check "taken out again, there is nothing left of it in Ear" n_levels caller-out ear -9 -13 -

  n_stop
  cli daemon reset-audio
  sleep 3
  engine_up || fail "the engine did not come back"
  for n in pipes drums caller ear tape; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not come back"; done
  n_play pipes "$N_PIPES"
  n_play drums "$N_DRUMS"
  n_play caller "$N_CALLER"
  sleep 0.5
  level_check "after an engine reset the mixes are nested as before" n_levels reset tape -7 -11 -12
  n_stop

  n_play pipes "$N_PIPES"
  cli mix set-mix-send-gain Ear Tape 2
  sleep 0.5
  check "a source heard only through nested mixes fades out when it is removed" n_fades source-gone cli node edit Pipes remove
  cli node create virtual-source Pipes
  wait_node mixyard_pipes > /dev/null || fail "mixyard_pipes did not come back"

  # `mixyard apply` knows no sends between mixes: it says so, keeps the layout and takes them out.
  mixyard_json apply --store "$store" --dry-run
  check "mixyard apply --dry-run lists the mix send it would remove" \
    n_json '[s["subject"] for s in r["steps"] if s["action"] == "remove-mix-send"] == ["Ear -> Tape"]'
  mixyard_json apply --store "$store" --reviewed || fail "apply failed"
  check "mixyard apply saves the layout first and matches afterwards" \
    n_json 'r["matchesDesired"] and any(s["from"] != s["into"] for s in json.load(open(r["replacedLayoutSavedAs"]))["submix_sends"])'
  n_stop
  n_play pipes "$N_PIPES"
  n_play caller "$N_CALLER"
  sleep 0.5
  level_check "then Tape has only what the profile sends there" n_levels applied tape - - 0
  n_stop
  for n in Pipes Caller Ear Tape; do cli node edit "$n" remove; done
}
