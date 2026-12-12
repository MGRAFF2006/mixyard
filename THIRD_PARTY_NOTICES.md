# Third-party notices

Mixyard is MIT-licensed (see [LICENSE](LICENSE)). It includes or depends on
the following third-party work, whose notices must travel with copies of
Mixyard.

## Pipeweaver

`engine/pipeweaver/` is an independently maintained fork of
[Pipeweaver](https://github.com/pipeweaver/pipeweaver), imported at
`b9c1559f43918dac0ca4098686ca3c18535f2f6b` and modified by the Mixyard
contributors. Pipeweaver does not endorse or support Mixyard. Its license
([engine/pipeweaver/LICENSE](engine/pipeweaver/LICENSE)):

```text
Copyright 2025 Craig McLure

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the “Software”), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED “AS IS”, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

The imported [engine/pipeweaver/AI_POLICY.md](engine/pipeweaver/AI_POLICY.md)
is Pipeweaver's contribution policy, licensed CC BY 4.0 by its authors (The
Pipeweaver Team, The GoXLR Utility Team, The FlorisBoard Contributors and
Gusted, as listed in the file). It is kept unmodified as upstream history; it
governs contributions to Pipeweaver, not to Mixyard.

## GoXLR Utility (in the Pipeweaver import)

Pipeweaver reuses code and assets from
[GoXLR Utility](https://github.com/GoXLR-on-Linux/goxlr-utility), whose
copyright holders differ from Pipeweaver's. Files in `engine/pipeweaver/` that
are byte-identical to GoXLR Utility at
`ea751d99e413e5e4d838a568bb4562c657b8f1ab`:

- `ipc/src/clients/ipc/asynchronous/ipc_socket.rs`,
  `ipc/src/clients/ipc/tokio/ipc_socket.rs` and
  `ipc/src/clients/ipc/asynchronous/mod.rs` (from `ipc/src/clients/ipc/`);
- `web/public/wheel.png` and the four `web/public/images/submix/`
  `linked-*`/`unlinked-*` images (from `daemon/web-content/`);
- `.github/FUNDING.yml`.

Other parts of the engine may derive from GoXLR Utility without being
identical. GoXLR Utility does not endorse or support Mixyard. Its license:

```text
MIT License

Copyright (c) 2022 - 2024 Craig McLure, Nathan Adams

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

GoXLR Utility also carries a licence grant from Music Tribe
([`LICENSE-3RD-PARTY`](https://github.com/GoXLR-on-Linux/goxlr-utility/blob/ea751d99e413e5e4d838a568bb4562c657b8f1ab/LICENSE-3RD-PARTY))
that does not say which files it covers. The images listed above reached
GoXLR Utility with its web UI and their origin is not confirmed, so that grant
is reproduced here as well:

```text
Copyright 2022 Music Tribe Brands CA Ltd.

This code and documentation contain information and intellectual property that is owned by MUSIC TRIBE. Permission is hereby granted to any person obtaining a copy of this software and associated documentation files to use the information without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and to permit persons to whom the software and documentation is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## pipewire-rs (FrostyCoolSlug fork)

The engine's PipeWire bindings (`pipewire`, `pipewire-sys`, `libspa`,
`libspa-sys`) come from
[FrostyCoolSlug/pipewire-rs](https://github.com/FrostyCoolSlug/pipewire-rs) at
`4d2195fb6677cf0f106b0f32fd1284c27d2c6a4c`, a fork of pipewire-rs that adds a
`pw_filter` wrapper. Its license:

```text
Copyright The pipewire-rs Contributors.

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice (including the next
paragraph) shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

## Other dependencies

A targeted review of the engine's dependencies found permissive licenses so
far. A complete inventory of the exact Rust, JavaScript, native and asset
inputs, with their notices, is still required before Mixyard distributes
binaries or packages.

| Dependency | Used for | License |
| --- | --- | --- |
| actix-web, actix-ws, actix-cors | Control API and WebSockets | MIT or Apache-2.0 |
| rubato | Resampling in the noise filter | MIT or Apache-2.0 |
| nnnoiseless | RNNoise noise suppression; a patched copy of 0.5.2 is vendored in `engine/pipeweaver/vendor/nnnoiseless` with its `COPYING` and `AUTHORS` | BSD-3-Clause |
| Font Awesome Free (`@fortawesome/*`) | SVG icons in the web UI | Icons CC BY 4.0, code MIT |
| Vue, @shopify/draggable, focus-trap, click-outside-vue3, fast-json-patch | Web UI | MIT |
| lilv-sys / lv2_raw, Lilv | LV2 plugin host, **not built** (the `lv2` feature is off) | MIT / ISC |
| Qt WebEngine | Desktop wrapper in `engine/pipeweaver/app`, **not built** | LGPL/GPL/commercial; would need its own review |
| libpipewire | System library, linked dynamically | MIT |

LV2 plugins that a user loads carry their own licenses.
