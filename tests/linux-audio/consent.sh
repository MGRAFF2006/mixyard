# Microphone consent, output arming, foreign links and link endpoints (cases 12-15), for run.sh.
#
# Expects from run.sh, lib.sh and matrix.sh: RATE, SECONDS_PER_CAPTURE, CAPTURE_FRAMES, CASE_OUT,
# BIN, API, cli, status_json, pw_id, pw_serial, recreated, engine_up, capture_level, record_start,
# record_stop, record_frames, play_into, wait_node, check, level_check, expect_fail, pwh_ok,
# pwh_quiet, db_gain, m_restart_players, M_TOL, M_FREQ_alpha, and from session.sh
# fake_hw_source_create / fake_hw_source_unplug.
#
# The oracles are the graph (pw-dump) and the audio: exact zeros where nothing may arrive, and
# where the microphone must arrive, an exact copy of its index-coded signal. The daemon's status
# is checked only for what it reports, never as proof that audio flows or not.

# How long a revoke or disarm may take to end the audio (the daemon's own work is milliseconds).
C_DEADLINE_MS=1000
C_DEADLINE_FRAMES=$((RATE * C_DEADLINE_MS / 1000))
C_FRAMES=$((SECONDS_PER_CAPTURE * RATE))
# Case 15: how much sound a link that landed on the wrong device may carry before Mixyard destroys
# it. Mixyard destroys it when it handles the link's registry global, and otherwise within one
# foreign-link pass (FOREIGN_LINK_TICK, 50 ms).
E_BOUND_MS=50
E_BOUND_FRAMES=$((RATE * E_BOUND_MS / 1000))

# c_link_ids FROM TO: ids of the links between two nodes, each named by node.name or, with a
# "desc:" prefix, by node.description (strip filters share their node.name).
c_link_ids() {
  pwh dump | python3 -c '
import json, sys
dump = json.load(sys.stdin)
def match(o, key):
    p = (o.get("info") or {}).get("props") or {}
    return p.get("node.description") == key[5:] if key.startswith("desc:") else p.get("node.name") == key
nodes = {o["id"]: o for o in dump if o.get("type") == "PipeWire:Interface:Node"}
src = {i for i, o in nodes.items() if match(o, sys.argv[1])}
dst = {i for i, o in nodes.items() if match(o, sys.argv[2])}
ids = [o["id"] for o in dump if o.get("type") == "PipeWire:Interface:Link"
       and o["info"].get("output-node-id") in src and o["info"].get("input-node-id") in dst]
print(" ".join(map(str, ids)))' "$1" "$2"
}

# c_attachment STRIP INDEX STATE: the daemon reports STATE for attachment INDEX of STRIP.
c_attachment() {
  status_json | python3 -c '
import json, sys
audio = json.load(sys.stdin)["audio"]
strip, index, want = sys.argv[1], int(sys.argv[2]), sys.argv[3]
devs = audio["profile"]["devices"]
ids = [x["description"]["id"] for side in ("sources", "targets") for kind in ("physical_devices", "virtual_devices")
       for x in devs[side][kind] if x["description"]["name"] == strip]
got = audio["attachments"].get(ids[0], []) if ids else []
print(f"{strip}[{index}]: {got}", file=sys.stderr)
sys.exit(not (index < len(got) and got[index] == want))' "$1" "$2" "$3"
}

# c_device_flag KIND NAME FIELD VALUE: the status device list shows FIELD (consented or armed).
c_device_flag() {
  status_json | python3 -c '
import json, sys
kind, name, field, want = sys.argv[1:5]
devs = [d for d in json.load(sys.stdin)["audio"]["devices"][kind] if d["name"] == name]
print(f"{name}: {[(d[field], d["serial"]) for d in devs]}", file=sys.stderr)
sys.exit(not (len(devs) == 1 and str(devs[0][field]).lower() == want))' "$1" "$2" "$3" "$4"
}

# c_foreign FIELD FROM TO [KIND]: status foreign_links.FIELD (links or removed) has a FROM -> TO
# entry (of KIND); with KIND "-", none.
c_foreign() {
  status_json | python3 -c '
import json, sys
field, src, dst = sys.argv[1:4]
kind = sys.argv[4] if len(sys.argv) > 4 else None
report = json.load(sys.stdin)["audio"]["foreign_links"]
found = [x for x in report[field] if x["from_name"] == src and x["to_name"] == dst]
print(json.dumps(report), file=sys.stderr)
if kind == "-":
    sys.exit(bool(found))
sys.exit(not found or (kind is not None and any(x["kind"] != kind for x in found)))' "$@"
}

# c_listed KIND NAME: waits (up to 10 s) until the daemon lists a usable device NAME of KIND.
c_listed() {
  local _
  for _ in $(seq 50); do
    status_json | python3 -c '
import json, sys
devs = json.load(sys.stdin)["audio"]["devices"][sys.argv[1]]
sys.exit(not any(d["name"] == sys.argv[2] and d["is_usable"] for d in devs))' "$1" "$2" && return 0
    sleep 0.2
  done
  echo "the daemon does not list $1 $2" >&2
  return 1
}

# c_mic_copy LABEL: Ctap carries the microphone, as an exact copy of its signal.
c_mic_copy() {
  record_frames mixyard_ctap "$CASE_OUT/$1.wav" "$CAPTURE_FRAMES" --monitor || return 1
  # The signal repeats every 32768 frames, so this covers any phase of the running mic. The
  # recorder's two port links can start a quantum apart; its first 4096 frames are skipped.
  pwh gen "$CASE_OUT/mic-expected.wav" --signal mic --seconds $((SECONDS_PER_CAPTURE + 2)) --rate "$RATE" > /dev/null
  pwh_ok "compare-$1" compare --expected "$CASE_OUT/mic-expected.wav" --captured "$CASE_OUT/$1.wav" \
    --from-frame 4096 --max-offset 32768 --min-frames $((C_FRAMES - 4096))
}

# c_silent NODE LABEL: NODE's monitor is exact zeros for a whole capture.
c_silent() {
  record_frames "$1" "$CASE_OUT/$2.wav" "$CAPTURE_FRAMES" --monitor || return 1
  pwh_ok "silence-$2" silence --captured "$CASE_OUT/$2.wav" --min-frames "$C_FRAMES"
}

# c_unlinked_within FROM TO: no link FROM -> TO (either may be empty for "any") within the deadline,
# measured from C_T0 (ms).
c_unlinked_within() {
  local args=() elapsed
  [ -n "$1" ] && args+=(--from "$1")
  [ -n "$2" ] && args+=(--to "$2")
  local unlinked
  while :; do
    unlinked=0
    pwh links "${args[@]}" --expect-count 0 > "$CASE_OUT/unlinked-within.json" 2> /dev/null && unlinked=1
    # Timed when the look has finished: a look that ends after the deadline proves nothing, even
    # if it found the links gone.
    elapsed=$(($(date +%s%3N) - C_T0))
    [ "$elapsed" -le "$C_DEADLINE_MS" ] || { cat "$CASE_OUT/unlinked-within.json" >&2; return 1; }
    [ "$unlinked" -eq 1 ] && break
    sleep 0.05
  done
  note "unlinked within $elapsed ms"
}

# c_race SOURCE TARGET COMMAND...: drops the managed link SOURCE -> TARGET from outside, then sends
# COMMAND, while the daemon is still recovering other dropped links: each recovery waits 100 ms
# and blocks the daemon's loop, and a waiting command goes before a waiting link event. So the
# daemon handles COMMAND before its recovery of SOURCE -> TARGET (#153). The other links are the
# sources' and Mon's matrix links, which the daemon recovers.
c_race() {
  local ids busy=() n rc=0 id
  ids=$(c_link_ids "$1" "$2")
  [ -n "$ids" ] || { echo "no link from $1 to $2" >&2; return 1; }
  for n in alpha bravo delta; do busy+=($(c_link_ids "mixyard_$n" mixyard_matrix)); done
  busy+=($(c_link_ids mixyard_matrix mixyard_mon))
  [ "${#busy[@]}" -ge 6 ] || { echo "too few matrix links to drop: ${busy[*]}" >&2; return 1; }
  shift 2
  for id in "${busy[@]}" $ids; do pw-cli destroy "$id" > /dev/null || rc=1; done
  "$BIN/mixyard-client" "$@" >> "$CASE_OUT/client.log" 2>&1 || rc=1
  # Leave the recoveries time to act.
  sleep 2
  return $rc
}

c_new_serial() { [ "$(pw_serial ci_hw_source)" != "$1" ]; }
# c_listing KIND DEVICE: the id of the daemon's current listing of DEVICE.
c_listing() {
  status_json | python3 -c '
import json, sys
kind, name = sys.argv[1:3]
print([d["id"] for d in json.load(sys.stdin)["audio"]["devices"][kind] if d["name"] == name][0])' "$1" "$2"
}
# c_grant_as COMMAND DEVICE LISTING OUT: send COMMAND (SetMicConsent or SetOutputArmed) with
# DEVICE's node id, but the listing id LISTING (#167, #189); the daemon's answer goes to OUT.
c_grant_as() {
  curl -s -X POST -H 'Content-Type: application/json' \
    --data "{\"Pipewire\":{\"$1\":[$(pw_id "$2"),\"$3\",true]}}" "$API/api/command" > "$4"
}
c_both_linked() {
  pwh links --to ci_hw_sink --from-owned --min-count 2 > /dev/null &&
    pwh links --from ci_hw_source --min-count 2 > /dev/null
}
c_no_app_reports() {
  status_json | python3 -c '
import json, sys
r = json.load(sys.stdin)["audio"]["foreign_links"]["links"]
sys.exit(any((x[end] or "").startswith("harness.") for x in r for end in ("from_name", "to_name")))'
}

# c_misdirected KIND STRIP: case 15 for one kind of output strip. STRIP plays Alpha into
# ci_hw_decoy; arming the decoy makes a link that lands on ci_hw_victim (the fault hook).
c_misdirected() {
  local kind=$1 strip=$2 label=e-$2 victim from
  victim=$(pw_id ci_hw_victim)
  cli node create "$kind" "$strip"
  if [ "$kind" = virtual-target ]; then
    wait_node "mixyard_${strip,,}" > /dev/null || fail "mixyard_${strip,,} did not appear"
  fi
  cli mix add-send Alpha "$strip" 0
  cli node edit "$strip" attach-physical-node "$(pw_id ci_hw_decoy)"
  sleep 0.5
  check "$strip: before arming nothing is linked into ci_hw_victim" \
    pwh_ok "$label-before" links --to ci_hw_victim --expect-count 0
  # Only what the daemon logs from here on counts.
  from=$(($(wc -l < "$DAEMON_LOG") + 1))
  record_start ci_hw_victim "$CASE_OUT/$label.wav" --monitor
  record_wait "$RATE"
  C_T0=$(date +%s%3N)
  # The destroyed link fails the arming, so the command reports an error (checked below).
  "$BIN/mixyard-client" arm ci_hw_decoy > "$CASE_OUT/$label-arm.log" 2>&1 || true
  check "$strip: no link into ci_hw_victim within ${C_DEADLINE_MS} ms of arming" c_unlinked_within "" ci_hw_victim
  record_stop "$CAPTURE_FRAMES"
  tail -n +"$from" "$DAEMON_LOG" > "$CASE_OUT/$label.log"
  # The graph check alone would pass if the link never existed: the log shows it was made, and
  # destroyed for joining the victim.
  check "$strip: the daemon asked PipeWire for ci_hw_victim's port" \
    grep -q "Fault injection: asking PipeWire for ci_hw_victim's port" "$CASE_OUT/$label.log"
  check "$strip: and destroyed the link that landed on ci_hw_victim (node $victim)" \
    grep -Eq "Destroying link [0-9]+: it joins ActualEnds \{.*input_node: $victim," "$CASE_OUT/$label.log"
  check "$strip: ci_hw_victim got at most ${E_BOUND_MS} ms of sound" \
    pwh_ok "$label" sound-frames --captured "$CASE_OUT/$label.wav" --max-frames "$E_BOUND_FRAMES" \
    --min-frames "$C_FRAMES"
  expect_fail "a capture of an armed output has more than ${E_BOUND_MS} ms of sound" \
    pwh_quiet "$label-control" sound-frames --captured "$CASE_OUT/a-armed.wav" \
    --max-frames "$E_BOUND_FRAMES" --min-frames 1
  sleep 0.5
  check "$strip: afterwards nothing is linked into ci_hw_victim" \
    pwh_ok "$label-after" links --to ci_hw_victim --expect-count 0
  check "$strip: ci_hw_victim gets exact silence" c_silent ci_hw_victim "$label-after"
  # The failed link withdraws the decoy's arming, as any failed link to a real device does.
  check "$strip: arming reports the failed link" \
    grep -q "ci_hw_decoy\" failed, so it was disarmed again" "$CASE_OUT/$label-arm.log"
  check "$strip: status says ci_hw_decoy is disarmed" c_device_flag Target ci_hw_decoy armed false
  check "$strip: nothing is linked into ci_hw_decoy" pwh_ok "$label-decoy" links --to ci_hw_decoy --expect-count 0
  cli node edit "$strip" remove
}

consent_cases() {
  note "== 12. microphone consent: nothing captured before consent, revoked within ${C_DEADLINE_MS} ms"
  cli node create physical-source Cmic
  cli node create virtual-target Ctap
  wait_node mixyard_ctap > /dev/null || fail "mixyard_ctap did not appear"
  cli mix add-send Cmic Ctap 0
  cli node edit Cmic attach-physical-node "$(pw_id ci_hw_source)"
  sleep 0.5
  check "attached without consent: nothing is linked from ci_hw_source" \
    pwh_ok c-no-consent links --from ci_hw_source --expect-count 0
  check "and no capture bridge exists" \
    pwh_ok c-no-bridge nodes --prop node.name=mixyard.bridge-get.ci_hw_source --expect-count 0
  check "attached without consent: Ctap is exact silence" c_silent mixyard_ctap c-before-consent
  check "status: the attachment needs consent" c_attachment Cmic 0 NeedsConsent
  check "status: ci_hw_source has no consent" c_device_flag Source ci_hw_source consented false
  cli consent grant ci_hw_source
  sleep 0.5
  check "consent captures ci_hw_source" pwh_ok c-consent links --from ci_hw_source --min-count 2
  check "with consent, Ctap is an exact copy of the microphone" c_mic_copy c-consent
  check "status: the attachment is active" c_attachment Cmic 0 Active
  check "status: ci_hw_source has consent" c_device_flag Source ci_hw_source consented true

  # Revoke while recording: exact zeros from the deadline on.
  record_start mixyard_ctap "$CASE_OUT/c-revoke.wav" --monitor
  record_wait "$RATE"
  local at
  at=$(record_count)
  C_T0=$(date +%s%3N)
  cli consent revoke ci_hw_source
  check "revoking unlinks ci_hw_source within ${C_DEADLINE_MS} ms" c_unlinked_within ci_hw_source ""
  record_stop "$CAPTURE_FRAMES"
  expect_fail "Ctap carried the microphone before the revoke" \
    pwh_quiet c-revoke-before silence --captured "$CASE_OUT/c-revoke.wav" --min-frames 1
  check "Ctap is exact silence from ${C_DEADLINE_MS} ms after the revoke" \
    pwh_ok c-revoke-after silence --captured "$CASE_OUT/c-revoke.wav" \
    --from-frame $((at + C_DEADLINE_FRAMES)) --min-frames "$RATE"
  check "and the capture bridge is gone" \
    pwh_ok c-revoke-bridge nodes --prop node.name=mixyard.bridge-get.ci_hw_source --expect-count 0

  # A device that comes back is a new device: its consent is gone.
  cli consent grant ci_hw_source
  sleep 0.5
  check "consent captures ci_hw_source again" pwh_ok c-regrant links --from ci_hw_source --min-count 2
  local old_serial old_listing
  old_serial=$(pw_serial ci_hw_source)
  old_listing=$(c_listing Source ci_hw_source) || fail "the daemon does not list ci_hw_source"
  fake_hw_source_unplug
  for _ in $(seq 50); do pwh_quiet c-mic-gone nodes --prop node.name=ci_hw_source --expect-count 0 && break; sleep 0.1; done
  check "while the microphone is unplugged, Ctap is exact silence" c_silent mixyard_ctap c-unplugged
  check "and its bridge is gone" \
    pwh_ok c-unplugged-bridge nodes --prop node.name=mixyard.bridge-get.ci_hw_source --expect-count 0
  fake_hw_source_create
  wait_node ci_hw_source > /dev/null || fail "ci_hw_source did not come back"
  c_listed Source ci_hw_source || fail "the daemon did not list ci_hw_source again"
  check "the microphone came back as a new node" c_new_serial "$old_serial"
  sleep 1
  check "after the device changed, nothing is linked from ci_hw_source" \
    pwh_ok c-changed links --from ci_hw_source --expect-count 0
  check "after the device changed, Ctap is exact silence" c_silent mixyard_ctap c-changed
  check "status: the attachment needs consent again" c_attachment Cmic 0 NeedsConsent
  c_grant_as SetMicConsent ci_hw_source "$old_listing" "$CASE_OUT/c-stale-grant.json"
  check "granting as listed before the device changed is refused" grep -q 'changed since it was listed' "$CASE_OUT/c-stale-grant.json"
  check "and links nothing" pwh_ok c-stale links --from ci_hw_source --expect-count 0
  c_grant_as SetMicConsent ci_hw_source "$(c_listing Target ci_hw_sink)" "$CASE_OUT/c-other-listing.json"
  check "granting as another device's listing is refused" \
    grep -q 'changed since it was listed' "$CASE_OUT/c-other-listing.json"
  check "and links nothing either" pwh_ok c-other-listing links --from ci_hw_source --expect-count 0
  check "status: ci_hw_source still has no consent" c_device_flag Source ci_hw_source consented false
  cli consent grant ci_hw_source
  sleep 0.5
  check "consent for the new device captures it" c_mic_copy c-new-device

  # #153: a detach handled before the queued recovery of a dropped link must win. The
  # microphone feeds Cmic and Cmic2 through one bridge, so the bridge stays when Cmic2 lets go.
  cli node create physical-source Cmic2
  cli node create virtual-target Ctap2
  wait_node mixyard_ctap2 > /dev/null || fail "mixyard_ctap2 did not appear"
  cli mix add-send Cmic2 Ctap2 0
  cli node edit Cmic2 attach-physical-node "$(pw_id ci_hw_source)"
  sleep 0.5
  check "the bridge feeds Cmic and Cmic2" pwh_ok c-bridge-two links --from mixyard.bridge-get.ci_hw_source --expect-count 4
  check "a drop and a detach at once" \
    c_race mixyard.bridge-get.ci_hw_source desc:mixyard/cmic2 node edit Cmic2 remove-physical-node 0
  check "the detached strip was not linked again" \
    pwh_ok c-race-detach links --from mixyard.bridge-get.ci_hw_source --expect-count 2
  check "Ctap2 is exact silence" c_silent mixyard_ctap2 c-race-detach
  check "Cmic keeps the microphone" c_mic_copy c-race-keep
  # The same with a revoke, where the bridge goes with its last strip: the queued recovery must
  # neither link the microphone again nor fail on the bridge that is gone.
  check "a drop and a revoke at once" \
    c_race mixyard.bridge-get.ci_hw_source desc:mixyard/cmic consent revoke ci_hw_source
  check "after the race nothing is linked from ci_hw_source" \
    pwh_ok c-race-revoke links --from ci_hw_source --expect-count 0
  check "Ctap is exact silence after the race" c_silent mixyard_ctap c-race-revoke
  check "the daemon logged no panic in the race" \
    sh -c 'grep -q "panicked at" "$1"; [ "$?" -eq 1 ]' _ "$DAEMON_LOG"
  cli consent grant ci_hw_source
  sleep 0.5
  check "consent after the race captures the microphone again" c_mic_copy c-race-regrant
  cli node edit Cmic2 remove
  cli node edit Ctap2 remove

  note "== 13. output arming: a real output plays only while armed"
  cli node create physical-target Cspk
  cli mix add-send Alpha Cspk -6
  cli node edit Cspk attach-physical-node "$(pw_id ci_hw_sink)"
  sleep 0.5
  check "attached but disarmed: nothing is linked into ci_hw_sink" \
    pwh_ok a-disarmed links --to ci_hw_sink --expect-count 0
  check "attached but disarmed: ci_hw_sink gets exact silence" c_silent ci_hw_sink a-disarmed
  check "status: the attachment is disarmed" c_attachment Cspk 0 Disarmed
  # As for consent: arming with ci_hw_sink's node id but another listing.
  c_grant_as SetOutputArmed ci_hw_sink "$(c_listing Source ci_hw_source)" "$CASE_OUT/a-other-listing.json"
  check "arming as another device's listing is refused" \
    grep -q 'changed since it was listed' "$CASE_OUT/a-other-listing.json"
  check "and links nothing into ci_hw_sink" pwh_ok a-other-listing links --to ci_hw_sink --expect-count 0
  check "status: ci_hw_sink is still disarmed" c_device_flag Target ci_hw_sink armed false
  cli arm ci_hw_sink
  sleep 0.5
  check "arming links Cspk into ci_hw_sink" pwh_ok a-armed links --to ci_hw_sink --from-owned --min-count 2
  level_check "armed ci_hw_sink plays Alpha at -6 dB" \
    capture_level ci_hw_sink a-armed --rel-tol "$M_TOL" --expect "$M_FREQ_alpha=$(db_gain -6)"
  check "status: ci_hw_sink is armed" c_device_flag Target ci_hw_sink armed true

  record_start ci_hw_sink "$CASE_OUT/a-disarm.wav" --monitor
  record_wait "$RATE"
  at=$(record_count)
  C_T0=$(date +%s%3N)
  cli disarm ci_hw_sink
  check "disarming unlinks ci_hw_sink within ${C_DEADLINE_MS} ms" c_unlinked_within "" ci_hw_sink
  record_stop "$CAPTURE_FRAMES"
  expect_fail "ci_hw_sink played before the disarm" \
    pwh_quiet a-disarm-before silence --captured "$CASE_OUT/a-disarm.wav" --min-frames 1
  check "ci_hw_sink gets exact silence from ${C_DEADLINE_MS} ms after the disarm" \
    pwh_ok a-disarm-after silence --captured "$CASE_OUT/a-disarm.wav" \
    --from-frame $((at + C_DEADLINE_FRAMES)) --min-frames "$RATE"

  # #153: a disarm handled before the queued recovery of a dropped link must win.
  cli arm ci_hw_sink
  sleep 0.5
  check "armed again" pwh_ok a-rearmed links --to ci_hw_sink --from-owned --min-count 2
  check "a drop and a disarm at once" c_race desc:mixyard/cspk ci_hw_sink disarm ci_hw_sink
  check "the disarmed output was not linked again" pwh_ok a-race links --to ci_hw_sink --expect-count 0
  check "ci_hw_sink gets exact silence" c_silent ci_hw_sink a-race

  # Neither waits for a command before it (#160, #164): PipeWire never answers for the link into
  # ci_hw_stuck, which holds the arm of it for 5 s.
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_stuck
    node.description=ci_hw_stuck media.class=Audio/Sink audio.position=[FL FR] object.linger=true }" > /dev/null
  wait_node ci_hw_stuck > /dev/null || fail "ci_hw_stuck did not appear"
  c_listed Target ci_hw_stuck || fail "the daemon did not list ci_hw_stuck"
  cli node create physical-target Cstuck
  cli node edit Cstuck attach-physical-node "$(pw_id ci_hw_stuck)"
  cli arm ci_hw_sink
  cli consent grant ci_hw_source
  sleep 0.5
  check "ci_hw_sink and ci_hw_source are linked before the stuck arm" c_both_linked
  local stuck revoke disarm
  "$BIN/mixyard-client" arm ci_hw_stuck > "$CASE_OUT/a-stuck.log" 2>&1 &
  stuck=$!
  sleep 0.5
  C_T0=$(date +%s%3N)
  "$BIN/mixyard-client" disarm ci_hw_sink > "$CASE_OUT/a-stuck-disarm.log" 2>&1 &
  disarm=$!
  "$BIN/mixyard-client" consent revoke ci_hw_source > "$CASE_OUT/a-stuck-revoke.log" 2>&1 &
  revoke=$!
  check "a disarm unlinks ci_hw_sink within ${C_DEADLINE_MS} ms, though another arm is stuck" c_unlinked_within "" ci_hw_sink
  check "and a revoke ci_hw_source" c_unlinked_within ci_hw_source ""
  check "while that arm still waits" kill -0 "$stuck"
  expect_fail "the stuck arm fails" wait "$stuck"
  check "the disarm and the revoke are then handled" wait "$disarm" "$revoke"
  check "status: ci_hw_sink is disarmed" c_device_flag Target ci_hw_sink armed false
  sleep 1
  check "neither device was linked again" pwh_ok a-stuck-after links --to ci_hw_sink --expect-count 0
  check "nor the microphone" pwh_ok a-stuck-after-mic links --from ci_hw_source --expect-count 0
  cli arm ci_hw_sink
  sleep 0.5
  check "a later arm links ci_hw_sink again" pwh_ok a-stuck-again links --to ci_hw_sink --from-owned --min-count 2
  cli consent grant ci_hw_source
  sleep 0.5
  check "ci_hw_sink and ci_hw_source are linked before the next stuck arm" c_both_linked
  # The same from one page of the UI, whose commands share a connection.
  pwh ws-switch ci_hw_stuck=on ci_hw_sink=off ci_hw_source=off --gap 0.3 > "$CASE_OUT/a-stuck-ws.json" &
  stuck=$!
  sleep 0.6
  C_T0=$(date +%s%3N)
  check "one UI connection: a disarm unlinks ci_hw_sink within ${C_DEADLINE_MS} ms" c_unlinked_within "" ci_hw_sink
  check "and a revoke ci_hw_source" c_unlinked_within ci_hw_source ""
  check "while that arm still waits" kill -0 "$stuck"
  check "all three are then answered" wait "$stuck"
  cli consent grant ci_hw_source
  cli node edit Cstuck remove
  pw-cli destroy "$(pw_id ci_hw_stuck)" > /dev/null

  # An output that comes back is a new device: it is disarmed.
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_out2
    node.description=\"CI Hardware Output 2\" media.class=Audio/Sink audio.position=[FL FR] object.linger=true }" > /dev/null
  wait_node ci_hw_out2 > /dev/null || fail "ci_hw_out2 did not appear"
  c_listed Target ci_hw_out2 || fail "the daemon did not list ci_hw_out2"
  cli node edit Cspk attach-physical-node "$(pw_id ci_hw_out2)"
  cli arm ci_hw_out2
  sleep 0.5
  check "armed ci_hw_out2 is linked" pwh_ok a-out2 links --to ci_hw_out2 --from-owned --min-count 2
  pw-cli destroy "$(pw_id ci_hw_out2)" > /dev/null
  for _ in $(seq 50); do pwh_quiet a-out2-gone nodes --prop node.name=ci_hw_out2 --expect-count 0 && break; sleep 0.1; done
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_out2
    node.description=\"CI Hardware Output 2\" media.class=Audio/Sink audio.position=[FL FR] object.linger=true }" > /dev/null
  wait_node ci_hw_out2 > /dev/null || fail "ci_hw_out2 did not come back"
  c_listed Target ci_hw_out2 || fail "the daemon did not list ci_hw_out2 again"
  sleep 1
  check "the output that came back is disarmed" pwh_ok a-out2-back links --to ci_hw_out2 --expect-count 0
  check "status: its attachment is disarmed" c_attachment Cspk 1 Disarmed

  # A second output of that name: the attachment stands for the one that was there. Nobody chose
  # the other, so it gets no links, no attachment and no arming, and nor does the first anew.
  local first second refusal="$CASE_OUT/a-twin.log"
  cli arm ci_hw_out2
  first=$(pw_id ci_hw_out2)
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_hw_out2
    node.description=\"CI Hardware Output 2 twin\" media.class=Audio/Sink audio.position=[FL FR] object.linger=true }" > /dev/null
  for _ in $(seq 50); do pwh_quiet a-twin-up nodes --prop node.name=ci_hw_out2 --expect-count 2 && break; sleep 0.1; done
  sleep 1
  check "the armed output keeps its links, one of the same name gets none" \
    pwh_ok a-twin links --to ci_hw_out2 --expect-count 2
  second=$(pwh nodes --prop node.name=ci_hw_out2 | python3 -c '
import json, sys
print(next(n["id"] for n in json.load(sys.stdin)["nodes"] if str(n["id"]) != sys.argv[1]))' "$first")
  cli node create physical-target Ctwin
  expect_fail "the second output of that name cannot be attached" \
    sh -c '"$1" node edit Ctwin attach-physical-node "$2" > "$3" 2>&1' _ "$BIN/mixyard-client" "$second" "$refusal"
  check "the refusal says why" grep -q "More than one device is named" "$refusal"
  cli node edit Ctwin remove
  local twin
  for twin in "$first" "$second"; do
    expect_fail "nor can node $twin be armed while both are there" \
      sh -c '"$1" arm "$2" > "$3" 2>&1' _ "$BIN/mixyard-client" "$twin" "$refusal"
    check "and the refusal says why" grep -q "More than one output is named" "$refusal"
  done
  pw-cli destroy "$first" > /dev/null
  sleep 1
  check "with the armed one gone, the other stays silent" pwh_ok a-twin-left links --to ci_hw_out2 --expect-count 0
  check "status: the attachment is disarmed again" c_attachment Cspk 1 Disarmed
  pw-cli destroy "$second" > /dev/null
  expect_fail "a microphone cannot be attached to an output" \
    sh -c '"$1" node edit Cspk attach-physical-node "$2" > "$3" 2>&1' _ "$BIN/mixyard-client" "$(pw_id ci_hw_source)" "$refusal"
  check "the refusal names the direction" grep -q "not an output" "$refusal"

  # An engine restart forgets consent and arming. (A daemon restart forgets the attachments
  # themselves; see case 10.)
  cli arm ci_hw_sink
  sleep 0.5
  check "ci_hw_sink and ci_hw_source are linked before the reset" c_both_linked
  ALPHA_SERIAL=$(pw_serial mixyard_alpha)
  [ -n "$ALPHA_SERIAL" ] || fail "no object.serial for mixyard_alpha before the consent reset"
  curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' "$API/api/command" > "$CASE_OUT/reset-audio-consent.json"
  check "engine reset recreates mixyard_alpha" recreated
  wait_node mixyard_alpha > /dev/null || fail "mixyard_alpha not back after the consent reset"
  engine_up || fail "the daemon did not answer after the consent reset"
  sleep 1
  check "after the reset nothing is linked from ci_hw_source" pwh_ok r-mic links --from ci_hw_source --expect-count 0
  check "after the reset nothing is linked into ci_hw_sink" pwh_ok r-sink links --to ci_hw_sink --expect-count 0
  check "status after the reset: the microphone needs consent" c_attachment Cmic 0 NeedsConsent
  check "status after the reset: the output is disarmed" c_attachment Cspk 0 Disarmed
  cli node edit Cmic remove
  cli node edit Cspk remove
  m_restart_players

  note "== 14. foreign links: a feedback loop is broken, a deliberate link is reported"
  # Mon carries Alpha at 0 dB; Mon's monitor into Alpha closes a loop through the matrix.
  pwh_ok f-loop-link link mixyard_mon mixyard_alpha --monitor || fail "could not link mixyard_mon -> mixyard_alpha"
  C_T0=$(date +%s%3N)
  check "the loop link is removed within ${C_DEADLINE_MS} ms" c_unlinked_within mixyard_mon mixyard_alpha
  check "status lists the removed loop link" c_foreign removed mixyard_mon mixyard_alpha Loop
  # A deliberate link that makes no loop: the microphone straight into Bravo (it bypasses consent,
  # which governs only what Mixyard links itself; it is reported).
  pwh_ok f-mic-link link ci_hw_source mixyard_bravo || fail "could not link ci_hw_source -> mixyard_bravo"
  sleep 1
  check "the deliberate link stays" pwh_ok f-mic-stays links --from ci_hw_source --to mixyard_bravo --expect-count 2
  check "status reports it as a link from a real source" c_foreign links ci_hw_source mixyard_bravo FromSource
  record_start mixyard_mon "$CASE_OUT/f-recorder.wav" --monitor
  sleep 0.5
  check "applications playing into Mixyard or recording from it are not reported" c_no_app_reports
  record_stop 4800
  pwh_ok f-mic-unlink unlink ci_hw_source mixyard_bravo || fail "could not unlink ci_hw_source -> mixyard_bravo"
  sleep 0.5
  check "once gone, it is no longer reported" c_foreign links ci_hw_source mixyard_bravo -
  # A patchbay already plays Mon into the output that is about to be armed: PipeWire allows one
  # link between two ports, and the one the user made stays (#157).
  local theirs
  cli node edit Mon attach-physical-node "$(pw_id ci_hw_sink)"
  pwh_ok f-out-link link mixyard_mon ci_hw_sink --monitor || fail "could not link mixyard_mon -> ci_hw_sink"
  sleep 0.5
  theirs=$(c_link_ids mixyard_mon ci_hw_sink)
  expect_fail "arming an output another program already links is refused" \
    sh -c '"$1" arm ci_hw_sink > "$2" 2>&1' _ "$BIN/mixyard-client" "$CASE_OUT/f-out-arm.log"
  check "the refusal names the other program's link" \
    grep -q "Another program also links to it" "$CASE_OUT/f-out-arm.log"
  check "that link is untouched" test "$(c_link_ids mixyard_mon ci_hw_sink)" = "$theirs"
  check "status: ci_hw_sink is disarmed" c_device_flag Target ci_hw_sink armed false
  pwh_ok f-out-unlink unlink mixyard_mon ci_hw_sink || fail "could not unlink mixyard_mon -> ci_hw_sink"
  sleep 0.5
  cli arm ci_hw_sink
  sleep 0.5
  check "with the link gone, arming links Mon into ci_hw_sink" \
    pwh_ok f-out-armed links --from mixyard_mon --to ci_hw_sink --expect-count 2
  cli node edit Mon remove-physical-node 0
  cli disarm ci_hw_sink

  note "== 15. link endpoints: a link that lands on another device is destroyed (#163)"
  # The daemon's fault hook (run.sh) asks PipeWire for ci_hw_victim's ports whenever Mixyard links
  # ci_hw_decoy, as PipeWire 1.0 does when the decoy's port ids passed to another device before
  # it handled the request. Mixyard checks the decoy's grant and serial; the link lands on the
  # victim, which is attached nowhere and never armed.
  check "the daemon runs with the fault hook" grep -q "Fault injection enabled" "$DAEMON_LOG"
  local sink
  for sink in ci_hw_decoy ci_hw_victim; do
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$sink
      node.description=$sink media.class=Audio/Sink audio.position=[FL FR] object.linger=true }" > /dev/null
    wait_node "$sink" > /dev/null || fail "$sink did not appear"
    c_listed Target "$sink" || fail "the daemon did not list $sink"
  done
  # A physical output's filter runs in the daemon; a virtual output's node runs in the PipeWire
  # server, so its link can start before the daemon has seen it.
  c_misdirected physical-target Cdecoy
  c_misdirected virtual-target Cvdecoy
  for sink in ci_hw_decoy ci_hw_victim; do pw-cli destroy "$(pw_id "$sink")" > /dev/null; done
}

# c_excused STALL TRUE_OR_FALSE DESCRIPTION [AMPLITUDE [MUTATION...]]: whether a jump at 1002 s of the
# machine's clock counts as the machine's, had rt-late printed STALL. MUTATION: something else that is
# wrong with the recording too.
c_excused() {
  local wav=$CASE_OUT/excuse.wav amplitude=${4:-$AMP}
  if [ $# -gt 4 ]; then
    pwh mutate --captured "$CASE_OUT/excuse-jump.wav" --out "$wav" --all-channels "${@:5}" > /dev/null
  else
    cp "$CASE_OUT/excuse-jump.wav" "$wav"
  fi
  printf '%s' "${1:+$1$'\n'}" > "$CASE_OUT/excuse-stalls.txt"
  pwh steady --captured "$wav" --freq 1000 --amplitude "$amplitude" --min-seconds 3 \
    --stalls "$CASE_OUT/excuse-stalls.txt" --clock 0 1000 > "$CASE_OUT/excuse.json" || true
  check "$3" test "$(json_get stalled < "$CASE_OUT/excuse.json")" = "$2"
}

# c_excuses: which jumps case 21 lays on the machine. Needs no sound.
c_excuses() {
  local stall="1002.010 12.0 1"
  pwh tone "$CASE_OUT/excuse-tone.wav" --tone "1000=$AMP" --seconds 5 --rate "$RATE" > /dev/null
  pwh mutate --captured "$CASE_OUT/excuse-tone.wav" --out "$CASE_OUT/excuse-jump.wav" \
    --frame $((2 * RATE)) --frames $((RATE / 4000)) --skip > /dev/null
  c_excused "$stall" True "a stall of the machine just before a jump excuses it"
  c_excused "$stall" True "also with a cycle of silence" "$AMP" --value 0 --frame $((2 * RATE)) --frames $((RATE / 20))
  c_excused "1001.500 12.0 1" False "one half a second before does not, as when only Mixyard is late"
  c_excused "" False "nor does none"
  c_excused "$stall" False "nor any, if the tone is too quiet" "$(python3 -c "print($AMP * 1.5)")"
  c_excused "$stall" False "or stays silent" "$AMP" --value 0 --frame $((2 * RATE)) --frames $((2 * RATE))
  c_excused "$stall" False "or is a constant from then on" "$AMP" --value "$AMP" --frame $((2 * RATE)) --frames $((3 * RATE))
  c_excused "$stall" False "or stays spoilt" "$AMP" --add-tone "3100=$AMP" --frame $((2 * RATE)) --frames $((2 * RATE))
}

# own_clock_case: a microphone whose clock runs slower than the graph Mixyard plays in, on a driver
# and cycle length of its own (#170). PipeWire runs its driver at RATE - 20 Hz, 417 ppm off at
# 48 kHz, which is more than real devices are; without correction the capture bridge runs dry every
# 13 s.
own_clock_case() {
  note "== 21. a microphone on a slower clock of its own plays on without a gap or a jump (#170)"
  local rate=$((RATE - 20)) seconds=40 mic
  pw-metadata -n settings 0 clock.force-quantum 0 > /dev/null
  pw-metadata -n settings 0 clock.min-quantum 256 > /dev/null
  pw-metadata -n settings 0 clock.allowed-rates "[ $RATE $rate ]" > /dev/null
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=ci_slow_clock
    media.class=Audio/Sink node.group=ci.slow priority.driver=1 priority.session=1 node.force-rate=$rate
    node.force-quantum=256 node.always-process=true audio.position=[FL FR] object.linger=true }" > /dev/null
  pwh tone "$CASE_OUT/tone-slow.wav" --tone "1000=$AMP" --seconds $((3 * seconds + 80)) --rate "$RATE" > /dev/null
  pw-cat --playback --target 0 -P '{ node.name=ci_slow_mic node.description=ci_slow_mic
    media.class=Audio/Source node.group=ci.slow priority.session=1 }' "$CASE_OUT/tone-slow.wav" > /dev/null &
  mic=$!
  wait_node ci_slow_mic > /dev/null || fail "ci_slow_mic did not appear"
  c_listed Source ci_slow_mic || fail "the daemon did not list ci_slow_mic"
  cli node create physical-source Smic
  cli node create virtual-target Stap
  cli node create physical-target Sout # keeps Mixyard on ci_hw_sink's clock
  wait_node mixyard_stap > /dev/null || fail "mixyard_stap did not appear"
  cli mix add-send Smic Stap 0
  cli node edit Sout attach-physical-node "$(pw_id ci_hw_sink)"
  cli arm ci_hw_sink
  cli node edit Smic attach-physical-node "$(pw_id ci_slow_mic)"
  cli consent grant ci_slow_mic
  sleep 1
  # A machine that stalls makes a jump too. rt-late tells: it depends on nothing of Mixyard's. So a jump
  # without a stall is a fault, and a recording whose every jump comes with one is made again.
  # Without the right to watch, as on some machines, every jump counts as a fault.
  c_excuses
  local try late judged=0 clock excuse
  for try in 1 2 3; do
    "$RT_LATE" 3 > "$CASE_OUT/slow-mic-stalls-$try.txt" 2> "$CASE_OUT/slow-mic-stalls.log" &
    late=$!
    record_start mixyard_stap "$CASE_OUT/slow-mic.wav" --monitor
    sleep 2
    pw-top -b -n 5 > "$CASE_OUT/slow-mic-top.txt" || true # the first ones may miss a driver's cycles
    check "the microphone runs on its own clock" \
      grep -Eq "^R +[0-9]+ +256 +$rate .* ci_slow_clock\$" "$CASE_OUT/slow-mic-top.txt"
    record_wait $((seconds * RATE))
    clock=$(record_clock)
    record_stop $((seconds * RATE))
    excuse=()
    if kill "$late" 2> /dev/null; then
      # shellcheck disable=SC2206
      excuse=(--stalls "$CASE_OUT/slow-mic-stalls-$try.txt" --clock $clock)
    else
      note "stalls of this machine are not watched: $(cat "$CASE_OUT/slow-mic-stalls.log")"
    fi
    wait "$late" 2> /dev/null || true
    pwh_ok "slow-mic-$try" steady --captured "$CASE_OUT/slow-mic.wav" --freq 1000 --amplitude "$AMP" \
      --min-seconds $((seconds - 2)) "${excuse[@]}" && { judged=1; break; }
    check "every jump in recording $try comes with a stall of the machine" \
      grep -q '"stalled": true' "$CASE_OUT/slow-mic-$try.json"
  done
  if [ $judged = 1 ]; then
    note "ok: its tone goes on for $seconds s without a gap or a jump"
    pwh_ok slow-mic-skip-wav mutate --captured "$CASE_OUT/slow-mic.wav" --out "$CASE_OUT/slow-mic-skip.wav" \
      --frame $((seconds * RATE / 2)) --frames $((RATE / 4000)) --skip
    expect_fail "steady detects a skipped quarter of a period" pwh_quiet negative-steady steady \
      --captured "$CASE_OUT/slow-mic-skip.wav" --freq 1000 --amplitude "$AMP" --min-seconds $((seconds - 2))
  else
    note "NOT JUDGED: this machine stalled during every recording"
    [ -z "${GITHUB_ACTIONS:-}" ] || echo "::warning::Case 21 (a microphone on a slower clock) was not judged: the machine stalled during every recording"
  fi
  local strip
  for strip in Smic Stap Sout; do cli node edit "$strip" remove; done
  cli disarm ci_hw_sink
  kill "$mic" 2> /dev/null || true
  wait "$mic" 2> /dev/null || true
  pw-cli destroy "$(pw_id ci_slow_clock)" > /dev/null
  pw-metadata -n settings 0 clock.allowed-rates "[ $RATE ]" > /dev/null
  pw-metadata -n settings 0 clock.min-quantum "${MIXYARD_PW_QUANTUM:-32}" > /dev/null
  pw-metadata -n settings 0 clock.force-quantum "${MIXYARD_PW_QUANTUM:-0}" > /dev/null
}
