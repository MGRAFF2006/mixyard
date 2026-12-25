# Third-party notices

<!-- license-inventory: complete -->

Mixyard is MIT-licensed (see [LICENSE](LICENSE)). It includes or depends on
the following third-party work, whose notices must travel with copies of
Mixyard. This file covers upstream code, images and system libraries;
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) lists every Rust crate and
npm package in the binaries with its license text. Both files ship in the
release archive.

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
- `web/public/wheel.png` (from `daemon/web-content/`; see also below);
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
that does not say which files it covers. The image listed above reached
GoXLR Utility with its web UI and its origin is not confirmed, so that grant
is reproduced here as well:

```text
Copyright 2022 Music Tribe Brands CA Ltd.

This code and documentation contain information and intellectual property that is owned by MUSIC TRIBE. Permission is hereby granted to any person obtaining a copy of this software and associated documentation files to use the information without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and to permit persons to whom the software and documentation is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

### The GoXLR UI's colour wheel

`web/public/wheel.png` is also byte-identical (Git blob
`c8f82870f525ad4df91c1f3c972daf30f1b2ea23`) to the image that the GoXLR UI
([GoXLR-on-Linux/goxlr-ui](https://github.com/GoXLR-on-Linux/goxlr-ui))
added in commit `1e276bbb15fd7e69d62d10c4fd6ab3d2acfe8fb0` (2022-10-02,
"Replaced the OS Colour Selector with a Colour Wheel"), under that project's
license at that commit:

```text
MIT License

Copyright (c) 2022 Craig McLure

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

## Files the daemon ships

`mixyard-daemon` embeds its web UI (`engine/pipeweaver/web`, built by Vite)
and a tray icon. Every file in `web/public/`, every other file under `web/`
apart from source code and the project's own files (configuration,
`index.html`, README), and every file the Rust code includes with
`include_bytes!` (or `include_str!`, apart from code and configuration) is
listed here with its origin and license. `scripts/license-inventory.sh --check`
fails on one that is not, on a symlink under `web/` (Vite would follow it), and
on an `include_dir!` other than the UI's build output. The check reads source
text: it catches ordinary assets and includes, not code written to evade it.
The release build also checks the files the compiler says it embedded.

| File (in `engine/pipeweaver/`) | Origin | License |
| --- | --- | --- |
| `web/public/favicon.ico` | Mixyard's own (replaced Pipeweaver's) | MIT ([LICENSE](LICENSE)) |
| `web/public/wheel.png` | GoXLR UI (2022), via GoXLR Utility; byte-identical (above) | The GoXLR UI's and GoXLR Utility's MIT licenses and the Music Tribe grant (above) |
| `daemon/resources/icons/mixyard-large.png` | Mixyard's own (tray icon) | MIT ([LICENSE](LICENSE)) |
| `vendor/nnnoiseless/src/weights.rnn` | RNNoise model weights, from nnnoiseless 0.5.2 (unmodified) | BSD-3-Clause (nnnoiseless's `COPYING`, in THIRD_PARTY_LICENSES.md) |

The UI ships no font files; its CSS names fonts that the browser takes from
the system. Its icons are Font Awesome Free's, compiled into the UI's
JavaScript (next section).

## Rust crates and npm packages

[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) is generated by
`scripts/license-inventory.sh` with cargo-about from
`engine/pipeweaver/Cargo.lock` and `engine/pipeweaver/web/package-lock.json`.
It lists every Rust crate in the engine's dependency graph for x86_64 Linux
(the root crate `mixyard` is part of that graph, so its dependencies are
included) and every production npm package of the web UI, each with its
license texts. Where cargo-about can only print a generic license text, it adds
the crate's own copyright notice: from the crate's files, its source files, or a
notice reviewed from its upstream repository
(`scripts/licenses/crate-copyrights.json`). CI checks that it matches the
lockfiles; a crate or package under a license that has not been reviewed or
cannot be identified, or a crate without a copyright notice, fails the check.
It also reproduces the copyright lines in each crate's source files, and
verbatim every source comment that grants a license of its own, where some
crates carry code taken from elsewhere (`is-wsl` from `sys-info`, the Brotli
crates from Google's Brotli, `futures-channel`'s queue under Dmitry Vyukov's
BSD license). Licenses that need a note:

- **Font Awesome Free** (`@fortawesome/free-solid-svg-icons`,
  `@fortawesome/fontawesome-svg-core`, `@fortawesome/vue-fontawesome`):
  Icons: Font Awesome Free by Fonticons, Inc. (<https://fontawesome.com>),
  licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/);
  the code is MIT-licensed. The UI uses the icons unmodified. The packages'
  `LICENSE.txt`, with the MIT text and the CC BY 4.0 link, is in
  THIRD_PARTY_LICENSES.md.
- **option-ext 0.2.0** (MPL-2.0), used through `directories`: shipped
  unmodified, compiled into `mixyard-daemon`. Its source code is available at
  <https://github.com/soc/option-ext>, <https://crates.io/crates/option-ext/0.2.0>
  and as the exact published package at
  <https://static.crates.io/crates/option-ext/option-ext-0.2.0.crate>; the MPL-2.0 text is in
  THIRD_PARTY_LICENSES.md. `scripts/license-inventory.sh` fails if another
  MPL-2.0 crate or another option-ext version or source appears, until this
  notice is reviewed. Mixyard's license does not limit or alter
  anyone's rights under the MPL-2.0 to option-ext's source code.
- **ksni** (Unlicense): a public-domain dedication. **doctest-file**
  (0BSD): a permissive license without conditions.
- **nnnoiseless 0.5.2** (BSD-3-Clause), with the RNNoise model weights under
  the same license, is **modified**: a patched copy is vendored in
  `engine/pipeweaver/vendor/nnnoiseless`, with its `COPYING` and `AUTHORS`,
  and `MIXYARD.md` there describes the changes. cargo-about skips it (it is not
  published), so `scripts/licenses/crate-notices.mjs` lists it, and every
  other vendored crate, in THIRD_PARTY_LICENSES.md under "Vendored crates,
  modified by Mixyard", with its license files.

## Rust standard library (compiled in)

The Rust standard library is compiled into all three binaries. Its copyright
notices, with those of the crates it includes, are in
`rust-std-licenses/COPYRIGHT-library.html` and the license texts in
`rust-std-licenses/licenses/` in the release archive, copied from the Rust
toolchain that built it (the version CI pins in `.github/workflows/release.yml`).

## PipeWire SPA headers (compiled in)

`libspa-sys` (from the pipewire-rs fork in `Cargo.lock`) compiles the
`static inline` functions of PipeWire's SPA headers (`spa-0.2`, from the
build machine's `libspa-0.2-dev`) into `mixyard-daemon`. Those headers are
MIT-licensed:

```text
Copyright © 2018-2023 Wim Taymans, Red Hat, Inc., Collabora Ltd.,
Asymptotic Inc. and the PipeWire authors (as stated in each header file)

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
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

## System libraries (linked, not shipped)

The binaries are dynamically linked against these libraries of the user's
distribution. The release archive does not contain them; the release smoke
test fails if a binary needs any other library.

| Library | Project | License | Used by |
| --- | --- | --- | --- |
| `libpipewire-0.3.so.0` | PipeWire | MIT | `mixyard-daemon` |
| `libc.so.6`, `libm.so.6`, `ld-linux-x86-64.so.2` | GNU C Library | LGPL-2.1-or-later | all three binaries |
| `libgcc_s.so.1` | GCC runtime library | GPL-3.0-or-later with the GCC Runtime Library Exception | all three binaries |

The linker also adds small start-up objects of glibc and GCC (such as
`crt1.o`, `crti.o`, `crtbeginS.o` and `libc_nonshared.a`) statically to
every binary. Their licenses' linking exceptions (glibc's for these files,
the GCC Runtime Library Exception) put no conditions on the binaries for
that.

## Not built

- The LV2 plugin host (`lilv-sys`, `lv2_raw`; the daemon's `lv2` feature)
  is off and not in the binaries. LV2 plugins that a user loads carry their
  own licenses.
- Upstream's Qt WebEngine desktop wrapper (`engine/pipeweaver/app`) is not a
  workspace member and is not built.
