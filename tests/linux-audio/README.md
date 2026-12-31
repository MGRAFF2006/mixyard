# Linux audio acceptance suite

Headless checks for the Mixyard engine daemon (`engine/pipeweaver`) in a
private PipeWire session. CI runs it on every pull request in
[`linux-audio.yml`](../../.github/workflows/linux-audio.yml), on Ubuntu 24.04
(PipeWire 1.0) and in a `debian:trixie` container (PipeWire 1.4). The nightly
run repeats it with 20-second captures (by hand: `gh workflow run linux-audio.yml -f seconds=20`).

The oracles do not ask the daemon what it did. They measure the audio and the
graph:

| Case | What must hold | Oracle |
| --- | --- | --- |
| 1. First start | Nodes say Mixyard, never Pipeweaver; every node the daemon creates is named `mixyard_…` or `mixyard.…` (also filters and capture bridges, checked again after an attach); Mixyard devices have the lowest default priority; no physical devices in the default layout; streams that identify as Firefox and Chromium get no links from Mixyard and no stream targets, and assigning one is refused; the `default` metadata (defaults and stream targets) is unchanged; nothing linked to the fake hardware; the daemon's PipeWire data thread has real-time priority (checked where the user may use one: `ulimit -r` above 0, as in CI) | `pw-dump`, `pw-metadata`, daemon status, `ps` |
| 2. Control surface | Socket directory 0700 and socket 0600, owned by the user; the daemon listens on `127.0.0.1:6498` and, only to send a page there, `[::1]:6498`; a connection to a non-loopback address is refused; a request from another user of the machine gets 403, for the API and the UI page (needs root or a sudo without a password); a foreign `Host` (DNS rebinding, or `localhost`) and a command or WebSocket upgrade from another origin (including another loopback address) get 403; responses forbid framing; the client refuses a runtime directory other users can write | `stat`, `ss`, `curl` |
| 3. Mix matrix | Four sources (one tone each) into three mixes: every tone at `AMP · 10^(dB/20)` of its send within 0.01 dB in every second and every 10 ms block, with no glitch, sends from −40 to +12 dB; a tone without a send below −90 dB in every block | per-frequency correlation of the captures (`pwh.py levels`) |
| 4. One send change, mix switch | Changing one send moves only that tone, only in that mix; a target switched to another mix while it plays carries that mix's tones at its send levels from two seconds into the capture (the switch is not ramped, so the second it falls in is not checked) | `levels` on all three mixes and on the switched target |
| 5. Mutes | A send muted mid-capture fades on both channels, not before the capture frame at which the command was sent and at most 200 ms after it: full level until 10 ms before the end, then a linear 10 ms fade (the peak of each 2.5 ms quarter inside the linear envelope, and every sample within 5 % of full level of the tone times a linear gain), no step above twice the bound of a 10 ms fade, then exact zeros; so does a send removed mid-capture; a mute button and a target mute give exact zeros; unmute restores the level | `pwh.py click`, `silence`, `levels` |
| 6. Live add | Adding a source and a mix while a mix plays: no run of exact zeros and every level held in that mix; a tone then played into the new source is in that mix at its send level; the new mix plays at once | `levels`, `pwh.py zero-runs` |
| 7. Source loss | Removing a source while two mixes play: the other tones keep their levels, with no run of zeros, and the lost one ends in a linear 10 ms fade on both channels; afterwards it is absent | `levels`, `zero-runs`, `click` |
| 8. Latency | A 0 dB send through the matrix and target node is a bit-exact copy, in the same cycle (lag 0), of the signal entering the matrix, on each channel; the ramp's right channel is −0.5 times its left, so a left channel fed to both sides fails | `pwh.py lag`: index-coded ramp, the source's monitor and the target's in one recording per channel |
| 9. Explicit attach | (Outputs armed and the microphone given consent where the case needs them; each engine reset is checked to forget both first.) A physical target attached by the user plays its mix into the fake sink at the send level and stays attached across an engine reset (which recreates the Mixyard nodes), after which the matrix plays again; a second sink with the same description is not linked in its place; removing a microphone from one of two strips keeps the other's input, and deleting the last strip that uses it releases it; a microphone on two strips and a sink on two physical and two virtual output strips stay linked to every strip after an engine reset; a detached microphone stays released through an engine reset even while saving the profile fails, and the other attachments stay; requests to change the default output or input are refused and the `default` metadata stays | monitor capture, `pw-dump`, `pw-metadata` |
| 10. Teardown and restart | (After the restart an attached output is checked to be disarmed.) SIGTERM ends the daemon with status 0, removes its IPC socket, leaves no panic in its log and leaves no Mixyard nodes or links (a crash would free the graph objects too, so the exit status is required; the same holds for the final SIGTERM); after a restart all three kinds of attachment and a seeded application assignment are gone, in the saved profile too, so nothing links to the fake hardware; mixes, sends and each target's mix are kept. Then a strip that syncs volume and mute with its devices (seeded in the profile) sets the attached sink's volume and mute, also after an engine reset that replays the sink onto a second strip; once detached it no longer changes them, and the other strip stays linked | `pw-dump` (node `Props`), profile file, daemon status |
| 11. No other output | With every other sink removed, WirePlumber may fall back to a Mixyard sink, but from removal to return the `default` metadata (monitored) changes only in the effective default sink: not while the application sink is removed; once the last other output is going (no other `Audio/Sink` or `Audio/Duplex` in a graph dump taken then) only to a Mixyard sink present in that dump, and once the real sink is back only to the starting default, with no second fallback; nothing is removed, and the configured defaults read during the fallback stay as at the start; once the real sink is back, fresh reads show it is the default again and the `default` metadata matches the start (the monitor must still be running then, but its log need not show the restore: one PipeWire 1.0.5 run logged the fallback and not the restore, and a missed entry can only hide a change). Metadata records no writer, so the daemon's own PipeWire protocol log (`PIPEWIRE_DEBUG=conn.protocol-native`), read after each of its first two runs has ended, shows that it wrote no metadata at all (#154); a write by `pw-metadata` is the positive control; after the final SIGTERM the graph's nodes match the baseline | `pw-metadata`, `pw-dump` |
| 12. Microphone consent | (Runs after case 8.) An attached microphone without consent is not linked, has no capture bridge, and its strip's mix is exact zeros; with consent the mix is an exact copy of the microphone's index-coded signal; a revoke unlinks it within 1 s and the mix is exact zeros from 1 s after the command; a microphone that comes back (same name, new node) has no consent, and a grant naming the listing from before is refused, as is one naming another device's listing (#167, #189), and neither links anything; while it is unplugged, the mix is exact zeros and its bridge is gone; a drop of the bridge's link to a strip and a detach of that strip handled before the queued recovery (#153) leave the strip unlinked and silent, while the other strip keeps the microphone; a drop and a revoke where the bridge goes with its last strip leave nothing linked from the microphone, the mix silent and no panic in the daemon log | `pw-dump`, monitor capture (`silence`, `compare`), daemon status |
| 13. Output arming | An attached output that is not armed gets no link and exact zeros, and an arm that names another listing than the daemon's current one is refused and links nothing (#167, #189); armed, it plays its mix at the send level; a disarm unlinks it within 1 s with exact zeros from 1 s after the command; with an arm of another output stuck (test-only hook), a disarm and a revoke still unlink and silence their devices within 1 s, and neither is linked again (#160, #164); a drop and a disarm handled before the queued recovery leave it unlinked and silent; an output that comes back is disarmed; while a second output has the name of an armed one, the armed one keeps its links, the other gets none and cannot be attached, and neither can be armed; a microphone cannot be attached to an output strip; an engine reset forgets consent and arming | `pw-dump`, monitor capture (`levels`, `silence`), daemon status |
| 14. Foreign links | A foreign link from Mon's monitor into Alpha (a loop through the matrix) is removed within 1 s and reported as removed; a foreign link from the microphone into Bravo stays and is reported; application streams are not reported; a removed foreign link is no longer reported; arming an output that another program already links to Mon is refused with that reason and leaves the link alone, and works once the link is gone (#157) | `pw-dump`, daemon status |
| 15. Link endpoints | (Test-only hook, see Run it.) Arming a sink makes Mixyard's link land on another sink that was never armed, as PipeWire 1.0 does when the armed sink's port id passed to another device before it handled the request (#163): for a physical and a virtual output, the daemon logs that it destroyed the link that joined the other sink, the other sink has no link within 1 s and hears at most 50 ms of sound (exact zeros afterwards), and the armed sink ends disarmed and unlinked | daemon log, `pw-dump`, monitor capture (`pwh.py sound-frames`, `silence`), daemon status |
| 16. Product CLI | (Runs last, against the daemon of cases 10 and 11.) `mixyard status` without a profile claims nothing applied; `mixyard apply` of a profile with recording inputs is refused without `--reviewed` and saves no draft or engine change, and `--dry-run` lists steps and changes nothing; with it, the engine holds exactly the profile (the earlier strips are gone, and their layout is saved first in a private file, #181) and `status` agrees; the profile's sends play at their levels; `mixyard set` moves one send to a new level and leaves the other, and saves it in the desired draft; `mute` silences that send, `unmute` restores it; a send changed with `mixyard-client` shows as the only difference in `status`, `set` on another send is then refused (exit 6) and saves nothing, and `apply` restores it with one step; with another program that is always faster between `mixyard` and the daemon (`rival.py`), `set` and `apply` plan again, and `apply` repeats a step that program undid (#184); with every mix of the profile renamed by hand, `apply` makes them again and the renamed ones go, their layout with its sends saved first; if it cannot be saved, `apply` exits 4 and the engine keeps them; the install guide's starter profile, with the fake devices: nothing is captured or played until `mixyard consent grant` and `mixyard arm`, `status` gives each device's state at every step (also unplugged and back), and `mute` and `unmute` of the headphones are heard there (#182); `mixyard setup`, answered question by question: nothing changes without a yes, a device allowed before is not used until the yes, and the music starts at −30 dB also if a strip of the same name had a gain; a stop sent to the HTTP API is refused and the daemon keeps running; `mixyard stop`, sent while an engine reset has the PipeWire manager down, ends the daemon with status 0, removes its socket and every Mixyard node, and logs no panic; afterwards `status` reports `not-running`, a second `stop` succeeds, and `set` exits 4 without changing the draft | `levels` on the output's capture, the profile store, `pw-dump`, exit status |
| 17. Real-time safety | (Runs after case 15.) PipeWire's data threads make no malloc-family call, futex wait or wake, contended pthread lock wait, condition wait, `sched_yield` or sleep: over each daemon's whole run from the thread's first loop wait on, teardown included (checked at every stop, in the full suite and in `--matrix-only`), and in three windows of this case, which puts every effect (gain, RNNoise, bleep) on one source. Before the daemon starts, a positive control shows the audit flags each kind. First each effect shows in the target's audio: RNNoise's voice detector takes the tone for speech, so it passes at −6 dB in every second (a detector that never ran would close the gate; the denoiser reshapes the tone's phase from frame to frame, so its 10 ms blocks are not checked), and with the detector's threshold at 1, so nothing counts as speech, the gate takes it at least 20 dB below the gain's −6 dB; the bleep replaces it with its own tone. On one meter socket, from its first reading on, the source's meter reads the tone at −6 dB, follows it to −26 dB and reads 0 % once it stops: every reading of each 2 s step is in its band, with at least 5 readings in every second. Then the windows: all effects running while their parameters change, with a meter reading in every second; edit batches (2000 values each, from four connections, at least 10 000 values applied and at least 2 replies for every filter in every second, none started after the window) back to back, including two-property gain batches that alternate between two unity settings, while the target stays at exactly 0 dB in every 10 ms block (half a batch would play at +12 dB); and the same edits at a 64-frame quantum, where a lock the callback shared with the edits would be hit many times a second. A probe filter that lives only around that window (its last reply at most 0.5 s after the end) must log, after its disconnect, that its shortest and longest cycle were both 64 frames, and so many cycles that at least 3/4 of what a 64-frame quantum gives fell within the edits (from the first request to the last reply), even if it ran at full rate whenever it lived outside them (`pwh.py probe-bound`). Every daemon's whole run is audited when it stops, also the last one, which `mixyard stop` ends (case 16) | `rt-audit.so` (`LD_PRELOAD`), `rt-audit-selftest`, `pwh.py rt-audit`, `levels`, `hammer`, `meter-ws`, `meter-steps`, `probe-bound`, daemon log |
| 18. Devices at start | (Checked at the daemon starts of cases 1 and 10.) The daemon's device list, read as soon as `mixyard status` first reports it running (what `scripts/preview.sh install` waits for), already lists the fake speakers and microphone, which existed before it started (#193: they used to arrive about a second later, so an `apply` or `arm` right after the start found them missing) | `/api/get-devices` at the first `"running": true` |
| 19. Closed terminal | (Runs last, with a daemon of its own.) A daemon started in a terminal ends with status 0 when that terminal closes (SIGHUP), removes its IPC socket and leaves no Mixyard nodes or links (#196) | exit status, `pw-dump` |
| 21. A clock of its own | (Runs after case 15.) A microphone on a driver of its own, with cycles of 256 frames and a clock 20 Hz slower than the graph Mixyard plays in, plays a tone for 40 s without a gap or a jump (#170). A jump fails unless the machine itself stalled just then, which threads above PipeWire's priority on every processor tell (`rt-late.c`); such a recording is made again, and if all three are like that the case is reported as not judged | `pw-top`, `rt-late`, `pwh.py steady` on a monitor capture |
| 22. Above full scale | (Runs after case 8.) A tone at 0.8 through a +6 dB send leaves the mix at 1.596: neither clipped nor limited | `levels` |
| 23. Live effects | (Runs after case 17.) A source gets effects while it plays, without a click, and with every stage off they are a copy. Five equalizer bands and the low cut give the levels of the RBJ cookbook's formulas, computed apart from Mixyard's code, within 0.03 dB; compressor, gate and limiter hold their static curves; `mixyard effects levels` reports what was measured. Every parameter and switch turned from end to end, going through the presets, and taking the effects out make no click and no forbidden call on the data thread. On an output next to another filter, in both orders, both count, also after an engine reset; a value out of range and a second set of effects are refused; removed channels leave no filter behind | `levels`, `pwh.py eq-gain`, `smooth`, `stats`, rt-audit |
| 24. Applications and levels | (With a daemon of its own, before case 19; the earlier ones must write no stream target.) WirePlumber places the streams, as on a desktop. An application plays into the default device until a channel is chosen for it, then into that channel, also when it is started again, while another application stays; a recorder gets the mix, also the next time, and its file holds the mix's tone at its level. Taking a route back works while the application runs and while it does not. A level set with `wpctl` on an output goes back to the user's, `mixyard status` tells, a mute from outside stands, `keep-level off` lets a level stand, and Mixyard's own quick changes are not taken for another program's | `links`, `wpctl`, `levels`, daemon status |
| 25. Buttons of a device | (After case 24, with its daemon.) Two sinks with the properties of Bluetooth headsets and an input device for each, and four players that play from a child process. While the setting is off, the daemon has no input device open. Switched on, it has that headset's buttons and not the other's. Play/pause pauses exactly the two players heard there, and a second press resumes exactly those, not one paused by hand before; the player on the other headset is asked nothing, nor is `playerctld`. Pause never starts anything, next goes to one player, a primary application is the only one asked, and with the send muted none is. A volume key gives the buttons back, and the reconnected headset's are taken again. They are given back when the device is detached or unplugged, when the setting is switched off and when the daemon stops, and taken again after an engine reset. The setting outlives a daemon restart, and the buttons are taken again with the headset, which comes back by itself | the players' own log of requests, `/proc/locks`, `/proc/PID/fd`, `mixyard status` |
| 26. Mixes in mixes | (After case 25, with its daemon.) Sources go through one and two nested mixes at the product of the levels, within 0.01 dB; a source that is only in the outer mix is not in the inner one. A level changed in the inner mix is heard in both outer ones. Changing levels, muting, adding a second way and taking it out make no click; muting a mix in another, a mute button for the inner mix, taking the mix out and removing the source each fade in 10 ms to exact zeros. A second way adds up, and `mixyard-client` says so. A loop is refused with the way it takes. A call that gets into its own mix through another is reported by `mixyard status`. The nesting outlives an engine reset, and `mixyard apply` saves the layout, removes it and matches | tone levels, `pwh.py smooth` and `click` on monitor captures, reports of `mixyard` |
| 27. Devices after a start | (After case 26, with its daemon.) Bluetooth headphones and two USB microphones, simulated with the PipeWire properties real ones have; each microphone has its own tone. One is allowed at every start, the headphones are by default, the other microphone is not. After a daemon restart, an audio reset and a killed daemon the first two are linked again and play at their levels, the other has no link and its mix is exact silence, until `mixyard resume`; mixes, sends and volumes are the same throughout. A missing device is reported and comes back when it appears, also after unplugging. Another address or serial number under a remembered name, a second device of the name, another USB port and another computer are not taken. A USB microphone without a serial number is refused for every start and not taken after one, an output without one is; `at-start` does not act on the remembered microphone while another of its name is allowed, and one allowed without a strip is still offered; `resume` with a name of two devices takes neither. A strip that shares its level changes no other headphones, gives its own the volume before they play, and leaves them muted if they were muted meanwhile. A revoked (then killed), disarmed, detached or switched-off device stays away, also one revoked as it is pulled out; a revoke that cannot be saved fails, also when repeated. | `links`, tone levels, `silence`, `mixyard status`, the profile |
| 20. Soak | (Only with `--soak MINUTES`, alone, nightly for 30.) While applications come and go, levels and mutes move, every source and output runs effects, a mix and a source with changing effects are made, renamed and deleted, an output changes its mix and a UI opens and closes its meters, over and over: after 2 minutes of warm-up the daemon's memory grows by at most 8 MiB and the graph counts at most 6 xruns per minute (without the one a test player's own start may cost); with nothing playing, the daemon holds exactly as many threads and open files at the end as after 10 rounds; afterwards every mix still plays its levels, and the stop leaves nothing behind | `/proc`, `pw-top`, `pwh.py sample-loop`, `soak-check`, `levels` |

Expected levels come from the dB values the test sets, not from the daemon.
Cases 3–8 and 17 also run on their own at 44.1 kHz (`--rate 44100 --matrix-only`).

`levels` checks each tone in every second and in every 10 ms block: the
signal must be exactly the expected tones, without silence, clicks or a phase
jump (a skipped or repeated buffer), and an absent tone stays below its floor
in every block, so a gain or routing fault of 10 ms fails. Only case 7 allows
a few glitched blocks, where the removed source's tone stops: at most four,
all within two adjacent 10 ms blocks (on either channel). Those blocks are not
checked for the other tones' levels, so a gain fault of the surviving tones
inside that 20 ms passes; a longer one, or one elsewhere, fails (a negative
control drops a surviving send to 10 % for 40 ms). Its limit: every
tone is a multiple of 100 Hz, so a skipped or repeated stretch of a whole
number of 10 ms blocks keeps every phase and passes. The tones are the same on
both channels; case 8 checks that each channel reaches its own side.

`click` checks the fade's shape twice: each quarter's peak within 3 % of a
linear fade's, and every sample against the same sample a whole number of
tone periods earlier times a linear gain, within 5 % of full level (the fade may
sit up to two frames off). A fade that bends less than that passes. With the
command's capture frame it bounds when the fade starts: not before that frame
(less 20 ms) and not more than 200 ms after it. The recorder counts whole cycles of
the graph, so a fade up to a quantum later than the engine could have started it
passes.

Negative controls check that `levels`, `silence` and `click` detect a 0.02 dB
error, a tone that should be absent, a short gap, a skipped buffer, one second
at half gain, another tone mixed in, 10 ms at 95 % gain, an absent send heard
for 10 ms, sound where silence is expected, an unramped cut (also one at a
zero crossing with a silent channel), fades ten times or 20 % too long or
of the wrong shape, a 55 % dip inside the fade, a fade 300 ms before the mute command, a fade before the
command's capture frame that the 800 ms full-level window alone accepts, a fade
300 ms after that frame, and a mono capture. `lag` and `zero-runs` were checked against synthetic
signals with a one-quantum delay, silent channels and a gap.

Any deviation fails the run, including a dropout. There are no automatic
retries. Captures are made by `rt-record.c`, not `pw-record`, which loses whole
cycles without a word while the disk is busy (#222): it copies the samples on
PipeWire's data thread, and a thread of its own writes the file, which may take
up to a minute (each run checks two seconds at its start). If the graph itself runs a
cycle without the recorder, the run fails with "missed FRAMES at FRAME", also
where the check would not have noticed: Mixyard may be what was too slow. (Not
between two drivers of the graph, whose clocks are unrelated.) The suite waits
for the disk (`sync`) before it starts. A failed level check
writes what was measured to the log and the job summary, and CI keeps the
captures.

## Real-time audit

`rt-audit.c` is built at the start of each run and preloaded into the
daemon. It interposes the allocator; `syscall` for futex waits (how Rust's
`std` and `parking_lot` block on a lock or channel) and futex wakes (how
they hand work to a thread waiting on a lock, condvar, `std` channel or
thread park, even when the sender neither allocates nor blocks; a tokio
worker parked in its I/O driver is woken through an eventfd instead, which
is not seen); `sched_yield` (`parking_lot` spinning on a
held lock); the sleep calls; pthread mutexes, rwlocks and semaphores (tried
first, so only a lock another thread holds counts); and condition waits. It
logs each such call made on a thread PipeWire names `data-loop`
(`pw-data-loop` on 1.0, `data-loop.N` later) once its loop runs (PipeWire's
`module-rt` has a new thread take a held lock before that), with a backtrace for a
thread's first 200. One wait is counted apart and does not fail a check: that
for the lock PipeWire's own event loop has from 1.6 on. Once a second it logs that each data thread is alive, so
a check fails if it saw no data thread at all. It counts everything else on the
thread, PipeWire's own work included. Each daemon gets a fresh log, and a
check accepts only that daemon's process in it.

Its limits: a lock taken without contention is a single atomic instruction;
glibc's own internal futex calls, other system calls (PipeWire signals its
graph with `write` and `read` on eventfds) and lock-free spinning leave no
trace either. Case 17 therefore makes contention likely: while edit batches
run (at least 10 000 values/s), a shared lock is held for well under 1 % of
the time, so at CI's quantum (2048) the callback rarely meets it; at 64
frames it does many times a second, and a probe filter's cycle count shows
that window ran at that quantum. Checked by mutants on a Boat VM (PipeWire 1.0.5), one
`--matrix-only` run each from a clean build of the changed crates, after an
unmutated run passed: one `Vec` allocated per cycle in the filter callback
fails the first window (4878 allocations); a `try_send` per cycle on a
channel whose receiver waits, which neither allocates nor blocks, fails it
too (2483 wakes); upstream's per-filter lock, taken by the callback and by
parameter edits, fails the 64-frame window (4 waits in `parking_lot`'s
rwlock; in one earlier run it failed the first window), and with the first
two windows' audits switched off it failed the 64-frame window in 7 runs of
7 (6 to 35 waits); an RNNoise that never runs its network fails the speech
check (the tone at 5e-5); a meter that publishes a constant peak fails the
−26 dB step.
A gain that reads its two values without `ParamSeq` passes the suite: a
cycle would have to land between the two stores of one batch, nanoseconds
apart, so the unit test `a_cycle_inside_a_batch_keeps_the_previous_settings`
in `pwv/gain.rs` covers it instead and fails on that mutant. The audit found that
RNNoise allocated in its first frame on every new data thread (nnnoiseless
plans its FFTs lazily in thread-locals), now patched (see
`engine/pipeweaver/vendor/nnnoiseless/MIXYARD.md`).

Case 8 measures from the source node's monitor, not from the player: on
PipeWire 1.4 the hop from a client stream into a virtual source node can add
one quantum (2048 frames in CI), on 1.0 it does not. That hop is PipeWire's
scheduling of the source node, before the matrix.

## Run it

The session refuses to start outside CI or a container, so it cannot touch
your own audio. In a throwaway container or VM:

```sh
cargo build --locked --release --manifest-path engine/pipeweaver/Cargo.toml \
  --features mixyard-daemon/fault-injection   # mixyard-daemon, mixyard-client, mixyard
tests/linux-audio/install-deps.sh
tests/linux-audio/run.sh --bin engine/pipeweaver/target/release --out linux-audio-out
```

The `fault-injection` feature builds in a test-only hook that case 15 needs:
with `MIXYARD_FAULT_LINK_LANDS_ON=<decoy>:<victim>` (run.sh sets it), every
link Mixyard asks for into the device `<decoy>` is requested from PipeWire
with `<victim>`'s ports (`engine/pipeweaver/pipewire/src/store/fault.rs`).
CI's audio lanes build with it; release builds never do. Without it, case 15
fails at its first check.

Case 25 needs it too: `MIXYARD_FAULT_INPUT=<directory>` holds the input devices
the daemon finds, instead of the machine's (`daemon/src/media/buttons.rs`). The
key events come from a pipe, and a lock on it stands for the grab, so the
kernel's own grab (`EVIOCGRAB`) is not tested here.

`MIXYARD_HARNESS_ALLOW_HOST=1` overrides the container check on a disposable
machine. Logs, captures, `pw-dump` snapshots and each check's JSON land in
`--out`; CI uploads them when a lane fails.

## Files

- `session.sh`: private D-Bus, PipeWire and WirePlumber with fake hardware
  (`ci_hw_sink`, `ci_hw_source`), no real devices, all state in a temporary
  directory. From the Linux preview harness of PR #144.
- `pwh.py`: signal generation, audio checks and `pw-dump` queries (Python
  standard library only). Every check prints one JSON line and exits 0 (pass),
  1 (fail) or 2 (error).
- `lib.sh`: shell helpers for playing, recording and checks.
- `matrix.sh`: the mix matrix cases (3–8).
- `consent.sh`: microphone consent, output arming, foreign links and link
  endpoints (12–15), run after case 8.
- `rt.sh`, `rt-audit.c`, `rt-audit-selftest.c`: the real-time audit, its
  positive control and case 17. The audit needs a C
  compiler (`install-deps.sh` installs `gcc`) and `addr2line` (binutils) to
  name the code in a backtrace.
- `apps.sh`: applications and levels (24).
- `keys.sh`, `player.py`: the buttons of a device (25), with players that speak
  MPRIS.
- `nested.sh`: mixes that go into other mixes (26).
- `resume.sh`: the user's devices after a start (27).
- `cli.sh`: the product CLI `mixyard` against the daemon (16), run last.
- `run.sh`: the cases above; `--rate HZ` sets the graph rate and
  `--matrix-only` runs cases 3–8 and 17 alone.
