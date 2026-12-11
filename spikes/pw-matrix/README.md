# N-mix matrix in PipeWire: design spike (2026-12-11)

Throwaway measurement code for the "matrix in one pw_filter (A) vs one gain
filter per send with PipeWire fan-in (B)" decision. Not product code.

- `src/main.rs`: one binary, three modes, built against the exact pipewire-rs
  fork Pipeweaver `b9c1559` locks (`FrostyCoolSlug/pipewire-rs@4d2195f`).
  - `gen`: stereo test tones (or noise) on `src{k}_FL/FR` output ports.
  - `matrix` (A): Mixyard's `audio::Processor` inside one `pw_filter` with
    `in{k}_*` and `mix{m}_*` ports. Control runs on the PipeWire main loop; a
    compiled `Core` (processor, port handles, dense send table) is handed to the
    RT callback through an `rtrb` SPSC ring and the old one returned through a
    second ring, so allocation and freeing stay off the RT thread. Gain commands
    use a third ring. stdin: `g S M GAIN RAMP_FRAMES`, `addsrc K M GAIN`,
    `addmix M GAIN` (the last two add ports live and swap a new Core).
  - `sends` (B): one 2-in/2-out gain filter per send (`mxsend_S_M`), optional
    linear ramp; summing is left to PipeWire's input-port mixing.
  - A counting global allocator reports allocations made inside RT callbacks.
- `run.sh`: scenarios in an isolated PipeWire session (`harness/` is the PR #144
  harness): `perf`, `click`, `lag`, `vanish`, `rate`, `grow`.
- `analyze.py`: independent numpy oracle (per-tone projection, second
  difference click metric, cross-correlation lag, windowed tone tracking).
- `batch.sh`, `batch2.sh`: the runs reported in the design note.

Run inside a disposable sandbox or container only (`run.sh` refuses the host
session unless `MIXYARD_HARNESS_ALLOW_HOST=1`).
