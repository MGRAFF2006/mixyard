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
# daemon_stop checks the whole run; case 16 checks its own windows.

# rt_audit_build DIR: compiles the shim into DIR. Sets RT_AUDIT_SO.
rt_audit_build() {
  RT_AUDIT_SO=$1/rt-audit.so
  cc -O2 -Wall -Werror -shared -fPIC -o "$RT_AUDIT_SO" "$MIXYARD_HARNESS/rt-audit.c" -ldl -lpthread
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

# rt_hammer NAME SECONDS: parameter edits on every effect, back to back.
# They keep every value (Gain -6 dB, RNNoise's VAD threshold, Bleep's frequency).
rt_hammer() {
  pwh_ok "$1" hammer --port "$PORT" --seconds "$2" --batch "$RT_BATCH" --clients "$RT_CLIENTS" \
    --min-rate "$RT_MIN_EDIT_RATE" --set "$gain:1={\"Float32\": -6.0}" \
    --set "$rnnoise:2={\"Float32\": 0.6}" --set "$bleep:1={\"Float32\": $RT_BLEEP_FREQ}"
}

rt_cases() {
  note "== 16. real-time safety: every filter type, parameters hammered while audio plays"
  local fx gain rnnoise bleep since play meter hammer rc=0 i id cycles min_cycles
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
  level_check "RNNoise's voice detector runs and takes the tone for speech: FxOut keeps it at -6 dB" \
    capture_level mixyard_fxout fx-rnnoise-speech --rel-tol 0.05 --floor "$M_FLOOR" \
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
  # They keep every value, so the audio must stay exactly at -6 dB: any
  # dropout, or a cycle the callback waited out, shows in the capture.
  rt_set "$rnnoise" 0 '{"Bool":false}' || fail "could not disable RNNoise"
  sleep 1 # RNNoise fades out and stays dry (delayed) from here on
  since=$(pwh now)
  rt_hammer hammer $((SECONDS_PER_CAPTURE + 3)) &
  hammer=$!
  sleep 1
  level_check "FxOut stays at -6 dB in every block while parameter edits run back to back" \
    capture_level mixyard_fxout fx-hammer --rel-tol "$M_TOL" --floor "$M_FLOOR" \
    --expect "$RT_FREQ=$(db_gain -6)"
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
  # The filters' cycle counts, checked when they are removed below, show the
  # quantum took effect.
  pw-metadata -n settings 0 clock.force-quantum 64 > /dev/null
  sleep 1
  since=$(pwh now)
  check "the parameter edits at quantum 64 ran back to back, at least $RT_MIN_EDIT_RATE values/s" \
    rt_hammer hammer-q64 "$RT_CONTENTION_SECONDS"
  check "no lock wait, wake or allocation on the data thread under edits at a 64-frame quantum" \
    rt_audit_check contention --since "$since" --min-alive $((RT_CONTENTION_SECONDS / 2))
  pw-metadata -n settings 0 clock.force-quantum "${MIXYARD_PW_QUANTUM:-0}" > /dev/null
  kill "$play"; wait "$play" 2> /dev/null || true
  cli node edit FxOut remove
  cli node edit Fx remove
  sleep 1

  # Every effect's own callback ran through the windows above, and more than
  # half of the 64-frame window's cycles happened: without the forced quantum
  # the whole case runs only a fraction of that.
  min_cycles=$((RT_CONTENTION_SECONDS * RATE / 64 / 2))
  for id in "gain:$gain" "rnnoise:$rnnoise" "bleep:$bleep"; do
    cycles=$(rt_cycles "${id#*:}")
    check "the ${id%%:*} filter's callback ran at least $min_cycles cycles (${cycles:-no count logged})" \
      test "${cycles:-0}" -ge "$min_cycles"
  done
}
