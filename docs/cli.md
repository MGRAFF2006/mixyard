# The `mixyard` command line

`mixyard` is Mixyard's one product command. It is built with the engine
(`engine/pipeweaver/cli`, package `mixyard-cli`):

```sh
cd engine/pipeweaver
cargo build --locked --release
./target/release/mixyard --help
```

Results are one JSON object on stdout, errors one JSON object on stderr
(`{"schemaVersion": 2, "code", "message", "exitCode"}`).

## Offline commands

`validate`, `plan`, `inspect`/`explain`, `plan-media` and `profiles` read
JSON files and the local profile store. They open no audio device and need no
daemon. See [diagnostics](diagnostics.md) and [profiles](profiles.md).

## Engine commands

These talk to a running `mixyard-daemon` over its private local socket
(`$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket`). They never use the HTTP
control API.

| Command | What it does |
| --- | --- |
| `setup` | Asks in the terminal for a microphone and headphones, applies the starter profile with them (the music at −30 dB in the headphones), and asks before it allows the microphone and arms the headphones. Only `y` or `yes` is a yes. It prints text, not JSON. Without a yes to the setup it changes nothing and exits 3 |
| `apply [--reviewed] [--dry-run] [CONFIG.json]` | Makes `CONFIG.json` the profile store's draft and brings the engine to it. Without a file it re-applies the draft. `--dry-run` lists the first pass of steps and changes nothing |
| `status` | Compares the engine with the draft: whether it runs, whether it matches, which devices are active or why not, and warnings |
| `set SOURCE MIX DB` | Sets one send's own level (−90 to +12 dB) in the draft and in the engine. The engine's level is that plus the mix master's gain in dB |
| `mute`/`unmute SOURCE MIX` | Mutes one send, in the draft and in the engine |
| `mute`/`unmute OUTPUT` | Mutes one output |
| `consent grant\|revoke DEVICE` | Lets the engine capture a microphone, or stops it |
| `arm`/`disarm DEVICE` | Lets an output device play, or stops it |
| `effects ...` | Changes and measures the live effects of a source or output at once: `preset`, `set`, `on`, `off`, `show`, `levels`, `remove`, `presets` ([effects](effects.md)). They are the engine's own: `apply` and `status` leave them alone |
| `apps` | Lists the applications that play or record, where they are, and their routes. The commands below take an application's name, its process, or both as `PROCESS/NAME` where several share one |
| `apps route APPLICATION CHANNEL` | Sends an application to a virtual source (it plays into it) or gives it a virtual output (it records it), now and every time it runs |
| `apps release APPLICATION [plays\|records]` | Takes that back: it uses the system's default device again |
| `keep-level OUTPUT on\|off` | Whether a virtual output keeps its level when a program that records it changes its volume or balance (on by default) |
| `stop` | Stops the daemon as SIGTERM does and waits until its process has ended: its devices are gone and a new daemon can start. (A daemon from before 2026-12-25 does not tell when it has ended: `stopped` is `null` then.) A daemon that ended without a clean stop gives `stop-failed` |

`apply`, `status`, `set`, `mute` and `unmute` take `--store DIRECTORY` for the
profile store (default: the per-user store). `DEVICE` is a PipeWire node id or
`node.name`; a number that is one device's id and another's name is refused.
Consent and arming last until the audio engine restarts. An id or device that
starts with `-` goes after `--` (`mixyard mute -- -phones`,
`mixyard arm -- -sink`).

`set`, `mute` and `unmute` change only an engine that already holds the draft
apart from that one send or output. If it differs anywhere else (a change made
in the web UI, say), they change nothing and exit 6 (`engine-differs`): run
`mixyard apply` first. A desired device that is not plugged in does not stop
them; their output lists it under `blocked`. `apply`, `set`, `mute` and
`unmute` take a lock in the daemon's runtime directory and read the draft
under it, so two of them never interleave and the draft that is reviewed is
the one applied; a second one waits and says so. `mixyard profiles` and other
writers to the daemon (its web UI, `mixyard-client`) do not take the lock.
Each of their steps runs only while the engine's profile is still the one it
was planned on. If the web UI changes it in between, `apply` plans the rest
again; so does a live change, which stops with `engine-differs` if the engine
now differs elsewhere (the new draft is saved then).

### Who owns the desired state

The profile store's **draft** is the desired state, and the only one that is
written by Mixyard's tools. The daemon's own profile is the applied state.
`apply`, `set`, `mute` and `unmute` write the draft first and then send the
change to the daemon. A change made elsewhere (the daemon's web UI, or
`mixyard-client`) is not copied back: `status` lists it under `differences`
and the next `apply` undoes it.

### How a profile maps to the engine

| Mixyard profile | Engine |
| --- | --- |
| source (`mic` selector) | physical source strip named after the source id; the device whose `node.name` is the selector's `deviceUid` is attached |
| source (`app`, `call-return`) | virtual source strip. Applications are sent to it with `mixyard apps route` or in the UI (note `application-routing-manual`: a profile does not do it) |
| mix | mix with the same name |
| send | send at `20·log10(send gain × mix master gain)` dB, clamped to −90…+12; muted if the send or the mix master is muted |
| output (`device`) | physical target strip playing its mix, with the device attached by `node.name` |
| output (`virtual-input`) | virtual target strip playing its mix |
| output gain and mute | target volume (rounded to the engine's 0–100 steps; note `output-gain-quantized` when not exact) and mute |

Strip names are the profile ids; they must be 1–20 letters, digits, spaces,
`_` or `-`, and two ids that give the same PipeWire node name are refused.
The engine renders every mix in stereo at the graph rate (notes
`mix-rendered-stereo`, `mix-follows-graph-rate`), and media controls are not
applied (`media-controls-not-applied`).

`apply` removes the strips, mixes, sends and device attachments the profile
does not name. While it works, nothing is heard that the profile does not
route: an output that has to wait for its own mix stays muted; sends and
outputs that get quieter, and devices that go, change before an output moves
to a mix; new devices and whatever gets louder change after it. A profile can
use at most 31 mixes: the engine holds 32 and gives every new output a mix of
its own first. When the engine is full, outputs wait muted on one old mix
until their own fits. This covers the engine's own graph: when `apply`
removes an application strip, the system moves the applications that played
into it, usually to the default output. An output strip set (in the web UI)
to sync mute and volume with its devices mutes those devices too, and
unmuting one of them on the desktop unmutes the strip (except for a device without
routes, such as a card in the "Pro Audio" profile: unmute its strip). Filters, colours, order, mute buttons,
input trim and application assignments are not part of a profile and stay
as they are.

Before it removes a strip or mix, `apply` saves the layout it found in the
engine, filters included, as `engine-layout-<unix time>.json` in a directory
next to the profile store (`~/.local/share/mixyard/profiles-replaced`) and
reports the path as `replacedLayoutSavedAs` (otherwise `null`). To go back to
it, stop the daemon, copy that file over
`~/.config/mixyard-daemon/mixyard-profile.json` (with `XDG_CONFIG_HOME` set, in
`mixyard-daemon` there) and start the daemon; real devices then need attaching
again. If the file cannot be written, `apply` stops
before it removes anything. If the web UI or another program changes the layout
while `apply` runs, `apply` plans again (`replans` counts how often) and saves
the layout again before it removes what was added (`laterLayoutsSavedAs`). After
20 times it stops with exit code 6. Mixyard never deletes these files, except on
`scripts/preview.sh uninstall --purge`; delete old ones as you like.

A profile that routes a microphone or feeds a recording input needs
`--reviewed`; the check runs before anything is written or sent.

### `status`

```json
{
  "mode": "engine-status", "schemaVersion": 1,
  "daemon": {"running": true},
  "desiredRevision": 3,
  "matchesDesired": true,
  "audioApplied": true,
  "differences": [],
  "waiting": [],
  "blocked": [],
  "devices": [{"strip": "mic", "device": "alsa_input.usb-…", "state": "needs-consent", "desired": true, "nodeId": 57}],
  "warnings": [],
  "notes": [],
  "foreignLinks": {"present": 0, "removedTotal": 0}
}
```

- `daemon.reason` is `not-running` or `unreachable` when the daemon cannot be
  asked, and `engine-not-ready` (with `running: true`) while its audio engine
  starts, also again after PipeWire went away; `matchesDesired` is then `null`,
  as it is without a draft.
- `audioApplied` is true when the engine holds the draft and every desired
  device is present. A device waiting for consent or arming does not count
  against it; it shows in `devices`.
- `desiredError` (`code`, `message`) says why a draft cannot be mapped to the
  engine; `matchesDesired` is null then.
- `differences` are the steps `apply` would take now; `waiting` names what
  differs but needs an earlier step first (`no-room-for-mix`,
  `no-room-for-output`, `own-mix-missing`), or an engine restart (**Restart Audio
  Engine** in the web UI's settings): `source-not-connected` is a source PipeWire refused to
  link into the mixes. `blocked` names desired
  devices no step can fix (`missing-device`, `unusable-device`, or
  `ambiguous-device` when two devices share the name), also one that was
  attached and has gone away since.
- `devices[].state`: `active`, `needs-consent`, `disarmed`, `missing`,
  `unusable`, `not-attached` or `unknown`.
- `warnings`: `peak-above-full-scale` (a mix's unmuted sends add up to more
  than full scale), `mute-button-pressed`, `source-muted-from-desktop`.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | done (a status or plan may still report problems; `apply` exits 0 when only `blocked` devices keep the engine from the draft, so check `matchesDesired`) |
| 2 | usage |
| 3 | invalid input or policy (`review-required`, `unsupported-by-engine`, `invalid-policy`, `no-such-send`, `no-such-output`, `no-such-device`, `ambiguous-device`, `no-desired-state`) |
| 4 | I/O, or no daemon (`daemon-not-running`, `daemon-unreachable`, `stop-timeout`, `stop-failed`, `lock-failed`, `backup-failed`); after the draft was saved the message says so |
| 5 | profile store conflict |
| 6 | the engine refused a change, or differs from the draft after `apply` (`engine-rejected`, `engine-differs`) |

## `mixyard-client`

`mixyard-client` stays as the engine's low-level tool: it reaches every daemon
command (nodes, filters, port maps, applications) and the HTTP API, outside
any profile. It does not write the draft, so its changes show up as
differences in `mixyard status`. The audio checks in
[tests/linux-audio](../tests/linux-audio/README.md) use both.
