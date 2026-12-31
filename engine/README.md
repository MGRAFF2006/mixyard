# Mixyard engine

`engine/pipeweaver/` is Mixyard's Linux audio engine: an independently
maintained fork of [Pipeweaver](https://github.com/pipeweaver/pipeweaver)
(MIT), imported with its full history at
`b9c1559f43918dac0ca4098686ca3c18535f2f6b` as a non-squashed `git subtree`.
The import commit is unmodified upstream content; every Mixyard change is a
separate commit on top. Why we forked and what we accepted:
[foundation decision](../docs/foundation-decision.md). Licenses:
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).

## What is built

| Crate (path) | Package | Notes |
| --- | --- | --- |
| `daemon/` | `mixyard-daemon` | PipeWire graph, filters, control API and the embedded web UI (`web/`, built by `build.rs` with `npm ci`) |
| `cli/` | `mixyard-cli` | The product command `mixyard` ([guide](../docs/cli.md)): the root crate's offline commands, plus `apply`, `status`, `set`, `mute`, `consent`, `arm`, `resume` and `stop` against the daemon. Not from upstream |
| `client/` | `mixyard-client` | Low-level engine tool over the local socket, or `--use-http`: every daemon command, outside any profile |
| `ipc/`, `pipewire/`, `profile/`, `shared/` | `mixyard-engine-*` | Libraries. Dependents alias them to the upstream crate names, so the source keeps `use pipeweaver_*` |
| `matrix/` | `mixyard-engine-matrix` | Mixyard's mix matrix: the real-time renderer and its lock-free control, wrapping the root crate's audio core (path dependency). Not from upstream |
| `app/` | not built | Upstream's Qt WebEngine wrapper; not a workspace member |
| `vendor/nnnoiseless/` | `nnnoiseless` | nnnoiseless 0.5.2 (BSD-3-Clause) through `[patch.crates-io]`, patched so RNNoise never allocates on the audio thread ([MIXYARD.md](pipeweaver/vendor/nnnoiseless/MIXYARD.md)). Not a workspace member |

The LV2 plugin host (`lv2` feature) is off by default. If it is ever enabled,
its own part of the callback stays as real-time safe as the rest (control
values reach it as one set through atomics, control ports are connected
beforehand), but the callback calls into third-party code: each plugin's
`connect_port()` (audio ports are connected every cycle) and `run()`, which may
allocate, lock or block on the audio thread, and nothing in Mixyard can check
it. A plugin that maps URIs while it runs reaches Mixyard's URID mapper, which
allocates and takes a mutex (the LV2 URID spec lets a host's map be
non-real-time; plugins are meant to map in `instantiate()`). The suite's audit
(`tests/linux-audio/rt-audit.c`) would show allocations, futex waits and
contended pthread locks for the plugins it is run with, not an uncontended
lock or blocking I/O, and no LV2 plugin runs in the suite today. Upstream's workflows in
`engine/pipeweaver/.github/` are history only: GitHub runs workflows from the
repository root, and Mixyard's checks are in
[`.github/workflows/linux-audio.yml`](../.github/workflows/linux-audio.yml).

What differs from upstream at runtime:

- **Mixes:** upstream's two mixes (A/B) with per-source volume filters and
  routing links are replaced by a mix matrix in one `pw_filter` node
  (`mixyard_matrix`). Each source chain ends in a matrix input and each mix
  output feeds the targets that play it; sends, mutes and new mixes change
  data inside the filter, not links. Profiles are version 2; an A/B profile
  migrates on first start and is kept as `<profile>.ab-backup`
  ([decision](../docs/foundation-decision.md#mix-matrix-one-engine-filter-for-all-mixes-2026-12-11)).
  A mix can go into another mix. The matrix knows nothing of that: the daemon
  gives it each source's gain in each mix, the sum over all ways of the product
  of the levels on the way (`Profile::effective_gains`), so nesting adds no
  delay. A muted or lowered mix send is a gain of 0, not a new matrix.
- **Real-time callbacks:** no filter callback Mixyard creates (matrix, gain,
  volume, pass-through, meter, microphone bridge, RNNoise, bleep) allocates,
  takes a lock, waits or sends on a channel on PipeWire's data thread.
  Parameters reach a callback through atomics, applied at the start of a
  cycle, a batch as one set (a sequence lock the callback never waits on); a
  meter keeps its peak in an atomic that a task publishes ten times a second.
  Every filter is disconnected before its callback is freed, and skips an
  output port whose last buffer is still unconsumed rather than falling a
  quantum behind. The audio suite audits the data thread over every daemon
  run (what the audit can and cannot see: `tests/linux-audio/README.md`).
- **Names:** nodes `mixyard_<name>` ("Mixyard <name>"), filter and
  microphone-bridge nodes `mixyard.<filter>`, application id
  `io.mixyard.daemon`, config and logs in `~/.config/mixyard-daemon` and
  `~/.local/share/mixyard-daemon`.
- **Control API:** `http://127.0.0.1:6498`, loopback only, with no option to
  change that; `--port` or `MIXYARD_PORT` chooses another port, which then
  replaces 6498 in all of this. Requests need `Host: 127.0.0.1:6498` (a page opened at `localhost` or `[::1]` is sent
  there; the API refuses both, as `localhost` can resolve to another program
  on `::1`) and, if they carry an `Origin`,
  exactly `http://127.0.0.1:6498`; a repeated `Host` or `Origin` is
  rejected. Responses forbid framing. The Vite dev
  server (`npm run dev`) is a different origin, so its commands are rejected:
  build the UI into the daemon instead.
- **Local socket:** `$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket`, directory
  0700 and socket 0600. Daemon and client refuse a runtime directory that is a
  symlink, belongs to another user or is accessible to others, or that lies
  below a directory other users can change.
- **Real devices:** the first-start layout has none; attachments to real
  devices last for one daemon session (an engine reset keeps them, a daemon
  restart drops them, and known devices get theirs back, below); the daemon
  never changes the default sink or source.
- **Consent and arming:** an attached microphone is captured only after
  `mixyard consent grant <device>`, and an attached output plays only
  after `mixyard arm <device>` (`<device>` is a node id or `node.name`;
  the web UI's channel menu has the same switches). Grants are per device and
  per audio-engine session: an engine start of any kind forgets them, and so
  does the device's node going away. A known device can get a new one without a
  click, see the next item. `consent revoke` and `disarm` unlink as
  soon as the daemon handles them (one command at a time: a grant or arm
  that PipeWire leaves hanging delays them by up to 5 s for a new capture
  bridge plus 5 s per link). A link to the device that fails withdraws its
  grant again. A grant names the device by node id, serial and `node.name`
  as the status lists them, and the daemon refuses it when the device's
  serial or name has changed since (#167). The
  status lists `consented`, `armed` and `serial` per device and, in
  `attachments`, why each attached device is or is not linked (`Active`,
  `NeedsConsent`, `Disarmed`, `Missing`, `Unusable`). Links that other
  programs make to a real device stay theirs, unless such a link also
  touches a Mixyard node and closes a feedback loop (below).
- **Known devices:** the profile keeps in `known_devices` each real device the
  user allowed: direction, node name, identity, strips, and whether it is allowed
  at every start (`profile/src/known.rs` has the rules). The identity is the
  Bluetooth address, or the card's sysfs path without its card and USB bus
  numbers, with vendor id, product id and serial number. PipeWire's
  `device.serial` is there without a serial number too, so the PipeWire thread
  reads the hardware's own from sysfs (`usb_serial`); a USB microphone without one
  is never certain. A file that lists a device twice loses it. At each engine start
  and whenever a device appears, `components/known.rs` attaches and allows those
  with `at_start` whose identity is equal and whose name no other device has.
  The rest wait for `ResumeDevices` (`mixyard resume`, or the web UI's question),
  which names each device by the listing the user saw. Both take the way of a
  user's arm: the matrix's fades end first, the output's effects are emptied, and
  the strip's volume and mute are set (`components/level.rs`: only once the device
  is armed, the volume before the unmute, and no link before the device reports
  it). `ResumeDevices` answers for each device. `WithdrawDevice` revokes or disarms by
  name, so it reaches a device that has gone or got another node id. The status lists `known_devices` with
  their state and `by_itself`. A grant the engine withdraws, or an unplugged
  device, changes nothing here; only the user's revoke, disarm, detach or removal
  of a strip does, and the profile is saved before the answer; until the file holds
  it, each such command is an error and the daemon tries again every 5 s. The list belongs to one
  computer (a hash of its machine id) and is emptied on another.
- **Foreign links:** a link another program made to a Mixyard node is removed
  when it closes a feedback loop (rules in the
  [roadmap](../docs/ROADMAP.md)); other such links stay, and the status
  reports them in `foreign_links`, with the last removed ones.
- **Applications:** the daemon moves an application only after the user chose a
  channel for it (`application_routes` in the profile), never by itself. Like a
  system mixer it writes the stream's target into PipeWire's `default` metadata,
  but as the node's name in `target.object`: WirePlumber follows that and
  remembers nothing. It remembers serials and ids, before 0.5.15 under the
  stream's media role, so other programs would follow. The device it had remembered is written
  again as `target.node`, which it stores and does not follow while
  `target.object` is there, and noted by name in `mixyard.remembered-target` for
  a Mixyard that starts while the stream runs. Taking a route back removes the name. Two channels
  whose names PipeWire cannot tell apart are refused. Assignments from upstream profiles are dropped,
  and moving a single stream is refused.
- **Levels:** a virtual output keeps the level set in Mixyard when another
  program changes it (`keep_level`, on by default); the status counts the
  attempts. A mute from outside is accepted, since a keyboard's microphone key
  works that way.
- **Media keys:** for an output with `media_keys` on (off by default), the
  daemon takes the input device of the attached sound device for itself
  (`EVIOCGRAB`) and asks the MPRIS players heard on that output to pause, play
  or skip (`daemon/src/media`). The input device is found in sysfs by BlueZ's
  name or address or by the USB device; no other is opened, and none while the
  setting is off everywhere. A player is matched to its streams by its process
  and those above and below it. Keys Mixyard does not handle are not forwarded:
  that needs `/dev/uinput`, which users may not open. A device that has them is
  left to the desktop ([rules](../docs/cli.md#play-and-skip-buttons-per-device)).
- **Default selection:** Mixyard nodes have the lowest `priority.session`, so
  WirePlumber prefers any other sink or source. With no other device at all,
  WirePlumber may still fall back to a Mixyard node.

## Build and run

Needs a recent stable Rust (CI uses 1.97.1; older versions are not tested),
`libpipewire-0.3-dev`, `clang`, `pkg-config` and Node.js 24 with npm.

```sh
cd engine/pipeweaver
cargo build --locked --release
./target/release/mixyard-daemon            # opens http://127.0.0.1:6498
./target/release/mixyard --help
```

The install guide has a [first mix in the web UI](../docs/install-linux.md#a-first-mix-in-the-web-ui)
and says how to [go back to the first-start layout](../docs/install-linux.md#stop-and-uninstall).

`--background` starts the daemon without opening the browser. Stopping it
(Ctrl-C, closing its terminal, SIGTERM or `mixyard stop`) removes all of its PipeWire nodes and
links. `mixyard stop` is accepted on the local socket only; the HTTP API and
WebSocket refuse it. The audio
checks are in [tests/linux-audio](../tests/linux-audio/README.md).

## Upstream changes

We never contribute to Pipeweaver or FrostyCoolSlug/pipewire-rs and never
contact either project: no issues, pull requests, comments or mentions. Their
AI policy does not accept AI-written contributions, and Mixyard is developed
with AI assistance. Reading and cloning their public repositories is fine.

We take selected upstream fixes as cherry-picks, one PR each:

```sh
# Once per clone: a fetch-only remote.
git remote add pipeweaver-upstream https://github.com/pipeweaver/pipeweaver.git
git remote set-url --push pipeweaver-upstream DISABLED
git fetch --no-tags pipeweaver-upstream

# On a branch from main: apply one upstream commit under engine/pipeweaver/.
git cherry-pick -x -Xsubtree=engine/pipeweaver <upstream-sha>
```

Before opening the PR:

- Edit the picked commit message so it cannot act on GitHub: remove `#`
  from issue numbers (`upstream issue 12`, not `#12`), because `#12` refers
  to *Mixyard's* issue 12 and `fixes #12` would close it. Do not write
  `pipeweaver/pipeweaver#12` or link upstream issues or pull requests: that
  posts a back-reference on their tracker.
- Keep the `(cherry picked from commit …)` line and the upstream author.
- Resolve conflicts in favour of the Mixyard changes listed above. The
  Linux audio workflow must pass on both PipeWire lanes; it runs on every PR.

A full `git subtree pull --prefix=engine/pipeweaver pipeweaver-upstream <ref>`
(no `--squash`) is possible because the import kept upstream's history, but
it brings in everything since the last import. Decide that in its own PR.
The pinned `pipewire-rs` revision (`pipewire/Cargo.toml`) changes only in a
reviewed PR as well.
