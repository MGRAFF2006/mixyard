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
- **In the tray and the bar.** The tray icon's menu mutes every channel and
  switches its effects, and a [panel](packaging/dms/README.md) for
  DankMaterialShell shows levels and volumes too.
- **Applications go to their channel by themselves.** Choose a channel for an
  application once, in the UI or with `mixyard apps route`; Mixyard sends it
  there every time it runs, so a recorder gets the recording mix by itself. Its
  first fraction of a second can still come from the default microphone.
  Nothing is moved before you choose, and `mixyard apps release` takes it back.
  A program that does not let itself be moved stays where it is, and Mixyard
  says so.
- **Pause per device.** The play and skip buttons on a headset or speaker can
  act on the players heard there instead of on whatever the desktop takes for
  the current player, or on one application of your choice. Off until you
  switch it on in the channel menu or with `mixyard media-keys`; `mixyard
  status` says what is missing ([rules](docs/cli.md#play-and-skip-buttons-per-device)).
- **Levels other programs cannot change.** A call app that turns its microphone
  up or down no longer changes the level of the mix; the UI and `mixyard
  status` say when one tried. `mixyard keep-level OUTPUT off` allows it.
- **The UI opens at `localhost` too**, with a readable page instead of a bare
  "Forbidden" at any other address. `MIXYARD_PORT` or `mixyard-daemon --port`
  chooses another port, and `scripts/preview.sh` says which program holds a
  port that is taken.
- **Live effects** on every source and output: input gain, low cut, gate,
  five-band equalizer, compressor, delay and look-ahead limiter, with six
  presets, meters, "set gain from my voice" and "measure my room", and
  `mixyard effects` on the command line. Every value can change while audio
  plays without a click ([effects](docs/effects.md)). The dialog for adding
  filters no longer offers the 17 LV2 plugins this version cannot run.
- **Offline DSP core.** Float64 processing chains with gain/polarity,
  eight biquad types, delay, compressor, expander, FIR and channel matrices;
  offline rendering with real meters, block-budget measurements,
  impulse-response delay probing and per-channel compensation
  ([DSP](docs/dsp.md), [latency](docs/latency.md)).
- **`mixyard` drives the Linux engine.** `mixyard apply` brings the running
  `mixyard-daemon` to a Mixyard profile and saves it as the desired draft;
  `set` (send level in dB), `mute` and `unmute` change the draft and the
  engine together; `status` compares the engine with the draft and says why
  audio is not applied (daemon not running, microphone needs consent, output
  disarmed, device missing, mix peak above full scale); `consent`, `arm` and
  `stop` reach the daemon over its private local socket. A profile that routes
  a microphone or feeds a recording input needs `--reviewed`
  ([CLI guide](docs/cli.md)). Before `apply` removes strips or mixes, it saves
  the engine's layout to a file the daemon can load again (#181).
- **`mixyard setup`** asks for your microphone and headphones, sets up two
  mixes with them and asks before it uses either device. The music starts at
  −30 dB.
- **Installer in the release archive.** `./install.sh install` sets Mixyard up
  as a service of the user, updates it and uninstalls it, without building.
- **Linux preview from source.** `scripts/preview.sh` checks the build tools
  and the PipeWire session, builds with `--locked`, runs the daemon in a
  terminal or installs it as a systemd user service, and uninstalls it
  (settings, profiles and logs only with `--purge`). The
  [install guide](docs/install-linux.md) covers the packages per
  distribution and a first setup from
  [`examples/starter.json`](examples/starter.json): mixes, a microphone with
  consent, armed headphones and live changes with `mixyard`. It also has a
  first mix in the web UI without real devices, and says how to go back to the
  first-start layout.
- **Clean stops.** Closing the terminal `mixyard-daemon` runs in stops it as
  Ctrl-C does, removing its devices and socket, instead of killing it (a
  daemon started with `nohup` keeps running) (#196). `mixyard stop` returns
  once the daemon's process has ended, so another one can start at once, and
  a socket it may not look at is reported as unreachable, not as "not
  running" (#180).
- **License inventory.** `THIRD_PARTY_LICENSES.md` lists every Rust crate
  and npm package in the Linux binaries with its license texts, generated by
  `scripts/license-inventory.sh` (cargo-about 0.9.3) and checked against the
  lockfiles in CI and in the release build; a license that has not been
  reviewed, or a shipped image without a recorded origin, fails the check.
  `THIRD_PARTY_NOTICES.md` covers upstream code, images and the system
  libraries the binaries link. The release archive carries both, a quick
  start for the packaged binaries and `starter.json` (#186, #187).
- **Mix management in the web UI.** The Mixes tab creates, renames and deletes
  mixes; one that an output plays cannot be deleted.
- **Your devices come back after a restart.** Until now you had to attach and
  allow them again, and the way the guide suggested, `mixyard apply`, also undid
  every level and send changed in the UI. Now one click on the page, or `mixyard
  resume`, uses the same devices as last time and changes nothing else. With
  "Allow at every start" in a device's menu (`mixyard at-start`) it needs no
  click: on from the start for headphones and speakers, off for microphones until
  you switch it on. Mixyard does it only for a device it recognises for certain,
  so never for a USB microphone without a serial number of its own;
  a device that is not connected is used once it is. Revoking, disarming or
  detaching a device ends it. Devices allowed with an earlier version have to be
  allowed once more ([rules](docs/cli.md#your-devices-after-a-restart)).
- **Mixes that go into other mixes.** Send a whole mix, such as "Music" with
  your players at their balance, into others at one level: a change in Music is
  heard wherever it goes. In the Mixes tab the mixes are the columns after the
  sources; on the command line `mixyard-client mix add-mix-send`. A source that
  gets into a mix in several ways adds up, and Mixyard says so; a mix that
  would feed itself is refused. Profiles for `mixyard apply` cannot hold such
  sends: `apply` removes them and saves the layout first
  ([rules](docs/cli.md#mixes-in-mixes)).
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
  removed; at 32 mixes new targets fail until you delete unused ones
  ([decision](docs/foundation-decision.md#mix-matrix-one-engine-filter-for-all-mixes-2026-12-11)).

### Changed

- **An output whose mute follows its device opens cleanly.** Unmuting the
  device on the desktop no longer lets a send be heard that was removed just
  before. A mix with many mixes in it shows faster, and a send at −90 dB no
  longer counts as heard.
- **Other users of the same computer cannot connect to your Mixyard** (#159).
  The web UI and the control API answer only the user who runs the daemon. What
  this does not cover is in [SECURITY.md](SECURITY.md).
- **"Start on login" controls the installed service** when there is one,
  instead of adding a second start next to it, and says so when it fails
  (#197). An open browser tab reloads itself when the daemon was upgraded, and
  a device is matched by its name only (#190). When another program uses port
  6498, the daemon says so. `scripts/preview.sh` tells prereleases from
  releases, and waits for the service's own daemon (#195, #198).
- **Real devices stay under your control.** A physical output strip that syncs
  mute and volume with its device still does so after a rename; before, its
  mute no longer reached the device, which kept playing (#185). When arming
  an output fails and another program links to it too, the message says so
  (#157). While two devices share a name, neither can be attached, armed or
  given consent; one that already plays goes on alone. An input can no longer
  be attached to an output strip, or the other way round.
- **`mixyard status` tells more of the truth** (#183). An output or a source that
  PipeWire refused to link to its mixes shows as a difference, not as applied,
  and `mixyard apply` links such an output again. While the daemon runs but its
  audio engine is starting, the reason is `engine-not-ready`, not
  `unreachable`.
- **A player that lost its stream leaves the buttons after two seconds,** not
  after up to ten.
- **Revoking and disarming act at once,** also while the engine is busy with
  another device that PipeWire leaves hanging (#160, #164). A grant or arm
  names the listing of the device the client saw, so a client that missed a
  PipeWire restart cannot grant another device by mistake (#189). The control
  API's `SetMicConsent` and `SetOutputArmed` now take the node id, the
  device's `id` from the status, and on or off; `mixyard-client` and `mixyard`
  must have the daemon's version.
- **The engine starts again when PipeWire goes away** in the middle of its
  start, or while it waits for PipeWire's answer, instead of waiting for ever
  (#202).
- **The audio thread asks for real-time priority on PipeWire 1.0 to 1.2** (such
  as Ubuntu 24.04) too. The engine used PipeWire's client configuration
  without it there, so its audio normally ran at normal priority. It now reads
  `client-rt.conf`: overrides of yours in `client.conf.d` that Mixyard should
  follow belong in `client-rt.conf.d` on these versions.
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

### Removed

- The pre-fork stack, once `mixyard` drove the engine: the headless runtime
  (`mixyard-runtime`, its IPC, device inventory, PCM worker and recorder), the
  local web service and console (`mixyard-web`, `apps/web`,
  `scripts/run-web.sh`) with the DSP workbench UI, the Tauri desktop prototype
  (`apps/desktop`), the old Linux adapter (`adapters/linux`) and the native
  engine C ABI (`adapters/engine`). The engine's daemon, web UI and `mixyard`
  replace them; the history keeps them.
- Two icons of unknown origin that the engine's web UI shipped without using
  them (`web/public/images/hold.svg`, `press.svg`).

### Known limitations

- **Live audio routing works on Linux only**, built from source, with
  PipeWire 1.0 or newer. Windows and macOS have no audio backend.
- Applications are routed into Mixyard devices from the system's sound
  settings, not from Mixyard.
- No desktop app, tray, installer, mobile app or remote control.
- Hosted CI covers builds and a headless PipeWire session with fake devices;
  physical-device audio quality, latency and endurance are not qualified.

[Unreleased]: https://github.com/MGRAFF2006/mixyard/commits/main
