# Roadmap

Order (Mathis, 2026-12-11):

1. **Linux:** live audio routing on the user's PipeWire session, on the
   [Pipeweaver fork](foundation-decision.md) in [`engine/`](../engine/README.md).
2. **Windows,** then **macOS,** on the same fork
   ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).
3. **Network audio** between Mixyard devices.
4. **1.0.** Mobile clients, casting and automation come after 1.0.

Stages are dependencies, not dates.

## Linux 0.1

Tracking issue: [#132](https://github.com/MGRAFF2006/mixyard/issues/132).

- [x] Pipeweaver imported with its history; pipewire-rs pinned to one commit;
      LV2 host and Qt app not built.
- [x] Mixyard identity everywhere: crates, binaries, nodes, socket,
      directories, application id, desktop file and UI.
- [x] Control API on loopback only, rejecting foreign `Host` values,
      cross-origin writes and cross-origin WebSocket upgrades; private local
      socket (0700 directory, 0600 socket).
- [x] No real devices at first start; attachments to real devices last one
      daemon session; the system default sink and source are never changed.
- [x] Headless audio suite on every pull request, on PipeWire 1.0 and 1.4:
      mix levels, mute, mix-minus, live control, explicit attach, hardware left
      untouched, and clean teardown after SIGTERM.
- [x] Mix matrix: up to 32 mixes from up to 64 sources in one engine filter
      ([decision](foundation-decision.md#mix-matrix-one-engine-filter-for-all-mixes-2026-12-11)).
      Sends from −90 to +12 dB with a 10 ms ramp; absent sends give
      mix-minus; per-mix meters warn above full scale. A/B profiles migrate
      once, with a backup. Tested at 48 and 44.1 kHz.
- [ ] Mix management in the UI (create, rename, delete mixes) and sends on
      faders. The CLI and API have mix management already. Until then, a mix
      created for a target outlives it, so after 32 targets in total new
      outputs fail until `mixyard-client mix delete` removes unused mixes.
- [ ] Switching the mix a target plays with a fade, not a cut.
- [ ] Real-time-safe audio callbacks: no allocation, locks or blocking sends.
      The mix matrix's callback is; Pipeweaver's per-source filters and
      meter are not. Also open: adding a port to the running matrix filter
      races, inside PipeWire, with its process callback (`alloc_port`
      against `impl_node_process`, in 1.0.5 and 1.4); harmless on x86 so
      far, unproven elsewhere. Pipeweaver's other filters free their process
      callback before disconnecting the filter (the matrix disconnects first).
- [ ] Soak test: 30–60 minutes with bounded xruns and memory.
- [ ] Source loss gives silence and leaves no nodes or links behind. (Done:
      removing a source leaves the other sources in every mix untouched.)
- [ ] A shared microphone that disappears and returns is reattached to every
      strip that used it (upstream reattaches only the first).
- [ ] Microphone consent and output arming, both forgotten on restart.
- [ ] Foreign-link policing: links into Mixyard's inputs or from its outputs to
      real sinks that Mixyard did not create are removed. The old contract in
      the [`archive/pre-pipeweaver-2026-12-11/main`](https://github.com/MGRAFF2006/mixyard/blob/archive/pre-pipeweaver-2026-12-11/main/docs/linux-preview.md)
      tag is the starting point.
- [ ] Moving applications into Mixyard devices from Mixyard's UI, without
      leaving targets that WirePlumber restores after Mixyard restarts.
- [ ] No Mixyard sink as the fallback default while no other output exists
      (accepted for 0.1; suite case 11 checks that Mixyard writes no default and
      a real sink wins back). Investigate a WirePlumber policy snippet or other
      priority settings; the sinks stay visible in sound settings.
- [ ] Access token for the control API, so other local users cannot use it.
- [ ] Newest PipeWire release added to the audio suite.
- [ ] Retire the old Linux adapter (`adapters/linux`), the engine C ABI
      (`adapters/engine`), the duplicate web service (`mixyard-web` and
      `apps/web`), and the leftover Windows/macOS inventory code in the runtime
      (its helper sources were removed in #148).
- [ ] Installable Linux build and a tagged preview release (tagged by Mathis).

## Toward 1.0

- [ ] Windows backend on the fork
      ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).
- [ ] macOS backend on the fork
      ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).
- [ ] DSP chains on live audio
      ([#33](https://github.com/MGRAFF2006/mixyard/issues/33)).
- [ ] Network audio between paired Mixyard devices, with authenticated pairing.
- [ ] Desktop app with tray controls on each supported platform.
- [ ] Signed packages and updates on each supported platform.

After 1.0: mobile clients, casting and streaming protocols, and situation
automation.

## Working agreements

- Pull requests and CI runs are the record. Docs describe behaviour and
  decisions, not evidence narratives.
- An audio claim needs a passing case in
  [tests/linux-audio](../tests/linux-audio/README.md) on the PipeWire versions it
  names. Tests run in isolated sessions, never in a developer's desktop
  session.
- Safe defaults stay on: loopback only, no real devices without an explicit
  user action, and no changes to system default devices.
- Every pull request gets an independent Claude review and an independent GPT
  review of its exact head commit before it merges.
- Upstream is read-only: we never contribute to or contact Pipeweaver or
  FrostyCoolSlug/pipewire-rs. Upstream fixes come in by cherry-pick, as
  described in [engine/README.md](../engine/README.md).
- Pull requests that change the `engine/pipeweaver` subtree history merge with
  a merge commit, never squash.
- Release tags are set by Mathis.
