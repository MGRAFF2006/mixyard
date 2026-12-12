# Mixyard

Mixyard is a free, open-source audio router for **Linux with PipeWire**.
Build separate mixes for a call, a recording and your headphones, and adjust
how much of each application or microphone goes into each mix. Use the local
web UI or apply a JSON profile with the `mixyard` command.

> [!WARNING]
> **Early development, source only.** There is no published release or installer.
> Live routing is tested on Linux with PipeWire 1.0 and 1.4. Windows and macOS
> have no live audio backend yet ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).

Mixyard's Linux audio engine in [`engine/`](engine/README.md) is an
independently maintained, AI-assisted fork of
[Pipeweaver](https://github.com/pipeweaver/pipeweaver). Pipeweaver's
authors are not involved: report Mixyard problems and send contributions to this
repository only, never to Pipeweaver.

## What works today

| Area | Today | Not yet |
| --- | --- | --- |
| Linux audio engine | Virtual inputs and outputs on your PipeWire session, a mix matrix (up to 32 mixes, each source sent into each mix at −90 to +12 dB with mute, mix-minus by leaving a send out), volume and mute per source, a mix and a mute per output, Mixyard links real microphones and outputs only with consent and arming per session, feedback loops through Mixyard broken, a web UI on `127.0.0.1` and a CLI | Mix management in the web UI, an access token for the local API |
| Routing setups | Define sources, mixes, sends and outputs in JSON; validate them, plan them against a device inventory and explain each route; apply them to the engine with `mixyard apply`, change sends live with `mixyard set` and `mute`, and see with `mixyard status` what is applied and why not | Moving applications into Mixyard devices from Mixyard (choose the output in your sound settings) |
| Audio processing | Gain, EQ (biquads), delay, compressor, expander, FIR and channel matrices in the core library, rendered offline with real meters and latency measurement | Processing live audio |

The [roadmap](docs/ROADMAP.md) explains what comes next and in which order;
the [foundation decision](docs/foundation-decision.md) explains why the engine
is a Pipeweaver fork. [docs/STATUS.md](docs/STATUS.md) is a one-page summary of
where things stand.

## Try it

### Build and start on Linux

Use a Linux desktop with a running PipeWire session, recent stable Rust
(CI uses 1.97.1) and Node.js 24 with npm. On Ubuntu 24.04, install the
remaining build dependencies with
`sudo apt install git build-essential libpipewire-0.3-dev clang pkg-config`.
The build downloads Rust dependencies and runs `npm ci` for the embedded UI.

```sh
git clone https://github.com/MGRAFF2006/mixyard.git
cd mixyard/engine/pipeweaver
cargo build --locked --release
./target/release/mixyard-daemon
```

Leave this terminal running. The daemon opens `http://127.0.0.1:6498` and
adds virtual devices to your session. Mixyard never sets your system defaults.
If no other device is available, your desktop may temporarily select a Mixyard
device.

### First virtual mix

On a fresh profile, **Chat Mic** is an empty mix feeding a virtual microphone.
This exercise sends one application's output into it without attaching a
microphone or speakers. Keep calls and recordings closed while testing, as
any app listening to **Mixyard Chat Mic** can receive the mix.

1. In a playback app or your desktop's per-app sound settings, select
   **Mixyard Browser** (`mixyard_browser`) as the output for just that app.
   The name **Browser** does not route any app automatically.
2. In **Mixes**, find the **Chat Mic** row and the **Browser** column.
   Click **+** where they meet. A level control appears at **0 dB**.
   Leave **System** empty.
3. To check the route, select **Mixyard Chat Mic** (`mixyard_chat_mic`) as
   the input in a second app with a local input meter. Start playback and
   keep the **Mixes** tab visible. Look for movement on the **Chat Mic** mix
   meter and the receiving app's meter. This route has no speaker output.
4. Click **M** in the Browser cell. Both meters should fall to silence.
   Click **M** again to restore the send. If the meters stay flat, check the
   playback app's output and the receiving app's input first.

### Undo the test and stop

Pause playback, click **×** in that cell to remove the send, and restore
both apps' previous device selections. If you enabled **Auto start**, turn it
off under the gear icon to prevent a launch at login. Press Ctrl-C in the daemon
terminal or run `./target/release/mixyard stop` from `engine/pipeweaver` in
a second terminal. Closing the browser tab leaves the daemon running.

Stopping removes Mixyard's PipeWire nodes and links. The daemon keeps its
profile (including any sends you leave in place) and logs. Restarting the
daemon clears physical device attachments, consent and arming. See the
[engine guide](engine/README.md#stopping-and-resetting) for storage and reset.

### Command line

The build above also produces `mixyard`. Add it to the path in a second
terminal starting at the repository root.

```sh
cd engine/pipeweaver
export PATH="$PWD/target/release:$PATH"
```

Offline commands work on JSON files and need no daemon:

```sh
# Check a routing setup
mixyard validate ../../examples/config.json

# Plan it against a (simulated) device inventory and explain each decision
mixyard plan ../../examples/config.json ../../examples/inventory.json
mixyard explain ../../examples/config.json ../../examples/inventory.json
```

The example uses fictional devices. To inspect what it would change on a
running daemon without replacing your mix, use a dry run. Missing devices
are expected. A real `apply` replaces the desired draft and removes routes
absent from the profile, including edits made in the web UI.

```sh
mixyard apply --dry-run ../../examples/config.json
mixyard status
```

[examples/config.json](examples/config.json) shows the configuration format: a
microphone, two media players and a call feeding separate call, recording,
monitor and per-room mixes. See the [CLI guide](docs/cli.md) for every
command, how a profile maps to the engine and what `status` reports, and
[diagnostics](docs/diagnostics.md) and [profiles](docs/profiles.md) for the
offline commands.

## How it is built

| Path | What it is |
| --- | --- |
| [`engine/pipeweaver/`](engine/README.md) | Linux audio engine, a fork of Pipeweaver: `mixyard-daemon` (PipeWire graph, control API and web UI), the `mixyard` [CLI](docs/cli.md) and `mixyard-client` (low-level engine tool) |
| [`src/`](src) | Rust core library `mixyard`: routing policy and planner, profile store, PCM and Float64 DSP core, diagnostics. No binaries; the engine and the CLI build on it |
| [`tests/`](tests) | Core integration tests, independent policy and PCM [oracles](tests/oracles/README.md), and the headless [Linux audio suite](tests/linux-audio/README.md) for the engine |

Design documents live in [`docs/`](docs): start with the
[roadmap](docs/ROADMAP.md), the [foundation decision](docs/foundation-decision.md)
and the [CLI guide](docs/cli.md).

## Contributing

Bug reports, testing on real hardware and pull requests are welcome. Read
[CONTRIBUTING.md](CONTRIBUTING.md) for build and test commands and what a pull
request should contain, and follow the [Code of Conduct](CODE_OF_CONDUCT.md).
Report security issues privately as described in [SECURITY.md](SECURITY.md).
Changes are listed in the [changelog](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE). The engine is based on Pipeweaver (including
code and images it reuses from GoXLR Utility) and uses a fork of the
pipewire-rs bindings, all under their own MIT licences; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
