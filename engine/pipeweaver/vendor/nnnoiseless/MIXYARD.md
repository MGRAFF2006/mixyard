# nnnoiseless 0.5.2, patched for real-time use

Mixyard's RNNoise filter (`daemon/.../pwv/rnnoise.rs`) runs
`DenoiseState::process_frame` inside the PipeWire filter callback, on the
real-time data thread, where nothing may allocate or wait on a lock.

Upstream nnnoiseless 0.5.2 (the latest release, crates.io, BSD-3-Clause, see
`COPYING` and `AUTHORS`) computes its FFTs with easyfft, which plans each
transform and allocates its scratch buffers lazily in thread-locals. The first
frame on every new thread therefore allocated (about 56 calls on PipeWire 1.0),
and each data thread freed them again when it exited. The suite's real-time
audit (`tests/linux-audio/rt-audit.c`) found this.

This copy is upstream's library with one functional change, in
`src/features.rs`: `DenoiseFeatures` owns its realfft plans and every buffer
they use, created in `DenoiseFeatures::new` (off the audio thread), and `new`
also builds the shared window and DCT tables. The arithmetic is unchanged.

Removed, since Mixyard does not use them: the `nnnoiseless` and `train`
binaries, the C API, the dasp `DenoiseSignal` adapter, the benches, examples
and tests (their test data is not in the crates.io package), and the
`static_assertions` test, now a compile-time check in `src/denoise.rs`.

Drop this copy (and the `[patch.crates-io]` entry in `../../Cargo.toml`) if
a later upstream release allocates nothing per frame.
