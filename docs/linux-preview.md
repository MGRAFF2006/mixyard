# Linux preview 0.1: live audio on the user's PipeWire session

Status: accepted direction, in implementation. Decision recorded 2026-12-01
([#132](https://github.com/MGRAFF2006/mixyard/issues/132)). This file is the contract
between the workstreams; change it in the same PR as any code that changes a
boundary described here.

## Decision

Mixyard 0.1 routes live audio on Linux by attaching its engine to the
**user's own PipeWire session** as a standard `pw_filter`. This reverses the
earlier private-daemon-only stance. The private PipeWire 1.4.8 daemon with
generated signals (draft PRs #90, #115, #116) is parked as qualification
evidence; its companion process, real-time owner and stop/fence code may be
reused, its pinned-SDK scope is not required.

Evidence: spike branch `spike/linux-session-pwfilter` (e44f408), run
[46657991319](https://github.com/MGRAFF2006/mixyard/actions/runs/46657991319):
the canonical engine (`adapters/engine`, C ABI `mixyard_host.h`) inside a
session `pw_filter` on PipeWire 1.0.5, 1.4.2, 1.4.11 and 1.6.12 produced
bit-exact output in 32 cells, including a live host swap.

Why the session and not a private daemon: users need apps to play into
Mixyard and other apps to record from it. Both live on the session graph. A
private daemon would need a bridge back into the session anyway.

Windows and macOS report `backend: "unavailable"` with reason
`not-available-in-preview`. Nothing on those platforms changes in 0.1.

## Supported environment

- PipeWire ≥ 1.0.5 with WirePlumber (stock Ubuntu 24.04 or newer).
- The worker uses only synchronous DSP ports (`PW_FILTER_PORT_FLAG_MAP_BUFFERS`
  is fine; no `PW_FILTER_FLAG_ASYNC`/async ports), never requests a buffer
  count or size, and does not use `pw_stream`. Under those constraints the
  mapping bug [pipewire#4884](https://gitlab.freedesktop.org/pipewire/pipewire/-/issues/4884)
  (fixed in 1.4.8) does not apply. Any change that needs async ports, buffer
  parameters or `pw_stream` raises the floor to 1.4.8 and must update this file.
- A startup probe refuses to run on a libpipewire known to corrupt mappings
  for the worker's port configuration and reports `buggy-libpipewire`.
- Format inside the worker: Float32 planar DSP ports, the session's graph rate.
  The engine runs at the graph rate; 0.1 accepts 44.1 kHz and 48 kHz graphs.

## What 0.1 does

| Config element | Session object | Rule |
| --- | --- | --- |
| Source, selector `app` or `call-return` | A Mixyard **virtual sink** (`Audio/Sink`, null-audio-sink) per source | Users move apps into it with any mixer. Optional: the runtime may set WirePlumber `target.object` on matching app streams (W4). |
| Source, selector `mic` | Capture link from the bound real `Audio/Source` | Only with **fresh consent** (see below). |
| Output, target `virtual-input` | A Mixyard **virtual microphone** (`Audio/Source/Virtual`) per output | Other apps can record it. |
| Output, target `device` | Playback link to the bound real `Audio/Sink` | Only while **armed** (see below). |

All mixing, gain and mute happen in the engine. PipeWire carries audio
between the Mixyard endpoints, the worker's filter node, and consented or
armed real devices.

Owned objects carry `mixyard.owned = "true"` and `mixyard.instance = <runtime
instance>`, and `node.name = mixyard.<instance>.<kind>.<config id>` with a
human `node.description` ("Mixyard: Music", "Mixyard Mic: Call"). Mixyard
never writes default-node metadata, and its sinks must not be picked as the
default sink when any other sink exists. Mixyard never captures or links its
own nodes as a source (no feedback through Mixyard objects).

### Binding (W4)

Real devices are bound by stable identity, not raw object IDs:
`mic.deviceUid` and `device.deviceUid` match the node's `node.name` (the
inventory reports it as the device UID). The runtime resolves the UID to the
current `object.serial` from a fresh inventory and passes both to the worker.
The worker links only if the node with that serial still has that name and
the expected media class; otherwise it reports `binding-mismatch` and links
nothing. A serial is never reused by PipeWire, so a replugged device needs a
fresh resolve (and, for a mic, fresh consent).

### Consent and arming (W5)

Both are held in runtime memory only. They are never persisted, never
restored by profiles, undo or restart, and are cleared by `audio stop`.

- **Mic consent**: `mic-consent {sourceId, grant}`. A grant is bound to the
  resolved node serial. Without a current grant the source is treated as
  missing (silence) and no capture link exists. Revoking removes the link
  before the reply. `allowMicMonitor` in a config stays a separate policy
  requirement for routing a mic to a device output; it is not consent.
- **Output arming**: `arm-output {outputId, armed}`. Without arming no link
  to a real sink exists; the mix still runs. Disarming removes the link
  before the reply.
- **Apply review**: `audio-apply` carries `reviewedSensitivePaths`, the
  digest of the `sensitivePaths` list the client showed (from preview).
  The runtime recomputes it and rejects a mismatch with `review-required`.

### Status truth

| Field | Meaning |
| --- | --- |
| `backendAvailable` | The worker is running, connected to the session and passed the probe. |
| `backend` | `"pipewire-session"` or `"unavailable"`; `backendReason` says why. |
| `desiredRevision` | Config revision the runtime accepted for apply. |
| `appliedRevision` | Config revision the worker acknowledged as processed by the audio thread. |
| `audioApplied` | `appliedRevision == desiredRevision` and no endpoint is in error. |
| `endpoints[]` | Per source/output: `ready`, `missing`, `needs-consent`, `disarmed`, `binding-mismatch` or `error`. |

A failed or crashed worker makes `backendAvailable` false and
`appliedRevision` null immediately. The runtime restarts the worker at most
with backoff and comes back with nothing armed and no mic consent.

## Process model

```
mixyard / mixyard-web ──IPC (8 KiB frames)──▶ mixyard-runtime ──stdin/stdout NDJSON──▶ mixyard-pw-worker ──▶ session PipeWire
```

- `mixyard-runtime` (Rust) owns policy, the profile store read, consent,
  arming, binding and supervision. It never runs audio callbacks.
- `mixyard-pw-worker` (C, `adapters/linux/session-worker/`) links
  `libmixyard_host.a` and libpipewire. It owns the filter, the Mixyard nodes
  and links, and the engine host. It never reads the profile store or decides
  policy. It exits when stdin closes (and sets `PR_SET_PDEATHSIG`).
- Clients send small commands. The configuration itself never travels over
  IPC: `audio-apply` names the store revision, and the runtime reads the
  current draft from the profile store. Live gain and mute changes are draft
  writes followed by `audio-apply`; the runtime sends a live `control` to the
  worker when only gains and mutes changed, and a full `apply` otherwise.
  CLI and web therefore act on one desired state.

### Runtime IPC additions (W3)

Requests gain an optional `args` object. New commands:

| Command | Args | Result |
| --- | --- | --- |
| `audio-apply` | `storeRevision`, `reviewedSensitivePaths` | `{accepted: configRevision}`; applied state follows in status/events |
| `audio-stop` | — | after nodes and links are gone: `{stopped: true}` |
| `mic-consent` | `sourceId`, `grant` | consent state after links changed |
| `arm-output` | `outputId`, `armed` | arming state after links changed |
| `audio-levels` | — | bounded per-output peak/RMS since last call |

Errors: `backend-unavailable`, `stale-revision`, `review-required`,
`needs-consent`, `binding-mismatch`, `worker-failed`.

### Worker protocol v1 (W1 ⇄ W3)

Newline-delimited JSON, one object per line, at most 1 MiB, stdin/stdout.
stderr is free-form log. Unknown fields or ops fail closed with an error reply.

Runtime → worker:

- `{"op":"apply","id":N,"revision":R,"plan":PLAN}` builds a new engine host
  from `PLAN.host` (an `mx_host_create` request JSON built by the runtime),
  creates/removes Mixyard nodes and links to match `PLAN`, and swaps the host
  at a cycle boundary. Nodes whose `key` is unchanged survive, so connected
  apps stay connected.
- `{"op":"control","id":N,"revision":R,"sends":[{"source","mix","gain","mute"}],"outputs":[{"output","gain","mute"}],"mixes":[{"mix","gain","mute"}]}`
  changes gains and mutes on the running host without a rebuild (W2 ABI).
- `{"op":"levels","id":N}`
- `{"op":"stop","id":N}` removes every owned node and link, replies, exits 0.

`PLAN` = `{virtualSinks:[{key,description}], virtualMics:[{key,description}],
captures:[{key,nodeSerial,nodeName}], playbacks:[{key,nodeSerial,nodeName}],
host:{...}}`. `key` is `source:<id>` or `output:<id>`; the engine host's
source/output `observedId` equals the key.

Worker → runtime:

- `{"event":"ready","protocol":1,"libpipewire":V,"server":V,"rate":HZ,"quantum":Q}`
  once connected and probed, or `{"event":"fatal","code":C,"message":M}` then exit.
- `{"reply":N,"ok":true,"revision":R,"frame":F}` for `apply`/`control`
  only after the audio thread processed its first cycle with the change.
- `{"reply":N,"ok":false,"code":C,"message":M}`.
- `{"event":"endpoint","key":K,"state":S}`, `{"event":"xruns","count":C}`.

## Real-time rules (W1, W2)

- Missing input, an `EMPTY` chunk, or a chunk with bad offset/size is silence
  for that cycle. It never revokes the host or marks the source lost
  (finding R2: inputs have no buffer for 3–10 cycles during link setup).
- Chunk sizes are clamped to `maxsize - offset` and to the cycle's frames.
  Buffer size follows the session's `quantum-limit` (up to 8192 frames).
- Gain changes ramp linearly over a bounded number of frames (≤ 10 ms).
  Mute reaches exact 0.0 at the end of the ramp. Non-finite gains are rejected
  on the control thread.
- No allocation, locks or I/O on the audio thread. Host swap, gain updates and
  host destruction hand over through atomics; the old host is destroyed on
  the control thread after the audio thread released it.

## Workstreams

| # | Workstream | Depends on |
| --- | --- | --- |
| W1 | Session audio worker | — |
| W2 | Engine live control and silence-on-missing | — |
| W3 | Runtime apply/stop/levels, supervision, status | W1 protocol (this file) |
| W4 | Binding and inventory | W1 |
| W5 | Consent and arming | W3 |
| W6 | Web and CLI live controls; remove fail-closed guards | W3 |
| W7 | Headless PipeWire CI harness and version matrix | — |
| W8 | Packaging and install docs | W3 |
| W9 | Physical laptop qualification | laptop offline |

## Acceptance (CI, isolated headless session, never a developer session)

1. Two sources into two mixes into two virtual mics route exactly; excluded
   sends are absent.
2. A live gain change via CLI and HTTP takes effect within a bounded number of
   frames, without restart and without non-finite samples.
3. Mute gives exact zeros; unmute restores.
4. Source loss gives silence, no leaked nodes, links or memory.
5. Stop removes all owned nodes and links (`pw-dump`); status is truthful;
   a restart comes back disarmed and without mic consent.
6. A mic needs fresh consent and revocation unlinks it; a real sink is never
   linked unarmed; Mixyard never becomes the default sink.
7. A 30–60 min soak with bounded xruns and memory.
8. Version matrix: 1.0.5, 1.4.2 and ≥ 1.4.8.
