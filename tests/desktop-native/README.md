# Desktop native harness

Builds and drives the release Tauri shell on Linux against a real `mixyard-runtime`
and `mixyard-web` in an owned Xvfb display with disposable storage. The nightly
workflow (`.github/workflows/nightly.yml`, job `desktop-native`) runs it.

```sh
python3 -B tests/desktop-native/test_window_evidence.py
python3 -B tests/desktop-native/test_process_exit.py
python3 -B tests/desktop-native/test_native_input.py
bash tests/desktop-native/run-linux.sh DESKTOP_BINARY RUNTIME_BINARY CLI_BINARY WEB_BINARY OUTPUT_DIRECTORY
```

`WEB_BINARY` must be the production `mixyard-web` serving the current
`apps/desktop/dist` assets. `evidence.py --guard` refuses to run with less than
10 GiB free. `packages.py` checks that every declared installer format was built.
`Dockerfile` describes the SDK container for running the same checks locally.
Nothing here exercises audio.
