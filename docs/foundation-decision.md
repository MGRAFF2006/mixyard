# Foundation decision: build Linux on a Pipeweaver fork (2026-12-11)

**Decision (Mathis, 2026-12-11):**
- Mixyard's Linux audio engine is a fork of
  [Pipeweaver](https://github.com/pipeweaver/pipeweaver) (MIT), imported with
  its full history under [`engine/pipeweaver/`](../engine/README.md).
- The fork is maintained independently. We never contribute to Pipeweaver or to
  FrostyCoolSlug/pipewire-rs and never contact either project. Their AI policy
  does not accept AI-written contributions.
- Mixyard's own `pw_filter` worker is retired and archived.
- Code off the live-audio path is archived and removed (#148).
- Windows and macOS come after Linux, on the same fork.

## Why the pw_filter worker was retired

The worker passed all 12 cases of its headless suite. Several items from the
Linux 0.1 acceptance list were still open, though:

- two sources into two mixes into two virtual microphones, end to end;
- a live gain change through the CLI and HTTP;
- source loss;
- a soak test.

Each of those needed new runtime, protocol and UI work. Pipeweaver already does
most of that on the same PipeWire versions.

The old work is kept under tags; nothing was deleted from history:

| Tag (`archive/pre-pipeweaver-2026-12-11/…`) | Commit | What |
| --- | --- | --- |
| `main` | `f3bf921` | main before the prune, including the old [Linux preview contract](https://github.com/MGRAFF2006/mixyard/blob/archive/pre-pipeweaver-2026-12-11/main/docs/linux-preview.md) |
| `linux-worker` | `a7b12b0` | the `pw_filter` worker |
| `linux-runtime-core` | `adeff75` | runtime side of the worker |
| `linux-acceptance-cases` | `f6ecd98` | its acceptance cases |
| `pr-<number>-<topic>` | | one tag per archived pull request branch |

## Why Pipeweaver

Pipeweaver already has virtual sources and targets, per-mix routing, a web UI,
a CLI and a control API. Upstream `b9c1559`, measured in isolated headless
PipeWire sessions:

| Property | Result | Conditions |
| --- | --- | --- |
| Gain | within 1.2 × 10⁻⁷ (relative) of `(v/100)^3.8`; bit-exact at 100, within 2 ULP at 80 | PipeWire 1.0.5 and 1.4.2 |
| Mix-minus | excluded source at 2 × 10⁻¹⁰ (−181 dB) | 1.0.5 and 1.4.2 |
| Live volume change | median 21 ms, 10–32 ms, one 42 ms outlier | 1.0.5 |
| Live volume change | 21–32 ms | 1.4.2 |
| Teardown after SIGTERM | graph back to its start in 0.3–1.3 s | 1.0.5 and 1.4.2 |
| Cost | 1–2 % of one CPU core, 22–24 MB resident | 1.0.5 and 1.4.2 |
| Cold release build | 153 s | Boat sandbox |
| Not measured | long-run stability (soak), source loss, real hardware, latency under load | |

## Alternatives rejected

| Alternative | Reason |
| --- | --- |
| Keep our own `pw_filter` worker | It still needed the runtime, protocol, live-control and UI work that Pipeweaver already has. |
| Fork into a new repository | Would split issues, review history and CI between two repositories. |
| Import a source snapshot without history | Loses authorship and makes later upstream fixes harder to bring in. |
| Contribute to upstream instead of forking | Pipeweaver's AI policy does not accept AI-written contributions. |

## Risks we accept, and how we contain them

- **The audio callback is not real-time safe.** It allocates, takes a write
  lock, and the meter uses `blocking_send`. This is fixed in a later PR on the
  fork; until then, the soak test on the roadmap stays open.
- **The control API has no authentication.** This fork binds it to loopback
  only, with no option to change that, and rejects foreign `Host` values,
  cross-origin writes and cross-origin WebSocket upgrades. Any other local user
  can still reach it, and so can any local process. An access token is on the
  roadmap.
- **The Vite dev server cannot control the daemon.** Its origin differs from the
  daemon's, so the origin check rejects it. Develop against the UI that the
  daemon serves.
- **Upstream has no consent, arming or foreign-link policing.** This fork starts
  with no real devices, forgets attachments to real devices when the daemon
  restarts, never writes the default sink or source, and does not move
  application streams (users pick a Mixyard device in their system's sound
  settings). Consent, arming and foreign-link
  policing follow in separate PRs.
- **WirePlumber can use a Mixyard sink as the default** while no other sink
  exists (accepted for 0.1). Mixyard never writes or configures a default, its
  nodes have the lowest priority, and a real sink takes over again when it
  appears; suite case 7 checks both.
- **Only two mixes (A/B), and gain is an integer 0–100.** There is no boost or
  smoothing. Further mixes and finer gain are separate roadmap items.
- **Upstream has no tests.** The fork carries its own unit tests and the
  [headless audio suite](../tests/linux-audio/README.md), which runs on every
  pull request on PipeWire 1.0 and 1.4.
- **The PipeWire bindings are a fork.** The engine depends on
  FrostyCoolSlug/pipewire-rs, pinned to one commit. A change to that pin is a
  separate, reviewed PR.
- **Upstream depends on one person.** 675 of its 685 commits are by one author.
  We take upstream fixes by cherry-picking them; we do not depend on upstream
  releases.
- **Licences.** Pipeweaver, the GoXLR Utility code it reuses, and the
  pipewire-rs fork are MIT. The LV2 host and the Qt app are not built.
  [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) lists what we ship. A
  full dependency inventory is needed before the first binary release.
