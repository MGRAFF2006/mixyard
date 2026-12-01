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
- Profile previews include `sensitivePathsDigest`, a SHA-256 digest of the
  reviewed microphone and recording paths that the Linux preview's
  `audio-apply` will require ([profiles](docs/profiles.md)).
- **Local web console** (`mixyard-web`, `scripts/run-web.sh`). Loopback-only
  Vue interface to edit and persist routing drafts, manage profiles and run
  authoritative inspection ([web console](apps/web/README.md),
  [service contract](docs/web-service.md)).
- **Offline DSP workbench.** Float64 processing chains with gain/polarity,
  eight biquad types, delay, compressor, expander, FIR and channel matrices;
  offline previews with real meters, block-budget measurements, impulse-response
  delay probing and per-channel compensation ([DSP](docs/dsp.md),
  [workbench](docs/dsp-web.md), [latency](docs/latency.md)).
- **Situations.** Typed rules that pick a stored profile from explicit
  observations (for example which headphones are connected), with explanations, settings
  and guarded profile activation ([automation](docs/automation.md)).
- **Headless runtime.** `mixyard-runtime serve` with current-user-only local
  IPC; CLI `status`, `events` and `shutdown`; read-only native device
  inventory on Linux, Windows and macOS ([runtime](docs/runtime.md)).
- **Network audio foundation.** Authenticated QUIC transport between paired
  peers with directional permissions, packetization, bounded playout, PCM
  codecs and RTT/queue telemetry ([network audio](docs/network-audio.md)).
- **Desktop prototype.** Tauri/Vue shell that can attach read-only to a running
  local runtime and show a labelled demo ([desktop](apps/desktop/README.md)).
- Platform adapter groundwork for Linux (PipeWire), Windows and macOS, with
  synthetic and fixture-based verification ([native integration](docs/native-integration.md)).
- **Linux preview runtime commands.** `mixyard-runtime serve` supervises the
  session audio worker through `audio-apply`, `audio-set`, `audio-stop`,
  `audio-status`, `audio-levels`, `mic-consent` and `arm-output`, with
  accepted-vs-applied status and in-memory consent and arming
  ([runtime](docs/runtime.md#linux-preview-audio-commands)).

### Changed

- Linux inventory now leaves out Mixyard's own PipeWire nodes (filter, virtual
  sinks and virtual mics) instead of failing, so `inventory` keeps working
  while the Linux preview worker runs ([linux preview](docs/linux-preview.md)).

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
