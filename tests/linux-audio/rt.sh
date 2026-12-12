# Real-time safety for run.sh: the PipeWire data thread may not allocate, wait
# on a lock, wake another thread or sleep in a Mixyard filter callback.
#
# Expects from run.sh and lib.sh: API, BIN, CASE_OUT, RATE, AMP, SECONDS_PER_CAPTURE,
# CAPTURE_FRAMES, cli, node_id, play_into, record_frames, wait_node, check,
# level_check, pwh_ok, pwh; from matrix.sh: db_gain, M_TOL, M_FLOOR.
#
# The oracle is rt-audit.so (rt-audit.c), preloaded into the daemon by
# daemon_start. It counts what the daemon cannot hide: every malloc family
# call, futex wait or wake, contended pthread lock, sched_yield and sleep made
# on a thread PipeWire names data-loop (rt-audit.c lists what it cannot see).
# daemon_stop checks the whole run; case 17 checks its own windows.

# rt_audit_build DIR: compiles the shim into DIR. Sets RT_AUDIT_SO.
rt_audit_build() {
  RT_AUDIT_SO=$1/rt-audit.so
  cc -O2 -Wall -Werror -shared -fPIC -o "$RT_AUDIT_SO" "$MIXYARD_HARNESS/rt-audit.c" -ldl -lpthread
}

# rt_audit_selftest: the audit's positive control. rt-audit-selftest makes an
# allocation, a futex wake and wait, and a contended pthread mutex lock on a
# thread named like a data thread; the audit must report every one.
rt_audit_selftest() {
  local bin=$SESSION_DIR/rt-audit-selftest log=$CASE_OUT/rt-audit-selftest.log pid
  cc -O2 -Wall -Werror -o "$bin" "$MIXYARD_HARNESS/rt-audit-selftest.c" -lpthread || return 1
  rm -f "$log"
  LD_PRELOAD=$RT_AUDIT_SO MIXYARD_RT_AUDIT_LOG=$log "$bin" &
  pid=$!
  wait "$pid" || return 1
  pwh_ok rt-audit-selftest rt-audit "$log" --pid "$pid" --min-alive 0 \
    --expect alloc=2 --expect wake --expect wait=2
}

# rt_audit_check LABEL [ARGS...]: no forbidden call on a data thread in the
# daemon's audit log (ARGS narrow the window, see pwh rt-audit).
rt_audit_check() {
  local label=$1
  shift
  # The mappings name the code in a backtrace (daemon_stop saves them before the stop).
  [ -z "$DAEMON_PID" ] || cp "/proc/$DAEMON_PID/maps" "$DAEMON_MAPS" 2> /dev/null || true
  pwh_ok "rt-audit-$label" rt-audit "$DAEMON_RT_LOG" --maps "$DAEMON_MAPS" --pid "$DAEMON_AUDIT_PID" "$@"
}

# rt_command JSON: one daemon command through the HTTP API; the reply must not be an error.
rt_command() {
  local reply
  reply=$(curl -s -X POST -H 'Content-Type: application/json' --data "$1" "$API/api/command") ||
    { echo "no reply to $1" >&2; return 1; }
  case $reply in
    *'"Err'*) echo "$1: $reply" >&2; return 1 ;;
  esac
}

# rt_add_filter NODE TYPE: adds a Pipeweaver filter to NODE's chain; prints its ULID.
rt_add_filter() {
  local id
  id=$(pwh ulid)
  rt_command "{\"Pipewire\":{\"AddFilterToNode\":[\"$1\",{\"id\":\"$id\",\"filter\":{\"PWV\":{\"plugin_type\":\"$2\",\"values\":{}}}}]}}" ||
    return 1
  echo "$id"
}

# rt_set FILTER ID VALUE_JSON
rt_set() {
  rt_command "{\"Pipewire\":{\"SetFilterValue\":[\"$1\",$2,$3]}}"
}

RT_FREQ=1000
RT_BLEEP_FREQ=3000
RT_BLEEP_AMP=0.5
RT_BATCH=${RT_BATCH:-2000}
RT_CLIENTS=${RT_CLIENTS:-4}
RT_CONTENTION_SECONDS=${RT_CONTENTION_SECONDS:-8}
# Parameter values the edits must apply per second: a stalled or slow edit
# path would leave a lock shared with the callback unexposed. (Boat runs
# reach about 45 000.)
RT_MIN_EDIT_RATE=${RT_MIN_EDIT_RATE:-10000}

# rt_cycles FILTER: the cycles the filter's process callback ran, from the
# line the daemon logs when it removes the filter.
rt_cycles() {
  sed -n "s/.*\[$1\] Filter closing: cycles \([0-9]*\),.*/\1/p" "$DAEMON_LOG" | tail -1
}

# rt_frames FILTER: "MIN MAX", the shortest and longest cycle in frames the
# filter's process callback ran, from the same line.
rt_frames() {
  sed -n "s/.*\[$1\] Filter closing: cycles [0-9]*, frames \([0-9]*\) to \([0-9]*\),.*/\1 \2/p" \
    "$DAEMON_LOG" | tail -1
}

# rt_hammer NAME SECONDS [ARGS...]: parameter edits on every effect, back to back.
# RNNoise's VAD threshold and Bleep's frequency keep their values. The gain
# alternates between two batches of two properties, both unity in the audio:
# on at 0 dB, and bypassed at +12 dB. Each batch is ordered so that a block
# that saw only part of it plays at +12 dB, so FxOut stays exact only if every
# batch reaches the callback whole.
rt_hammer() {
  local name=$1 seconds=$2
  shift 2
  pwh_ok "$name" hammer --port "$PORT" --seconds "$seconds" --batch "$RT_BATCH" --clients "$RT_CLIENTS" "$@" \
    --min-rate "$RT_MIN_EDIT_RATE" --min-filter-requests 2 \
    --batch-body "$gain=[{\"id\": 0, \"value\": {\"Bool\": true}}, {\"id\": 1, \"value\": {\"Float32\": 0.0}}]" \
    --batch-body "$gain=[{\"id\": 1, \"value\": {\"Float32\": 12.0}}, {\"id\": 0, \"value\": {\"Bool\": false}}]" \
    --set "$rnnoise:2={\"Float32\": 0.6}" --set "$bleep:1={\"Float32\": $RT_BLEEP_FREQ}"
}

# rt_meter_step NAME START END MIN MAX: in the Fx meter log, every second
# from START (ns) to END has readings, all within MIN..MAX %.
rt_meter_step() {
  pwh_ok "meter-steps-$1" meter-steps --log "$CASE_OUT/meter-steps.jsonl" --step "$2:$3:$4:$5"
}

rt_cases() {
  note "== 17. real-time safety: every filter type, parameters hammered while audio plays"
  local fx gain rnnoise bleep probe since until play meter hammer rc=0 i id cycles min_cycles
  cli node create virtual-source Fx
  cli node create virtual-target FxOut
  for n in mixyard_fx mixyard_fxout; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
  cli mix add-send Fx FxOut 0
  fx=$(node_id Fx)
  [ -n "$fx" ] || fail "no ULID for Fx"
  gain=$(rt_add_filter "$fx" Gain) || fail "could not add a Gain filter to Fx"
  rnnoise=$(rt_add_filter "$fx" RNNoise) || fail "could not add an RNNoise filter to Fx"
  bleep=$(rt_add_filter "$fx" Bleep) || fail "could not add a Bleep filter to Fx"
  rt_set "$gain" 0 '{"Bool":true}' && rt_set "$gain" 1 '{"Float32":-6.0}' ||
    fail "could not set the Gain filter to -6 dB"
  rt_set "$bleep" 1 "{\"Float32\":$RT_BLEEP_FREQ}" && rt_set "$bleep" 2 "{\"Float32\":$RT_BLEEP_AMP}" ||
    fail "could not set the Bleep filter's tone"
  pwh tone "$CASE_OUT/tone-fx.wav" --tone "$RT_FREQ=$AMP" --seconds $((6 * SECONDS_PER_CAPTURE + 40)) \
    --rate "$RATE" > /dev/null
  play_into mixyard_fx "$CASE_OUT/tone-fx.wav"
  play=$PLAY_PID
  sleep 1

  # Each effect is in the signal path. RNNoise (on by default) passes the
  # tone only because its voice detector, which runs the denoiser's network,
  # takes it for speech: a detector that never ran reads 0 and its gate (60 dB
  # by default) would close. With the threshold at 1, nothing counts as speech
  # and the gate takes the tone at least 20 dB further down than the gain's
  # -6 dB. The bleep, when on, replaces the signal with its own tone.
  # The denoiser reshapes the tone (its pitch filter shifts the phase from
  # frame to frame, and at 44.1 kHz it resamples to 48 kHz and back), so this
  # check skips the 10 ms block checks; per-second levels and silent gaps
  # still count. Case 17's 0 dB window checks every block with RNNoise off.
  level_check "RNNoise's voice detector runs and takes the tone for speech: FxOut keeps it at -6 dB" \
    capture_level mixyard_fxout fx-rnnoise-speech --rel-tol 0.05 --floor "$M_FLOOR" --no-blocks \
    --expect "$RT_FREQ=$(db_gain -6)"
  rt_set "$rnnoise" 2 '{"Float32":1.0}' || fail "could not set RNNoise's VAD threshold"
  sleep 1 # past the VAD grace period and the gate's release
  level_check "RNNoise's gate, with nothing taken for speech, holds FxOut's tone 20 dB below the gain's -6 dB" \
    capture_level mixyard_fxout fx-rnnoise --floor "$(db_gain -26)" --expect "$RT_FREQ=0"
  rt_set "$rnnoise" 2 '{"Float32":0.6}' || fail "could not set RNNoise's VAD threshold"
  rt_set "$bleep" 0 '{"Bool":true}' || fail "could not enable the Bleep filter"
  sleep 0.5
  level_check "Bleep replaces FxOut's signal with its own tone" \
    capture_level mixyard_fxout fx-bleep --rel-tol 0.01 --floor "$(db_gain -40)" \
    --expect "$RT_BLEEP_FREQ=$RT_BLEEP_AMP" --expect "$RT_FREQ=0"
  rt_set "$bleep" 0 '{"Bool":false}' || fail "could not disable the Bleep filter"

  # The meter (after the effects) follows the signal: the tone at -6 and -26 dB,
  # then silence. Readings are 100 * peak^(1/3.8) %, the peak taken from every
  # 16th sample, so a 1 kHz tone at 48 kHz may read up to 4 % low. RNNoise is
  # off for this (dry, delayed), so the levels are exact.
  # One socket sees all three steps, each 2 s after 0.5 s to settle, with
  # readings in every second.
  rt_set "$rnnoise" 0 '{"Bool":false}' || fail "could not disable RNNoise"
  sleep 1
  rm -f "$CASE_OUT/meter-steps.jsonl"
  pwh meter-ws --port "$PORT" --id "$fx" --seconds 14 --min-percent 0 --log "$CASE_OUT/meter-steps.jsonl" \
    > "$CASE_OUT/meter-ws-steps.json" &
  meter=$!
  # The steps start once the first Fx reading is in (the socket is open).
  for i in $(seq 50); do
    [ -s "$CASE_OUT/meter-steps.jsonl" ] && break
    sleep 0.1
  done
  [ -s "$CASE_OUT/meter-steps.jsonl" ] || fail "no Fx meter reading within 5 s"
  local m6a m6b m26a m26b m0a m0b
  m6a=$(pwh now); sleep 2; m6b=$(pwh now)
  rt_set "$gain" 1 '{"Float32":-26.0}' || fail "could not set the gain to -26 dB"
  sleep 0.5
  m26a=$(pwh now); sleep 2; m26b=$(pwh now)
  kill "$play"; wait "$play" 2> /dev/null || true
  sleep 0.5
  m0a=$(pwh now); sleep 2; m0b=$(pwh now)
  rc=0
  wait "$meter" || rc=$?
  cat "$CASE_OUT/meter-ws-steps.json"
  check "the Fx meter socket stays open through the steps, with readings in every second" test "$rc" -eq 0
  check "the Fx meter reads the tone at -6 dB (about 45 %)" rt_meter_step tone-6 "$m6a" "$m6b" 40 48
  check "the Fx meter follows the tone down to -26 dB (about 24 %)" rt_meter_step tone-26 "$m26a" "$m26b" 20 27
  check "the Fx meter reads silence once the tone stops (0 %)" rt_meter_step silence "$m0a" "$m0b" 0 0
  play_into mixyard_fx "$CASE_OUT/tone-fx.wav"
  play=$PLAY_PID
  rt_set "$gain" 1 '{"Float32":-6.0}' && rt_set "$rnnoise" 0 '{"Bool":true}' ||
    fail "could not restore the gain and RNNoise"
  sleep 1

  # Every effect running, its parameters changing: RNNoise denoises, the bleep
  # switches on and off, the gain moves. The audit judges this phase, and the
  # meter must keep reporting through it.
  since=$(pwh now)
  pwh meter-ws --port "$PORT" --id "$fx" --seconds 5 > "$CASE_OUT/meter-ws-fx.json" &
  meter=$!
  for i in 1 2 3 4 5; do
    rt_set "$bleep" 0 '{"Bool":true}' && rt_set "$gain" 1 '{"Float32":-3.0}' &&
      rt_set "$rnnoise" 2 '{"Float32":0.5}' || fail "a parameter edit was refused"
    sleep 0.5
    rt_set "$bleep" 0 '{"Bool":false}' && rt_set "$gain" 1 '{"Float32":-6.0}' &&
      rt_set "$rnnoise" 2 '{"Float32":0.6}' || fail "a parameter edit was refused"
    sleep 0.5
  done
  rc=0
  wait "$meter" || rc=$?
  cat "$CASE_OUT/meter-ws-fx.json"
  check "meters reach the meter WebSocket from the RT callback in every second (Fx)" test "$rc" -eq 0
  check "no allocation, lock wait, wake or sleep on the data thread while every effect runs and changes" \
    rt_audit_check effects --since "$since" --min-alive 3

  # Contention: edits back to back while the tone plays through the chain.
  # Every batch leaves the audio at unity (see rt_hammer), so it must stay
  # exactly at 0 dB: a dropout, a cycle the callback waited out, or a block
  # that saw half a batch shows in the capture.
  rt_set "$rnnoise" 0 '{"Bool":false}' && rt_set "$gain" 1 '{"Float32":0.0}' ||
    fail "could not disable RNNoise and set the gain to 0 dB"
  sleep 1 # RNNoise fades out and stays dry (delayed) from here on
  since=$(pwh now)
  rt_hammer hammer $((SECONDS_PER_CAPTURE + 3)) &
  hammer=$!
  sleep 1
  level_check "FxOut stays at 0 dB in every block while two-property gain batches alternate back to back" \
    capture_level mixyard_fxout fx-hammer --rel-tol "$M_TOL" --floor "$M_FLOOR" \
    --expect "$RT_FREQ=$(db_gain 0)"
  rc=0
  wait "$hammer" || rc=$?
  check "the parameter edits ran back to back, at least $RT_MIN_EDIT_RATE values/s" test "$rc" -eq 0
  check "no allocation, lock wait, wake or sleep on the data thread while edits run back to back" \
    rt_audit_check hammer --since "$since" --min-alive 3

  # The same edits at a 64-frame quantum: a lock the callback shared with the
  # edits is held only while a batch is applied (well under 1 % of the time),
  # so the callback must take it often to run into it. At CI's quantum (2048)
  # it rarely does; at 64 it does many times a second. The audit judges this
  # window alone, since a non-real-time runner may drop audio at 64 frames.
  # A probe filter (a unity gain) lives exactly as long as the window, the
  # edits inside it: the shortest and longest cycle it logs when removed show
  # every cycle ran at 64 frames, and its cycle count that it ran throughout.
  pw-metadata -n settings 0 clock.force-quantum 64 > /dev/null
  sleep 1
  local probe_from probe_until edit_from edit_until outside under
  probe_from=$(pwh now)
  probe=$(rt_add_filter "$fx" Gain) || fail "could not add the probe filter to Fx"
  since=$(pwh now)
  check "the parameter edits at quantum 64 ran back to back, at least $RT_MIN_EDIT_RATE values/s every second" \
    rt_hammer hammer-q64 "$RT_CONTENTION_SECONDS" --max-overrun 0.5
  rt_command "{\"Pipewire\":{\"RemoveFilter\":\"$probe\"}}" || fail "could not remove the probe filter"
  # The close line is logged after the disconnect: no cycle runs after it.
  for i in $(seq 50); do
    [ -n "$(rt_cycles "$probe")" ] && break
    sleep 0.1
  done
  probe_until=$(pwh now)
  check "no lock wait, wake or allocation on the data thread under edits at a 64-frame quantum" \
    rt_audit_check contention --since "$since" --min-alive $((RT_CONTENTION_SECONDS / 2))
  pw-metadata -n settings 0 clock.force-quantum "${MIXYARD_PW_QUANTUM:-0}" > /dev/null
  sleep 0.5
  check "every cycle of the probe ran at a 64-frame quantum (frames $(rt_frames "$probe" | tr ' ' '-'))" \
    test "$(rt_frames "$probe")" = "64 64"
  # The probe lived within [probe_from, probe_until], the edits ran within
  # [edit_from, edit_until] (the hammer's first request to its last reply).
  # At 64 frames a callback runs at most RATE/64 times a second, so at most
  # `outside` of its cycles fell outside the edits; the rest, `under`, must be
  # at least 3/4 of what a 64-frame quantum gives during the edits.
  edit_from=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["start_ns"])' "$CASE_OUT/hammer-q64.json")
  edit_until=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["last_reply_ns"])' "$CASE_OUT/hammer-q64.json")
  cycles=$(rt_cycles "$probe")
  outside=$((((probe_until - probe_from) - (edit_until - edit_from)) / 1000000 * RATE / 64 / 1000 + 1))
  under=$((${cycles:-0} - outside))
  min_cycles=$(((edit_until - edit_from) / 1000000 * RATE / 64 / 1000 * 3 / 4))
  check "the callbacks ran at a 64-frame quantum through the edits: at least $under of the probe's ${cycles:-no} cycles fell in them, at least $min_cycles" \
    test "$under" -ge "$min_cycles"
  kill "$play"; wait "$play" 2> /dev/null || true
  cli node edit FxOut remove
  cli node edit Fx remove
  sleep 1

  # Every effect's own callback ran through the windows above, the 64-frame
  # one included.
  min_cycles=$((RT_CONTENTION_SECONDS * RATE / 64 * 3 / 4))
  for id in "gain:$gain" "rnnoise:$rnnoise" "bleep:$bleep"; do
    cycles=$(rt_cycles "${id#*:}")
    check "the ${id%%:*} filter's callback ran at least $min_cycles cycles (${cycles:-no count logged})" \
      test "${cycles:-0}" -ge "$min_cycles"
  done
}
