# Desktop inspection boundary check

A standalone Cargo workspace that compiles `apps/desktop/src-tauri/src/inspection.rs`
without Tauri or platform SDKs and tests it against the core inspector.

```sh
cargo test --locked --manifest-path tests/desktop-inspection/Cargo.toml
```
