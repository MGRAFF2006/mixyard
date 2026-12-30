# Case 20, for run.sh --soak: the daemon under steady use for a long time.
#
# Expects what matrix.sh expects, and from run.sh DAEMON_PID, API and SOAK_MINUTES.

SOAK_WARMUP=120             # seconds until every kind of object has been made and freed often
SOAK_WARMUP_ROUNDS=10       # about the same time, in rounds
SOAK_MAX_RSS_GROWTH=8192    # KiB after that, over the whole run
SOAK_MAX_XRUNS_PER_MINUTE=6 # pw-top's ERR over every node; a shared runner has some of its own

# soak_round N: what a user does in a while: applications come and go, levels and mutes move, a mix
# and a source with changing effects are made, renamed and deleted, an output changes its mix, a UI opens and closes.
soak_round() {
  local n=$1 src pids=() ids=()
  rm -f "$CASE_OUT/soak-meters"
  for src in $M_SOURCES; do
    play_into "mixyard_$src" "$CASE_OUT/tone-$src.wav"
    pids+=("$PLAY_PID")
  done
  timeout 8 curl -sN -o "$CASE_OUT/soak-meters" -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H "Origin: $API" \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: c29hazEyMzQ1Njc4OTAxMg==' "$API/api/websocket/meter" &
  ids+=("$!")
  cli mix set-send-gain Alpha Mon $((-(n % 20)))
  cli mix set-send-mute Bravo Mon true
  cli mix create Soak
  cli mix add-send Alpha Soak -3
  cli node edit Rec set-target-mix Soak
  sleep 2
  cli mix set-send-mute Bravo Mon false
  cli node edit Rec set-target-mix Rec
  cli mix delete Soak
  cli node create virtual-source Guest
  fx_do preset Guest podcast
  fx_do set Guest input_gain $((n % 12)) eq_2_gain $((n % 9 - 4)) delay_on on
  cli mix add-send Guest Mon -6
  sleep 2
  fx_do preset Guest night
  cli node edit Guest rename Guest2
  [ $((n % 2)) = 0 ] || fx_do remove Guest2
  sleep 1
  cli node edit Guest2 remove
  sleep 1
  kill "${pids[@]}" 2> /dev/null || true
  wait "${pids[@]}" "${ids[@]}" 2> /dev/null || true
  grep -aq '"percent"' "$CASE_OUT/soak-meters" || fail "round $n: the UI's connection got no meters"
}

# soak_objects: the daemon's threads and open files while nothing plays and no UI is open. In use
# their number follows the clients, so only two quiet moments can be compared.
soak_objects() {
  sleep 5
  echo "$(ls "/proc/$DAEMON_PID/task" | wc -l) $(ls "/proc/$DAEMON_PID/fd" | wc -l)"
}

soak_case() {
  note "== 20. soak: $SOAK_MINUTES minutes of steady use"
  local src mix key n=0 end sampler before after duration=$((SOAK_MINUTES * 60))
  for src in $M_SOURCES; do
    cli node create virtual-source "$(title "$src")"
    pwh tone "$CASE_OUT/tone-$src.wav" --tone "$(freq "$src")=$AMP" --seconds $((20 + 4 * SECONDS_PER_CAPTURE)) --rate "$RATE" > /dev/null
  done
  for mix in $M_MIXES; do cli node create virtual-target "$(title "$mix")"; done
  for n in $M_SOURCES $M_MIXES; do wait_node "mixyard_$n" > /dev/null || fail "mixyard_$n did not appear"; done
  for key in "${!M_DB[@]}"; do
    [ "${M_DB[$key]}" = - ] || cli mix add-send "$(title "${key#*.}")" "$(title "${key%%.*}")" "${M_DB[$key]}"
  done
  # Effects at work on every source and output, set so that they leave the test tones' level alone.
  for n in $M_SOURCES $M_MIXES; do
    fx_do on "$(title "$n")"
    fx_do set "$(title "$n")" gate_on on gate_threshold -80 comp_on on comp_threshold 0 comp_knee 0 \
      limiter_on on limiter_ceiling 0 eq_on on eq_high_freq 20000 eq_high_gain 0
  done
  # Not through pwh: a function runs in a subshell, and killing that leaves the sampler behind.
  python3 -I "$MIXYARD_HARNESS/pwh.py" sample-loop --out "$CASE_OUT/soak-samples.jsonl" --interval 2 --pid "daemon=$DAEMON_PID" &
  sampler=$!
  n=0
  end=$((SECONDS + duration))
  while [ "$SECONDS" -lt "$end" ]; do
    n=$((n + 1))
    soak_round "$n"
    kill -0 "$DAEMON_PID" 2> /dev/null || fail "the daemon ended in round $n"
    [ "$n" != "$SOAK_WARMUP_ROUNDS" ] || before=$(soak_objects)
  done
  kill "$sampler"
  wait "$sampler" 2> /dev/null || true
  after=$(soak_objects)
  note "$n rounds; threads and open files at rest: ${before:-none} after $SOAK_WARMUP_ROUNDS, $after now"
  check "at rest the daemon holds as many threads and open files as before" test "$after" = "${before:-}"
  check "memory and xruns stay bounded" \
    pwh_ok soak soak-check "$CASE_OUT/soak-samples.jsonl" --warmup "$SOAK_WARMUP" \
    --min-duration $((duration - SOAK_WARMUP - 60)) --max-xruns $((SOAK_MINUTES * SOAK_MAX_XRUNS_PER_MINUTE)) \
    --max-rss-growth-kib "$SOAK_MAX_RSS_GROWTH"
  cat "$CASE_OUT/soak.json"
  M_DB[mon.alpha]=$((-(n % 20)))
  for src in $M_SOURCES; do m_play "$src"; done
  sleep 0.5
  level_check "afterwards every mix still carries its levels" m_capture_and_check soak $M_MIXES
}
