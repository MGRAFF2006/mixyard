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

We built upstream `b9c1559` and ran it in isolated headless PipeWire sessions on
PipeWire 1.0.5 (Ubuntu 24.04) and 1.4.2 (Debian 13):

- **Gain is exact.** Measured gains are within 1.2 × 10⁻⁷ (relative) of the
  documented curve (v/100)^3.8. At 100 the output is bit-exact; at 80 it is
  within 2 ULP.
- **Mix-minus works.** A source excluded from a mix measures 2 × 10⁻¹⁰ there
  (−181 dB), which is numerical noise.
- **Live control is fast.** A volume change reaches the audio in about 21 ms
  (median) on 1.0.5, with a range of 10–32 ms and one 42 ms outlier. On 1.4.2
  it takes 21–32 ms.
- **Teardown is clean.** After SIGTERM, the graph is back to its starting state
  within 0.3–1.3 s.
- **Cost is small.** 1–2 % of one CPU core and 22–24 MB resident memory. A cold
  release build takes 153 s.
- **It covers what we were still missing.** Pipeweaver already has virtual
  sources and targets, per-mix routing, a web UI, a CLI and a control API.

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
  with no real devices, forgets attachments to real devices and application
  assignments when the daemon restarts, never changes the default sink or
  source, and moves no application until the user assigns it in the running
  session. Consent, arming and foreign-link
  policing follow in separate PRs.
- **WirePlumber can still pick a Mixyard node as the default** when no other
  sink or source exists. Mixyard nodes have the lowest priority, so any
  other device wins.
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
- **Licences.** Pipeweaver and the pipewire-rs fork are MIT. The LV2 host and
  the Qt app are not built.
  [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) lists what we ship. A
  full dependency inventory is needed before the first binary release.
