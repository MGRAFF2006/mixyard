#!/bin/bash
# Harness self-test: the isolated session, fake hardware and every helper work
# on this lane, and each check is shown to fail on a deliberately wrong input
# (negative controls), so a broken harness cannot pass silently.
source "$MIXYARD_HARNESS/lib.sh"
cd "$CASE_OUT"
R=$MIXYARD_PW_RATE

note "session and fake hardware"
check "ci_hw_sink is an Audio/Sink" pwh nodes --prop node.name=ci_hw_sink --prop media.class=Audio/Sink --expect-count 1
check "ci_hw_source is an Audio/Source" pwh nodes --prop node.name=ci_hw_source --prop media.class=Audio/Source --expect-count 1
check "fake devices are the defaults" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
check "no Mixyard-owned objects" pwh assert-no-owned

note "playback into ci_hw_sink, recorded from its monitor, is bit-exact"
pwh gen ramp.wav --signal ramp --seconds 4 --rate "$R" > /dev/null
pwh gen mic.wav --signal mic --seconds 3 --rate "$R" > /dev/null
record_start ci_hw_sink sink.wav --monitor
play_into ci_hw_sink ramp.wav
check "player is linked into ci_hw_sink" pwh links --to ci_hw_sink --expect-count 2
check "no owned node is linked into ci_hw_sink" pwh assert-not-linked ci_hw_sink
# Stop recording before the player reaches the end of its file: pw-play 1.0.5
# delivers its last quanta late, after a silent gap.
record_stop $((R * 3))
wait "$PLAY_PID"
check "sink monitor == ramp, exact" pwh compare --expected ramp.wav --captured sink.wav --min-frames $((R * 5 / 2))
pwh compare --expected ramp.wav --captured sink.wav --min-frames $((R * 5 / 2)) > sink-compare.json
onset=$(json_get onset_frame < sink-compare.json)
check "stats on the capture" pwh stats --captured sink.wav

note "negative controls: the comparison helpers detect wrong expectations"
expect_fail "wrong gain (0.5)" pwh compare --expected ramp.wav --captured sink.wav --gain 0.5
expect_fail "wrong signal (mic instead of ramp)" pwh compare --expected mic.wav --captured sink.wav --max-offset 32768
expect_fail "too few frames for --min-frames" pwh compare --expected ramp.wav --captured sink.wav --min-frames $((R * 10))
expect_fail "onset later than --max-onset" pwh compare --expected ramp.wav --captured sink.wav --max-onset -1
python3 - "$onset" "$R" <<'EOF2'
import array, os, sys
sys.path.insert(0, os.environ["MIXYARD_HARNESS"])
import pwh
onset, rate = int(sys.argv[1]), int(sys.argv[2])
r, ch, s = pwh.read_wav("sink.wav")
zeros = lambda n: array.array("f", [0.0] * n * ch)
# A 1024-frame silent gap after which the signal continues: a dropout.
at = (onset + rate // 2) * ch
pwh.write_wav("gap.wav", s[:at] + zeros(1024) + s[at:], r, ch)
# The ramp scaled by exactly 0.5 (positive gain control).
pwh.write_wav("half.wav", array.array("f", [v * 0.5 for v in s]), r, ch)
# Link setup (finding R2): R arrives 500 frames after L. Allowed.
ramp = pwh.signal_samples("ramp", 0, 3 * rate)
lagging = array.array("f", ramp)
for i in range(1, 500 * ch, ch):
    lagging[i] = 0.0
pwh.write_wav("lagging-channel.wav", zeros(1000) + lagging, r, ch)
# 2000 frames of the wrong signal, then the right one: wrong data inside the
# settle window must fail.
pwh.write_wav("wrong-settle.wav", zeros(1000) + pwh.signal_samples("mic", 0, 2000) + ramp[2000 * ch:], r, ch)
# A short burst, silence, then the signal resumes with the silent frames' worth
# lost, all inside the settle window: a dropout that lost data.
pwh.write_wav("lost-in-settle.wav", zeros(100) + ramp[:10 * ch] + zeros(1000) + ramp[1010 * ch:], r, ch)
# Mono: channel count differs from the stereo expectation.
pwh.write_wav("mono.wav", array.array("f", ramp[0::2]), r, 1)
# A truncated WAV: the helpers must report an error (2), not a failed check (1).
with open("ramp.wav", "rb") as f:
    head = f.read(30)
with open("truncated.wav", "wb") as f:
    f.write(head)
EOF2
expect_fail "a silent gap (dropout)" pwh compare --expected ramp.wav --captured gap.wav --min-frames "$R"
check "the same gap is accepted with --max-gaps 1" pwh compare --expected ramp.wav --captured gap.wav --min-frames "$R" --max-gaps 1
check "the capture halved == ramp with --gain 0.5" pwh compare --expected ramp.wav --captured half.wav --gain 0.5 --min-frames $((R * 5 / 2))
check "one channel lagging at link setup is accepted" pwh compare --expected ramp.wav --captured lagging-channel.wav --min-frames $((R * 2))
expect_fail "wrong signal inside the settle window" pwh compare --expected ramp.wav --captured wrong-settle.wav --min-frames "$R"
expect_fail "frames lost inside the settle window" pwh compare --expected ramp.wav --captured lost-in-settle.wav --min-frames "$R"
expect_error() {
  local desc=$1 rc=0
  shift
  "$@" || rc=$?
  [ "$rc" = 2 ] || fail "$desc gave rc=$rc, want 2 (error, not a failed check)"
  note "ok: $desc is an error (rc 2)"
}
expect_error "a truncated WAV" pwh silence --captured truncated.wav
expect_error "a channel-count mismatch" pwh compare --expected ramp.wav --captured mono.wav
expect_error "--src-port without --dst-port" pwh link ci_hw_sink ci_hw_sink --monitor --src-port monitor_FL
bad=$((onset + R))
pwh mutate --captured sink.wav --out one-sample.wav --frame "$bad" --channel 1 --value 0.123 > /dev/null
expect_fail "one corrupted sample" pwh compare --expected ramp.wav --captured one-sample.wav
pwh compare --expected ramp.wav --captured one-sample.wav > one-sample.json || true
[ "$(json_get first_mismatch.frame < one-sample.json)" = "$bad" ] ||
  fail "corrupted sample reported at the wrong frame (want $bad): $(cat one-sample.json)"
note "ok: corrupted sample reported at frame $bad"
pwh mutate --captured sink.wav --out nan.wav --frame "$bad" --value nan > /dev/null
expect_fail "one NaN sample" pwh compare --expected ramp.wav --captured nan.wav
expect_fail "NaN in stats" pwh stats --captured nan.wav
expect_fail "sound is not silence" pwh silence --captured sink.wav
pwh gen empty.wav --seconds 0 --rate "$R" > /dev/null
expect_fail "an empty recording is not silence" pwh silence --captured empty.wav

note "an idle sink monitor is exact silence"
record_frames ci_hw_sink idle.wav "$R" --monitor
check "idle monitor is silence" pwh silence --captured idle.wav --min-frames "$R"

note "ci_hw_source delivers the known mic signal"
record_frames ci_hw_source mic-cap.wav $((R * 3 / 2))
check "mic == mic signal, exact" pwh compare --expected mic.wav --captured mic-cap.wav --max-offset 32768 --min-frames "$R"
expect_fail "mic is not the playback ramp" pwh compare --expected ramp.wav --captured mic-cap.wav --max-offset 32768

note "negative controls: pw-dump queries detect owned objects, links and defaults"
pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=mixyard.selftest.sink.fake
  media.class=Audio/Sink mixyard.owner=selftest audio.position=[FL FR] object.linger=true
  priority.session=5000 priority.driver=5000 }" > /dev/null
pwh wait-node mixyard.selftest.sink.fake > fake.json || fail "fake owned sink did not appear"
fake_id=$(json_get nodes.0.id < fake.json)
expect_fail "an owned node remains" pwh assert-no-owned
pwh link mixyard.selftest.sink.fake ci_hw_sink --monitor > /dev/null || fail "could not link the fake owned sink"
expect_fail "an owned node is linked into ci_hw_sink" pwh assert-not-linked ci_hw_sink
# Link, unlink and re-link repeatedly (what a "keeps getting re-linked" test does).
for n in 1 2 3; do
  check "unlink #$n" pwh unlink mixyard.selftest.sink.fake ci_hw_sink
  check "nothing from the fake sink into ci_hw_sink #$n" pwh links --from mixyard.selftest.sink.fake --to ci_hw_sink --expect-count 0
  pwh link mixyard.selftest.sink.fake ci_hw_sink --monitor > /dev/null || fail "re-link #$n"
  check "re-linked #$n" pwh links --from mixyard.selftest.sink.fake --to ci_hw_sink --expect-count 2
done
pwh unlink mixyard.selftest.sink.fake ci_hw_sink > /dev/null
pwh link mixyard.selftest.sink.fake ci_hw_sink --monitor --src-port monitor_FL --dst-port playback_FR > /dev/null ||
  fail "single-port link"
check "single-port link FL -> FR" pwh links --from mixyard.selftest.sink.fake --to ci_hw_sink --expect-count 1
expect_fail "unlink of a link that does not exist" pwh unlink ci_hw_sink mixyard.selftest.sink.fake
# Priority 5000 beats ci_hw_sink, so WirePlumber makes the fake owned sink the
# default; the defaults check must then fail.
default_sink() { pwh defaults | json_get sink.default; }
for _ in $(seq 50); do [ "$(default_sink)" = mixyard.selftest.sink.fake ] && break; sleep 0.2; done
[ "$(default_sink)" = mixyard.selftest.sink.fake ] || fail "WirePlumber did not pick the priority-5000 fake sink"
expect_fail "an owned node is the default sink" pwh defaults
pw-cli destroy "$fake_id" > /dev/null
for _ in $(seq 50); do pwh defaults --expect-sink ci_hw_sink > /dev/null && break; sleep 0.2; done
check "fake owned sink and its links are gone" pwh assert-no-owned
check "ci_hw_sink is the default again" pwh defaults --expect-sink ci_hw_sink --expect-source ci_hw_source
check "nothing linked into ci_hw_sink" pwh links --to ci_hw_sink --expect-count 0

note "xrun and RSS sampling"
check "one sample" pwh sample --pid pipewire="$MIXYARD_PIPEWIRE_PID" --pid wireplumber="$MIXYARD_WIREPLUMBER_PID"
pwh_bg sample-loop --out samples.jsonl --interval 1 \
  --pid pipewire="$MIXYARD_PIPEWIRE_PID" --pid wireplumber="$MIXYARD_WIREPLUMBER_PID" &
sampler=$!
sleep 8
kill "$sampler"
wait "$sampler" || true
check "soak check over 8 s" pwh soak-check samples.jsonl --warmup 0 --min-duration 2 --max-xruns 1000 --max-rss-growth-kib 65536
expect_fail "RSS growth above a negative bound" pwh soak-check samples.jsonl --warmup 0 --max-xruns 1000 --max-rss-growth-kib -1
expect_fail "xruns above a negative bound" pwh soak-check samples.jsonl --warmup 0 --max-xruns -1 --max-rss-growth-kib 65536
expect_fail "too short for --min-duration" pwh soak-check samples.jsonl --warmup 0 --min-duration 3600 --max-xruns 1000
note "self-test passed"
