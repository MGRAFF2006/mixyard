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
| `resume [DEVICE ...]` | Attaches and allows the devices you used before the restart again, and changes nothing else ([below](#your-devices-after-a-restart)) |
| `at-start DEVICE on\|off` | Whether Mixyard does that by itself at every start |
| `effects ...` | Changes and measures the live effects of a source or output at once: `preset`, `set`, `on`, `off`, `show`, `levels`, `remove`, `presets` ([effects](effects.md)). They are the engine's own: `apply` and `status` leave them alone |
| `apps` | Lists the applications that play or record, where they are, and their routes. The commands below take an application's name, its process, or both as `PROCESS/NAME` where several share one |
| `apps route APPLICATION CHANNEL` | Sends an application to a virtual source (it plays into it) or gives it a virtual output (it records it), now and every time it runs |
| `apps release APPLICATION [plays\|records]` | Takes that back: it uses the system's default device again |
| `keep-level OUTPUT on\|off` | Whether a virtual output keeps its level when a program that records it changes its volume or balance (on by default) |
| `media-keys OUTPUT off\|heard\|primary APPLICATION` | What the play and skip buttons on the output's headset or speaker act on: what the desktop decides (off, as at first), the players heard there, or one application ([below](#play-and-skip-buttons-per-device)) |
| `stop` | Stops the daemon as SIGTERM does and waits until its process has ended: its devices are gone and a new daemon can start. (A daemon from before 2026-12-25 does not tell when it has ended: `stopped` is `null` then.) A daemon that ended without a clean stop gives `stop-failed` |

`apply`, `status`, `set`, `mute` and `unmute` take `--store DIRECTORY` for the
profile store (default: the per-user store). `DEVICE` is a PipeWire node id or
`node.name`; a number that is one device's id and another's name is refused.
Consent and arming last until the audio engine restarts or the device goes away;
what comes back then is [below](#your-devices-after-a-restart). An id or device that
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
and the next `apply` undoes it. So `apply` is not the way to get your devices
back after a restart: it attaches them, but undoes your changes and allows
nothing. Use `resume`.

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

`apply` removes the strips, mixes, sends (also those from mix to mix, see
[below](#mixes-in-mixes)) and device attachments the profile does not name, and
forgets devices that would come back where it wants another (`forget-device`). While it works, nothing is heard that the profile does not
route: an output that has to wait for its own mix stays muted; sends and
outputs that get quieter, and devices that go, change before an output moves
to a mix; new devices and whatever gets louder change after it. A profile can
use at most 31 mixes: the engine holds 32 and gives every new output a mix of
its own first. When the engine is full, outputs wait muted on one old mix
until their own fits. This covers the engine's own graph: when `apply`
removes an application strip, the system moves the applications that played
into it, usually to the default output. An output strip set (in the web UI)
to sync mute and volume with its devices mutes those devices too while they are
armed, and
unmuting one of them on the desktop unmutes the strip (except for a device without
routes, such as a card in the "Pro Audio" profile: unmute its strip). Filters, colours, order, mute buttons,
input trim and application assignments are not part of a profile and stay
as they are.

Before it removes a strip, a mix or a send from mix to mix, `apply` saves the layout it found in the
engine, filters included, as `engine-layout-<unix time>.json` in a directory
next to the profile store (`~/.local/share/mixyard/profiles-replaced`) and
reports the path as `replacedLayoutSavedAs` (otherwise `null`). To go back to
it, stop the daemon, copy that file over
`~/.config/mixyard-daemon/mixyard-profile.json` (with `XDG_CONFIG_HOME` set, in
`mixyard-daemon` there) and start the daemon; real devices then need attaching
and allowing again, as the file does not hold which ones you allowed. If the file cannot be written, `apply` stops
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
  "devices": [{"strip": "mic", "device": "alsa_input.usb-…", "state": "needs-consent", "desired": true, "nodeId": 57, "atStart": false, "byItself": false}],
  "resume": [],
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
  `unusable`, `not-attached` or `unknown`. `atStart`: Mixyard uses it at every
  start without asking. `byItself`: it is in use now because of that, nobody
  allowed it since the audio engine started.
- `resume`: the devices you allowed that are not in use, each with its `kind`,
  its `strips`, a `message` with what to do, `asksBecause` (why it can never come
  back by itself, or null), `problem` (what went wrong when it was to, or null) and
  its `state`: `waiting`
  (`mixyard resume` uses it), `unsure`, `different`, `missing`, `ambiguous` or
  `unusable` ([meaning](#your-devices-after-a-restart)).
- `warnings`: `peak-above-full-scale` (a mix's unmuted sends add up to more
  than full scale, those of mixes in it included), `mute-button-pressed`,
  `source-muted-from-desktop`, `call-in-its-own-mix` (a `call-return` source gets
  into a mix that excludes its group, directly or through another mix),
  `media-keys` (an output's buttons do not work, and what to do).
- `mediaKeys`: each output whose buttons Mixyard was asked to handle, with its
  `primary` application or null, the state of each device's `buttons`, the
  `players` they act on now, and what is `missing`: `no-device`,
  `not-connected`, `no-buttons-found`, `ambiguous-buttons`, `other-keys`,
  `no-access`, `buttons-in-use`, `shared-device`, `no-session-bus` or
  `no-player`.

## Your devices after a restart

Mixyard remembers which microphones and outputs you allowed and where they
were attached. When its audio engine starts again (a restart, an audio reset, a
new buffer size, a crash, PipeWire restarting) it uses none of them until one
of these happens:

- **You say so.** The web UI shows their names and asks once for all of them;
  `mixyard resume` does the same. Levels, sends and everything else stay as they are.
- **You said so for every start.** "Allow at every start" in the device's entry
  of the channel menu, or `mixyard at-start DEVICE on`. It is on for an output
  from the first time you arm it, and off for a microphone until you switch it on:
  **Mixyard then listens to it from every start on, without asking.** The UI and
  `mixyard status` always name the devices in use this way.

By itself Mixyard takes only a device it recognises for certain:

| Device | Recognised by |
| --- | --- |
| Bluetooth | its address |
| USB | the port it is plugged into, with its vendor, product and the serial number in its hardware |
| USB output without a serial number | the same without it: at that port, with these ids |
| USB microphone without a serial number | nothing: it cannot be told from another of its kind, so Mixyard asks at every start and `at-start` refuses it |
| Built in | its place in the computer |

**Built-in sound** is one device to Mixyard: your desktop switches between the
built-in microphone and one plugged into the jack, and between speakers and
headphones. If you allow it at every start, Mixyard listens to whichever is in
use, and plays through the speakers when no headphones are in the jack.

Its name and direction must be the same too. Otherwise Mixyard asks:

- `unsure`: it can be the same one, but also another of its kind: a USB device
  at another port, a USB microphone without a serial number, or a device without
  any of the above. The last two are asked for at every start; `asksBecause`
  says why. A device allowed at its new port is recognised there.
- `different`: other hardware has the name now. `mixyard resume` leaves it;
  `mixyard resume DEVICE`, with its name, or **Use this one** in the UI takes it. A
  microphone's yes to every start does not carry over to it.
- `ambiguous`: two devices have the name. Mixyard uses neither until one is gone.
- `missing`: Mixyard starts without it. Once it is connected, it is used by
  itself if that is on for it, else Mixyard asks. The same holds for a device you
  unplug while Mixyard runs.

What ends it:

- `consent revoke` and `disarm`, also for a device that is not connected or went
  away just then: every device of that name stops, and it is not used or offered
  any more. The command reports success only once that is saved; if it cannot be,
  it exits with 6, however often you repeat it. It works also while the audio engine
  restarts. If you allow it again later, it is as the first time;
  only an output's "off" stays off.
- Detaching it from its channel, or removing the channel, forgets it there.
- `at-start DEVICE on` needs the device in use: attached, allowed and connected.
  `off` always works.
- Switching "Allow at every start" off changes nothing now; the next start asks.
- Unplugging it changes nothing.

`mixyard resume` brings back what it can and says in `problems` what it could not
(then it exits with 6). A device that keeps changing its connection while Mixyard
uses it is taken three times, then Mixyard asks. If a name or number fits more
than one remembered device, nothing is taken and the message names them; use the
node id.

An output strip that shares its volume and mute with its device gives the device
its volume first and plays only once the device confirms it. If it does not
within two seconds, it stays silent and disarmed, and Mixyard says so. A device
that was muted on the desktop meanwhile comes back muted, and so does the strip;
if you arm it yourself, it is unmuted.

A device keeps one identity: if you use one headset at two docks, Mixyard asks
each time you change. The list is part of the daemon's profile, but only for the
computer it was made on. A profile from before this version has none: attach and
allow your devices once.

## Mixes in mixes

A mix can go into other mixes as a whole, at one level. In the web UI's
**Mixes** tab the mixes are the columns after the sources, and with
`mixyard-client`:

```sh
mixyard-client mix create Music
mixyard-client mix add-send Spotify Music -6
mixyard-client mix add-send VLC Music
mixyard-client mix add-mix-send Music Headphones -3     # default 0 dB
mixyard-client mix set-mix-send-gain Music Headphones -10
mixyard-client mix set-mix-send-mute Music Headphones true
mixyard-client mix remove-mix-send Music Headphones
```

- Levels multiply on the way: Spotify at −6 dB in Music and Music at −3 dB in
  Headphones is Spotify at −9 dB in Headphones. No delay is added, however deep
  the mixes are nested.
- **In several ways means louder.** A source that is in Headphones itself and
  through Music adds up there. The UI and `mixyard-client` say so.
- **No loops.** A mix that already gets another one, directly or through
  others, cannot go into it. A stored profile with a loop loads without the send
  that closes it, with a note in the daemon's log.
- **Mute buttons** silence a source in the mixes they cover, and so also in
  what those mixes send on. Muted in Headphones, it is silent there whichever
  way it comes.
- **A call must not hear itself.** A mix brings all of its sources: if Headphones
  has the caller and goes into the call's mix, the caller hears themselves. The
  UI shows `via Headphones` in the caller's column, `mixyard-client` names the
  sources that get in, and `mixyard status` warns (`call-in-its-own-mix`) if the
  draft excludes the call there. Without a draft Mixyard cannot know which
  source is a call.
- Deleting a mix takes its sends with it, both ways. One that an output plays
  cannot be deleted.
- **`mixyard apply` removes sends from mix to mix.** A profile file cannot hold
  them, and what it does not name must not be heard. `--dry-run` lists them
  (`remove-mix-send`), `status` shows them as differences, and `apply` saves the
  layout before it removes one (`replacedLayoutSavedAs`). `set`, `mute` and
  `unmute` stop with `engine-differs` while there are any: if you use mixes in
  mixes, make your changes in the UI or with `mixyard-client`.
- An older Mixyard does not know these sends and drops them the next time it
  saves the profile.

## Play and skip buttons per device

With several headsets and speakers in use, the desktop sends a press on any of
them to the one player it takes for the current one. `mixyard media-keys OUTPUT
heard`, or the channel menu of an output with a device, makes the buttons of
that output's device act on what is heard there. It is off for every output
until you switch it on, stays on after a restart (the buttons are taken again when
the device comes back), and `off` takes it back.

- **Play/pause** pauses every player that plays there. The next press resumes
  exactly those; if there are none, the one that paused there last.
- **Pause and stop** only ever pause. Headsets send them when you take them
  off, so they never start anything. **Play** counts as play/pause, as many
  headsets send nothing else.
- **Next and previous** go to one player: the one that plays, or played last.
- `media-keys OUTPUT primary APPLICATION` (its name, or `PROCESS/NAME`)
  leaves only that application to the buttons, and only while it is heard there.
  A press does nothing for any other player.
- A player is heard on an output when its channel has an unmuted send into the
  output's mix, itself or through another mix, the output is armed and not muted, or when it plays into the
  output's device directly. Mixyard never falls back to another player.
- **A player pauses everywhere.** It has one pause, so one that is heard on
  two headsets stops on both. To silence one headset only, mute it.

A player must offer the desktop's media controls (MPRIS), as browsers and most
music players do. Mixyard knows where a paused one belongs once it has played
while the setting was on. A program in a sandbox that hides its process
(Flatpak) may not be matched to its sound: `mixyard status` then says that it
cannot tell where it plays.

**Which buttons.** For a Bluetooth device, the remote control BlueZ makes under
the device's own name; for a USB device, the input device on the same USB
device. Two connected headsets of the same name cannot be told apart, and are
left alone. While the setting is on and the device is attached, Mixyard has
the buttons for itself, or the desktop would act on the same press. It gives
them back at once when you switch it off, detach the device or stop Mixyard,
and while the audio engine is down.

**Volume and other keys on the same input device** would stop working, so
Mixyard does not take a USB device that has them (many USB headsets), and
`status` says `other-keys`. BlueZ lists volume keys for every Bluetooth device,
whether it has them or not. Mixyard takes those devices, and gives one back
until it connects again as soon as it sends such a key; that one press is
lost. Most Bluetooth headsets change their volume another way, which keeps
working.

**Access.** Reading input devices needs the group `input` on most systems
(`sudo usermod -aG input $USER`, then log in again). It lets every program of
yours read the keyboard, so weigh it; without it everything else in Mixyard
works.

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
