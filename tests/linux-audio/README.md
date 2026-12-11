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
| 1. First start | Nodes say Mixyard, never Pipeweaver; no physical devices in the default layout; default sink and source unchanged; nothing linked to the fake hardware | `pw-dump`, daemon status, `default` metadata |
| 2. Control surface | Socket directory 0700 and socket 0600, owned by the user; the daemon's only listener is `127.0.0.1:6498`; a connection to a non-loopback address is refused; a foreign `Host` (DNS rebinding) and a cross-origin command or WebSocket upgrade get 403 | `stat`, `ss`, `curl` |
| 3. Gain and mix-minus | Tones played into two virtual sinks arrive on two virtual sources at the expected gain (relative error under 1e-3 in every second); the tone without a route is below 1e-5 | per-frequency correlation of the captures (`pwh.py levels`) |
| 4. Live control | A volume change takes effect; source mute and target mute give exact zeros; unmute restores the level | `levels`, `silence` |
| 5. Explicit attach | A physical target attached by the user plays into the fake sink at the expected gain; a request to change the default output is refused and the defaults stay | monitor capture, `default` metadata |
| 6. Teardown and restart | SIGTERM leaves no Mixyard nodes or links and the graph's nodes match the baseline; after a restart the attachment is gone, so nothing links to the fake hardware | `pw-dump` |

Negative controls check that `levels` and `silence` detect a wrong gain, a
tone that should be absent, and sound where silence is expected.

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
`--out`; CI uploads them when a lane fails.

## Files

- `session.sh`: private D-Bus, PipeWire and WirePlumber with fake hardware
  (`ci_hw_sink`, `ci_hw_source`), no real devices, all state in a temporary
  directory. From the Linux preview harness of PR #144.
- `pwh.py`: signal generation, audio checks and `pw-dump` queries (Python
  standard library only). Every check prints one JSON line and exits 0 (pass),
  1 (fail) or 2 (error).
- `lib.sh`: shell helpers for playing, recording and checks.
- `run.sh`: the cases above.
