# Linux preview 0.1: live audio on the user's PipeWire session

Status: accepted direction, in implementation. Decision recorded 2026-12-01
([#132](https://github.com/MGRAFF2006/mixyard/issues/132)). This file is the
contract between the workstreams; change it in the same PR as any code that
changes a boundary described here.

## Decision

Mixyard 0.1 routes live audio on Linux by attaching its engine to the
**user's own PipeWire session** as a standard `pw_filter`. This reverses the
earlier private-daemon-only stance. The private PipeWire 1.4.8 daemon with
generated signals (draft PRs #90, #115, #116) is parked as qualification
evidence; its companion process, real-time owner and stop/fence code may be
reused, its pinned-SDK scope is not required. The private-daemon notes in
[native Linux qualification](native-linux-qualification.md) describe that
parked path, not 0.1.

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

- PipeWire ≥ 1.0.5 with WirePlumber 0.4 or 0.5 (stock Ubuntu 24.04 or newer).
- The worker uses one synchronous `pw_filter` with Float32 DSP ports and
  `PW_FILTER_FLAG_RT_PROCESS`; no async ports, no buffer count or size
  parameters, no `pw_stream`. Under those constraints the mapping bug
  [pipewire#4884](https://gitlab.freedesktop.org/pipewire/pipewire/-/issues/4884)
  (fixed in 1.4.8) does not apply. Anything that needs async ports, buffer
  parameters or `pw_stream` raises the floor to 1.4.8 and must update this file.
- The worker never adds or removes ports on a live filter (1.0.5/1.4.2 change
  the port list on the main thread while the data thread walks it). An apply
  that changes ports builds a new filter and destroys the old one.
- Startup probe: the worker reads the runtime libpipewire and server versions
  and refuses with `buggy-libpipewire` when its port configuration is in a
  known-affected range. The worker README states exactly which conditions the
  probe checks and what it cannot prove.
- Rate: the engine runs at the session graph rate reported by the worker; the
  runtime sets every mix's rate to it. 0.1 accepts 44.1 kHz and 48 kHz. A
  graph rate change is reported as an event and the runtime re-applies.

## What 0.1 does

| Config element | Session object | Rule |
| --- | --- | --- |
| Source, selector `app` or `call-return` | A Mixyard **virtual sink** (`Audio/Sink`, `support.null-audio-sink`) per source | Users move apps into it with any mixer. Optional: the runtime may set WirePlumber `target.object` on matching app streams (W4). |
| Source, selector `mic` | Capture link from the bound real `Audio/Source` | Only with **fresh consent** (see below). |
| Output, target `virtual-input` | A Mixyard **virtual microphone** (`Audio/Source/Virtual`) per output | Other apps can record it. |
| Output, target `device` | Playback link to the bound real `Audio/Sink` | Only while **armed** (see below). |

All mixing, gain and mute happen in the engine. The runtime builds the
engine's inventory entry for each virtual sink itself (`observedId` = the
endpoint key, the configured selector, origin external).

What enters a virtual sink is whatever the user routes there; Mixyard cannot
tell a music player from a call app inside one sink. Mix-minus exclusion
therefore works per source: route the call app to its own `call-return`
source's sink.

### Owned objects

- Every node and link the worker creates carries `mixyard.owner =
  <instance>`; nodes get `node.name = mixyard.<instance>.<kind>.<id>`, where
  `<id>` is the config id if it matches `[A-Za-z0-9_-]{1,64}`, otherwise
  `h` + the first 16 hex digits of its SHA-256. `node.description` is human
  ("Mixyard: Music", "Mixyard Mic: Call"). This matches the existing
  discovery rule (`mixyard.` name prefix or `mixyard.owner`).
- Owned objects are created with `object.linger = false`, so they disappear
  with the worker's PipeWire connection, including after a crash.
- Every owned node gets `priority.session = -1000` (and `priority.driver`
  low), so any other sink or source wins WirePlumber's default selection.
  Mixyard never writes default-node metadata. If no other sink or source
  exists, WirePlumber may fall back to a Mixyard node, and a user may choose
  one as default deliberately; both are outside Mixyard's control.
- The filter node sets `node.autoconnect = false` and `node.always-process =
  true`, and has no `target.object`.

### Allowed links

The worker owns the only allowed links into the filter's input ports and
into the virtual microphones' inputs:

- virtual sink monitor → filter input of the same source key;
- consented real mic (bound serial) → filter input of that mic source;
- filter output → virtual microphone of the same output key;
- filter output → armed real sink (bound serial).

The worker watches the registry. Any other link whose input side is the
filter or a Mixyard virtual microphone is destroyed and reported as a
`foreign-link` event. Mixyard never uses a virtual microphone or a filter
output as a source. Links *into a virtual sink* are how apps reach Mixyard
and are not policed.

### Binding (W4)

Real devices are bound by stable identity, not raw object IDs. Device UIDs
use the existing inventory form `pipewire:node.name:<node.name>`. The runtime
resolves a UID to the node's current `object.serial` (and `node.name`) from a
fresh session snapshot: `Capture` must be `Audio/Source`, `Playback` must be
`Audio/Sink`, owned nodes are skipped, and two matches are `ambiguous`.
Discovery skips owned nodes (any media class, including the filter node)
instead of failing on them.

The worker links only if the node with that serial still has that name and
media class; otherwise it reports `binding-mismatch` and links nothing.
When a bound node disappears the worker reports the endpoint `missing`; the
runtime re-resolves on every `endpoint` event. A reappearing device has a
new serial, so it needs fresh arming or consent. Serials restart with the
PipeWire server, but a server restart also ends the worker, which clears all
consent and arming.

### Consent and arming (W5)

Both are held in runtime memory only. They are never persisted, never
restored by profiles, undo or restart, and are cleared by `audio-stop`, a
worker restart and a runtime restart.

- **Mic consent**: `mic-consent {sourceId, grant}`. A grant is bound to the
  tuple (source id, device UID, resolved serial). If any part changes, the
  grant is void. Without a valid grant no capture link exists and the source
  is silent. Revoking removes the link before the reply. `allowMicMonitor`
  stays a separate config policy for routing a mic to a device output.
- **Output arming**: `arm-output {outputId, armed}`. Arming is bound to the
  tuple (output id, device UID, resolved serial). Retargeting the output (a
  draft, profile load or undo), a new serial or a different device voids it.
  Without valid arming no link to a real sink exists; the mix still runs.
  Disarming removes the link before the reply.
- If the worker does not acknowledge a consent revoke, a disarm or a stop
  within 1.5 s, the runtime kills it (its links die with its connection) and
  then replies.
- **Apply review**: `audio-apply` carries `reviewedSensitivePaths`, which is
  `sha256:` + lowercase hex of SHA-256 over the compact `serde_json` bytes of
  the draft's `sensitivePaths` array as returned by preview (preview exposes
  it as `sensitivePathsDigest`). The runtime recomputes it from the draft it
  reads and rejects a mismatch with `review-required`.

### Status truth

| Field | Meaning |
| --- | --- |
| `backend` | The build's backend kind: `"pipewire-session"` on Linux, `"unavailable"` elsewhere. |
| `backendAvailable` | The worker is running, connected to the session and passed the probe. |
| `backendReason` | When not available: `idle`, `starting`, `stopped`, `restarting`, `failed`, `buggy-libpipewire`, `no-session`, `not-available-in-preview`. |
| `desiredRevision` | Config revision the runtime **accepted** for apply. |
| `appliedRevision` | Config revision the worker acknowledged as processed by the audio thread; null when not running. |
| `audioApplied` | Running and `appliedRevision == desiredRevision`. Endpoints that are intentionally silent (`needs-consent`, `disarmed`) or `missing` do not make it false; they are listed per endpoint. |
| `endpointCounts` | Counts per endpoint state (fits the 8 KiB frame). |

`audio-status` returns the full per-endpoint list (`ready`, `missing`,
`needs-consent`, `disarmed`, `binding-mismatch`, `ambiguous`, `error`) plus
consent and arming state, in a bounded frame of at most 1 MiB like inventory.
The typed clients (`src/runtime/client.rs`, `apps/web`, `apps/desktop`) accept
these fields and still reject contradictions such as `audioApplied: true` with
a null `appliedRevision`. The pre-existing `audioRevision` and
`nativeAudioProof` fields and the legacy `apply`/`mute` commands are
redefined or retired by W3 in the same PR as the typed client.

## Process model

```
mixyard / mixyard-web ──IPC (8 KiB frames)──▶ mixyard-runtime ──stdin/stdout NDJSON──▶ mixyard-pw-worker ──▶ session PipeWire
```

- `mixyard-runtime` (Rust) owns policy, the profile store read, consent,
  arming, binding and supervision. It never runs audio callbacks. It reads
  the same profile store as `mixyard profiles` (default per-user location or
  `--store`).
- `mixyard-pw-worker --instance <instance>` (C,
  `adapters/linux/session-worker/`) links `libmixyard_host.a` and
  libpipewire. It owns the filter, the Mixyard nodes and links, and the
  engine host. It never reads the profile store or decides policy. It exits
  when stdin closes and sets `PR_SET_PDEATHSIG`. The runtime finds it next to
  its own executable unless `--worker /ABS` is given.

Lifecycle:

- Serving IPC does not start audio. The first `audio-apply` starts the
  worker (`backendReason: starting`, then available).
- `audio-stop` stops the worker after it removed every owned object;
  status becomes `backendAvailable: false`, `backendReason: stopped`.
  Runtime `shutdown` performs `audio-stop` first.
- If the worker crashes, the runtime restarts it with backoff (at most 3
  times in 60 s, then `failed`) and re-applies the last accepted config with
  consent and arming cleared. Status is not available until that apply is
  acknowledged.

### Desired state and live controls

The configuration never travels over IPC. `audio-apply` names the store
revision and the runtime reads the current draft from the profile store.
Gain and mute changes use `audio-set`: explicit values (never toggles) for
named sends, mixes and outputs at an expected store revision. The runtime
writes the draft once (read, modify, validate, write) and then applies it.
Because only gains and mutes changed, it sends a `control` to the worker
instead of a full `apply`. CLI and web act on the same desired state; a
concurrent writer gets `stale-revision` with the current revision and
re-sends its absolute values. Clients commit at most one `audio-set` per
control per 100 ms during a drag and always the final value; the store's
single-step undo therefore reverts the last committed value only.

### Runtime IPC additions (W3)

Requests gain an optional `args` object. New commands:

| Command | Args | Result |
| --- | --- | --- |
| `audio-apply` | `storeRevision`, `reviewedSensitivePaths` | `{accepted: configRevision}`; applied state follows in status/events |
| `audio-set` | `storeRevision`, `sends[]`, `mixes[]`, `outputs[]` with `gain`/`mute` | `{storeRevision, accepted: configRevision}` |
| `audio-stop` | — | after owned objects are gone: `{stopped: true}` |
| `audio-status` | — | full endpoint, consent and arming state (≤ 1 MiB) |
| `mic-consent` | `sourceId`, `grant` | consent state after links changed |
| `arm-output` | `outputId`, `armed` | arming state after links changed |
| `audio-levels` | — | per-output `{key, peak, rms}` since the last call (≤ 1 MiB) |

Errors: `backend-unavailable`, `stale-revision`, `review-required`,
`needs-consent`, `binding-mismatch`, `worker-failed`, `no-draft`,
`unknown-endpoint`, `malformed-request`.

### Worker protocol v1 (W1 ⇄ W3)

Newline-delimited JSON, one object per line, at most 2 MiB, stdin/stdout.
stderr is free-form log. Unknown fields or ops fail closed with an error
reply. The worker handles ops strictly in order; an op that arrives while an
`apply` is pending waits for it.

Runtime → worker:

- `{"op":"apply","id":N,"revision":R,"plan":PLAN}` builds a new engine host
  from `PLAN.host` (an `mx_host_create` request JSON built by the runtime,
  ≤ 1 MiB), creates or removes Mixyard nodes and links to match `PLAN`, and
  swaps the host at a cycle boundary (or rebuilds the filter if ports
  changed). Nodes whose key is unchanged survive, so connected apps stay
  connected.
- `{"op":"control","id":N,"revision":R,"sends":[{"source":S,"mix":M,"gain":G,"mute":B}],"mixes":[{"mix":M,"gain":G,"mute":B}],"outputs":[{"output":O,"gain":G,"mute":B}]}`
  sets the listed values (absolute, only the changed entries) on the running
  host without a rebuild, using config ids. The runtime has already validated
  them against the config policy; the worker rejects non-finite or negative
  values.
- `{"op":"levels","id":N}`
- `{"op":"stop","id":N}` removes every owned node and link, replies, exits 0.

`PLAN` = `{virtualSinks:[{key,description}], virtualMics:[{key,description}],
captures:[{key,nodeSerial,nodeName}], playbacks:[{key,nodeSerial,nodeName}],
host:{...}}`. `key` is `source:<id>` or `output:<id>`; the engine host's
source/output `observedId` equals the key. Port count and channels come from
`PLAN.host`: sources are stereo FL/FR, outputs have their mix's channels.

Worker → runtime:

- `{"event":"ready","protocol":1,"libpipewire":V,"server":V,"rate":HZ,"quantum":Q,"quantumLimit":L}`
  once connected and probed, or `{"event":"fatal","code":C,"message":M}` then exit.
- `{"reply":N,"ok":true,"revision":R,"frame":F}` for `apply`/`control`, sent
  only after the audio thread processed its first cycle with the change. If
  that does not happen within 2 s: `{"reply":N,"ok":false,"code":"apply-timeout"}`.
- `{"reply":N,"ok":true,"levels":[{"key":K,"peak":P,"rms":R}]}`.
- `{"reply":N,"ok":false,"code":C,"message":M}`.
- `{"event":"endpoint","key":K,"state":S}`, `{"event":"foreign-link",...}`,
  `{"event":"rate","rate":HZ}`, `{"event":"xruns","count":C}`.

## Real-time rules (W1, W2)

- Missing input, an `EMPTY` chunk, or a chunk with bad offset/size is silence
  for that cycle. It never revokes the host or marks the source lost
  (finding R2: inputs have no buffer for 3–10 cycles during link setup).
- Chunk sizes are clamped to `maxsize - offset` and to the cycle's frames.
  Buffers follow the session's `quantum-limit` (8192 frames by default); the
  worker sizes for the limit it reads at startup.
- The worker owns the engine stamps: one generation per host, monotonic
  sequence and frame position per cycle, the host's config revision. A
  `control` does not change the host's revision or generation, so it can
  never make input look stale.
- Gain changes ramp linearly over a bounded number of frames (≤ 10 ms).
  Mute reaches exact 0.0 at the end of the ramp. The engine reports which
  control update the audio thread has applied.
- No allocation, locks or I/O on the audio thread. Host swap and gain
  updates hand over through atomics; the old host is destroyed on the
  control thread after the audio thread released it.

## Workstreams

| # | Workstream | Depends on |
| --- | --- | --- |
| W1 | Session audio worker | — |
| W2 | Engine live control and silence-on-missing | — |
| W3 | Runtime apply/set/stop/levels, supervision, status | W1 protocol (this file) |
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
   linked unarmed, including after the output is retargeted; a foreign link
   into the filter is removed; while non-Mixyard hardware exists, no Mixyard
   node becomes the default sink or source.
7. A 30–60 min soak with bounded xruns and memory.
8. Version matrix: 1.0.5, 1.4.2 and ≥ 1.4.8.
