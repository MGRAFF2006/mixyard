# Mixyard for Linux (preview)

Mixyard is an audio router for PipeWire: you build several independent mixes
from your microphones and applications and send each mix to its own outputs.
This archive holds three programs:

- `mixyard-daemon`: the audio engine, with its web UI at
  <http://127.0.0.1:6498>;
- `mixyard`: applies a routing profile to the engine, changes levels live,
  shows the status, allows a microphone and arms an output;
- `mixyard-client`: low-level engine commands.

> **Preview.** Tested only in headless virtual PipeWire sessions, not yet on
> real hardware. Dropouts can happen, especially under load. Do not rely on
> it for a live show.

## Requirements

Linux on x86_64 with glibc 2.39 or newer, PipeWire 1.0.5 or newer and
WirePlumber: the default on current GNOME and KDE desktops (Ubuntu 24.04,
Debian 13, Fedora). `install.sh install` also needs a systemd user session,
which these desktops have; `install.sh run` works without one. `ldd --version`
and `pipewire --version` show what you have.

## Start

In a terminal, in this directory:

```sh
./install.sh install
cp -i starter.json ~/my-profile.json
```

This checks your system, copies the three programs to `~/.local/bin` and starts
the daemon as a service of your user, which from then on starts with your login
("start on login" in the UI's settings turns that off). It needs no root and
changes nothing in PipeWire's configuration. To update, run it again from the
directory of a newer archive; if the new daemon does not come up, the old
programs return.

To only try Mixyard, use `./install.sh run` instead: the daemon runs in this
terminal until Ctrl-C, or until you close it, and nothing is installed.

Open <http://127.0.0.1:6498>. Mixyard adds only its own virtual devices to your
session; it uses none of your real microphones or outputs until you attach
and allow them, and never changes your default devices. (While you have no other
output at all, your desktop may use a Mixyard device until a real one is back.)
`mixyard stop` ends the
daemon and removes everything it added to the session.

The commands below go in a **second terminal**. If `command -v mixyard` prints
nothing there, run `export PATH="$HOME/.local/bin:$PATH"` first, or
`export PATH="$PWD:$PATH"` in this directory if you used `run`.

## First setup

`starter.json` in this archive is a small profile: your microphone and a
music input, a `stream` mix sent to a virtual microphone **Mixyard
stream-mic**, and a `monitor` mix on your headphones.

1. Find your devices' names: `wpctl status`, then
   `wpctl inspect <number> | grep node.name` for your microphone and your
   headphones.
2. In `~/my-profile.json` (copied above), replace
   `REPLACE-WITH-YOUR-MICROPHONE` and `REPLACE-WITH-YOUR-HEADPHONES` with
   those names, and `cd ~`.
3. Apply it and look at the result:

   ```sh
   mixyard apply --dry-run my-profile.json
   mixyard apply --reviewed my-profile.json
   mixyard status
   ```

   `--reviewed` is required because the profile routes a microphone.
   `status` shows the microphone as `needs-consent` and the headphones as
   `disarmed`.
4. Allow the microphone and arm the headphones (use your names):

   ```sh
   mixyard consent grant alsa_input.usb-My_Mic-00.analog-stereo
   mixyard arm alsa_output.usb-My_Headphones-00.analog-stereo
   ```

5. In your sound settings, play music into **Mixyard music**; pick
   **Mixyard stream-mic** as the microphone in a call or recording app.
   Change levels live: `mixyard set music stream -20`,
   `mixyard mute mic stream`, `mixyard unmute mic stream`.

Consent and arming last until the audio engine restarts, and the attached
devices until the daemon restarts. After a daemon restart run
`mixyard apply --reviewed`, then grant and arm again. `mixyard consent revoke`
and `mixyard disarm` take a device back at once.

## Remove

`./install.sh uninstall` stops Mixyard and removes the service and the programs
in `~/.local/bin`. With `--purge` it also deletes Mixyard's settings, profiles
and logs. Then delete this directory and `~/my-profile.json`.

## More

- Full guide, troubleshooting and known limitations:
  <https://github.com/MGRAFF2006/mixyard/blob/main/docs/install-linux.md>
- Every `mixyard` command:
  <https://github.com/MGRAFF2006/mixyard/blob/main/docs/cli.md>
- Problems: <https://github.com/MGRAFF2006/mixyard/issues>
- Licenses: `LICENSE`, `THIRD_PARTY_NOTICES.md` and
  `THIRD_PARTY_LICENSES.md` in this archive. Changes: `CHANGELOG.md`.
