# Status

Updated 2026-12-12.

## Current state

Live audio routing works on Linux through the engine in
[`engine/pipeweaver`](../engine/README.md), a fork of Pipeweaver, built from
source. It is tested headlessly on PipeWire 1.0 and 1.4 on every pull request;
nothing has been released. A preview runs from source as a systemd user
service with [`scripts/preview.sh`](../scripts/preview.sh) and the
[install guide](install-linux.md); it has not been tried on a physical desktop
or with real hardware. The third-party license inventory is complete, so a
tagged release is no longer blocked on licensing. Windows and macOS have no audio backend
([#51](https://github.com/MGRAFF2006/mixyard/issues/51)). Open work for the
Linux 0.1 preview is in the [roadmap](ROADMAP.md) (#132).

Work outside the live audio path was parked on 2026-12-11: network audio and
codecs, remote/paired control, situations and automation, context observers,
interoperability adapters, mobile, and the Windows/macOS native adapters. On
2026-12-12 the pre-fork stack was removed once `mixyard` drove the engine: the
headless runtime (`mixyard-runtime`), the web service and console
(`mixyard-web`, `apps/web`), the Tauri desktop prototype (`apps/desktop`), the
old Linux adapter (`adapters/linux`) and the engine C ABI (`adapters/engine`).
Parked code, history and evidence are in the annotated tags
`archive/pre-pipeweaver-2026-12-11/*` (`git tag -l 'archive/pre-pipeweaver-2026-12-11/*'`);
the removed stack is in Git history before its removal.

## What exists and runs

| Part | Where | State |
| --- | --- | --- |
| Audio engine | `engine/pipeweaver`: `mixyard-daemon` | PipeWire graph, mix matrix, consent and arming, devices that come back after a start, foreign-link policing, loopback web UI and API, private local socket |
| Product command | `engine/pipeweaver/cli`: `mixyard` | Offline validate/plan/explain and profiles; `apply`, `status`, `set`, `mute`, `consent`, `arm`, `resume`, `stop` against the daemon ([CLI guide](cli.md)) |
| Engine tool | `engine/pipeweaver/client`: `mixyard-client` | Every daemon command, outside any profile |
| Routing policy, planner, diagnostics | `src/lib.rs`, `src/diagnostics.rs` | Pure JSON computations; no device access |
| Profiles and drafts | `src/profiles.rs` | Revisioned local store with undo and conflict detection; its draft is the desired state `mixyard apply` brings the engine to |
| Live effects | `src/dsp/rack.rs`, in the engine as one filter per channel | Gate, equalizer, compressor, delay, limiter on any source or output, with presets and meters ([effects](effects.md)); measured headlessly, not yet judged by ear |
| PCM, clock adaptation, Float64 DSP, latency | `src/audio*`, `src/dsp`, `src/latency.rs` | Offline and callback-safe processing, tested with synthetic signals; the engine's mix matrix uses the audio core |

## Where the record lives

- Decisions, reviews and verification: GitHub pull requests and issues.
- Checks on every pull request: [`ci.yml`](../.github/workflows/ci.yml)
  (`rust`: the core library) and
  [`linux-audio.yml`](../.github/workflows/linux-audio.yml) (`Engine fmt,
  clippy and unit tests`, and the audio suite on PipeWire 1.0 and 1.4).
  [`nightly.yml`](../.github/workflows/nightly.yml) runs the core on Windows,
  macOS, beta and the release toolchain plus the DSP render; it also gates
  [`release.yml`](../.github/workflows/release.yml), which builds the Linux
  engine archive with its installer.
- Shipped changes: [CHANGELOG](../CHANGELOG.md) and GitHub releases.
