# Independent oracles

Python 3.10+ standard library only. None of these import Mixyard code or open devices.

```sh
cargo build --locked --manifest-path engine/pipeweaver/Cargo.toml -p mixyard-cli
python3 -B tests/oracles/policy_check.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/policy_selfcheck.py engine/pipeweaver/target/debug/mixyard
python3 -B tests/oracles/selfcheck.py
```

- `policy_check.py` runs black-box schema-2 policy cases against an already built
  CLI using `examples/` and temporary mutations, with independently written
  expected routes, gains, mutes and media-control plans. Exit 0 pass, 1 contract
  failure, 2 blocked (missing binary or fixtures).
- `policy_selfcheck.py` corrupts real CLI replies through wrappers to prove that
  `policy_check.py` catches wrong routes, empty outputs and wrong actions.
- `qualify.py` generates test tones and analyzes captured WAV files against
  independent per-output expectations (`dynamic-audio.json` is the example set):
  `tones`, `reference`, `analyze`, `analyze-set` and `compare` subcommands; see `--help`.
- `selfcheck.py` checks the analyzer itself on synthetic and deliberately damaged
  PCM. It does not exercise Mixyard.
