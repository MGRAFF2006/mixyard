# Mix matrix cases for run.sh, driven through the daemon's CLI (its IPC socket).
#
# Expects from run.sh and lib.sh: RATE, AMP, SECONDS_PER_CAPTURE, CAPTURE_FRAMES,
# CASE_OUT, cli, capture_level, play_into, record_start, record_stop, record_frames,
# wait_node, check, level_check, expect_fail, pwh_ok, pwh_quiet.
#
# The oracle is the audio: each source plays one tone, and a mix must carry each tone
# at AMP * 10^(dB/20) of its send (within 0.01 dB), or not at all when there is no send.
# Expected levels come from the dB values this file sets, never from the daemon.
#
# Checks on captured levels go through level_check (lib.sh). There are no retries:
# any deviation, including a dropout, fails the run.

# Four sources, 800 Hz apart, so a tone that stops mid-second leaks less than the
# 0.01 dB tolerance into its neighbours.
M_FREQ_alpha=300
M_FREQ_bravo=1100
M_FREQ_charlie=1900
M_FREQ_delta=2700
M_FREQ_echo=3500  # the source case 6 adds while Mon records
M_SOURCES="alpha bravo charlie delta"
M_MIXES="mon rec aux"
M_TOL=0.00115     # 0.01 dB as a relative amplitude error
M_FLOOR=3.1e-6    # AMP at -90 dB: an absent send must stay below this

# Send levels in dB, "-" for no send. Kept in step with the daemon by the cases.
declare -A M_DB=(
  [mon.alpha]=0 [mon.bravo]=-6 [mon.charlie]=- [mon.delta]=-20
  [rec.alpha]=- [rec.bravo]=0 [rec.charlie]=0 [rec.delta]=-3.5
  [aux.alpha]=-12 [aux.bravo]=- [aux.charlie]=-40 [aux.delta]=12
)

title() { python3 -c 'import sys; print(sys.argv[1].capitalize())' "$1"; }
db_gain() { python3 -c "import sys; print($AMP * 10 ** (float(sys.argv[1]) / 20))" "$1"; }
freq() { eval echo "\$M_FREQ_$1"; }

# m_expect MIX [SOURCE...]: --expect arguments for the tones of MIX, from M_DB
# (all sources unless named).
m_expect() {
  local mix=$1 src db
  shift
  for src in ${*:-$M_SOURCES}; do
    db=${M_DB[$mix.$src]}
    if [ "$db" = - ]; then
      printf -- '--expect %s=0 ' "$(freq "$src")"
    else
      printf -- '--expect %s=%s ' "$(freq "$src")" "$(db_gain "$db")"
    fi
  done
}

# m_sounding MIX SOURCE...: the named sources that have a send in MIX.
m_sounding() {
  local mix=$1 src
  shift
  for src in "$@"; do
    [ "${M_DB[$mix.$src]}" = - ] || printf '%s ' "$src"
  done
}

# m_record_mixes LABEL MIX...: records the mixes at the same time into LABEL-MIX.wav.
m_record_mixes() {
  m_record_mixes_while "$1" : "${@:2}"
}

# m_record_mixes_while LABEL COMMAND MIX...: like m_record_mixes, running COMMAND
# one second into the captures.
m_record_mixes_while() {
  local label=$1 action=$2 mix pids=() wavs=() i
  shift 2
  for mix in "$@"; do
    record_start "mixyard_$mix" "$CASE_OUT/$label-$mix.wav" --monitor
    pids+=("$REC_PID") wavs+=("$REC_WAV")
  done
  if [ "$action" != : ]; then
    sleep 1
    eval "$action"
  fi
  for i in "${!pids[@]}"; do
    REC_PID=${pids[$i]} REC_WAV=${wavs[$i]}
    record_stop "$CAPTURE_FRAMES"
  done
}

# m_check_levels LABEL MIX [SOURCE...]: the tones of MIX in LABEL-MIX.wav at their levels.
m_check_levels() {
  local label=$1 mix=$2
  shift 2
  LEVELS_JSON+=("$CASE_OUT/levels-$label-$mix.json")
  # shellcheck disable=SC2046 # m_expect prints separate arguments
  pwh_ok "levels-$label-$mix" levels --captured "$CASE_OUT/$label-$mix.wav" --rel-tol "$M_TOL" \
    --floor "$M_FLOOR" --min-seconds "$SECONDS_PER_CAPTURE" $(m_expect "$mix" "$@")
}

# m_capture_and_check LABEL MIX...: record the mixes together, then check every tone.
m_capture_and_check() {
  local label=$1 mix
  shift
  m_record_mixes "$label" "$@"
  for mix in "$@"; do
    m_check_levels "$label" "$mix" || return 1
  done
}

m_play() {
  play_into "mixyard_$1" "$CASE_OUT/tone-$1.wav"
  eval "M_PLAY_$1=\$PLAY_PID"
}

m_stop_players() {
  local src pid
  for src in $M_SOURCES echo; do
    pid=$(eval echo "\${M_PLAY_$src:-}")
    [ -n "$pid" ] || continue
    kill "$pid" 2> /dev/null || true
    wait "$pid" 2> /dev/null || true
  done
}

# m_restart_players: Alpha, Bravo and Delta play their tones from the start again: into the new
# matrix after an engine reset (the players' links went with the old nodes), or because the tones
# would end before the cases that follow do.
m_restart_players() {
  local src
  m_stop_players
  for src in alpha bravo delta; do
    m_play "$src"
  done
}

# m_send_mute: Alpha is the only send in Solo; mute it mid-capture. The
# recorder is linked before the 1.5 s wait, so the tone must be at full level
# for 800 ms before the fade. The rest of the wait covers the capture's start
# (a quantum or more of silence). The capture's size just before the command
# anchors the fade: it may not start before that frame.
m_send_mute() {
  local bytes
  cli mix set-send-mute Alpha Solo false
  sleep 0.5
  record_start mixyard_solo "$CASE_OUT/send-mute.wav" --monitor
  sleep 1.5
  bytes=$(stat -c %s "$REC_WAV")
  cli mix set-send-mute Alpha Solo true
  record_stop "$CAPTURE_FRAMES"
  pwh_ok "click-send-mute" click --captured "$CASE_OUT/send-mute.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --ramp-ms 10 --max-ratio 2 --min-zero-frames "$RATE" --min-full-ms 800 \
    --command-bytes "$bytes" --command-max-ms 200
}

# m_send_remove: Alpha is the only send in Solo; remove the send mid-capture,
# then add it back.
m_send_remove() {
  local bytes
  record_start mixyard_solo "$CASE_OUT/send-remove.wav" --monitor
  sleep 1.5
  bytes=$(stat -c %s "$REC_WAV")
  cli mix remove-send Alpha Solo
  record_stop "$CAPTURE_FRAMES"
  cli mix add-send Alpha Solo 0
  sleep 0.5
  pwh_ok "click-send-remove" click --captured "$CASE_OUT/send-remove.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --ramp-ms 10 --max-ratio 2 --min-zero-frames "$RATE" --min-full-ms 800 \
    --command-bytes "$bytes" --command-max-ms 200
}

# m_live_add: while Mon records, add a source with a send into Mon and a target
# with a new mix.
m_live_add() {
  record_start mixyard_mon "$CASE_OUT/live-add.wav" --monitor
  sleep 1
  cli node create virtual-source Echo
  cli node create virtual-target Extra
  wait_node mixyard_echo > /dev/null || fail "mixyard_echo did not appear"
  wait_node mixyard_extra > /dev/null || fail "mixyard_extra did not appear"
  cli mix add-send Echo Mon -6
  cli mix add-send Alpha Extra 0
  record_stop "$CAPTURE_FRAMES"
  # Echo's tone starts only now: a tone starting mid-second leaks above the
  # -90 dB floor of the absent send. The next check hears Echo in Mon.
  play_into mixyard_echo "$CASE_OUT/tone-echo.wav"
  M_PLAY_echo=$PLAY_PID
  LEVELS_JSON+=("$CASE_OUT/levels-live-add.json")
  # shellcheck disable=SC2046
  pwh_ok levels-live-add levels --captured "$CASE_OUT/live-add.wav" --rel-tol "$M_TOL" \
    --floor "$M_FLOOR" --min-seconds "$SECONDS_PER_CAPTURE" $(m_expect mon) &&
    pwh_ok zero-runs-live-add zero-runs --captured "$CASE_OUT/live-add.wav" --max-run 1
}

# m_loss: while Rec, Aux and Gone (which plays only Charlie) record, remove Charlie.
m_loss() {
  local mix
  m_record_mixes_while loss "cli node edit Charlie remove" rec aux gone
  pwh_ok click-loss click --captured "$CASE_OUT/loss-gone.wav" --freq "$M_FREQ_charlie" \
    --amplitude "$AMP" --ramp-ms 10 --max-ratio 2 --min-zero-frames "$RATE" --min-full-ms 500 || return 1
  # Only the sources that still sound: in the second of the loss, the lost tone's
  # end leaks into an absent-send measurement. The after-loss capture checks those.
  # Charlie is fitted but not checked; its 10 ms fade and the short tail after it
  # touch up to three adjacent 10 ms blocks, which may glitch on either channel.
  for mix in rec aux; do
    LEVELS_JSON+=("$CASE_OUT/levels-loss-$mix.json")
    # shellcheck disable=SC2046
    pwh_ok "levels-loss-$mix" levels --captured "$CASE_OUT/loss-$mix.wav" --rel-tol "$M_TOL" \
      --fit "$M_FREQ_charlie" --allow-glitches 6 --glitch-span 3 \
      --min-seconds "$SECONDS_PER_CAPTURE" $(m_expect "$mix" $(m_sounding "$mix" alpha bravo delta)) &&
      pwh_ok "zero-runs-loss-$mix" zero-runs --captured "$CASE_OUT/loss-$mix.wav" --max-run 1 ||
      return 1
  done
  # Negative control: 40 ms at 10 % gain on one channel, off the block grid,
  # is more wrong blocks than one loss accounts for.
  pwh_ok loss-dip-wav mutate --captured "$CASE_OUT/loss-rec.wav" --out "$CASE_OUT/loss-dip.wav" \
    --frame $((RATE / 2 + RATE / 200)) --frames $((RATE / 25)) --channel 1 --gain 0.1
  # shellcheck disable=SC2046
  expect_fail "levels detects a 40 ms drop of a surviving send during a loss" pwh_quiet negative-loss-dip levels \
    --captured "$CASE_OUT/loss-dip.wav" --rel-tol "$M_TOL" --fit "$M_FREQ_charlie" \
    --allow-glitches 6 --glitch-span 3 \
    --min-seconds "$SECONDS_PER_CAPTURE" $(m_expect rec $(m_sounding rec alpha bravo delta))
}

# m_lag CHANNEL: channel 0 is one channel (FL or FR) of the Ramp source as it
# enters the matrix (the source's monitor), channel 1 the same channel after the
# matrix and the Tap target. The ramp's right channel is -0.5 times its left, so
# the FR check also fails if the matrix fed the left channel to both sides. The
# player itself is not the reference: on PipeWire 1.4 the hop from a player into a
# virtual source node can add a quantum, which is not the matrix's.
m_lag() {
  local chan=$1 name=harness.rec.lag-$1 wav=$CASE_OUT/lag-$1.wav
  pw-record --target 0 -P "{ node.name=$name node.autoconnect=false }" --format f32 \
    --rate "$MIXYARD_PW_RATE" --channels 2 "$wav" > "$CASE_OUT/$name.log" 2>&1 &
  REC_PID=$! REC_WAV=$wav
  wait_node "$name" > /dev/null || fail "recorder $name did not appear"
  pwh link mixyard_ramp "$name" --monitor --src-port "monitor_$chan" --dst-port input_FL \
    > "$CASE_OUT/lag-link-source-$chan.json" ||
    { kill "$REC_PID"; fail "linking Ramp to $name: $(cat "$CASE_OUT/lag-link-source-$chan.json")"; }
  pwh link mixyard_tap "$name" --monitor --src-port "capture_$chan" --dst-port input_FR \
    > "$CASE_OUT/lag-link-tap-$chan.json" ||
    { kill "$REC_PID"; fail "linking Tap to $name: $(cat "$CASE_OUT/lag-link-tap-$chan.json")"; }
  record_stop "$CAPTURE_FRAMES"
  pwh_ok "lag-$chan" lag --captured "$wav" --frames $((RATE / 2))
}

# m_switch: while the Aux target records, switch it to the Rec mix. From two
# seconds into the capture on it carries Rec's tones at Rec's send levels (Aux's
# differ in every tone). The switch itself is not ramped (a ROADMAP item), so the
# second it falls in is not checked.
m_switch() {
  record_start mixyard_aux "$CASE_OUT/switch.wav" --monitor
  sleep 1
  cli node edit Aux set-target-mix Rec
  record_stop $((CAPTURE_FRAMES + 2 * RATE))
  cli node edit Aux set-target-mix Aux
  LEVELS_JSON+=("$CASE_OUT/levels-switch.json")
  # shellcheck disable=SC2046
  pwh_ok levels-switch levels --captured "$CASE_OUT/switch.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" \
    --skip 2 --min-seconds "$SECONDS_PER_CAPTURE" $(m_expect rec)
}

matrix_cases() {
  note "== 3. mix matrix: 3 mixes x 4 sources at their send levels (0.01 dB), mix-minus"
  local src mix key n
  for src in $M_SOURCES; do
    cli node create virtual-source "$(title "$src")"
  done
  # Each new target gets its own, empty mix with the target's name.
  for mix in $M_MIXES; do
    cli node create virtual-target "$(title "$mix")"
  done
  for n in $M_SOURCES $M_MIXES; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not appear"; done
  for key in "${!M_DB[@]}"; do
    [ "${M_DB[$key]}" = - ] && continue
    cli mix add-send "$(title "${key#*.}")" "$(title "${key%%.*}")" "${M_DB[$key]}"
  done
  for src in $M_SOURCES; do
    pwh tone "$CASE_OUT/tone-$src.wav" --tone "$(freq "$src")=$AMP" \
      --seconds $((25 * SECONDS_PER_CAPTURE + 120)) --rate "$RATE" > /dev/null
    m_play "$src"
  done
  pwh tone "$CASE_OUT/tone-echo.wav" --tone "$M_FREQ_echo=$AMP" \
    --seconds $((25 * SECONDS_PER_CAPTURE + 120)) --rate "$RATE" > /dev/null
  sleep 0.5
  level_check "Mon, Rec and Aux carry each source at its send level; absent sends below -90 dB" \
    m_capture_and_check matrix $M_MIXES
  expect_fail "levels detects a 0.02 dB error" \
    pwh_quiet negative-matrix-tolerance levels --captured "$CASE_OUT/matrix-rec.wav" --rel-tol "$M_TOL" \
    --expect "$M_FREQ_bravo=$(db_gain 0.02)"
  expect_fail "levels detects a send that should be absent" \
    pwh_quiet negative-matrix-absent levels --captured "$CASE_OUT/matrix-mon.wav" --floor "$M_FLOOR" \
    --expect "$M_FREQ_alpha=0"
  # Continuity and short faults on a real capture: a 24-frame gap, a skipped
  # 1024-frame buffer, one second at half gain, another tone mixed in, and
  # 10 ms at 95 % gain all fail.
  local mon=$CASE_OUT/matrix-mon.wav
  pwh_ok gap-wav mutate --captured "$mon" --out "$CASE_OUT/mon-gap.wav" \
    --frame $((RATE + RATE / 2)) --frames 24 --all-channels --value 0
  # shellcheck disable=SC2046
  expect_fail "levels detects a 24-frame silent gap" pwh_quiet negative-gap levels \
    --captured "$CASE_OUT/mon-gap.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)
  pwh_ok skip-wav mutate --captured "$mon" --out "$CASE_OUT/mon-skip.wav" \
    --frame $((RATE + RATE / 2)) --frames 1024 --skip
  # shellcheck disable=SC2046
  expect_fail "levels detects a skipped buffer" pwh_quiet negative-skip levels \
    --captured "$CASE_OUT/mon-skip.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)
  pwh_ok half-wav mutate --captured "$mon" --out "$CASE_OUT/mon-half.wav" \
    --frame $((RATE / 2)) --frames "$RATE" --all-channels --gain 0.5
  # shellcheck disable=SC2046
  expect_fail "levels detects one second at half gain" pwh_quiet negative-half levels \
    --captured "$CASE_OUT/mon-half.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)
  pwh_ok leak-wav mutate --captured "$mon" --out "$CASE_OUT/mon-leak.wav" \
    --frame 0 --frames $((RATE * 1000)) --all-channels --add-tone "700=$(db_gain -20)"
  # shellcheck disable=SC2046
  expect_fail "levels detects another signal mixed in" pwh_quiet negative-leak levels \
    --captured "$CASE_OUT/mon-leak.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)
  pwh_ok short-wav mutate --captured "$mon" --out "$CASE_OUT/mon-short.wav" \
    --frame $((RATE + RATE / 2)) --frames $((RATE / 100)) --all-channels --gain 0.95
  # shellcheck disable=SC2046
  expect_fail "levels detects 10 ms at 95 % gain" pwh_quiet negative-short levels \
    --captured "$CASE_OUT/mon-short.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)
  # A send that should be absent, heard at -80 dB for 10 ms only.
  pwh_ok blip-wav mutate --captured "$mon" --out "$CASE_OUT/mon-blip.wav" \
    --frame $((RATE + RATE / 2)) --frames $((RATE / 100)) --all-channels --add-tone "$M_FREQ_charlie=$(db_gain -80)"
  # shellcheck disable=SC2046
  expect_fail "levels detects an absent send heard for 10 ms" pwh_quiet negative-blip levels \
    --captured "$CASE_OUT/mon-blip.wav" --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon)

  note "== 4. one send change moves one tone in one mix"
  cli mix set-send-gain Bravo Rec -10
  M_DB[rec.bravo]=-10
  sleep 0.3
  level_check "only Bravo in Rec moved, to -10 dB" m_capture_and_check send-change $M_MIXES
  cli mix set-send-gain Bravo Rec 0
  M_DB[rec.bravo]=0
  sleep 0.3
  level_check "a target switched to another mix while it plays carries that mix's levels" m_switch
  sleep 0.3

  note "== 5. mutes: a muted send fades within 2x the ramp bound, then exact zeros"
  cli node create virtual-target Solo
  wait_node mixyard_solo > /dev/null || fail "mixyard_solo did not appear"
  cli mix add-send Alpha Solo 0
  check "muting the send fades without a click, then exact zeros" m_send_mute
  pwh tone "$CASE_OUT/hard-cut.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10 + 17)) > /dev/null
  expect_fail "click detects an unramped cut" \
    pwh_quiet negative-click click --captured "$CASE_OUT/hard-cut.wav" --freq "$M_FREQ_alpha" --amplitude "$AMP"
  pwh tone "$CASE_OUT/zero-cut.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --cut-zero > /dev/null
  pwh_ok zero-cut-mono mutate --captured "$CASE_OUT/zero-cut.wav" --out "$CASE_OUT/zero-cut-mono.wav" \
    --frame 0 --frames $((RATE * 3)) --channel 1 --value 0
  expect_fail "click detects an unramped cut at a zero crossing, one channel silent" \
    pwh_quiet negative-click-zero click --captured "$CASE_OUT/zero-cut-mono.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  pwh tone "$CASE_OUT/slow-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --fade-ms 100 > /dev/null
  expect_fail "click detects a fade ten times too long" \
    pwh_quiet negative-click-slow click --captured "$CASE_OUT/slow-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  pwh tone "$CASE_OUT/long-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --fade-ms 12 > /dev/null
  expect_fail "click detects a linear fade 20 % too long" \
    pwh_quiet negative-click-long click --captured "$CASE_OUT/long-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  pwh tone "$CASE_OUT/curved-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --fade-ms 10 --fade-power 2 > /dev/null
  expect_fail "click detects a 10 ms fade of the wrong shape" \
    pwh_quiet negative-click-curved click --captured "$CASE_OUT/curved-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  pwh tone "$CASE_OUT/dip-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --fade-ms 10 --dip 0.55:1.0:1.2 > /dev/null
  expect_fail "click detects a dip inside a 10 ms fade" \
    pwh_quiet negative-click-dip click --captured "$CASE_OUT/dip-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  pwh tone "$CASE_OUT/early-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 7 / 10)) --fade-ms 10 > /dev/null
  expect_fail "click detects a fade 300 ms before the mute command" \
    pwh_quiet negative-click-early click --captured "$CASE_OUT/early-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE" --min-full-ms 800
  # A fade with a full 800 ms before it, but 200 ms before the command: only
  # the command anchor (here at 1.2 s past the 56-byte header) catches it.
  pwh tone "$CASE_OUT/before-command.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame "$RATE" --fade-ms 10 > /dev/null
  pwh_ok before-command-plain click --captured "$CASE_OUT/before-command.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE" --min-full-ms 800 ||
    fail "the fade before the command must pass without an anchor (control)"
  expect_fail "click detects a fade before the command's capture frame" \
    pwh_quiet negative-click-anchor click --captured "$CASE_OUT/before-command.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE" --min-full-ms 800 \
    --command-bytes $((56 + RATE * 12 / 10 * 8))
  # A fade 300 ms after the command's capture frame: only the upper bound catches it.
  pwh tone "$CASE_OUT/late-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 15 / 10)) --fade-ms 10 > /dev/null
  pwh_ok late-fade-plain click --captured "$CASE_OUT/late-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE" --min-full-ms 800 --command-bytes $((56 + RATE * 12 / 10 * 8)) ||
    fail "the late fade must pass with only the lower bound (control)"
  expect_fail "click detects a fade 300 ms after the command's capture frame" \
    pwh_quiet negative-click-late click --captured "$CASE_OUT/late-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE" --min-full-ms 800 \
    --command-bytes $((56 + RATE * 12 / 10 * 8)) --command-max-ms 200
  pwh tone "$CASE_OUT/mono-fade.wav" --tone "$M_FREQ_alpha=$AMP" --seconds 3 --rate "$RATE" \
    --cut-frame $((RATE * 13 / 10)) --fade-ms 10 --channels 1 > /dev/null
  expect_fail "click detects a mono capture" \
    pwh_quiet negative-click-mono click --captured "$CASE_OUT/mono-fade.wav" --freq "$M_FREQ_alpha" \
    --amplitude "$AMP" --min-zero-frames "$RATE"
  cli mix set-send-mute Alpha Solo false
  sleep 0.5
  check "removing the send fades like a mute, then exact zeros" m_send_remove
  # Mute button A with no mixes chosen silences the source in every mix.
  cli node edit Alpha add-source-mute-target target-a
  sleep 0.3
  record_frames mixyard_solo "$CASE_OUT/button-mute.wav" "$CAPTURE_FRAMES" --monitor
  check "mute button gives exact zeros" \
    pwh_ok silence-button-mute silence --captured "$CASE_OUT/button-mute.wav" --min-frames $((SECONDS_PER_CAPTURE * RATE))
  cli node edit Alpha del-source-mute-target target-a
  cli node edit Solo set-target-mute-state muted
  sleep 0.3
  record_frames mixyard_solo "$CASE_OUT/target-mute.wav" "$CAPTURE_FRAMES" --monitor
  check "target mute gives exact zeros" \
    pwh_ok silence-target-mute silence --captured "$CASE_OUT/target-mute.wav" --min-frames $((SECONDS_PER_CAPTURE * RATE))
  cli node edit Solo set-target-mute-state unmuted
  sleep 0.3
  level_check "unmute restores the level" \
    capture_level mixyard_solo unmuted --rel-tol "$M_TOL" --expect "$M_FREQ_alpha=$(db_gain 0)"
  expect_fail "silence detects sound" pwh_quiet negative-silence silence --captured "$CASE_OUT/unmuted.wav"

  note "== 6. live add of a source and a mix: no gap in a running mix"
  level_check "Mon keeps every level and has no run of zeros while a source and a mix are added" m_live_add
  # shellcheck disable=SC2046
  level_check "Echo, added live, plays in Mon at -6 dB beside the others" capture_level mixyard_mon echo \
    --rel-tol "$M_TOL" --floor "$M_FLOOR" $(m_expect mon) --expect "$M_FREQ_echo=$(db_gain -6)"
  level_check "the new mix plays at once" capture_level mixyard_extra extra --rel-tol "$M_TOL" --floor "$M_FLOOR" \
    --expect "$M_FREQ_alpha=$(db_gain 0)" --expect "$M_FREQ_bravo=0"

  note "== 7. losing a source leaves the other sources untouched"
  cli node create virtual-target Gone
  wait_node mixyard_gone > /dev/null || fail "mixyard_gone did not appear"
  cli mix add-send Charlie Gone 0
  sleep 0.5
  level_check "Charlie fades out while it is removed; Rec and Aux keep the other sources, with no run of zeros" m_loss
  cli node edit Gone remove
  M_DB[rec.charlie]=- M_DB[aux.charlie]=-
  level_check "after the loss, Charlie is gone from Rec and Aux" m_capture_and_check after-loss rec aux

  note "== 8. no added latency: a 0 dB send is the same sample in the same cycle"
  cli node create virtual-source Ramp
  cli node create virtual-target Tap
  for n in mixyard_ramp mixyard_tap; do wait_node "$n" > /dev/null || fail "$n did not appear"; done
  cli mix add-send Ramp Tap 0
  pwh gen "$CASE_OUT/ramp.wav" --signal ramp --seconds $((3 * SECONDS_PER_CAPTURE + 30)) --rate "$RATE" > /dev/null
  play_into mixyard_ramp "$CASE_OUT/ramp.wav"
  local ramp_play=$PLAY_PID
  M_RAMP_PLAYER=$PLAY_NAME
  sleep 0.5
  check "Tap's left channel is a bit-exact copy of the Ramp source's at lag 0" m_lag FL
  check "Tap's right channel is a bit-exact copy of the Ramp source's at lag 0" m_lag FR
  kill "$ramp_play"; wait "$ramp_play" 2> /dev/null || true

  note "== 22. above full scale: the mix is neither clipped nor limited"
  cli mix set-send-gain Ramp Tap 6
  pwh tone "$CASE_OUT/tone-loud.wav" --tone "$M_FREQ_alpha=0.8" --seconds $((SECONDS_PER_CAPTURE + 30)) --rate "$RATE" > /dev/null
  play_into mixyard_ramp "$CASE_OUT/tone-loud.wav"
  sleep 0.5
  level_check "a tone at 0.8 through a +6 dB send leaves the mix at 1.596" capture_level mixyard_tap loud \
    --rel-tol "$M_TOL" --expect "$M_FREQ_alpha=$(python3 -c 'print(0.8 * 10 ** (6 / 20))')"
  kill "$PLAY_PID"; wait "$PLAY_PID" 2> /dev/null || true
}
