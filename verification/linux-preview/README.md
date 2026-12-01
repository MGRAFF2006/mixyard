# Linux preview: headless PipeWire acceptance harness

Acceptance cases for [Linux preview 0.1](../../docs/linux-preview.md) run on
an isolated headless PipeWire + WirePlumber session with fake hardware, never
on a developer's audio session. CI runs every case on one lane per PipeWire
version ([`linux-preview.yml`](../../.github/workflows/linux-preview.yml)).

| Lane | Image | PipeWire |
| --- | --- | --- |
| `ubuntu-24.04` | GitHub runner | 1.0.5 |
| `debian-trixie` | `debian:trixie` | 1.4.2 |
| `fedora-43` | `fedora:43` | 1.4.11 at the time of writing (≥ 1.4.8; each run records the exact versions in its summary) |

WirePlumber is 0.4.17, 0.5.8 and 0.5.14 on these lanes.

## What a case gets

`harness/run-case.sh` gives every case its own fresh session:

1. Private `XDG_RUNTIME_DIR`, config, state and data directories, a private
   D-Bus session bus and no system bus. It unsets every `PIPEWIRE_*`,
   `PULSE_*`, `WIREPLUMBER_*`, `SPA_*` and `JACK_*` variable and disables
   WirePlumber's ALSA, Bluetooth, V4L2 and libcamera monitors, so real
   devices are never opened. Then it starts `pipewire` and `wireplumber`
   (and `pipewire-pulse` with `pulse=1`). It refuses to start outside GitHub
   Actions or a container unless `MIXYARD_HARNESS_ALLOW_HOST=1`. It waits until
   WirePlumber has published the `default` metadata and records the server,
   libpipewire and WirePlumber versions in `versions.json`.
2. Fake hardware that is not Mixyard-owned:
   - `ci_hw_sink`: `Audio/Sink` ("CI Hardware Speakers"), the default sink;
   - `ci_hw_source`: `Audio/Source` ("CI Hardware Microphone"), the default
     source: a never-ending stream of the `mic` signal (a `pw-cat` stream node
     with `media.class=Audio/Source`, priority 2000, never autoconnected).
   The run starts only once both are the defaults and nothing is linked into
   `ci_hw_sink`.
3. The case runs with a time limit (300 s by default).
4. After the case, the run fails if any process the case started is still
   running, or if any Mixyard-owned node or link remains 2 s after the case
   ended (`mixyard.owner` property or a `mixyard.` node name prefix, as in
   the contract). Then it
   saves `pw-dump.json`, `links.txt`, the default metadata and the daemon
   logs into the case's output directory and stops the session.

## Case convention

A case is an executable `cases/<name>.sh`; a `*.sh` file there without the
executable bit fails the run. Exit 0 means pass; anything else means fail.
There is no skip status. If a case can't run (for example, the
binary it needs isn't built), it fails. Cases in `cases/soak/` run only in
the soak job.

```bash
#!/bin/bash
# What this case proves, in one or two sentences.
# harness: quantum=256 quantum-limit=1024
source "$MIXYARD_HARNESS/lib.sh"          # set -euo pipefail, helpers below
cd "$CASE_OUT"                             # write evidence (WAVs, JSON) here
worker=$(require_bin mixyard-pw-worker)   # fails the case if it was not built
...
```

The `# harness:` line is optional. Its keys are `rate`, `quantum`,
`quantum-limit`, `pulse=1` and `timeout` (seconds); an unknown key fails the
case. `check` runs its command as a condition, so `set -e` does not apply
inside a shell function passed to it: such functions return their own status.

Environment provided to a case:

| Variable | Meaning |
| --- | --- |
| `CASE_OUT` | This case's artifact directory |
| `MIXYARD_HARNESS` | `harness/` |
| `MIXYARD_PW_RATE` | Graph rate (48000 unless the header sets `rate`) |
| `MIXYARD_PIPEWIRE_PID`, `MIXYARD_WIREPLUMBER_PID` | Daemon PIDs (for RSS sampling) |
| `MIXYARD_ENGINE_LIB`, `MIXYARD_ENGINE_INCLUDE` | `libmixyard_host.a` and its header directory |
| `MIXYARD_BUILD_BIN` | Directory of built binaries; also first on `PATH` |
| `MIXYARD_SOAK_SECONDS` | Soak duration (soak cases only) |

### How built binaries reach cases

`run-cases.sh --build DIR` exposes `DIR/lib/libmixyard_host.a` as
`MIXYARD_ENGINE_LIB` and `DIR/bin/*` through `require_bin NAME`. In CI,
`DIR` is `linux-preview-build`:

- **Engine library**: built once by the `build` job and downloaded into
  every lane.
- **Rust binaries** (`mixyard-runtime`, `mixyard`, `mixyard-web`; W3 and W6):
  add `cargo build --locked --release --features desktop --bin ...` to the
  `build` job and copy them into `linux-preview-build/bin/`. Glibc-built
  binaries from `ubuntu-24.04` run on every lane.
- **Session worker** (`mixyard-pw-worker`; W1): it links the lane's own
  libpipewire, so build it per lane at the marked step of the `cases` job,
  against `linux-preview-build/lib/libmixyard_host.a`, into
  `linux-preview-build/bin/`. `install-deps.sh` already installs gcc,
  pkg-config and the libpipewire headers.

When a case needs a new binary, the same PR adds its build step.

### Helpers (`lib.sh`)

| Helper | Does |
| --- | --- |
| `check DESC CMD...` | CMD must succeed |
| `expect_fail DESC CMD...` | Negative control: CMD must report a failed check (exit 1). Passing or crashing fails the case. |
| `require_bin NAME` | Prints the path of a built binary or fails |
| `play_into NODE WAV` | Plays a WAV into NODE through explicit links; sets `PLAY_PID` |
| `record_start NODE WAV [--monitor]` / `record_stop FRAMES` | Records NODE's outputs (a sink's monitor with `--monitor`) |
| `record_frames NODE WAV FRAMES [--monitor]` | Both in one step |
| `json_get PATH` | Reads a field from a `pwh` JSON line, e.g. `sink.default`, `nodes.0.id` |
| `pwh ...` | `harness/pwh.py` (below) |
| `pwh_bg ... &` | `pwh` for background use, so `$!` is Python itself (a backgrounded shell function would orphan its child when killed) |
| `"${RAW_PW_CAT[@]}" --playback\|--record ... -` | `pw-cat` with raw Float32 stereo on stdin/stdout on every version (1.0 has no `--raw`, 1.4 needs it), e.g. `pwh stream --signal ramp \| "${RAW_PW_CAT[@]}" --playback --target 0 -P '{ node.name=x }' - &` |

The run fails a case that leaves a process behind, so stop what you start.
The same goes for anything run in the background: make the program itself
the background process, not a function wrapping it.

### `pwh.py` (Python 3 standard library)

Every check prints one JSON line and exits 0 on pass, 1 on fail and 2 on
any error or crash (so `expect_fail` never mistakes a broken helper for a
detected problem). `--dump FILE` makes the pw-dump queries read a saved dump instead of
the live session.

| Command | Checks |
| --- | --- |
| `gen OUT --signal ramp\|mic --seconds S` | Writes a deterministic Float32 stereo WAV (index-coded ramp; `mic` can't be mistaken for `ramp`, not even with channels swapped) |
| `stream --signal S` | Endless raw signal on stdout (feeds `ci_hw_source`) |
| `compare --expected E --captured C [--gain G] [--tolerance-ulp N] [--min-frames N] [--max-offset N] [--max-settle N] [--max-gaps N] [--max-onset N] [--from-frame N]` | C holds one contiguous copy of `E × G`, bit-exact by default, at least N frames long, with only silence after it and no non-finite samples. The copy may start up to `--max-settle` frames (default 16384) after the first sound, because links are made port by port and one channel can arrive a few cycles before the other (finding R2). Inside that window every channel must already be silent or carry its aligned expected value, so a wrong signal there fails. Silent gaps after which the signal continues unchanged (dropouts, not wrong data) are reported in `gaps` and fail unless `--max-gaps` allows them. Also reports `onset_frame` (first non-silent frame), `settle_frames`, `offset` (frames of E lost before the copy) and `first_mismatch`. |
| `silence --captured C [--min-frames N]` | Exact zeros for at least N frames (an empty file fails) |
| `stats --captured C` | Frames, peak, RMS, onset; fails on non-finite samples |
| `mutate ...` | Copies a WAV with one sample replaced (negative controls) |
| `nodes [--prop k=v]... [--expect-count N]` | Node query (`id`, `serial`, `name`, `media_class`, `owned`) |
| `links [--to NODE] [--from NODE] [--expect-count N]` | Link query with node names and ownership. `--to X` lists X's input-side links and `--from X` its output-side links. `links --from <player>` shows which sink a stream plays into. |
| `assert-no-owned [--wait S]` | No Mixyard-owned node or link remains (re-checks for up to S seconds) |
| `assert-not-linked NODE` | No owned node or owned link feeds NODE (for example, an unarmed real sink) |
| `defaults [--expect-sink N] [--expect-source N]` | Neither the default sink nor the default source is owned (WirePlumber's `default` metadata) |
| `link SRC DST [--monitor] [--by-order] [--src-port NAME] [--dst-port NAME]` | Links ports by `audio.channel`, in id order, or one named port to another. Tests use it to create a foreign link, e.g. into the filter, or from a filter output or virtual mic to `ci_hw_sink`. Run it repeatedly to re-link. |
| `unlink SRC DST [--allow-none]` | Destroys every link from SRC to DST; fails if there was none |
| `wait-node NAME`, `wait-ready`, `versions` | Session plumbing |
| `sample`, `sample-loop --out F --interval S --pid name=PID...` | xruns (pw-top ERR column) and RSS samples |
| `soak-check F --warmup S --min-duration S --max-xruns N --max-rss-growth-kib K` | Bounded xruns and RSS growth after warmup |

## Version notes found while building the harness

- `pw-dump` does not reliably list metadata objects that WirePlumber
  exports (`default` among them); `pwh defaults` reads `pw-metadata -n default`.
  Metadata objects carry top-level `props`, not `info.props`.
- `pw-cat -` is a raw pipe on 1.0.5 (no `--raw` flag) but needs `--raw` on
  1.4; use `RAW_PW_CAT`.
- `pw-play` on 1.0.5 delivers the last quanta of a file after a silent gap,
  so record exact comparisons before the player reaches the end of its file.
- A `support.null-audio-sink` node with `media.class=Audio/Source` has only
  output ports, so it cannot be fed a signal.
- WirePlumber counts sinks (their monitors) as default-source candidates; on
  equal `priority.session` the first one wins.

## Running locally (container only)

Run the harness only in a throwaway container, never on a host whose audio
you use (it refuses to start elsewhere unless `MIXYARD_HARNESS_ALLOW_HOST=1`). From the repository root:

```sh
cargo build --locked --release --manifest-path adapters/engine/Cargo.toml
mkdir -p /tmp/lp-build/lib && cp adapters/engine/target/release/libmixyard_host.a /tmp/lp-build/lib/
docker run --rm -v "$PWD:/src:ro" -v /tmp/lp-build:/build:ro -w /src debian:trixie bash -c '
  bash verification/linux-preview/harness/install-deps.sh > /dev/null &&
  bash verification/linux-preview/harness/run-cases.sh --build /build /tmp/results verification/linux-preview/cases'
```

Use `podman` the same way, or `fedora:43` for a newer PipeWire. To run one
case, pass its path instead of the directory. To soak, add
`-e MIXYARD_SOAK_SECONDS=120` and pass `verification/linux-preview/cases/soak`.
Results land in the container's `/tmp/results`; mount a directory there to
keep them.

## Soak

Start the workflow manually with `soak_minutes` set (30–60 for acceptance 7,
75 at most). The `soak` job runs `cases/soak/` on every lane with
`MIXYARD_SOAK_SECONDS` set and uploads the samples. Pull requests never run
it. `harness-soak.sh` only proves the mechanism (sampling, bounds and a
bit-exact signal after the soak). Acceptance 7 adds the worker's PID and its
own bounds in the same shape.

## Acceptance map

Acceptance tests from [docs/linux-preview.md](../../docs/linux-preview.md#acceptance-ci-isolated-headless-session-never-a-developer-session):

| # | Acceptance test | Case | Status |
| --- | --- | --- | --- |
| 1 | Two sources → two mixes → two virtual mics route exactly; excluded sends absent | — | pending (W1, W3) |
| 2 | Live gain change via CLI and HTTP within bounded frames, no non-finite samples | `runtime-gain.sh` (runtime IPC; CLI/HTTP pending) | pending (W6) |
| 3 | Mute gives exact zeros; unmute restores | `runtime-gain.sh` | runtime cases |
| 4 | Source loss gives silence, no leaked nodes, links or memory | — | pending (W1, W3) |
| 5 | Stop removes all owned objects; status truthful; restart disarmed and without consent | `runtime-stop-restart.sh` | runtime cases |
| 6 | Mic consent, never linked unarmed, foreign link removed, no owned default | `runtime-consent-arming.sh`; foreign links: `worker-device-links.sh` | runtime cases |
| 7 | 30–60 min soak, bounded xruns and memory | `cases/soak/` mechanism only | pending (W1, W3) |
| 8 | Version matrix 1.0.5, 1.4.2, ≥ 1.4.8 | the three lanes above | lanes in place; met once 1–7 pass on every lane |

Runtime cases (`runtime-*.sh`) run the whole chain `mixyard-runtime serve` →
`mixyard-pw-worker` → the session. `cases/lib/runtime-case.sh` starts the
runtime with its own profile store and a traced worker (every protocol line
with a monotonic timestamp in `trace/`), and `cases/lib/ipc.py` sends one IPC
request per call (a stand-in until W6's CLI). `runtime-plan-crosscheck.sh`
compares the runtime's PLAN with W1's `wctl.py plan` for the same config.

Harness cases (not acceptance tests):

| Case | Proves |
| --- | --- |
| `harness-selftest.sh` | Session, fake hardware and defaults; playback into `ci_hw_sink` recorded bit-exact from its monitor; `ci_hw_source` delivers the `mic` signal bit-exact; idle monitor is exact silence; link, unlink, 3× re-link and single-port links; positive controls for an exact 0.5 gain, an allowed gap and a channel lagging at link setup; a truncated WAV is an error (rc 2). Negative controls, each of which must fail: wrong gain, wrong signal, wrong signal inside the settle window, a silent gap, one corrupted sample (reported at the right frame), NaN, too few frames, late onset, sound checked as silence, an empty recording, an owned node, an owned link into `ci_hw_sink`, an owned default sink, unlinking a missing link, and soak bounds |
| `harness-pulse.sh` | The `pulse=1` option: `pipewire-pulse` serves the private session |
| `harness-engine-lib.sh` | The workflow's engine library reaches cases and links with the lane's C toolchain |
| `soak/harness-soak.sh` | The soak mechanism (workflow dispatch only) |
