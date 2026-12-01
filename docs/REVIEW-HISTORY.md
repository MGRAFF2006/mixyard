# Integration and review history

This page keeps the integration provenance that used to live in the root
README. It is maintainer context, not user documentation. Current evidence,
exact reviewed heads and per-checkpoint check results are recorded in
[STATUS](STATUS.md); priorities are in the [roadmap](ROADMAP.md).

## Integrated baseline

The development baseline assembles the original seven reviewed components from
[#9](https://github.com/MGRAFF2006/mixyard/pull/9) with reviewed headless
runtime, routing diagnostics, local profiles and native desktop
build/lifecycle slices. The first complete source → mix → consumer/physical-output
workflow remains blocked.

The original seven components are preserved through merged
[#9](https://github.com/MGRAFF2006/mixyard/pull/9). Later normal merges import
[runtime #8](https://github.com/MGRAFF2006/mixyard/pull/8),
[diagnostics #10](https://github.com/MGRAFF2006/mixyard/pull/10),
[profiles #11](https://github.com/MGRAFF2006/mixyard/pull/11) and
[native desktop #12](https://github.com/MGRAFF2006/mixyard/pull/12). Exact heads
and combined checks are recorded in STATUS; later source-branch changes are not
implicitly included. Native private-client evidence #13 is excluded.

## Boundaries recorded at integration

- The Rust CLI validates and plans, explains configured routing, stores desired
  profiles/drafts, and connects to an explicitly started lifecycle runtime.
  Runtime status reports `backendAvailable: false` with null
  desired/audio/applied revisions; audio mutation and native media dispatch are
  unavailable. Diagnostics describe projected intent/planning with unknown
  native state; profiles never apply audio and report `confirmedWorkingSetup: null`.
- The desktop defaults to Not connected and can explicitly attach to an
  already-running owned local runtime through a read-only lifecycle bridge.
  Connected reports unavailable audio and null revisions; the optional fixture
  demo stays in memory. Its separate native shell has three-OS build gates and
  scoped Linux release-webview checks. Physical tray/Dock behavior,
  Windows/macOS GUI, assistive technology and broader performance qualification
  remain blocked.
- Linux external graph mutation is disabled; Windows/macOS virtual microphone
  injection is unimplemented and unqualified. IPC, storage and compilation do
  not prove audio quality or privacy.
- Optional mix-to-mix routing, native media controls and actual audio execution
  remain gated in the [reviewed plan](PLAN.md) ([interactive version](plan.html)).
  The [native discovery contract](backend-contract.md) defines what a backend
  must report.

Historical plan documents describe intended capabilities; STATUS records what
the checkout actually provides.

## Other maintainer context

The [laptop SSH setup prompt](LAPTOP-SSH-PROMPT.md) is separate machine-access
context for the maintainer's hardware, not a development prerequisite.
