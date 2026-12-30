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
~/.local/bin/mixyard setup
```

`install.sh` checks your system, copies the three programs to `~/.local/bin` and starts
the daemon as a service of your user, which from then on starts with your login
("start on login" in the UI's settings turns that off). It needs no root and
changes nothing in PipeWire's configuration. To update, run it again from the
directory of a newer archive; if the new daemon does not come up, the old
programs return.

`mixyard setup` asks for your microphone and headphones, sets up two mixes and
asks before it uses either device; the music starts very quietly. One mix is
for a call or a recording (your voice and music), the other for your headphones
(music only).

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

## After the setup

In your sound settings, play music into **Mixyard music**; pick **Mixyard
stream-mic** as the microphone in a call or recording app. Change levels in the
web UI or live: `mixyard set music stream -20`, `mixyard mute mic stream`,
`mixyard unmute mic stream`.

To write the profile yourself, start from `starter.json` in this archive: put
your devices' names in it (`wpctl status`, then
`wpctl inspect <number> | grep node.name`), run
`mixyard apply --reviewed starter.json`, then `mixyard consent grant` and
`mixyard arm` with those names.

After a restart, headphones that Mixyard recognises play again by themselves. For
the microphone the page asks once; one click, or `mixyard resume`, uses it again
and changes nothing else (`mixyard apply` would undo your changes from the UI).
"Allow at every start" in the channel's menu decides for each device whether
Mixyard asks. `mixyard consent revoke` and `mixyard disarm` take a device back at
once and for good.

## Remove

`./install.sh uninstall` stops Mixyard and removes the service and the programs
in `~/.local/bin`. With `--purge` it also deletes Mixyard's settings, profiles
and logs. Then delete this directory.

## More

- Full guide, troubleshooting and known limitations:
  <https://github.com/MGRAFF2006/mixyard/blob/main/docs/install-linux.md>
- Every `mixyard` command:
  <https://github.com/MGRAFF2006/mixyard/blob/main/docs/cli.md>
- Problems: <https://github.com/MGRAFF2006/mixyard/issues>
- Licenses: `LICENSE`, `THIRD_PARTY_NOTICES.md` and
  `THIRD_PARTY_LICENSES.md` in this archive. Changes: `CHANGELOG.md`.
