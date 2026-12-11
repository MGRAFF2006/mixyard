# Status

Updated 2026-12-11.

## Current state

Mixyard does not route live audio yet. `backendAvailable` and `audioApplied`
stay false everywhere until a live engine passes its acceptance tests.

The Linux side is being rebuilt on a fork of Pipeweaver. Work outside the live
audio path was parked on 2026-12-11: network audio and codecs, remote/paired
control, situations and automation, context observers, interoperability
adapters, mobile, and the Windows/macOS native adapters. Their code, history
and evidence are kept in the annotated tags `archive/pre-pipeweaver-2026-12-11/*`
(`git tag -l 'archive/pre-pipeweaver-2026-12-11/*'`); the former review history
document is in `archive/pre-pipeweaver-2026-12-11/main` at
`docs/REVIEW-HISTORY.md`.

## What exists and runs

| Part | Where | State |
| --- | --- | --- |
| Routing policy, planner, diagnostics | `src/lib.rs`, `src/diagnostics.rs`, `mixyard` CLI | Pure JSON computations; no device access |
| Profiles and drafts | `src/profiles.rs` | Revisioned local store with undo and conflict detection |
| PCM, clock adaptation, Float64 DSP, latency | `src/audio*`, `src/dsp`, `src/latency.rs` | Offline and callback-safe processing, tested with synthetic signals |
| Runtime | `src/runtime`, `mixyard-runtime` | Private local IPC, lifecycle, read-only PipeWire inventory; retired once callers move to the fork |
| Web service and console | `src/web`, `mixyard-web`, `apps/web` | Loopback console for routing drafts, profiles, inspection and offline DSP |
| Desktop shell | `apps/desktop` | Tauri prototype around the web console; read-only runtime connection |
| Linux adapter and native engine | `adapters/linux`, `adapters/engine` | Current Linux path until the fork replaces it |

## Where the record lives

- Decisions, reviews and verification: GitHub pull requests and issues.
- Checks: [`ci.yml`](../.github/workflows/ci.yml) on every pull request
  (`rust`, `engine`, `consoles`), [`nightly.yml`](../.github/workflows/nightly.yml)
  for Windows, macOS, beta and release toolchains, browser tests, the desktop
  shell and the DSP render; it also gates [`release.yml`](../.github/workflows/release.yml).
- Shipped changes: [CHANGELOG](../CHANGELOG.md) and GitHub releases.
