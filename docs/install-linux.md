# Install the Linux preview

This guide builds Mixyard from source and runs it on your own Linux desktop:
the audio engine `mixyard-daemon` with its web UI, and the `mixyard` command.
No release has been published yet.

> [!WARNING]
> **Preview.** Mixyard has been tested only in headless virtual PipeWire
> sessions (CI and disposable cloud machines). Nobody has run it on a real
> desktop with real devices or listened to it yet. Read
> [Known limitations](#known-limitations) before you route a microphone or
> your speakers through it. Problems and reports:
> [GitHub issues](https://github.com/MGRAFF2006/mixyard/issues).

## Supported systems

You need Linux on x86_64 with PipeWire 1.0.5 or newer and WirePlumber as the
session manager, which is the default on current GNOME and KDE desktops.

| Distribution | PipeWire | WirePlumber | Checked |
| --- | --- | --- | --- |
| Ubuntu 24.04 LTS | 1.0.5 | 0.4.17 | Guide followed; systemd user session on a VM (no desktop) |
| Debian 13 (trixie) | 1.4.2 | 0.5.8 | Guide followed; headless session in a container, no service |
| Fedora 45 | 1.6.12 | 0.5.19 | Guide followed; headless session in a container, no service |

Other distributions with PipeWire 1.0.5 or newer and WirePlumber should work
but are unverified. PulseAudio-only and JACK-only systems are not supported.
"Guide followed" means the commands in this guide were run in order on a
fresh machine without sound hardware (with a copy of the source tree in
place of `git clone`): installing the build tools, the build,
the daemon, the first setup with fake devices standing in for a microphone
and headphones (the audio measured at the expected levels), and stopping. On
Ubuntu that ran in the user's own systemd PipeWire session, with the service,
the restart, troubleshooting cases and uninstalling as well; on Debian and
Fedora in a headless session in a container, which has no systemd service, so
`install` and `uninstall` were checked on Ubuntu only.
No real desktop or sound card has been used yet; see
[Known limitations](#known-limitations).

## 1. Install the build tools

Building needs Rust 1.95 or newer, clang, pkg-config, PipeWire's
development files and Node.js 20.19+ or 22.12+ (24 recommended; it builds the
web UI). Running needs PipeWire with WirePlumber, which your desktop already
has.

**Ubuntu 24.04.** Ubuntu's own Rust (1.75) and Node.js (18) are too old, so
Rust comes from rustup and Node.js from nvm:

```sh
sudo apt update
sudo apt install build-essential clang pkg-config libpipewire-0.3-dev git curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
curl -fsSL https://raw.githubusercontent.com/nvm-sh/nvm/v0.40.3/install.sh | bash
```

Open a new terminal (so `cargo` and `nvm` are on your `PATH`), then:

```sh
nvm install 24
```

**Debian 13.** Debian's Node.js (20.19) is new enough; its Rust (1.85) is
not, so Rust comes from rustup:

```sh
sudo apt update
sudo apt install build-essential clang pkg-config libpipewire-0.3-dev git curl nodejs npm
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
```

**Fedora** (45 checked; its Node.js is 22):

```sh
sudo dnf install gcc clang pkgconf-pkg-config pipewire-devel git nodejs npm
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
```

**Arch Linux** (checked on 2026-12-27 in a container: the build, the start of
the daemon and stopping it). Leave out `rust` if you use rustup:

```sh
sudo pacman -Syu --needed base-devel clang git nodejs npm rust pipewire wireplumber
```

Open a new terminal after installing Rust.

## 2. Get the source and check your system

```sh
git clone https://github.com/MGRAFF2006/mixyard.git
cd mixyard
scripts/preview.sh check
```

`check` lists everything that is missing, with the command that installs it,
and confirms that a PipeWire session with WirePlumber answers. It prints
`ok: ...` when you are ready.

## 3. Build and start the daemon

Choose one:

**In a terminal** (Ctrl-C or closing the terminal stops it):

```sh
scripts/preview.sh run
```

**As a service** that starts with your desktop session (a systemd user
service, no root):

```sh
scripts/preview.sh install
```

Both build first (`cargo build --locked --release`; the first build takes a
few minutes and downloads the Rust and npm dependencies) and then print the
UI's address: **<http://127.0.0.1:6498>** (`localhost:6498` leads there too). `install` also copies `mixyard`,
`mixyard-daemon` and `mixyard-client` to `~/.local/bin`.

Make the `mixyard` command available in your terminal:

```sh
# after `install` (if ~/.local/bin is not on your PATH yet):
export PATH="$HOME/.local/bin:$PATH"
# after `run`, in a second terminal in the mixyard directory:
export PATH="$PWD/engine/pipeweaver/target/release:$PATH"
```

`mixyard status` should now report `"running": true`.

### What you see first

On its first start Mixyard adds only its own virtual devices to your PipeWire
session: two inputs, **Mixyard System** and **Mixyard Browser**, and one
virtual microphone, **Mixyard Chat Mic**, playing an empty mix. It uses none
of your real microphones or outputs until you attach them, and it never
changes your default input or output. Applications keep playing where they
did.

### A first mix in the web UI

Optional, and without a real microphone or speaker: send one application into
the empty **Chat Mic** mix and watch it arrive. Close calls and recordings
first, because anything that listens to **Mixyard Chat Mic** hears this mix.

1. In your desktop's sound settings (or pavucontrol), set the output of one
   playing application to **Mixyard Browser**. The name routes nothing by
   itself. You no longer hear that application, as no speaker is attached.
2. In the UI's **Mixes** tab, click **+** where the **Chat Mic** row meets the
   **Browser** column. A fader appears at 0 dB and the mix's meter moves.
3. To check the receiving end, choose **Mixyard Chat Mic** as the input of an
   application with an input meter, such as your sound settings.
4. Click **M** in that cell: both meters fall to silence. Click it again to
   restore the send.
5. To undo it, click **×** in the cell and give the application its old output
   back.

If the meters stay flat, check the application's output first. The next part
replaces this layout with a profile.

To give several players one balance everywhere, click **New mix**, name it
`Music`, add the players in its row, and click **+** in the **Music** column of
each mix that should get it ([rules](cli.md#mixes-in-mixes)).

## 4. First run: mixes, a microphone and your headphones

The short way is a command that asks for everything:

```sh
mixyard setup
```

It lists your microphones and headphones, sets up the two mixes below with the
ones you choose, and asks before it uses either. The music starts at −30 dB in
your headphones, and you raise it from there. What it does is what this
walk-through does by hand; continue with [Listen](#listen) after it.

This walk-through builds a small setup from
[`examples/starter.json`](../examples/starter.json):

- **Sources:** your microphone (`mic`) and a virtual input for music
  (`music`, the device **Mixyard music**).
- **Mixes:** `stream` (your microphone at −6 dB, music at −12 dB) and
  `monitor` (music only, at full level).
- **Outputs:** the `stream` mix as a virtual microphone **Mixyard stream-mic**
  that a call or recording app can pick, and the `monitor` mix on your
  headphones.

This part uses the `mixyard` command and a profile file, which you can keep
and apply again. The UI can build the same setup by hand, and shows the result: a strip per source and output, and the
send levels in its **Mixes** tab. It also has the consent and arming
switches.

### Find your devices

Mixyard names real devices by their PipeWire `node.name`. List the devices
and note the numbers of your microphone (under *Sources*) and headphones or
speakers (under *Sinks*):

```sh
wpctl status
```

Then read each one's name:

```sh
wpctl inspect 57 | grep node.name     # 57: your microphone's number
wpctl inspect 63 | grep node.name     # 63: your headphones' number
```

A name looks like `alsa_input.usb-Blue_Microphones_Yeti-00.analog-stereo`.

### Write your profile

```sh
cp examples/starter.json ~/mixyard-starter.json
```

In `~/mixyard-starter.json`, replace `REPLACE-WITH-YOUR-MICROPHONE` and
`REPLACE-WITH-YOUR-HEADPHONES` with the two names. Then check it and see what
applying it would change:

```sh
mixyard validate ~/mixyard-starter.json
mixyard apply --dry-run ~/mixyard-starter.json
```

### Apply it

```sh
mixyard apply --reviewed ~/mixyard-starter.json
```

The profile routes a microphone into a recording input, so `apply` refuses to
run without `--reviewed` (exit code 3, `review-required`): it wants you to
have looked at the dry run first. `apply` replaces Mixyard's whole layout
with the profile, so the first-start devices (System, Browser, Chat Mic)
go away.

Now ask what is running:

```sh
mixyard status
```

`matchesDesired` is `true`, and `devices` lists your microphone as
`needs-consent` and your headphones as `disarmed`: they are attached, but
Mixyard does not use them yet.

### Allow the microphone, arm the headphones

```sh
mixyard consent grant alsa_input.usb-Blue_Microphones_Yeti-00.analog-stereo
mixyard arm alsa_output.usb-Generic_Headphones-00.analog-stereo
mixyard status        # both devices are now "active"
```

Use your own names (or the numbers from `wpctl status`). In the web UI the
same switches are in each channel's menu (☰): **Allow microphone (not
capturing)** and **Arm output (silent until armed)**.

### Listen

- Start your music player, open **Applications** in Mixyard's UI and choose
  **music** for it. You hear it on your headphones through the `monitor` mix,
  and it goes there every time from now on. **System default** takes that back.
- Start a call or a recording and choose **stream-mic** for that application
  in the same place (or **Mixyard stream-mic** as the microphone inside it). It
  hears your voice at −6 dB and the music at −12 dB.
- Without a GUI: `pw-play --target mixyard_music song.wav` plays into
  Mixyard, and `pw-record --target mixyard_stream-mic test.wav` records the
  stream mix.

### Change levels live

```sh
mixyard set music stream -20     # music in the stream mix to -20 dB
mixyard mute mic stream          # take your voice out of the stream
mixyard unmute mic stream
mixyard mute headphones          # mute an output
mixyard unmute headphones
```

Each command changes the running engine and saves the change in your profile
store, so the next `mixyard apply --reviewed` (without a file) re-applies the
same state. If you change something in the web UI, `mixyard status` lists it
under `differences`, and the next `apply` undoes it; until then `set`, `mute`
and `unmute` can refuse with exit 6 (`engine-differs`). Every command is
described in the [CLI guide](cli.md).

### Take the microphone back

```sh
mixyard consent revoke alsa_input.usb-Blue_Microphones_Yeti-00.analog-stereo
mixyard disarm alsa_output.usb-Generic_Headphones-00.analog-stereo
```

### After a restart

Mixyard keeps your mixes, sends, levels and its virtual devices. When it starts
again (a new session, a reboot, `systemctl --user restart mixyard-daemon`, or
after a crash), your headphones play again by themselves if Mixyard recognises
them for certain. For the microphone the page at <http://127.0.0.1:6498> asks
whether to use the same device as last time: one click, or

```sh
mixyard resume
```

attaches it and allows it again, and changes nothing else. Do not use `mixyard
apply` for this: it would undo what you changed in the UI.

If you want no question for the microphone either, switch on **Allow at every
start** below it in its channel's menu, or run

```sh
mixyard at-start alsa_input.usb-Blue_Microphones_Yeti-00.analog-stereo on
```

Mixyard then listens to it from every start on. A USB microphone without a serial
number of its own cannot be told from another of its kind, so Mixyard always asks for
it. With built-in sound it listens to whichever is in use: the built-in microphone
or one plugged into the jack. `off` takes that back; for the
headphones it makes Mixyard ask, too. The [CLI guide](cli.md#your-devices-after-a-restart)
says how a device is recognised and when Mixyard asks all the same.

## What consent and arming mean for you

- **A microphone is captured only after you allow it.** Attaching it (in a
  profile or the UI) is not enough: until `mixyard consent grant`, Mixyard
  does not open it, and every mix it feeds stays silent for it.
- **An output plays only while it is armed.** Until `mixyard arm`, nothing
  from Mixyard reaches your speakers or headphones.
- **Both end** whenever the audio engine starts again: when the daemon or your
  computer restarts, after an audio reset in the UI, a change of buffer size, a
  crash or a PipeWire restart, and when the device is unplugged. Then Mixyard
  asks once for all your devices, except for those you allow at every start
  (headphones and speakers, unless you switch it off; microphones only if you
  switch it on). Your mixes, sends and levels are kept.
- `consent revoke` and `disarm` cut the device off as soon as the daemon
  handles the command (normally within a second). It does not come back by
  itself then, and Mixyard does not ask for it either, until you allow it again.
- Links that other programs make to your devices are theirs; Mixyard removes
  only a link that would feed one of its outputs back into its own inputs.

## Default devices

Mixyard never sets your default input or output, and its devices have the
lowest priority, so with its default policy WirePlumber prefers a real
device. The choice is WirePlumber's, though, and depends on its version and
configuration. In the tested sessions, while no other output existed at all
(as with headphones unplugged on a computer with no other sound card, or a
machine with only PipeWire's "Dummy Output"), WirePlumber fell back to a
Mixyard device as the default output until a real device was back; it may
pick a Mixyard device as the default input in the same way. Applications that follow the default
then play into Mixyard. Mixyard saves no default; check your sound settings
if the default looks wrong.

## Stop and uninstall

- **Stop** the daemon: Ctrl-C in its terminal, closing that terminal, or
  `mixyard stop`. With the
  service: `systemctl --user stop mixyard-daemon` (it starts again with your
  next session; `systemctl --user disable mixyard-daemon` stops that).
  Stopping removes every device and link Mixyard created; applications that
  played into a Mixyard device move to your default output.
- **Start over** with the first-start layout: stop the daemon, move
  `~/.config/mixyard-daemon/mixyard-profile.json` (with `XDG_CONFIG_HOME` set,
  in `mixyard-daemon` there) somewhere safe and start the daemon again. To get
  your layout back, stop it and move the file back. The profile you applied with
  `mixyard apply` is stored separately, so `mixyard apply --reviewed` also
  brings that one back.
- **Start on login**: the service starts Mixyard with your session, and the
  UI's "Start on login" setting turns that on and off. Without the service the
  setting writes a desktop autostart entry
  (`~/.config/autostart/io.mixyard.daemon.desktop`) that does the same;
  `scripts/preview.sh install` removes it.
- **Uninstall**: `scripts/preview.sh uninstall` stops the daemon, removes the
  service, the binaries in `~/.local/bin` and the login autostart entry, and
  keeps your settings, profiles and logs. It deletes nothing while a
  `mixyard-daemon` still runs. `scripts/preview.sh uninstall --purge` deletes
  those too: `~/.config/mixyard-daemon`, `~/.local/share/mixyard-daemon`
  (logs), `~/.local/share/mixyard/profiles` (with `profiles-replaced`, layouts
  `mixyard apply` replaced) and Mixyard's runtime directory
  if it holds only Mixyard's socket and lock file.
  Nothing else is touched. The paths follow `XDG_CONFIG_HOME` and
  `XDG_DATA_HOME` when you set them; set them the same in your shell and your
  desktop session. Before it changes anything, the script refuses `HOME`,
  the checkout's path and the XDG paths (with `XDG_RUNTIME_DIR`) unless they
  are printable ASCII without `.` or `..` components, and an XDG path of `/`.
  Purge skips the profile store and the runtime directory when a symbolic link
  is in their path, as Mixyard does not use them then. The build stays in the checkout: `engine/pipeweaver/target`
  (`cargo clean` in `engine/pipeweaver` removes it), `engine/pipeweaver/web/node_modules`
  and `engine/pipeweaver/daemon/web-content`.

WirePlumber may still remember choices you made for Mixyard devices (an
application you pointed at Mixyard music, say); with the devices gone it uses
your defaults instead.

## Troubleshooting

**`scripts/preview.sh` says the port is taken.** It names the program, if it is
one of yours. Give Mixyard another port: `MIXYARD_PORT=6598 scripts/preview.sh
run` (or `install`; the service then keeps it, also through updates). If it is another
`mixyard-daemon`, stop it with `mixyard stop`. (Started directly, the
daemon ends with `Cannot serve the interface on 127.0.0.1:6498`.)

**"No PipeWire session answers", or the daemon logs `Error Connecting to
Pipewire: Unable to Fetch Core from Context`.** Run the commands from your
desktop session, not over `sudo` or `su`. Check the session with
`systemctl --user status pipewire wireplumber` and start it with
`systemctl --user start pipewire.socket pipewire.service wireplumber.service`.
The daemon keeps retrying and connects once PipeWire is there.

**`mixyard status` says `not-running`, `engine-not-ready` or `unreachable`.** `not-running`
means nothing listens on the daemon's socket
(`$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket`): it is not started, or it
crashed and left the socket file behind. That stale file does no harm; the
next `mixyard-daemon` start removes it by itself, so start the daemon again
(the service restarts after a crash on its own). `engine-not-ready` means the
daemon runs but its audio engine is not up: it is starting or resetting, so
wait a few seconds and ask again, or PipeWire is not running (previous item).
`unreachable` means the daemon could not be asked, such as when
`XDG_RUNTIME_DIR` is not set or the socket does not answer. `daemon.message` in the output says
which. If it stays so, check `pgrep -a mixyard-daemon` and the log.

**A second `mixyard-daemon` exits at once.** One already runs; the second asks
it to open its UI and exits. Use `mixyard stop` first.

**`apply` exits 3 with `review-required`.** The profile routes a microphone
or feeds a recording input; look at `mixyard apply --dry-run` and add
`--reviewed`.

**`set`, `mute` or `unmute` exits 6 with `engine-differs`.** The engine no
longer matches your profile outside the change you asked for, usually after a
change in the web UI. `mixyard
status` lists the `differences`; `mixyard apply --reviewed` puts your profile
back, then run the command again.

**A device is `missing` or `not-attached` in `mixyard status`.** `missing`
(listed under `blocked` as `missing-device`): PipeWire has no node with the
`node.name` from your profile. It is unplugged, or the name is misspelled;
check it with `wpctl inspect` (some USB devices change their name on another
port). A device that was attached and was unplugged comes back on its own
when you plug it in again. One that was missing when you ran `apply` is not
attached later by itself, unless you had allowed it before: plug it in and run
`mixyard apply --reviewed` again (without a file it re-applies your profile). `not-attached`: the device is
not attached yet. After a start, `mixyard resume` attaches and allows it (see
[After a restart](#after-a-restart)). If it was never allowed or its strip is
missing, `differences` lists the steps and `mixyard apply --reviewed` attaches it.

**Mixyard asks for a device at every start although it should not.** `resume` in
`mixyard status` says why: it was plugged into another USB port, another device
has its name, or it has no serial number or anything else that would identify it.

**You hear nothing.** Check `mixyard status`: devices must be `active` (grant
consent, arm outputs), and the application must play into a Mixyard input
(sound settings). `warnings` lists mixes peaking above full scale and mute
buttons.

**Logs.** `~/.local/share/mixyard-daemon/logs/mixyard-daemon.log`, and with
the service `journalctl --user -u mixyard-daemon`.

## Known limitations

- **Tested only in virtual sessions.** Every check runs in headless PipeWire
  sessions with fake devices (CI on Ubuntu 24.04 with PipeWire 1.0 and Debian
  13 with PipeWire 1.4, plus this guide's walk-through on disposable cloud
  machines). Nobody has used it with real hardware, Bluetooth or USB devices,
  or listened to it.
- **Dropouts.** Dropouts (short gaps or clicks) can still happen, especially
  under load; the automated suite occasionally shows one. Do not rely on it
  for a live show. The audio thread needs real-time priority: PipeWire asks
  RTKit for it, or uses your `rtprio` limit. To check, run
  `ps -L -o cls,rtprio,comm -C mixyard-daemon | grep data-loop`: `FF` or `RR`
  is right, `TS` means the thread runs at normal priority. On PipeWire 1.0 to
  1.2, Mixyard follows overrides in `~/.config/pipewire/client-rt.conf.d`, not
  `client.conf.d`, as other real-time clients do.
- **No latency claim.** In tests the mixes add no buffering of their own. A
  microphone goes through a small buffer, as it runs on its own clock. Neither
  has been measured on real devices or under load.
- **Linux only.** Windows and macOS have no audio engine yet.
- **No access control between your own programs.** The local API at
  `127.0.0.1:6498` answers only the user who runs the daemon, but any program
  of that user can control Mixyard. On a computer you share, read the limits
  in [SECURITY.md](../SECURITY.md).
- An application must play or record once before you can choose its channel,
  and all its streams go to the same one.
- Not packaged: no published release, distribution package or desktop entry
  yet. The release archive will bring this guide's installer along, without
  the build.

See the [roadmap](ROADMAP.md) for what comes next.
