# Case 16 for run.sh: the product CLI (`mixyard`) against the running daemon.
#
# Expects from run.sh and lib.sh: BIN, CASE_OUT, RATE, AMP, SECONDS_PER_CAPTURE,
# CAPTURE_FRAMES, DAEMON_PID, DAEMON_LOG, SOCK, M_TOL, M_FLOOR, check, fail, note,
# pwh, pwh_ok, wait_node, json_get, play_into, record_start, record_stop, level_check;
# DAEMON_MAPS; from rt.sh: rt_audit_check (the whole-run audit after `mixyard stop`).
#
# The oracle for `set` and `mute` is the audio: the tone of the source whose send
# changed must be at AMP * 10^(dB/20) of the level the test asked for, the other
# tone unchanged. What `mixyard status` reports is checked against what the test
# did, not against the daemon's own account.

CLI_STORE=$CASE_OUT/cli-store
CLI_FREQ_A=300
CLI_FREQ_B=1100

# my LABEL ARGS...: run `mixyard ARGS`; stdout to mixyard-LABEL.json, stderr to
# mixyard-LABEL.err. Returns its exit status.
my() {
  local label=$1
  shift
  "$BIN/mixyard" "$@" > "$CASE_OUT/mixyard-$label.json" 2> "$CASE_OUT/mixyard-$label.err"
}

# my_ok LABEL ARGS...: like my; a nonzero exit fails the run.
my_ok() {
  my "$@" || fail "mixyard ${*:2} exited $?: $(cat "$CASE_OUT/mixyard-$1.err")"
}

# my_field LABEL PATH: one field of mixyard-LABEL.json (json_get syntax).
my_field() { json_get "$2" < "$CASE_OUT/mixyard-$1.json"; }

# my_expect LABEL PATH=VALUE|PATH!=VALUE...: fields of mixyard-LABEL.json. VALUE is
# the JSON text of the field (true, null, 3), a string's text without quotes, or
# `absent` for a path that must not exist (e.g. no second list entry).
my_expect() {
  python3 - "$CASE_OUT/mixyard-$1.json" "${@:2}" << 'EOF_PY'
import json, sys
doc = json.load(open(sys.argv[1]))
bad = []
for spec in sys.argv[2:]:
    negate = "!=" in spec
    path, want = spec.split("!=" if negate else "=", 1)
    v = doc
    try:
        for k in path.split("."):
            v = v[int(k)] if isinstance(v, list) else v[k]
    except (KeyError, IndexError, ValueError, TypeError):
        if (want == "absent") == negate:
            bad.append(f"{path}: absent")
        continue
    got = v if isinstance(v, str) else json.dumps(v)
    if (got == want) == negate:
        bad.append(f"{path} = {got}, expected {'not ' if negate else ''}{want}")
if bad:
    print("; ".join(bad), file=sys.stderr)
sys.exit(1 if bad else 0)
EOF_PY
}

cli_db_gain() { python3 -c "import sys; print($AMP * 10 ** (float(sys.argv[1]) / 20))" "$1"; }

# cli_levels LABEL A_DB B_DB: record Out and check both tones (B_DB "-" for absent).
cli_levels() {
  local label=$1 a=$2 b=$3 expect_b
  if [ "$b" = - ]; then expect_b=$CLI_FREQ_B=0; else expect_b=$CLI_FREQ_B=$(cli_db_gain "$b"); fi
  record_start mixyard_cli-out "$CASE_OUT/cli-$label.wav" --monitor
  record_stop "$CAPTURE_FRAMES"
  LEVELS_JSON+=("$CASE_OUT/levels-cli-$label.json")
  pwh_ok "levels-cli-$label" levels --captured "$CASE_OUT/cli-$label.wav" --rel-tol "$M_TOL" \
    --floor "$M_FLOOR" --min-seconds "$SECONDS_PER_CAPTURE" \
    --expect "$CLI_FREQ_A=$(cli_db_gain "$a")" --expect "$expect_b"
}

# cli_draft_send GAIN MUTE: the send cli-b -> cli-mix in the stored draft has this
# linear gain (within 1e-6) and mute (True/False).
cli_draft_send() {
  "$BIN/mixyard" profiles --store "$CLI_STORE" show | python3 -c '
import json, sys
sends = json.load(sys.stdin)["result"]["draft"]["sends"]
send = next(s for s in sends if s["source"] == "cli-b" and s["mix"] == "cli-mix")
ok = abs(send["gain"] - float(sys.argv[1])) < 1e-6 and str(send.get("mute", False)) == sys.argv[2]
if not ok:
    print(send, file=sys.stderr)
sys.exit(0 if ok else 1)' "$1" "$2"
}

# cli_saved_layout FILE SOURCE [MIX]: FILE is a private engine layout with SOURCE and a send of it
# (into MIX).
cli_saved_layout() {
  test "$(stat -c %a "$1")" = 600 && python3 - "$@" << 'EOF_PY'
import json, sys
layout = json.load(open(sys.argv[1]))
source = next(s for s in layout["devices"]["sources"]["virtual_devices"]
              if s["description"]["name"] == sys.argv[2])
mixes = [m["id"] for m in layout["mixes"] if m["name"] == (sys.argv[3:] or [m["name"]])[0]]
assert any(s["source"] == source["description"]["id"] and s["mix"] in mixes for s in layout["sends"])
EOF_PY
}

# my_device LABEL STRIP STATE: `mixyard status` lists the strip's one device in this state.
my_device() {
  python3 -c '
import json, sys
states = [d["state"] for d in json.load(open(sys.argv[1]))["devices"] if d["strip"] == sys.argv[2]]
if states != [sys.argv[3]]:
    print(f"{sys.argv[2]}: {states}, expected {sys.argv[3]}", file=sys.stderr)
    sys.exit(1)' "$CASE_OUT/mixyard-$1.json" "$2" "$3"
}

# The install guide's first setup, examples/starter.json, with the fake devices and only `mixyard`.
cli_starter() {
  local store=$CLI_STORE-starter config=$CASE_OUT/starter.json
  sed 's/REPLACE-WITH-YOUR-MICROPHONE/ci_hw_source/; s/REPLACE-WITH-YOUR-HEADPHONES/ci_hw_sink/' \
    "$MIXYARD_HARNESS/../../examples/starter.json" > "$config"
  my_ok starter apply --store "$store" --reviewed "$config"
  check "the starter profile is applied" my_expect starter matchesDesired=true
  my_ok starter-status status --store "$store"
  check "its microphone needs consent" my_device starter-status mic needs-consent
  check "its headphones are disarmed" my_device starter-status headphones disarmed
  check "nothing is captured before consent" pwh_ok starter-mic links --from ci_hw_source --expect-count 0
  check "nothing plays before arming" pwh_ok starter-out links --to ci_hw_sink --expect-count 0
  my_ok starter-consent consent grant ci_hw_source
  my_ok starter-arm arm ci_hw_sink
  sleep 0.5
  my_ok starter-active status --store "$store"
  check "with consent the microphone is active" my_device starter-active mic active
  check "and captured" pwh_ok starter-mic-on links --from ci_hw_source --min-count 2
  check "armed, the headphones are active" my_device starter-active headphones active
  play_into mixyard_music "$CASE_OUT/tone-cli-a.wav"
  local player=$PLAY_PID
  sleep 0.5
  level_check "the music plays on the headphones at 0 dB" \
    capture_level ci_hw_sink starter-music --rel-tol "$M_TOL" --expect "$CLI_FREQ_A=$AMP"
  my_ok starter-mute mute --store "$store" headphones
  sleep 0.2
  check "mixyard mute silences the headphones" c_silent ci_hw_sink starter-muted
  my_ok starter-unmute unmute --store "$store" headphones
  sleep 0.2
  level_check "unmuted, the music is back" \
    capture_level ci_hw_sink starter-unmuted --rel-tol "$M_TOL" --expect "$CLI_FREQ_A=$AMP"
  kill "$player" 2> /dev/null || true
  wait "$player" 2> /dev/null || true
  fake_hw_source_unplug
  local _
  for _ in $(seq 50); do
    my starter-unplugged status --store "$store" || true
    my_device starter-unplugged mic missing 2> /dev/null && break
    sleep 0.1
  done
  check "an unplugged microphone is reported missing" my_device starter-unplugged mic missing
  fake_hw_source_create
  wait_node ci_hw_source > /dev/null || fail "ci_hw_source did not come back"
  c_listed Source ci_hw_source || fail "the daemon did not list ci_hw_source again"
  my_ok starter-back status --store "$store"
  check "plugged in again, it needs consent again" my_device starter-back mic needs-consent
}

# cli_answer LABEL ANSWER...: `mixyard setup` with these answers, one per line; then the input ends.
cli_answer() {
  local label=$1
  shift
  printf '%s\n' "$@" | "$BIN/mixyard" setup > "$CASE_OUT/setup-$label.txt" 2>&1
}

# cli_number LABEL NAME: the number `mixyard setup` gave the device NAME.
cli_number() { grep -B1 -x " *$2" "$CASE_OUT/setup-$1.txt" | awk 'NR == 1 { print $1 }'; }

# cli_asked TEXT: wait until the running `mixyard setup` has asked this.
cli_asked() {
  local _
  for _ in $(seq 200); do
    tr '\n' ' ' < "$CASE_OUT/setup-allowed.txt" | grep -qF -- "$1" && return
    sleep 0.1
  done
  fail "mixyard setup did not ask '$1': $(cat "$CASE_OUT/setup-allowed.txt")"
}

# The profile store's revision: every change of the draft adds one.
cli_draft() { "$BIN/mixyard" profiles list | json_get storeRevision; }

# cli_music LABEL DB: the music's level on the headphones.
cli_music() {
  capture_level ci_hw_sink "$1" --rel-tol "$M_TOL" \
    --expect "$CLI_FREQ_A=$(python3 -c "print($AMP * 10 ** ($2 / 20))")"
}

# `mixyard setup` with the fake devices, in the session's own profile store.
cli_setup() {
  local rc=0 mic phones before draft
  cli_answer end no-number || rc=$?
  check "setup ends with status 3 when the input does" test "$rc" = 3
  mic=$(cli_number end ci_hw_source)
  cli_answer end2 "$mic" || true
  phones=$(cli_number end2 ci_hw_sink)
  note "setup offers ci_hw_source as $mic and ci_hw_sink as $phones"

  # What a setup before may leave: both devices allowed, and a strip of the new setup's name with
  # a gain of its own.
  check "setup runs with both devices refused" cli_answer refused "$mic" "$phones" y n ""
  local gain
  gain=$(rt_add_filter "$(node_id music)" Gain) || fail "could not add a gain to music"
  rt_set "$gain" 0 '{"Bool":true}' && rt_set "$gain" 1 '{"Float32":12.0}' || fail "could not set the gain"
  my_ok setup-consent consent grant ci_hw_source
  my_ok setup-arm arm ci_hw_sink
  before=$(status_json | json_get audio.profile_revision)
  draft=$(cli_draft)
  rc=0
  cli_answer declined "$mic" "$phones" "" || rc=$?
  check "setup without a yes ends with status 3" test "$rc" = 3
  check "and has changed neither the engine nor the profile" \
    test "$(status_json | json_get audio.profile_revision) $(cli_draft)" = "$before $draft"

  # Now question by question.
  mkfifo "$SESSION_DIR/setup-answers"
  "$BIN/mixyard" setup < "$SESSION_DIR/setup-answers" > "$CASE_OUT/setup-allowed.txt" 2>&1 &
  local setup=$! answers
  exec {answers}> "$SESSION_DIR/setup-answers"
  printf '%s\n' "$mic" "$phones" y >&"$answers"
  cli_asked "May Mixyard use the microphone?"
  check "the microphone is not captured before the yes, though it was allowed before" \
    pwh_ok setup-mic-off links --from ci_hw_source --expect-count 0
  echo y >&"$answers"
  cli_asked "May Mixyard play through the headphones?"
  check "the setup is one change of the profile, so the one before is one undo away" \
    test "$(cli_draft)" = $((draft + 1))
  check "with it, it is" pwh_ok setup-mic-on links --from ci_hw_source --min-count 2
  play_into mixyard_music "$CASE_OUT/tone-cli-a.wav"
  local player=$PLAY_PID
  check "the headphones play nothing before the yes" c_silent ci_hw_sink setup-silent
  echo yes >&"$answers"
  cli_asked "Music at -30 dB"
  sleep 0.5
  level_check "the music starts at -30 dB, without the gain from before" cli_music setup-start -30
  echo + >&"$answers"
  cli_asked "Music at -25 dB"
  sleep 0.5
  level_check "one step louder it is at -25 dB" cli_music setup-louder -25
  # The player has inherited the open pipe.
  kill "$player" 2> /dev/null || true
  wait "$player" 2> /dev/null || true
  exec {answers}>&-
  rc=0
  wait "$setup" || rc=$?
  check "the end of the input ends the setup well" test "$rc" = 0
  my_ok setup-status status
  check "and the engine matches its profile" my_expect setup-status matchesDesired=true
  my_ok setup-revoke consent revoke ci_hw_source
  my_ok setup-disarm disarm ci_hw_sink
}

cli_cases() {
  note "== 16. product CLI: apply a profile, live set and mute, status, stop"
  cat > "$CASE_OUT/cli-config.json" << 'EOF'
{
  "schemaVersion": 2, "revision": 1,
  "sources": [
    {"id": "cli-a", "selector": {"kind": "app", "applicationId": "harness:a"}},
    {"id": "cli-b", "selector": {"kind": "app", "applicationId": "harness:b"}}
  ],
  "mixes": [
    {"id": "cli-mix", "name": "CLI mix", "channels": 2},
    {"id": "cli-other", "name": "CLI other", "channels": 2}
  ],
  "sends": [
    {"source": "cli-a", "mix": "cli-mix", "gain": 1},
    {"source": "cli-b", "mix": "cli-mix", "gain": 0.5011872336272722},
    {"source": "cli-a", "mix": "cli-other", "gain": 0.25118864315095796}
  ],
  "outputs": [
    {"id": "cli-out", "mix": "cli-mix", "target": {"kind": "virtual-input", "endpointId": "harness:out"}, "gain": 1},
    {"id": "cli-out2", "mix": "cli-other", "target": {"kind": "virtual-input", "endpointId": "harness:out2"}, "gain": 1}
  ]
}
EOF

  my_ok status-before status --store "$CLI_STORE"
  check "status without a profile: daemon running, nothing claimed applied" \
    my_expect status-before daemon.running=true matchesDesired=null audioApplied=false

  # Recording inputs are sensitive paths: apply needs --reviewed and changes nothing without it.
  local rc=0
  my apply-unreviewed apply --store "$CLI_STORE" "$CASE_OUT/cli-config.json" || rc=$?
  check "apply without --reviewed exits 3 (review-required)" test "$rc" = 3
  check "apply without --reviewed names the reason" grep -q review-required "$CASE_OUT/mixyard-apply-unreviewed.err"
  my_ok list-unreviewed profiles --store "$CLI_STORE" list
  check "the refused apply saved no draft" my_expect list-unreviewed result.draftRevision=null
  check "the refused apply left the engine as it was" \
    pwh_ok cli-alpha-kept nodes --prop node.name=mixyard_alpha --expect-count 1

  # A dry run lists what apply would do and changes nothing.
  my_ok dry-run apply --store "$CLI_STORE" --dry-run "$CASE_OUT/cli-config.json"
  check "apply --dry-run lists steps" my_expect dry-run dryRun=true steps.0.action!=absent
  my_ok list-dry profiles --store "$CLI_STORE" list
  check "apply --dry-run saved no draft" my_expect list-dry result.draftRevision=null
  check "apply --dry-run left the engine as it was" \
    pwh_ok cli-alpha-dry nodes --prop node.name=mixyard_alpha --expect-count 1

  my_ok apply apply --store "$CLI_STORE" --reviewed "$CASE_OUT/cli-config.json"
  check "apply reports the engine at the desired state" my_expect apply matchesDesired=true audioApplied=true
  # The strips it removes were made by hand, so apply keeps their layout first (#181).
  check "apply saved the layout it replaced, Alpha and its sends included" \
    cli_saved_layout "$(my_field apply replacedLayoutSavedAs)" Alpha
  local revision
  revision=$(my_field apply desiredRevision)
  for node in mixyard_cli-a mixyard_cli-b mixyard_cli-out mixyard_cli-out2; do
    wait_node "$node" > /dev/null || fail "$node did not appear after apply"
  done
  check "apply removed the strips the profile does not name" \
    pwh_ok cli-no-alpha nodes --prop node.name=mixyard_alpha --expect-count 0
  my_ok status-applied status --store "$CLI_STORE"
  check "status after apply: matches the desired revision" \
    my_expect status-applied matchesDesired=true audioApplied=true "desiredRevision=$revision"

  pwh tone "$CASE_OUT/tone-cli-a.wav" --tone "$CLI_FREQ_A=$AMP" --seconds $((6 * SECONDS_PER_CAPTURE + 30)) \
    --rate "$RATE" > /dev/null
  pwh tone "$CASE_OUT/tone-cli-b.wav" --tone "$CLI_FREQ_B=$AMP" --seconds $((6 * SECONDS_PER_CAPTURE + 30)) \
    --rate "$RATE" > /dev/null
  play_into mixyard_cli-a "$CASE_OUT/tone-cli-a.wav"
  local play_a=$PLAY_PID
  play_into mixyard_cli-b "$CASE_OUT/tone-cli-b.wav"
  local play_b=$PLAY_PID
  sleep 0.5
  level_check "the applied profile plays A at 0 dB and B at -6 dB in cli-mix" cli_levels applied 0 -6

  my_ok set set --store "$CLI_STORE" cli-b cli-mix -20
  sleep 0.2
  level_check "mixyard set moves B to -20 dB and leaves A" cli_levels set 0 -20
  check "set saved the send in the desired draft at a gain of 0.1, unmuted" cli_draft_send 0.1 False
  check "set made a new desired revision" my_expect set "desiredRevision!=$revision"

  my_ok mute mute --store "$CLI_STORE" cli-b cli-mix
  sleep 0.2
  level_check "mixyard mute silences B in cli-mix and leaves A" cli_levels muted 0 -
  my_ok unmute unmute --store "$CLI_STORE" cli-b cli-mix
  sleep 0.2
  level_check "mixyard unmute brings B back at -20 dB" cli_levels unmuted 0 -20
  kill "$play_a" "$play_b" 2> /dev/null || true
  wait "$play_a" "$play_b" 2> /dev/null || true

  my_ok status-live status --store "$CLI_STORE"
  check "status after live changes: matches the newest desired revision" \
    my_expect status-live matchesDesired=true "desiredRevision=$(my_field unmute desiredRevision)"

  # A change made outside the profile (the web UI, or mixyard-client) is a difference.
  cli mix set-send-gain cli-b cli-mix -3
  my_ok status-drift status --store "$CLI_STORE"
  check "status reports the send changed outside the profile" my_expect status-drift \
    matchesDesired=false audioApplied=false differences.0.action=set-send \
    "differences.0.subject=cli-b -> cli-mix" differences.1.action=absent
  # A live change elsewhere is refused while the engine differs, and saves nothing.
  local drift_rc=0
  my set-drifted set --store "$CLI_STORE" cli-a cli-mix -10 || drift_rc=$?
  check "set on an engine that differs elsewhere exits 6" test "$drift_rc" -eq 6
  check "set on a differing engine names the reason" grep -q engine-differs "$CASE_OUT/mixyard-set-drifted.err"
  my_ok list-drifted profiles --store "$CLI_STORE" list
  check "the refused set saved no draft" \
    my_expect list-drifted "result.draftRevision=$(my_field status-drift desiredRevision)"
  my_ok reapply apply --store "$CLI_STORE" --reviewed
  my_ok status-reapplied status --store "$CLI_STORE"
  check "apply restores the send, and only it" my_expect reapply steps.0.action=set-send \
    "steps.0.subject=cli-b -> cli-mix" steps.1.action=absent replacedLayoutSavedAs=null
  check "status after the re-apply matches the desired draft" my_expect status-reapplied matchesDesired=true

  # A command decided on an older profile does not run (#184); on the current one it does.
  cli_run_at() {
    curl -s -X POST -H 'Content-Type: application/json' --data "{\"PipewireAt\":[$1,{\"CreateMix\":\"$2\"}]}" \
      "$API/api/command"
  }
  cli_profile_revision() {
    curl -s "$API/api/get-devices" | python3 -c 'import json, sys; print(json.load(sys.stdin)["audio"]["profile_revision"])'
  }
  local at
  at=$(cli_profile_revision)
  cli mix set-send-gain cli-b cli-mix -21
  check "a command for the profile before a change made elsewhere does not run" \
    test "$(cli_run_at "$at" Outdated)" = '"ProfileChanged"'
  check "and one for the profile of now runs" \
    grep -q '^{"PipewireAt":\[[0-9]*,{"Id":' <<< "$(cli_run_at "$(cli_profile_revision)" Current)"
  curl -s "$API/api/get-devices" > "$CASE_OUT/run-at.json"
  check "only the second made its mix" \
    bash -c 'grep -q "\"Current\"" "$1" && ! grep -q "\"Outdated\"" "$1"' _ "$CASE_OUT/run-at.json"
  cli mix delete Current
  my_ok after-run-at apply --store "$CLI_STORE" --reviewed

  # Another program that is always faster (rival.py, between `mixyard` and the daemon): it changes
  # a strip's colour right before the first command, so `set` and `apply` must plan again. It also
  # undoes the first step of `apply`, which must then run the same plan a second time.
  local rival
  cli_rival() { # NAME undo|leave
    rival=$SESSION_DIR/rival-$1
    mkdir -p -m 700 "$rival" "$rival/mixyard-daemon"
    python3 -I "$MIXYARD_HARNESS/rival.py" "$SOCK" "$rival/mixyard-daemon/daemon.socket" "$(node_id cli-a)" "$2" \
      > "$CASE_OUT/rival-$1.log" 2>&1 &
    local _
    for _ in $(seq 100); do [ -S "$rival/mixyard-daemon/daemon.socket" ] && return; sleep 0.05; done
    fail "the rival of $1 did not start: $(cat "$CASE_OUT/rival-$1.log")"
  }
  cli_rival set leave
  XDG_RUNTIME_DIR=$rival my_ok set-rival set --store "$CLI_STORE" cli-b cli-mix -10
  my_ok status-set-rival status --store "$CLI_STORE"
  check "set plans again when another program was faster, and gets its change in" \
    my_expect set-rival replans=1 applied=true
  check "and the engine holds it" my_expect status-set-rival matchesDesired=true
  cli mix set-send-gain cli-b cli-mix -3
  cli_rival apply undo
  XDG_RUNTIME_DIR=$rival my_ok apply-rival apply --store "$CLI_STORE" --reviewed
  my_ok status-apply-rival status --store "$CLI_STORE"
  check "apply plans again too, and repeats a step another program undid" \
    my_expect apply-rival replans=1 steps.0.action=set-send steps.1.action=set-send steps.2.action=absent
  check "and the engine matches in the end" my_expect status-apply-rival matchesDesired=true
  my_ok after-rival set --store "$CLI_STORE" cli-b cli-mix -20

  # With no mix of the profile left, the renamed ones go in a later pass than their sends: the
  # layout must be saved before the sends go, and nothing may change if it cannot be.
  cli mix rename cli-mix Byhand
  cli mix rename cli-other Byhand2
  mv "$CLI_STORE-replaced" "$CLI_STORE-was"
  touch "$CLI_STORE-replaced"
  rc=0
  my no-backup apply --store "$CLI_STORE" --reviewed || rc=$?
  check "apply exits 4 when it cannot save the layout" test "$rc" = 4
  check "and says so" grep -q backup-failed "$CASE_OUT/mixyard-no-backup.err"
  curl -s "$API/api/get-devices" \
    | python3 -c 'import json, sys; json.dump(json.load(sys.stdin)["audio"]["profile"], sys.stdout)' > "$CASE_OUT/no-backup.json"
  chmod 600 "$CASE_OUT/no-backup.json"
  check "and kept the renamed mix with its send" cli_saved_layout "$CASE_OUT/no-backup.json" cli-b Byhand
  rm "$CLI_STORE-replaced"
  mv "$CLI_STORE-was" "$CLI_STORE-replaced"
  my_ok unplayed apply --store "$CLI_STORE" --reviewed
  check "apply puts back a mix renamed by hand" my_expect unplayed matchesDesired=true
  check "and saved the renamed ones with their sends" \
    cli_saved_layout "$(my_field unplayed replacedLayoutSavedAs)" cli-b Byhand

  cli_starter
  cli_setup

  # The HTTP API must not stop the daemon: only its local socket tells when it has ended.
  curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"Stop"}' \
    "$API/api/command" > "$CASE_OUT/http-stop.json"
  check "the HTTP API refuses to stop the daemon" grep -q 'local socket only' "$CASE_OUT/http-stop.json"
  sleep 1
  check "the daemon still runs after the refused HTTP stop" kill -0 "$DAEMON_PID"
  # Stop over the socket: the same clean shutdown as SIGTERM (daemon_stop's checks). It
  # runs while an engine reset has the PipeWire manager down (the daemon waits 2 s before
  # starting the next one): a stop must be honoured then too, on a fresh connection.
  # A request sent before the manager stops waits for the next one, so wait for the
  # daemon's log to say it is down, then ask.
  local restarts
  restarts=$(grep -c "Restarting Pipewire Manager in" "$DAEMON_LOG" || true)
  curl -s -X POST -H 'Content-Type: application/json' --data '{"Daemon":"ResetAudio"}' \
    "$API/api/command" > "$CASE_OUT/reset-before-stop.json"
  local manager_down=""
  for _ in $(seq 100); do
    if [ "$(grep -c "Restarting Pipewire Manager in" "$DAEMON_LOG" || true)" -gt "$restarts" ]; then
      my status-resetting status --store "$CLI_STORE" || true
      [ "$(my_field status-resetting daemon.reason)" = engine-not-ready ] && manager_down=1
      break
    fi
    sleep 0.05
  done
  check "status reports the engine down during a reset" test -n "$manager_down"
  cp "/proc/$DAEMON_PID/maps" "$DAEMON_MAPS" 2> /dev/null || true # for rt_audit_check below
  my_ok stop stop
  check "mixyard stop reports the daemon stopped" my_expect stop wasRunning=true stopped=true
  local _ stop_rc=0
  for _ in $(seq 100); do kill -0 "$DAEMON_PID" 2> /dev/null || break; sleep 0.1; done
  kill -0 "$DAEMON_PID" 2> /dev/null && fail "daemon still running 10 s after mixyard stop"
  wait "$DAEMON_PID" || stop_rc=$?
  DAEMON_PID=""
  [ "$stop_rc" -eq 0 ] || fail "daemon exited with status $stop_rc after mixyard stop: $(tail -5 "$DAEMON_LOG")"
  note "ok: daemon exited with status 0 after mixyard stop"
  check "daemon removed its IPC socket after mixyard stop" test ! -e "$SOCK"
  check "daemon logged no panic (mixyard stop)" sh -c 'grep -q "panicked at" "$1"; [ "$?" -eq 1 ]' _ "$DAEMON_LOG"
  # As daemon_stop does: the whole run of this daemon, the reset and the stop included.
  check "no allocation, lock wait, wake or sleep on a PipeWire data thread (mixyard stop)" \
    rt_audit_check mixyard-stop
  my_ok status-stopped status --store "$CLI_STORE"
  check "status without a daemon: not running, nothing applied, desired revision kept" \
    my_expect status-stopped daemon.running=false daemon.reason=not-running audioApplied=false \
    "desiredRevision=$(my_field after-rival desiredRevision)"
  my_ok stop-again stop
  check "a second mixyard stop finds no daemon and succeeds" my_expect stop-again wasRunning=false
  rc=0
  my set-stopped set --store "$CLI_STORE" cli-b cli-mix 0 || rc=$?
  check "set without a daemon exits 4" test "$rc" = 4
  check "set without a daemon names the reason" grep -q daemon-not-running "$CASE_OUT/mixyard-set-stopped.err"
  my_ok list-stopped profiles --store "$CLI_STORE" list
  check "set without a daemon changes no draft" \
    my_expect list-stopped "result.draftRevision=$(my_field after-rival desiredRevision)"
}
