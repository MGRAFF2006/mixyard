# Contributing to Mixyard

Thanks for your interest. Mixyard is an early-stage project: the routing
policy, offline DSP, local web console and runtime plumbing exist, but **live
native audio routing does not work yet**. See the [README](README.md) for what
works today and the [roadmap](docs/ROADMAP.md) for what comes next.

## Ways to help

- **Bug reports** for anything that already exists (CLI, web console, offline
  DSP, runtime IPC). Use the bug report template and include the exact command,
  the output and your OS.
- **Native audio testing** on real Linux, Windows or macOS hardware once the
  native path lands. Hosted CI cannot prove that audio actually reaches a device.
- **Code and documentation** via pull requests. For anything larger than a
  focused fix, open an issue first so the approach can be agreed before you
  invest time.

Please follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security
issues privately as described in [SECURITY.md](SECURITY.md), not in public
issues.

## Development setup

Prerequisites:

- Current Rust stable with `rustfmt` and `clippy` (releases build with 1.99.0)
- Node.js 24 and pnpm 11 for the web console (`apps/web`) and desktop
  prototype (`apps/desktop`)
- Python 3.10+ for the independent verification scripts

Nothing below opens audio devices or changes system routing, defaults or
services. All commands run from the repository root.

### Rust core and CLI

```sh
cargo fmt --all --check
cargo build --locked --bins
cargo test --locked --lib --bins
cargo clippy --locked --all-targets -- -D warnings
```

The full integration suite (`cargo test --locked`) is large; on a busy or small
machine limit parallelism with `-j 2`, or run single targets such as
`cargo test --locked --test web_service --test profiles_cli`. Pull requests run
[`ci.yml`](.github/workflows/ci.yml); the fuller matrix (Windows, macOS, beta
toolchain, browser and desktop shell tests) runs in
[`nightly.yml`](.github/workflows/nightly.yml).

Independent policy and PCM oracles (see [tests/oracles](tests/oracles/README.md)):

```sh
cargo build --locked --manifest-path engine/pipeweaver/Cargo.toml -p mixyard-cli
python3 -B tests/oracles/policy_check.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/policy_selfcheck.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/selfcheck.py
```

### Web console

```sh
pnpm --dir apps/web install --frozen-lockfile
pnpm --dir apps/web check   # type check + unit tests
pnpm --dir apps/web build   # production bundle in apps/web/dist
./scripts/run-web.sh        # build and serve on loopback; prints the URL
# Optional: --port PORT, --store DIRECTORY, --instance NAME select local state
```

Browser flows use Playwright (`pnpm --dir apps/web test:e2e`); install its
browser first with `pnpm --dir apps/web exec playwright install chromium`
(add `--with-deps` on a fresh Linux machine to install system libraries).
See [apps/web/README.md](apps/web/README.md).

### Desktop prototype

```sh
cd apps/desktop
pnpm install --frozen-lockfile
pnpm check
pnpm build
```

The native Tauri shell needs the platform prerequisites listed in
[apps/desktop/README.md](apps/desktop/README.md).

### Platform adapters

The [Linux adapter](adapters/linux/README.md) documents its own portable checks
and prerequisites.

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
