# Mixyard

Mixyard is a free, open-source audio router for Linux, Windows and macOS. You
take your inputs (microphones, applications, the other side of a call), build
several independent mixes from them (one for the call, one for the recording,
one for your headphones) and send each mix to its own outputs at its own levels.
You set it up in a local web console or in plain JSON files.

Mixyard's Linux audio engine in [`engine/`](engine/README.md) is an
independently maintained, AI-assisted fork of
[Pipeweaver](https://github.com/pipeweaver/pipeweaver). Pipeweaver's
authors are not involved: report Mixyard problems and send contributions to this
repository only, never to Pipeweaver.

> [!WARNING]
> **Early development.** Live audio routing works on Linux (tested on PipeWire
> 1.0 and 1.4) through the engine in [`engine/`](engine/README.md), built from
> source. There is no release yet. Windows and macOS cannot route live audio
> yet ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).

## What works today

| Area | Today | Not yet |
| --- | --- | --- |
| Linux audio engine | Virtual inputs and outputs on your PipeWire session, a mix matrix (up to 32 mixes, each source sent into each mix at −90 to +12 dB with mute, mix-minus by leaving a send out), volume and mute per source, a mix and a mute per output, Mixyard links real microphones and outputs only with consent and arming per session, feedback loops through Mixyard broken, a web UI on `127.0.0.1` and a CLI | Mix management in the web UI, an access token for the local API |
| Routing setups | Define sources, mixes, sends and outputs in JSON; validate them, plan them against a device inventory and explain each route; apply them to the engine with `mixyard apply`, change sends live with `mixyard set` and `mute`, and see with `mixyard status` what is applied and why not | Moving applications into Mixyard devices from Mixyard (choose the output in your sound settings) |
| Web console | Edit and save routing drafts, manage named profiles, inspect plans in the browser on your own machine | Controlling live audio (use the engine's UI for that); access from other machines |
| Audio processing | Gain, EQ (biquads), delay, compressor, expander, FIR and channel matrices, previewed offline with real meters and latency measurement | Processing live audio |
| Runtime | A background service with private local IPC and read-only device discovery on Linux (PipeWire); superseded by the engine and retired next | — |
| Desktop app | Tauri prototype that connects read-only to a running runtime | A packaged, finished desktop app and tray controls |

The [roadmap](docs/ROADMAP.md) explains what comes next and in which order;
the [foundation decision](docs/foundation-decision.md) explains why the engine
is a Pipeweaver fork. [docs/STATUS.md](docs/STATUS.md) records older detailed
evidence.

## Try it

No release has been published yet, so Mixyard currently runs from source.

### Linux audio engine

Needs PipeWire (tested on 1.0 and 1.4), Rust, `libpipewire-0.3-dev`, `clang`,
`pkg-config` and Node.js 24 with npm.

```sh
cd engine/pipeweaver
cargo build --locked --release
./target/release/mixyard-daemon
```

The daemon adds Mixyard's virtual devices to your PipeWire session and opens
its UI at `http://127.0.0.1:6498`. It starts without any of your real devices
and never writes your default output or input. While you have no other
output at all (headphones unplugged, say), your desktop may use a Mixyard
device as the default until a real one is back; Mixyard saves no default.
Stopping it (Ctrl-C) removes everything it created. Details: [engine/README.md](engine/README.md).

### Web console

Nothing in this section opens audio devices or changes your system's audio
settings.

**Prerequisites:** [Rust](https://rustup.rs/) (stable), [Node.js](https://nodejs.org/) 24
and [pnpm](https://pnpm.io/installation) 11.

```sh
git clone https://github.com/MGRAFF2006/mixyard.git
cd mixyard
./scripts/run-web.sh
```

The script installs and builds the web console, then starts the local service.
Open the URL it prints (`Mixyard web: http://127.0.0.1:…`). The console starts
empty: import a config or load the labelled simulated example. Options such as
`--port PORT` and `--store DIRECTORY` are passed through, for example
`./scripts/run-web.sh --port 9000`. See the [web console guide](apps/web/README.md).

### Command line

`mixyard` is the product command. It is built with the engine:

```sh
cd engine/pipeweaver
cargo build --locked --release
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

Engine commands drive the running `mixyard-daemon`:

```sh
mixyard apply --dry-run ../../examples/config.json   # what apply would change
mixyard apply --reviewed ../../examples/config.json  # make it the desired state
mixyard status                                       # applied vs desired, and why not
mixyard set spotify monitor -12                      # one send, in dB
mixyard mute mic call
mixyard stop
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
| [`src/`](src) | Rust core crate `mixyard`: routing policy and planner, PCM and Float64 DSP engine, profiles, runtime, and the local web service. Binaries: `mixyard-runtime`, `mixyard-web` |
| [`apps/web/`](apps/web) | Vue web console served by `mixyard-web` on loopback |
| [`apps/desktop/`](apps/desktop) | Tauri desktop prototype |
| [`adapters/`](adapters) | The earlier [Linux](adapters/linux/README.md) (PipeWire) adapter and native [engine](adapters/engine) C ABI, to be retired (see the [roadmap](docs/ROADMAP.md)) |
| [`tests/`](tests) | Integration tests, independent policy and PCM [oracles](tests/oracles/README.md), desktop check crates, and the headless [Linux audio suite](tests/linux-audio/README.md) for the engine |

Design documents live in [`docs/`](docs): start with the
[roadmap](docs/ROADMAP.md), the [foundation decision](docs/foundation-decision.md)
and the [web service contract](docs/web-service.md).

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
