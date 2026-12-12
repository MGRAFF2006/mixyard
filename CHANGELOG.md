# Changelog

All notable changes to Mixyard are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
intends to follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
once it publishes releases. Before 1.0, minor versions may contain breaking
changes.

## [Unreleased]

No version has been released yet. This section summarizes what the `main`
branch provides today.

### Added

- **Routing policy and planner.** JSON configuration for sources, independent
  mixes and outputs with per-route levels, validated and planned against a
  device inventory. CLI commands `validate`, `plan`, `plan-media`, `inspect`
  and `explain` produce machine-readable plans and diagnostics without touching
  audio devices ([diagnostics](docs/diagnostics.md)).
- **Local profiles and drafts.** `mixyard profiles` stores named routing
  profiles and a revisioned draft with undo, conflict detection and preview
  ([profiles](docs/profiles.md)).
- **Local web console** (`mixyard-web`, `scripts/run-web.sh`). Loopback-only
  Vue interface to edit and persist routing drafts, manage profiles and run
  authoritative inspection ([web console](apps/web/README.md),
  [service contract](docs/web-service.md)).
- **Offline DSP workbench.** Float64 processing chains with gain/polarity,
  eight biquad types, delay, compressor, expander, FIR and channel matrices;
  offline previews with real meters, block-budget measurements, impulse-response
  delay probing and per-channel compensation ([DSP](docs/dsp.md),
  [workbench](docs/dsp-web.md), [latency](docs/latency.md)).
- **Headless runtime.** `mixyard-runtime serve` with current-user-only local
  IPC and read-only native device inventory on Linux
  ([runtime](docs/runtime.md)). Retired: `mixyard status` and `mixyard stop`
  now drive the engine daemon.
- **Desktop prototype.** Tauri/Vue shell that can attach read-only to a running
  local runtime and show a labelled demo ([desktop](apps/desktop/README.md)).
- Linux (PipeWire) adapter groundwork and a shared native engine, with
  synthetic and fixture-based verification ([Linux adapter](adapters/linux/README.md)).
- **`mixyard` drives the Linux engine.** `mixyard apply` brings the running
  `mixyard-daemon` to a Mixyard profile and saves it as the desired draft;
  `set` (send level in dB), `mute` and `unmute` change the draft and the
  engine together; `status` compares the engine with the draft and says why
  audio is not applied (daemon not running, microphone needs consent, output
  disarmed, device missing, mix peak above full scale); `consent`, `arm` and
  `stop` reach the daemon over its private local socket. A profile that routes
  a microphone or feeds a recording input needs `--reviewed`
  ([CLI guide](docs/cli.md)).
- **Mix matrix in the Linux engine.** Up to 32 mixes from up to 64 sources,
  rendered in one PipeWire filter in the engine daemon. Each source has a send
  into each mix, with a level from −90 to +12 dB and a mute; a source without
  a send is not in that mix (mix-minus). Level changes and mutes ramp over
  10 ms; switching the mix a target plays, or adding the first effect to a
  source or target, relinks it and cuts over without a fade. Each target
  plays one mix. A virtual source's own mute in the desktop's volume control
  is part of its input trim: it silences the source in every mix, is kept
  through engine resets and restarts, but is not a mute button and is not
  shown. A graph quantum above 8192
  frames silences every mix, with a warning in the log. If the engine fails
  to start from the profile, it retries after 2 s, doubling up to 64 s. Mixes
  and sends can be managed with `mixyard-client mix …` and the control API;
  the web UI shows a source × mix grid, a mix choice per target and a meter
  per mix. Each new target gets a new mix, which stays when the target is
  removed; the web UI cannot delete mixes yet, so after 32 mixes new targets
  fail until `mixyard-client mix delete` removes unused ones
  ([decision](docs/foundation-decision.md#mix-matrix-one-engine-filter-for-all-mixes-2026-12-11)).

### Changed

- **Microphone mute sync in the Linux engine** follows the matrix: with
  "sync with device" on, the microphone hardware is muted when every source it
  feeds is silent in every mix (all sends muted, at −90 dB or absent), once
  the engine has rendered the 10 ms fade, and unmuted when one becomes
  audible again. Mixyard unmutes only a microphone it muted itself while the
  daemon runs (an engine reset keeps that record): a mute set from the
  desktop stays through attaching the microphone to any strip, engine resets
  and its sources becoming audible, and unmuting it from the desktop ends
  Mixyard's claim. After a daemon restart, or when it is unplugged and
  plugged in again, a microphone Mixyard had muted stays muted until it is
  unmuted from the desktop. A live microphone newly
  attached to a silent synced source is muted at once. A software
  microphone (a capture node without a PipeWire device) is never muted:
  PipeWire reports no desktop mute for it, so the matrix alone keeps it
  silent. A microphone that switches inputs (a headset on a combo jack)
  keeps the new input's mute.
- **Sends can boost by up to +12 dB,** in the planner and in the Linux
  engine. A mix whose peak can exceed full scale gets a warning, not an
  error; nothing limits it.
- **Linux engine profiles move from mixes A/B to the mix matrix** on the
  first start of this version. Every target keeps what it heard: targets that
  heard the same thing share a mix, and each A/B volume becomes the send level
  in dB that gives the same gain (1–6 %, below −90 dB, become −90 dB,
  which is silent). The original file is kept as
  `<profile>.ab-backup`, written completely before the profile is migrated
  (an earlier backup with other contents stays, and this original is kept
  beside it as `<profile>.ab-backup-<time>`); if it cannot be written, or a
  file at that name is not a readable A/B profile, the daemon does not start
  and both are left as they are. A profile that would need more than 64
  sources or 32 mixes, a matrix profile with a target left without a mix and
  no room for another, or a file without a version that is not an A/B profile
  (it has mixes or sends, or a target's mix is not A or B), is refused and left
  as it is. Linked A/B volumes are not carried over. A profile
  from a newer version is set aside like any unreadable profile, as
  `<name>.unreadable-<time>.json`, before the defaults replace it.
- **Desktop runtime diagnostics** show the runtime's own status at connect
  (backend, reason, applied and desired revisions, endpoint counts) and accept
  the Linux preview's PipeWire session status while still rejecting
  contradictory reports. The panel stays read-only.

### Known limitations

- **Live native audio routing does not work yet.** No source is captured and no
  mix reaches a real output device or application; runtime status reports
  `backendAvailable: false`. Gain, mute and DSP settings change saved intent and
  offline previews only.
- No mobile app or paired remote-device management interface. The experimental
  `mixyard-control` service authenticates paired controllers for stored-intent
  edits only and is not qualified for remote use.
- The desktop app is a prototype and not packaged for end users.
- Hosted CI covers builds, IPC and fixtures; physical-device audio quality,
  latency and endurance are not qualified.

[Unreleased]: https://github.com/MGRAFF2006/mixyard/commits/main
