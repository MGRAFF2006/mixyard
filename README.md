# Mixyard

Mixyard is a free audio router that gives your call, your recording and your
headphones each their own mix of your microphone and applications.

![Mixyard's web UI: four sources and three outputs with level meters, and below them a grid that sets how loud each source is in the call, recording and headphones mixes](docs/images/screenshot.png)

*An example setup on Linux with simulated devices: the call hears you and the
game but not your music, the recording gets everything, your headphones leave
out your own voice.*

> [!WARNING]
> **Early development, Linux only for now.** Mixyard routes live audio on Linux,
> built from source. It is tested in headless PipeWire sessions with fake
> devices; nobody has confirmed it on a real desktop with real hardware yet.
> There is no release. Windows and macOS cannot route audio yet
> ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).

## Try it on Linux

You need x86_64 Linux, PipeWire 1.0.5 or newer with WirePlumber, Rust 1.95 or newer, Node.js
20.19+ or 22.12+ with npm, `clang`, `pkg-config` and the PipeWire development
files. `check` names whatever is missing and how to install it.

```sh
git clone https://github.com/MGRAFF2006/mixyard.git
cd mixyard
scripts/preview.sh check
scripts/preview.sh run
```

The first build takes a few minutes. Then open <http://127.0.0.1:6498>; Ctrl-C
stops Mixyard and removes the audio devices it created. The
[install guide](docs/install-linux.md) has the packages per distribution, a
first setup step by step, and how to run Mixyard as a service.

Mixyard starts without your real devices and never sets your default input or
output. While no other output exists, your desktop may pick a Mixyard device by
itself until a real one is back. Mixyard uses a microphone only after you allow it and plays on an output
only after you arm it. After a restart, headphones and speakers it recognises for certain play again
by themselves, and one click brings the rest back; you choose for each device whether Mixyard asks
(["After a restart"](docs/install-linux.md#after-a-restart)).

## What it does

- **Independent mixes.** Up to 32 mixes. Every source has its own level and
  mute in each mix, so you can leave a call out of what the call hears.
- **Mixes of mixes.** Balance your players once in a "Music" mix and send it
  at one level into the headphones, the stream and the recording.
- **Applications stay where you put them.** Choose once which channel an
  application plays into, or which mix a recorder or call app gets, and Mixyard
  sends it there every time it runs. You can take that back at any time.
- **Pause per device.** The play button on a headset pauses what is heard on
  that headset, and nothing else, once you switch that on for it.
- **Your levels are yours.** A call app that turns "its microphone" down cannot
  change the level of your mix.
- **Live effects.** Gate, equalizer, compressor, limiter, delay and more on any
  microphone, application or output, with presets for calls, podcasts and
  listening, and meters that help to set them ([effects](docs/effects.md)).
- **Web UI and command line.** Use the UI, let `mixyard setup` ask you a few
  questions, or keep a setup as a JSON profile that you
  [check, preview and apply](docs/cli.md).
- **Explains itself.** `mixyard plan` and `explain` show what a profile would do
  before anything changes; `mixyard status` says what is applied and why not.
- **Feedback protection.** Mixyard removes links that other programs make to its
  devices if they close a loop in the PipeWire graph. It cannot see sound that an
  application passes on internally.

The [known limitations](docs/install-linux.md#known-limitations) and the
[roadmap](docs/ROADMAP.md) have the rest.

## How it is built

| Path | What it is |
| --- | --- |
| [`engine/pipeweaver/`](engine/README.md) | Linux audio engine: `mixyard-daemon` with its web UI, and the `mixyard` [command](docs/cli.md) |
| [`src/`](src) | Rust core library: routing rules, planner, profiles and signal processing |
| [`tests/`](tests) | Core tests and the headless [Linux audio suite](tests/linux-audio/README.md) |

The engine is an independently maintained, AI-assisted fork of
[Pipeweaver](https://github.com/pipeweaver/pipeweaver)
([why](docs/foundation-decision.md)). Pipeweaver's authors are not involved:
report Mixyard problems and send contributions here, never to Pipeweaver.

## Contributing

Reports from real hardware help most right now. [CONTRIBUTING.md](CONTRIBUTING.md)
has the build and test commands; please follow the
[Code of Conduct](CODE_OF_CONDUCT.md) and report security issues as described in
[SECURITY.md](SECURITY.md). Changes are in the [changelog](CHANGELOG.md), and
[docs/STATUS.md](docs/STATUS.md) sums up where things stand.

## License

[MIT](LICENSE). Pipeweaver, code and an image it reuses from GoXLR Utility, and
the pipewire-rs bindings keep their own MIT licences:
[third-party notices](THIRD_PARTY_NOTICES.md) and
[licences of all dependencies](THIRD_PARTY_LICENSES.md).
