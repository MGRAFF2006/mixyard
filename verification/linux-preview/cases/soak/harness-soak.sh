#!/bin/bash
# Soak mechanism self-test (not acceptance test 7): keeps playback into
# ci_hw_sink and the fake mic running for MIXYARD_SOAK_SECONDS while sampling
# xruns and RSS of pipewire and wireplumber, then checks the bounds and that
# the mic signal is still bit-exact. Acceptance 7 copies this shape and adds
# the worker's PID and its own bounds.
#
# Bounds (environment): MIXYARD_SOAK_MAX_XRUNS (default 10),
# MIXYARD_SOAK_MAX_RSS_GROWTH_KIB (default 16384).
source "$MIXYARD_HARNESS/lib.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE
seconds=${MIXYARD_SOAK_SECONDS:-0}
[ "$seconds" -gt 0 ] || fail "MIXYARD_SOAK_SECONDS must be > 0 for soak cases"

pwh stream --signal ramp | "${RAW_PW_CAT[@]}" --playback --target 0 \
  -P '{ node.name=harness.soak.play }' - > soak-play.log 2>&1 &
player=$!
pwh wait-node harness.soak.play > /dev/null || fail "soak player did not appear"
pwh link harness.soak.play ci_hw_sink > /dev/null || fail "could not link the soak player"
pw-record --target 0 --format f32 --rate "$R" --channels 2 \
  -P '{ node.name=harness.soak.rec }' /dev/null > soak-rec.log 2>&1 &
recorder=$!
pwh wait-node harness.soak.rec > /dev/null || fail "soak recorder did not appear"
pwh link ci_hw_sink harness.soak.rec --monitor > /dev/null || fail "could not link the soak recorder"

pwh_bg sample-loop --out samples.jsonl --interval $((seconds >= 120 ? 10 : 2)) \
  --pid pipewire="$MIXYARD_PIPEWIRE_PID" --pid wireplumber="$MIXYARD_WIREPLUMBER_PID" &
sampler=$!
note "soaking for ${seconds}s"
sleep "$seconds"
pwh sample --pid pipewire="$MIXYARD_PIPEWIRE_PID" --pid wireplumber="$MIXYARD_WIREPLUMBER_PID" > last-sample.json
kill "$sampler"
wait "$sampler" || true

pwh gen mic.wav --signal mic --seconds 3 --rate "$R" > /dev/null
record_frames ci_hw_source mic-cap.wav $((R * 3 / 2))
check "mic still bit-exact after the soak" pwh compare --expected mic.wav --captured mic-cap.wav --max-offset 32768 --min-frames "$R"

kill "$player" "$recorder"
wait || true  # also reaps the signal generator feeding the player
warmup=$((seconds / 4 < 30 ? seconds / 4 : 30))
check "bounded xruns and RSS growth" pwh soak-check samples.jsonl --warmup "$warmup" \
  --min-duration $((seconds - warmup - 20)) --max-xruns "${MIXYARD_SOAK_MAX_XRUNS:-10}" \
  --max-rss-growth-kib "${MIXYARD_SOAK_MAX_RSS_GROWTH_KIB:-16384}"
