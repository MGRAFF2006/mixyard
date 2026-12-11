# Desktop profiles boundary check

A standalone Cargo workspace that compiles `apps/desktop/src-tauri/src/profiles.rs`
without Tauri or platform SDKs and tests it against the core profile store.

```sh
cargo test --locked --manifest-path tests/desktop-profiles/Cargo.toml
```
