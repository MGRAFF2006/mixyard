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

## Mix matrix: one engine filter for all mixes (2026-12-11)

**Decision (Mathis, 2026-12-11):**

- **A-hybrid.** Mixyard's Rust engine renders every mix in one `pw_filter`
  node inside the daemon. Pipeweaver keeps the source and target nodes,
  per-source effects, meters, physical devices and application routing.
  Links are fixed wiring: the end of each source chain goes to a matrix input,
  and each mix output goes to the start of every target chain that plays it.
  This replaces the A/B volume filters, the routing links and mute-by-unlink.
- **Headroom.** A send ranges from −90 dB (off) to +12 dB. A mix that peaks
  above full scale shows a warning; there is no limiter.
- **Migration.** A/B profiles convert once to the matrix, and the original is
  kept as `<profile>.ab-backup`. Each target gets one mix; targets with the
  same bank, routes and mute coverage share one. A volume `v` becomes
  `76 · log10(v / 100)` dB, the same level as the old `(v/100)^3.8` curve;
  `v = 0` becomes a muted send at −90 dB, and 1–6 %, below −90 dB on that
  curve, become −90 dB, which the matrix treats as silent. Linked A/B volumes
  are dropped.
- **Graph rate.** The matrix follows the graph rate and recompiles when it
  changes.
- **Failure domain.** The render path never panics. A source that delivers
  NaN or infinity is dropped from the mixes; the other sources are unaffected.
- **Capacity.** A profile with more than 64 sources or more than 32 distinct
  mixes after migration is refused, not merged; adding a 65th source or a
  33rd mix's target is refused before anything changes.

**Evidence.** A throwaway spike (tag `spike/n-mix-matrix-2026-12-11`)
compared option A (the engine in one `pw_filter`) with option B (one gain
filter per send, summed by PipeWire's input mixing). Both ran headless on
PipeWire 1.0.5 in a Boat VM, measured by an independent numpy oracle.
"Busy" is the CPU time spent in the filters per graph cycle at quantum 1024
(21.3 ms at 48 kHz). A's figures are from runs after the render-cost fix in
#150; one earlier A run, before the fix, also failed its level check.

| Case | A: one filter | B: filter per send |
| --- | --- | --- |
| Graph for 8 sources × 6 mixes | 16 nodes, 40 links | 57 nodes, 170 links |
| Graph for 16 × 8 | 20 nodes, 64 links | 139 nodes, 474 links |
| Busy per cycle, 8 × 6 | 88–112 µs | 88–164 µs |
| Busy per cycle, 16 × 8 | 163–267 µs | 227–478 µs |
| Runs with every level correct (≤ 3 × 10⁻⁶ dB), quantum 1024 | 8 × 6: 5 of 5; 16 × 8: 4 of 4 | 8 × 6: 3 of 5; 16 × 8: 1 of 5 |
| Click on a mute (2nd difference / sine bound) | 1.0–1.03 with a 10 ms ramp; 50.5 without | 1.03 with a ramp; 53.9 when unlinked |
| Added latency | 0 frames | 0 frames |
| Allocations in the audio callback | 0 | 0 |
| A source and a mix added live | no zero run in running mixes; others within 0.05 dB | not tested |
| 44.1 kHz | sends within 2 × 10⁻⁶ dB, absent sends at −153.6 dB | not tested |

B needs a filter and a link per send, so a change of routing becomes graph
surgery, and the graph grows with sources × mixes. A keeps the graph fixed;
sends, mutes and new mixes are data, ramped inside the engine.

**Limits of the evidence.**

- One virtual machine with measurable CPU steal; no real hardware.
- PipeWire 1.0.5 only. The audio suite runs the product on 1.0 and 1.4.
- At quantum 128 and 256 both options failed their level checks in the VM.
  The spike cannot separate VM scheduling from the options. Low quantum is
  not qualified.
- A source that disappeared was tested by killing its stream, not by removing
  ports from the filter. The product never adds or removes a port while the
  filter runs: it creates all 64 source and 32 mix port pairs before the
  filter starts, because PipeWire (1.0.5 and 1.4) appends a port added to a
  running filter to the list its data thread walks, without locking. It
  unlinks a lost source and keeps its port for reuse.

**Found while building it.** In PipeWire 1.0.5, `pw_filter` hands an input
buffer back to the port's mixer only if the process callback took it that
cycle. If a linked input port is skipped for a few cycles, the mixer runs out
of buffers, and the port stays silent until the graph renegotiates, even
though PipeWire reports the link as active. The first product build hit this
for sources linked before the callback rendered them: in about one harness
run in three, one source was silent in every mix. The matrix now reads every
input port once per cycle, on silent cycles too. It also links a port
only after the callback renders the matrix as the profile has it (sources,
mixes and sends); if that does not happen within the daemon's
timeout, the change fails and is undone rather than link a port the callback
may skip. A freed source or mix slot is reused only after the callback has
rendered without it, so a new source or mix never inherits another's sends.

**Ramps across graph changes.** A new source, mix or send compiles a new
engine core. The new core starts each send where the old one was and ramps
to its level over 10 ms, so a fade that was running continues and a new send
fades in. A removed send stays in the engine at zero gain while its source
and mix exist, so removing it fades like a mute. A fade that is running when
a new core arrives keeps its timing: it still ends 10 ms after it began. Only
a send whose source or mix goes away stops at once. Switching the mix a
target plays relinks the target, so it cuts over without a fade; so does
adding the first effect to a source or target.

**Latency on PipeWire 1.4.** The matrix adds no latency on 1.0 or 1.4: what
enters it and what leaves the target are the same sample in the same cycle.
On PipeWire 1.4.2, the hop from a client stream into a virtual source node
adds one quantum (2048 frames in CI); on 1.0.5 it does not. That hop is
before the matrix, so the latency case measures from the source node.

**Output buffers.** `pw_filter` moves a queued output buffer to the port
only once the consumer has taken the previous one, and only one per cycle
(`filter.c`, `impl_node_process`). A filter that queues a buffer while the
previous one is still unconsumed leaves it waiting behind that one, and the
port stays a quantum late for good. Since PipeWire 1.2 a port has at least
two buffers, so this can happen; the effect is one channel of a mix a quantum
behind the other. The matrix records each output port's io area and skips a
port whose last buffer is still unconsumed: that port loses the cycle's
quantum once instead of falling a quantum behind for good. The debug log
counts these skips ("held outputs"). This is a plausible cause of the one
capture on PipeWire 1.4 whose right channel stayed a quantum behind its left,
not a proven one: the guard never fired in the runs since. Pipeweaver's own
filters (the effects and pass-throughs of each chain) queued an output buffer
every cycle, so the same lag could arise there; since the real-time work of
2026-12-12 they share the matrix's port code and skip such a port too.

## Alternatives rejected

| Alternative | Reason |
| --- | --- |
| Keep our own `pw_filter` worker | It still needed the runtime, protocol, live-control and UI work that Pipeweaver already has. |
| Fork into a new repository | Would split issues, review history and CI between two repositories. |
| Import a source snapshot without history | Loses authorship and makes later upstream fixes harder to bring in. |
| Contribute to upstream instead of forking | Pipeweaver's AI policy does not accept AI-written contributions. |

## Risks we accept, and how we contain them

- **Pipeweaver's audio callbacks were not real-time safe.** The per-source
  filters allocated per cycle and took a write lock shared with parameter
  edits, and the meter used `blocking_send`. Fixed on 2026-12-12: no filter
  Mixyard creates allocates, locks, waits or sends on the data thread, and
  the audio suite audits that thread in a running daemon (case 17). On
  PipeWire 1.0 to 1.2 the thread also ran at normal priority, because the
  engine loaded PipeWire's default client configuration instead of the
  real-time one; fixed on 2026-12-25. What remains: the thread has normal
  priority where the user has neither RTKit nor an `rtprio` limit, and the
  LV2 host, still off, would run third-party plugin code there.
- **The control API answers only the user who runs the daemon.** This fork
  binds it to loopback only, with no option to change that, rejects foreign
  `Host` values, cross-origin writes and cross-origin WebSocket upgrades, and
  looks up in the kernel's connection table which user owns the other end of a
  connection. There is no token: every process of that user can still use the
  API, as it can read any token file of theirs.
- **The Vite dev server cannot control the daemon.** Its origin differs from the
  daemon's, so the origin check rejects it. Develop against the UI that the
  daemon serves.
- **Upstream has no consent, arming or foreign-link policing.** This fork starts
  with no real devices, forgets attachments to real devices when the daemon
  restarts, never writes the default sink or source, and does not move
  application streams (users pick a Mixyard device in their system's sound
  settings). It also captures an attached microphone only with consent, plays
  into an attached output only while it is armed (both per engine session),
  and removes foreign links that close a feedback loop (see the
  [roadmap](ROADMAP.md)).
- **WirePlumber can use a Mixyard sink as the default** while no other sink
  exists (accepted for 0.1). Mixyard never writes or configures a default, its
  nodes have the lowest priority, and a real sink takes over again when it
  appears. Suite case 11 checks the fallback and that a real sink wins back;
  the compiled-in gates and cases 1, 9 and 10 check that Mixyard writes no
  default (a protocol-level check is #154).
- **Microphone mute sync waits for the fade.** With "sync with device" on,
  the microphone hardware is muted once the engine has rendered the 10 ms
  fade to silence, as its callback reports it (cycles the engine skips, say
  at a graph rate change, do not count); if the callback does not confirm
  within 5 s, the device is muted anyway, since every source it feeds is
  silent in every mix. Mixyard unmutes only a microphone whose mute it owns:
  one it muted itself while the daemon runs. The record survives engine
  resets (for the same node id and name), not a daemon restart or a
  replug: after either, a microphone Mixyard had muted stays muted until it
  is unmuted from the desktop. Unmuting it from the desktop ends the claim. A mute set from the
  desktop stays through attaching the microphone to any strip, engine resets
  and its sources becoming audible. A live microphone newly attached to a
  silent synced source is muted at once. One no synced source uses any more
  keeps the mute it has. Every mute Mixyard sends (after the fade, or when an
  attach or detach leaves a microphone silent) is sent only if PipeWire still
  reports the microphone unmuted (or reported nothing since an unmute Mixyard
  sent less than 2 s earlier), so a desktop mute in the meantime stays the
  desktop's. PipeWire's reports carry no sender: for 2 s after a
  change Mixyard reads a report of its own last value as its echo, so a
  desktop change of that same value in that window, or one that crosses a
  Mixyard mute in flight, can still be taken for Mixyard's. A software
  microphone (a capture node without a PipeWire device) is never muted:
  PipeWire reports no desktop mute for it, so Mixyard could not tell its own
  mute from the desktop's. The matrix alone keeps it silent in the mixes.
  Ownership is per route: a microphone that switches inputs on the same
  node (a headset on a combo jack) keeps the new input's mute, and Mixyard
  does not mute a route until PipeWire has reported that route's mute.
- **Mix management in the UI is minimal.** The first matrix UI shows sends and
  lets each target choose its mix. Creating, renaming and deleting mixes from
  the UI, and sends on faders, follow in a separate PR; the CLI and the API
  already have them.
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
