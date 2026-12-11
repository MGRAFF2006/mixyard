# Linux audio acceptance suite

Headless checks for the Mixyard engine daemon (`engine/pipeweaver`) in a
private PipeWire session. CI runs it on every pull request in
[`linux-audio.yml`](../../.github/workflows/linux-audio.yml), on Ubuntu 24.04
(PipeWire 1.0) and in a `debian:trixie` container (PipeWire 1.4). The nightly
run repeats it with 20-second captures.

The oracles do not ask the daemon what it did. They measure the audio and the
graph:

| Case | What must hold | Oracle |
| --- | --- | --- |
| 1. First start | Nodes say Mixyard, never Pipeweaver, and have the lowest default priority; no physical devices in the default layout; streams that identify as Firefox and Chromium get no links from Mixyard and no stream targets, and assigning one is refused; the `default` metadata (defaults and stream targets) is unchanged; nothing linked to the fake hardware | `pw-dump`, `pw-metadata`, daemon status |
| 2. Control surface | Socket directory 0700 and socket 0600, owned by the user; the daemon's only listener is `127.0.0.1:6498`; a connection to a non-loopback address is refused; a foreign `Host` (DNS rebinding, or `localhost`) and a command or WebSocket upgrade from another origin (including another loopback address) get 403; responses forbid framing; the client refuses a runtime directory other users can write | `stat`, `ss`, `curl` |
| 3. Gain and mix-minus | Tones played into two virtual sinks arrive on two virtual sources at the expected gain (relative error under 1e-3 in every second); the tone without a route is below 1e-5 | per-frequency correlation of the captures (`pwh.py levels`) |
| 4. Live control | A volume change takes effect; source mute and target mute give exact zeros; unmute restores the level | `levels`, `silence` |
| 5. Explicit attach | A physical target attached by the user plays into the fake sink at the expected gain and stays attached across an engine reset (which recreates the Mixyard nodes); a second sink with the same description is not linked in its place; removing a microphone from one of two strips keeps the other's input, and deleting the last strip that uses it releases it; a detached microphone stays released through an engine reset even while saving the profile fails; requests to change the default output or input are refused and the `default` metadata stays | monitor capture, `pw-dump`, `pw-metadata` |
| 6. Teardown and restart | SIGTERM leaves no Mixyard nodes or links; after a restart all three kinds of attachment and a seeded application assignment are gone, in the saved profile too, so nothing links to the fake hardware | `pw-dump`, profile file |
| 7. No other output | With every other sink removed, WirePlumber may fall back to a Mixyard sink, but from removal to return the `default` metadata (monitored) changes only in the effective default sink, to a Mixyard sink and back, and the configured defaults read during the fallback stay as at the start; once the real sink is back it is the default again and the `default` metadata matches the start; after the final SIGTERM the graph's nodes match the baseline | `pw-metadata`, `pw-dump` |

Negative controls check that `levels` and `silence` detect a wrong gain, a
tone that should be absent, and sound where silence is expected.

The engine's audio callback is not real-time safe yet, so a capture can
contain a dropout. `levels` checks every 10 ms block: the signal must be
exactly the expected tones, without silence, clicks or a phase jump (a
skipped or repeated buffer). A failure counts as a dropout (`"dropout":
true`) when every second with a wrong level has at most 10 glitched blocks
and all its other blocks are at the expected level; a gain error shows in
those clean blocks. Negative controls check that a short gap and a skipped
buffer are dropouts, and that a wrong gain, with or without a gap in it, is
not. On pull requests only such a failure is retried, once; the retry is logged as a warning (a GitHub
annotation, and a line in the job summary with what was measured), and the
run keeps its captures. The nightly run sets `MIXYARD_AUDIO_STRICT=1`, so a
dropout fails it. A wrong level, a tone that should be absent, or a
failed capture or probe fails at once, as does a second failure. Mute checks
expect exact zeros and are not retried.

Gains follow the daemon's current volume curve, `(volume / 100) ^ 3.8`.
When Mixyard's dB gain model replaces it, `gain()` in `run.sh` changes with it.

## Run it

The session refuses to start outside CI or a container, so it cannot touch
your own audio. In a throwaway container or VM:

```sh
cargo build --locked --release --manifest-path engine/pipeweaver/Cargo.toml
tests/linux-audio/install-deps.sh
tests/linux-audio/run.sh --bin engine/pipeweaver/target/release --out linux-audio-out
```

`MIXYARD_HARNESS_ALLOW_HOST=1` overrides the container check on a disposable
machine. Logs, captures, `pw-dump` snapshots and each check's JSON land in
`--out`; CI uploads them when a lane fails or a check was retried.

## Files

- `session.sh`: private D-Bus, PipeWire and WirePlumber with fake hardware
  (`ci_hw_sink`, `ci_hw_source`), no real devices, all state in a temporary
  directory. From the Linux preview harness of PR #144.
- `pwh.py`: signal generation, audio checks and `pw-dump` queries (Python
  standard library only). Every check prints one JSON line and exits 0 (pass),
  1 (fail) or 2 (error).
- `lib.sh`: shell helpers for playing, recording and checks.
- `run.sh`: the cases above.
