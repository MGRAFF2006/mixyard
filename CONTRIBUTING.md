# Contributing to Mixyard

Thanks for your interest. Mixyard is an early-stage project: live audio
routing works on Linux through the engine in `engine/`, built from source;
Windows and macOS have no audio backend yet. See the [README](README.md) for what
works today and the [roadmap](docs/ROADMAP.md) for what comes next.

## Ways to help

- **Bug reports** for anything that already exists (the engine and its web UI,
  the `mixyard` CLI, offline DSP). Use the bug report template and include the exact command,
  the output and your OS.
- **Audio testing** on real Linux hardware. Hosted CI cannot prove that audio
  actually reaches a device.
- **Code and documentation** via pull requests. For anything larger than a
  focused fix, open an issue first so the approach can be agreed before you
  invest time.

Please follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security
issues privately as described in [SECURITY.md](SECURITY.md), not in public
issues.

## Development setup

Prerequisites:

- Current Rust stable with `rustfmt` and `clippy` (the engine's CI and releases
  pin 1.97.1)
- For the engine: `libpipewire-0.3-dev`, `clang`, `pkg-config` and Node.js 24
  with npm (see [engine/README.md](engine/README.md))
- Python 3.10+ for the independent verification scripts

Nothing below opens audio devices or changes system routing, defaults or
services. All commands run from the repository root.

### Core library

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

On a busy or small machine limit parallelism with `-j 2`, or run single
targets such as `cargo test --locked --test dsp_core`. Pull requests run
[`ci.yml`](.github/workflows/ci.yml); the fuller matrix (Windows, macOS and
beta toolchain) runs in [`nightly.yml`](.github/workflows/nightly.yml).

### Engine and `mixyard` CLI

```sh
cd engine/pipeweaver
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Pull requests also run [`linux-audio.yml`](.github/workflows/linux-audio.yml):
these checks plus the headless [audio suite](tests/linux-audio/README.md),
which needs a throwaway machine or container (it installs PipeWire and starts
a private session).

Independent policy and PCM oracles (see [tests/oracles](tests/oracles/README.md)):

```sh
cargo build --locked --manifest-path engine/pipeweaver/Cargo.toml -p mixyard-cli
python3 -B tests/oracles/policy_check.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/policy_selfcheck.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/selfcheck.py
```

## Pull requests

- Branch from `main` and open the pull request against `main`.
- Keep each pull request to one coherent change. Split unrelated fixes,
  refactors and features into separate pull requests (stacked if dependent).
- Describe **what changed, why, and how you verified it**: the commands you ran
  and their result. State what you could not verify, for example "not tested on
  macOS" or "no physical audio device". A passing build or hosted check is not
  evidence that audio reaches a device; do not claim it is.
- Add or update tests for behavior changes, and update the relevant document in
  [`docs/`](docs) when you change a documented contract.
- Add a line to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) for
  user-visible changes.
- CI must pass. Checks run on GitHub-hosted runners; workflows for first-time
  contributors may need a maintainer's approval before they start.
- Every pull request gets an independent review of its final commit before it is
  merged. Pushing new commits after review means the new head is reviewed again.

AI-assisted contributions are welcome. You remain responsible for the change:
review it, run the checks yourself and disclose substantial AI authorship in
the pull request description.

## License

By contributing, you agree that your contributions are licensed under the
[MIT License](LICENSE).
