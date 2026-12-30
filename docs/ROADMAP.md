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
      daemon session; Mixyard never writes the system default sink or source
      (WirePlumber's own fallback is the item below).
- [x] A device attached to several strips comes back on all of them after an
      engine reset or when it returns (upstream reattached only the first);
      the suite checks the reset.
- [x] Headless audio suite on every pull request, on PipeWire 1.0 and 1.4:
      mix levels, mute, mix-minus, live control, explicit attach, hardware left
      untouched, and clean teardown after SIGTERM.
- [x] Mix matrix: up to 32 mixes from up to 64 sources in one engine filter
      ([decision](foundation-decision.md#mix-matrix-one-engine-filter-for-all-mixes-2026-12-11)).
      Sends from −90 to +12 dB with a 10 ms ramp; absent sends give
      mix-minus; per-mix meters warn above full scale. A/B profiles migrate
      once, with a backup. Tested at 48 and 44.1 kHz.
- [x] Mix management in the UI (create, rename, delete mixes) and sends on
      faders. A mix a target plays cannot be deleted. A mix created for a
      target outlives it, so after 32 targets in total new outputs fail until
      unused mixes are deleted, in the Mixes tab or with
      `mixyard-client mix delete`.
- [x] Mixes that go into other mixes, as a whole at one level, in the UI and with
      `mixyard-client`; loops are refused (suite case 26,
      [rules](cli.md#mixes-in-mixes)).
- [ ] Sends from mix to mix in profile files (a new config schema), so that
      `mixyard apply` keeps them.
- [ ] Switching the mix a target plays, and adding the first effect to a
      target, with a fade, not a cut. (A source gets and loses its effects
      with a fade.)
- [x] Real-time-safe audio callbacks: no allocation, lock, wait or channel
      send on PipeWire's data thread in any filter Mixyard creates (matrix,
      gain, volume, pass-through, meter, microphone bridge, RNNoise, bleep).
      Parameters travel through atomics, a batch as one set, meters through
      an atomic peak read off the thread, and RNNoise's FFTs are planned when
      the filter is created (patched nnnoiseless). Every filter disconnects
      before its callback is freed and skips an output port whose last buffer
      is unconsumed. The suite audits the data thread (allocations, futex
      waits and wakes, contended pthread locks, sleeps) over every daemon run
      and while parameter edits run back to back, and shows each effect in
      the audio. The LV2 host stays off: a plugin's `connect_port()` and
      `run()` are third-party code, and its URID mapper is not real-time
      safe.
- [x] Soak test: 30 minutes of steady use with bounded xruns, memory, threads
      and open files, every night (suite case 20).
- [x] Source loss gives silence and leaves no nodes or links behind: an
      unplugged microphone's strip is exactly silent and its capture bridge
      goes (suite case 13); removing a source leaves the other sources in
      every mix untouched (case 7).
- [x] The user's devices come back after a start: with one click or `mixyard
      resume`, or by themselves where the user wants that and the device is for
      certain the same one ([rules](cli.md#your-devices-after-a-restart), suite
      case 27). Not yet seen with real hardware.
- [x] Microphone consent and output arming. An attached real input is
      captured only after `consent grant`, an attached real output plays only
      after `arm`; both are per device, held in memory and forgotten when the
      audio engine starts again (daemon start, audio reset, buffer-size change,
      crash, PipeWire restart) or the device's node goes away (a device that
      comes back has a new `object.serial`; a device whose ports change is
      unlinked and listed again without its grant). A grant or arm names the
      node id and the listing the client saw. The daemon gives every listing
      a new id and refuses a grant for an older one, so a client that missed a
      PipeWire restart cannot grant a device that took over the node id, not
      even one with the same `node.name` (#167, #189). Every link to a real device
      carries the serial its grant was checked against, checked when the link
      is requested and again when PipeWire confirms it (by then PipeWire has
      announced any device that took over a reused id), and a mismatch drops
      the link; a link that lands on another device anyway is destroyed (next
      item). A link to a real device that fails, also when a dropped one is
      made again, withdraws the device's grant, so the status never calls an
      unlinked device active. Revoking or disarming cuts the device's
      links in the PipeWire thread as soon as the daemon gets the command,
      also while another command waits for PipeWire, and no new link to it is
      made until the command is done (#160, #164). A dropped link to a
      real device is recovered only while the device holds its grant and its
      strip still lists it, which closes the detach
      race in [#153](https://github.com/MGRAFF2006/mixyard/issues/153); renaming
      a virtual output relinks its devices (#153, item 2). Consent and arming
      govern the links Mixyard makes; a link another program makes to a real
      device is a foreign link (next item).
- [x] Links to real devices are verified against their actual endpoints
      (#163). PipeWire resolves a link request's port ids only when it handles
      it (1.0 by global id on any node), so a port id another device took over
      meanwhile sends the link there. Mixyard keeps the registry's globals of
      its own links and checks each one's output and input node and port, as
      PipeWire reports them, against the port link it asked for: an end at a
      real device must be the requested node and port, on the node that still
      has the serial the grant was checked against. A link of Mixyard's that
      touches a node outside Mixyard and is not such a link is destroyed as
      soon as Mixyard's PipeWire thread handles its registry global, before
      Mixyard learns which request it answers; one that matched another
      pending request then is checked against its own on the next
      foreign-link pass (50 ms). A group still being created then fails like
      any failed link, which withdraws the device's grant. Suite case 15 makes such a link land on a
      sink that was never armed (a test-only hook, built only into the
      harness's binaries) and requires it gone, with that sink hearing at most
      50 ms of sound, for a physical and a virtual output.
- [x] Foreign links (links another PipeWire client made that touch a
      Mixyard node). A foreign link that closes a feedback loop is removed:
      one whose input node reaches its output node again through the graph's
      links, counting every node (the matrix included, since a send can be
      added at any time) as passing audio from any input to any output. Of
      several foreign links in one loop only the newest (by `object.serial`)
      goes. An application's playback stream into a Mixyard input, and a
      Mixyard node into an application's recording stream, are how
      applications use Mixyard and are left alone. Every other foreign link
      stays and is reported in the status (`foreign_links`) as into a real
      sink, from a real source, between Mixyard nodes, or other. Mixyard's own
      links, matrix links included, are told apart by their PipeWire client.
- [x] Sending an application to a channel, now and every time it runs, from
      the UI and with `mixyard apps`: only after the user chose it, visible, and
      reversible also in what WirePlumber remembers (suite case 24).
- [x] Outputs that programs record from keep their level when a program changes
      it (suite case 24).
- [x] The play and skip buttons of a headset or speaker act on the players
      heard on that output, or on one chosen application: off until switched
      on, per output (suite case 25, with a stand-in for the headset). Not yet
      tried with a real one.
- [ ] No Mixyard sink as the fallback default while no other output exists
      (accepted for 0.1; suite case 11 checks the fallback and that a real sink
      wins back, and the daemon's PipeWire protocol log shows that Mixyard
      writes no default, #154, #155). Investigate a
      WirePlumber policy snippet or other priority settings; the sinks stay
      visible in sound settings.
- [x] Other local users cannot connect to the control API or the UI: the
      daemon looks up which user owns a connection (#159). No access token: it
      would add nothing against the user's own processes.
- [ ] No false page on the UI's port while the daemon is stopped (see
      [SECURITY.md](../SECURITY.md)): systemd could hold the port for the
      service (socket activation).
- [x] Newest PipeWire release added to the audio suite: every night in a
      Debian unstable container, not on pull requests.
- [x] One product command: `mixyard` ([CLI guide](cli.md)). `apply` brings
      the engine to a Mixyard profile (sources, mixes, sends and outputs map
      to strips, mixes, sends and targets), `set`, `mute` and `unmute` change
      it live, `status` reports applied against desired with typed reasons
      (not running, needs consent, disarmed, missing device, peak above full
      scale), and `consent`, `arm` and `stop` reach the daemon over its local
      socket. The profile store's draft is the one desired state; changes
      made in the web UI show as differences until the next `apply`. Suite
      case 16 checks that `mixyard set` changes the measured level.
- [x] Retire the old Linux adapter (`adapters/linux`), the engine C ABI
      (`adapters/engine`), the duplicate web service (`mixyard-web` and
      `apps/web`), and the runtime with its leftover Windows/macOS inventory
      code. The Tauri desktop prototype (`apps/desktop`) went with them: it
      only attached to that runtime, and the desktop app comes back on the
      fork (Toward 1.0).
- [x] Complete the third-party license inventory before any binary is
      published ([#186](https://github.com/MGRAFF2006/mixyard/issues/186)):
      `scripts/license-inventory.sh` generates `THIRD_PARTY_LICENSES.md` from
      the lockfiles and fails CI on drift, an unreviewed license, an
      unrecorded asset or a missing copyright notice; `THIRD_PARTY_NOTICES.md`
      carries the `<!-- license-inventory: complete -->` marker the release
      workflow requires.
- [x] A preview to run from source on a desktop: `scripts/preview.sh` checks
      the prerequisites, builds with `--locked`, runs the daemon in a
      terminal or as a systemd user service and uninstalls it (settings,
      profiles and logs only with `--purge`), and the
      [install guide](install-linux.md) walks through a first setup with
      consent and arming. The guide was followed on fresh Ubuntu 24.04
      (systemd user session with PipeWire 1.0.5 on a VM without a desktop,
      with the service), Debian 13 and
      Fedora 45 machines (headless sessions in containers) with fake devices,
      from a copied source tree, the audio checked with the suite's oracle.
      Not yet run on a real desktop or with real devices.
- [x] Installable Linux build: the release archive has an `install.sh` that
      checks the system, installs the programs for the user with a systemd
      user service, updates and uninstalls them (`scripts/preview.sh`, which
      installs instead of building when it is next to the programs). No
      packages for a package manager yet.
- [ ] A tagged preview release (tagged by Mathis).

## Toward 1.0

- [ ] Windows backend on the fork
      ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).
- [ ] macOS backend on the fork
      ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).
- [x] Live effects on every source and output: input gain, low cut, gate,
      equalizer, compressor, delay and limiter, with presets, meters and
      `mixyard effects` ([effects](effects.md),
      [#33](https://github.com/MGRAFF2006/mixyard/issues/33)).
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
