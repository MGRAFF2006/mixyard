# Mixyard

Mixyard is a free, open-source audio router for Linux, Windows and macOS. You
take your inputs (microphones, applications, the other side of a call), build
several independent mixes from them (one for the call, one for the recording,
one for your headphones) and send each mix to its own outputs at its own levels.
You set it up in a local web console or in plain JSON files.

> [!WARNING]
> **Early development: Mixyard cannot route live audio yet.** You can design,
> validate and store routing setups and try audio processing offline, but no
> sound is captured from or delivered to your real devices. The native audio
> engine is the current focus ([#51](https://github.com/MGRAFF2006/mixyard/issues/51)).

## What works today

| Area | Today | Not yet |
| --- | --- | --- |
| Routing setups | Define sources, mixes, sends and outputs in JSON; validate them and plan them against a device inventory; explain why each route was or wasn't planned | Applying a plan to real audio devices |
| Web console | Edit and save routing drafts, manage named profiles, inspect plans in the browser on your own machine | Controlling live audio; access from other machines |
| Audio processing | Gain, EQ (biquads), delay, compressor, expander, FIR and channel matrices, previewed offline with real meters and latency measurement | Processing live audio |
| Runtime | A background service with private local IPC and read-only device discovery on Linux (PipeWire) | Capturing, mixing and playing audio |
| Desktop app | Tauri prototype that connects read-only to a running runtime | A packaged, finished desktop app and tray controls |

The [roadmap](docs/ROADMAP.md) explains what comes next and in which order.
[docs/STATUS.md](docs/STATUS.md) records the detailed evidence behind each claim.

## Try it

No release has been published yet, so Mixyard currently runs from source. Nothing
below opens audio devices or changes your system's audio settings.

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

The `mixyard` CLI works on JSON files and needs no running service:

```sh
# Check a routing setup
cargo run --locked --bin mixyard -- validate examples/config.json

# Plan it against a (simulated) device inventory and explain each decision
cargo run --locked --bin mixyard -- plan examples/config.json examples/inventory.json
cargo run --locked --bin mixyard -- explain examples/config.json examples/inventory.json

# Compare it with the current draft in a local profile store (writes nothing)
cargo run --locked --bin mixyard -- profiles --store ./build/demo-store preview examples/config.json examples/inventory.json
```

[examples/config.json](examples/config.json) shows the configuration format: a
microphone, two media players and a call feeding separate call, recording,
monitor and per-room mixes. Run `cargo run --locked --bin mixyard -- --help` for all
commands, and see [diagnostics](docs/diagnostics.md), [profiles](docs/profiles.md)
and [runtime](docs/runtime.md) for details.

## How it is built

| Path | What it is |
| --- | --- |
| [`src/`](src) | Rust core crate `mixyard`: routing policy and planner, PCM and Float64 DSP engine, profiles, runtime, and the local web service. Binaries: `mixyard` (CLI), `mixyard-runtime`, `mixyard-web` |
| [`apps/web/`](apps/web) | Vue web console served by `mixyard-web` on loopback |
| [`apps/desktop/`](apps/desktop) | Tauri desktop prototype |
| [`adapters/`](adapters) | [Linux](adapters/linux/README.md) (PipeWire) audio adapter and the shared native [engine](adapters/engine) |
| [`tests/`](tests) | Integration tests, independent policy and PCM [oracles](tests/oracles/README.md), desktop check crates |

Design documents live in [`docs/`](docs): start with [STATUS](docs/STATUS.md)
and the [web service contract](docs/web-service.md).

## Contributing

Bug reports, testing on real hardware and pull requests are welcome. Read
[CONTRIBUTING.md](CONTRIBUTING.md) for build and test commands and what a pull
request should contain, and follow the [Code of Conduct](CODE_OF_CONDUCT.md).
Report security issues privately as described in [SECURITY.md](SECURITY.md).
Changes are listed in the [changelog](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE).
