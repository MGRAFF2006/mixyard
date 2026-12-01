# Linux preview 0.1: live audio on the user's PipeWire session

Status: accepted direction, in implementation. Decision recorded 2026-12-01
([#132](https://github.com/MGRAFF2006/mixyard/issues/132)). This file is the
contract between the workstreams and supersedes earlier coordination notes;
change it in the same PR as any code that changes a boundary described here.

## Decision

Mixyard 0.1 routes live audio on Linux by attaching its engine to the
**user's own PipeWire session** as a standard `pw_filter`. This reverses the
earlier private-daemon-only stance. The private PipeWire 1.4.8 daemon with
generated signals (draft PRs #90, #115, #116) is parked as qualification
evidence; its companion process, real-time owner and stop/fence code may be
reused, its pinned-SDK scope is not required. The private-daemon notes in
[native Linux qualification](native-linux-qualification.md) describe that
parked path, not 0.1. The in-process null/file PCM helpers in
`src/runtime/linux_audio.rs` remain test tooling; the 0.1 audio path is the
worker described here.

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
  that changes ports builds a new filter and destroys the old one; that costs
  a few cycles of silence on those applies only.
- Startup probe: the worker reads the runtime libpipewire and server versions
  and refuses with `buggy-libpipewire` when its port configuration is in a
  known-affected range. The worker README states exactly which conditions the
  probe checks and what it cannot prove.
- Rate: the engine runs at the session graph rate reported by the worker; the
  runtime sets every mix's rate to it. 0.1 accepts 44.1 kHz and 48 kHz and
  refuses other graph rates with `unsupported-rate`. A graph rate change is
  reported as an event and the runtime re-applies (or stops with
  `unsupported-rate`).

## What 0.1 does

| Config element | Session object | Rule |
| --- | --- | --- |
| Source, selector `app` or `call-return` | A Mixyard **virtual sink** (`Audio/Sink`, `support.null-audio-sink`, stereo) per source | Users move apps into it with any mixer. |
| Source, selector `mic` | Capture link from the bound real `Audio/Source` | Only with **fresh consent** (see below). |
| Output, target `virtual-input` | A Mixyard **virtual microphone** (`Audio/Source/Virtual`) per output | Other apps can record it. |
| Output, target `device` | Playback link to the bound real `Audio/Sink` | Only while **armed** (see below). |

All mixing, gain and mute happen in the engine. The runtime builds the
engine's inventory entry for each virtual sink itself (`observedId` = the
endpoint key, the configured selector, origin external). Virtual sinks set
`monitor.channel-volumes = true` so their own volume slider affects what
Mixyard receives.

What enters a virtual sink is whatever the user routes there; Mixyard cannot
tell a music player from a call app inside one sink. Mix-minus exclusion
therefore works per source: route the call app to its own `call-return`
source's sink. Likewise a user who links a real mic straight into a virtual
sink (for example with `pw-link`) has routed it themselves; consent covers
Mixyard's own capture links only.

Optional (W4, opt-in, off by default): moving app streams that match an
`app` selector into its sink by writing `target.object` to the `default`
metadata. WirePlumber's restore-stream persists such choices in the user's
state, so the UI must say so before enabling it.

### Channel mapping

- Every source is stereo FL/FR in the engine host. A virtual sink is stereo.
  A real mic is linked MONO → FL and FR; FL/FR → FL/FR; any other mic layout
  (for example AUX0..3 arrays) is `unsupported-layout` for 0.1 and is not
  linked.
- An output has its mix's channels (1 or 2). A virtual microphone has the
  same channels. To a real sink: mono output → every front port the sink has
  (FL, FR or MONO); stereo output → FL/FR, or a MONO sink gets FL only
  (PipeWire would sum two links into one port, and L+R can exceed full
  scale); other layouts receive FL/FR on their FL/FR ports and nothing else.
  A sink with none of FL, FR or MONO (for example a pro-audio `AUX0..n`
  profile) is `unsupported-layout` and is not linked, even while armed.

### Owned objects

- `<instance>` is the runtime instance name (`--instance`, default
  `default`), stable across restarts so apps and WirePlumber remember Mixyard
  devices by name.
- Every node and link the worker creates carries `mixyard.owner =
  <instance>`. Node names are `mixyard.<instance>.filter`,
  `mixyard.<instance>.sink.<source id>` and
  `mixyard.<instance>.mic.<endpointId>` (the `virtual-input` target's
  `endpointId`; two outputs targeting the same `endpointId` are rejected with
  `duplicate-endpoint`). An id that does not match `[A-Za-z0-9_-]{1,64}` is
  replaced by `h` + the first 16 hex digits of its SHA-256; if two ids end
  up with the same node name the config is rejected with
  `duplicate-endpoint`. `<instance>` follows the existing runtime rule
  (1–32 ASCII letters, digits or hyphens).
  `node.description` is human ("Mixyard: Music", "Mixyard Mic: Call"). This
  matches the existing discovery rule (`mixyard.` name prefix or
  `mixyard.owner`).
- Owned objects are created with `object.linger = false`, so they disappear
  with the worker's PipeWire connection, including after a crash.
- Every owned node gets `priority.session = -1000` (and `priority.driver`
  low), so any other sink or source wins WirePlumber's default selection.
  Mixyard never writes default-node metadata. If no other sink or source
  exists, WirePlumber may fall back to a Mixyard node, and a user may choose
  one as default deliberately; both are outside Mixyard's control.
- The filter node sets `node.autoconnect = false` and `node.always-process =
  true`, and has no `target.object`.
- When the virtual sinks disappear (stop, crash), WirePlumber moves the apps
  that played into them to the default sink, which may be speakers. Mixyard
  cannot prevent this (`node.dont-fallback` belongs to the app's stream). The
  UI says so before Stop, and acceptance 5 records what happens.

### Allowed links

The worker owns the only allowed links touching the filter and the virtual
microphones:

- virtual sink monitor → filter input of the same source key;
- consented real mic (bound serial) → filter input of that mic source;
- filter output → virtual microphone of the same output key;
- filter output → armed real sink (bound serial).

The worker watches the registry and destroys, reporting a `foreign-link`
event, any other link that

- ends at a filter input or a virtual microphone input, or
- starts at a filter output, or
- starts at a Mixyard-owned node and ends at a Mixyard virtual sink
  (feedback), or
- starts at a Mixyard virtual microphone and ends at an `Audio/Sink` node
  (that would play a mix to a real sink without arming; recorders are
  streams and are not affected). This deliberately covers every
  `Audio/Sink`, including user null sinks, effect sinks and other Mixyard
  instances. A loopback *stream* a user sets up from a virtual mic to a
  sink is user routing outside arming.

Within these policed categories the allowed set is exactly the links the
worker created for its current state; it is re-evaluated on every change,
so a pre-existing link between otherwise allowed endpoints does not survive
a revoke or disarm. Links outside the categories (apps into virtual sinks,
recorders from virtual mics) are never touched.

This holds from the moment the filter exists. Policing is reactive: the
worker destroys a foreign link as soon as the registry announces it, so a
few cycles may pass through first. A *port group* is all ports of one
endpoint key on one node: a filter input (source key), a filter output
(output key), a virtual microphone's input, a virtual microphone's output,
or a virtual sink's input.
When the worker has removed a foreign link at the same port group 3 times
within 10 s (a patchbay fighting Mixyard), it latches silencing for that
key until no foreign link has existed there for 1 s:

- filter output, or a virtual microphone's output (links to an
  `Audio/Sink`): the filter output's ports for that key are written as
  silence, which also silences its virtual microphone;
- filter input, or a feedback link into a virtual sink: that source is
  processed as missing input (silence);
- virtual microphone input: the microphone is a server-side node, so the
  worker cannot silence foreign audio mixed into it; such links are only
  removed on sight, the endpoint reports the error, and the filter output
  for that key is not silenced.

The latch is keyed by endpoint key and survives a filter rebuild. The
affected endpoint reports state `error` with `reason: "foreign-link"`.
A tool that re-links less often than that is still removed on sight each
time but never triggers silencing. Status `foreignLinkRemovals` counts
removals since the worker started, so clients can say that another tool is
re-linking Mixyard. Links from non-Mixyard nodes into a virtual sink are
how apps reach Mixyard and are not policed. Mixyard never uses a virtual
microphone or a filter output as a source.

### Binding (W4)

Real devices are bound by stable identity, not raw object IDs. Device UIDs
use the existing inventory form `pipewire:node.name:<node.name>`. The binding
resolver looks only at `Audio/Source` and `Audio/Sink` nodes and matches by
`node.name`; problems with unrelated nodes (app streams with other roles,
`bluez5.loopback`, nodes in error) never fail binding, even where the
full-graph discovery inventory refuses them. `Capture` must be
`Audio/Source`, `Playback` must be `Audio/Sink`, Mixyard-owned nodes are
skipped, and two matches are `ambiguous`. Discovery also skips owned nodes
(any media class, including the filter) instead of failing on them.

Resolve rules in detail (`src/runtime/linux_preview/session.rs`):

- A UID without the `pipewire:node.name:` prefix names no PipeWire node and
  resolves to `missing`; it is not an error.
- A node with the right name and another media class is not eligible, so the
  endpoint is `missing`. Ambiguity counts eligible nodes only: a source and a
  sink sharing one name each bind to their own class.
- A `bluez5.loopback` placeholder or a node in error state is never
  eligible (linking a placeholder can switch a headset profile), so a want
  that only matches one is `missing`.
- `object.serial` is accepted as a JSON integer or a decimal string (pw-dump
  differs between releases). If the single eligible node has no serial or a
  non-integer one, the whole resolve fails instead of guessing; the runtime
  reports a failed resolve, not every endpoint missing.
- The optional `target.object` helper moves only playback streams with an
  ordinary media role (the inventory allowlist), never calls, and only into
  a sink whose `mixyard.owner` is this runtime instance.
- The snapshot is bounded like inventory: at most 4 MiB and 8192 objects,
  duplicate keys rejected; oversized input is rejected, never truncated.
  Within it, unknown fields and malformed or unrelated objects are ignored.
  A node whose `node.name` inventory could not report (over 4096 bytes,
  control characters, not a string or integer) can never match.

The worker links only if the node with that serial still has that name and
media class; otherwise it reports `binding-mismatch` and links nothing.
When a bound node disappears the worker reports the endpoint `missing`; the
runtime re-resolves on every `endpoint` event. A reappearing device has a
new serial, so it needs fresh arming or consent. Serials restart with the
PipeWire server, but a server restart also ends the worker, which clears all
consent and arming.

### Consent and arming (W5)

Both are held in runtime memory only. They are never persisted, never
restored by profiles, undo or restart, and are cleared by `audio-stop`, any
worker restart and a runtime restart.

- **Mic consent**: `mic-consent {sourceId, grant}`. A grant is bound to the
  tuple (source id, device UID, resolved serial). If any part changes, the
  grant is void. Without a valid grant no capture link exists and the source
  is silent. Revoking removes the link before the reply. `allowMicMonitor`
  stays a separate config policy for routing a mic to a device output.
  While any capture link exists, status reports `micCaptureActive: true` and
  the clients show it; desktop mic indicators may not see a filter capture.
- **Output arming**: `arm-output {outputId, armed}`. Arming is bound to the
  tuple (output id, device UID, resolved serial). Accepting a config that
  retargets the output (via `audio-apply` after a draft, profile load or
  undo), a new serial or a different device voids it; editing the draft
  alone does not.
- **One audio mutation at a time.** The runtime serializes `audio-apply`,
  `audio-set`, `mic-consent`, `arm-output` and `audio-stop`, and its own
  applies (crash or kill restart, graph-rate re-apply), through one queue:
  each runs to completion (worker reply, timeout or kill) before the next
  starts, so voiding is always evaluated against settled consent and arming
  state. Revoke, disarm and `audio-stop` only remove links, so they go ahead
  of queued mutations, never ahead of the one in flight. A mutation still
  queued when its 2 s request budget ends returns `busy`; nothing was sent,
  so the client can retry.
- **Runtime deadlines.** The runtime does not rely on the worker's own
  timeouts alone. If a reply to `apply`, `control` or `levels` does not
  arrive within 3 s, or to `links` within 1.5 s, or the worker is not ready
  within 5 s of starting, the runtime kills the worker. Every worker
  timeout, including a worker-reported `apply-timeout` on any op, is
  handled the same way: kill, restart, re-apply the **accepted** config
  with consent and arming cleared. Deadline kills have their own budget
  (3 within 60 s, then `failed`) separate from the crash budget. A `stop`
  gets 3 s, then a kill without restart. The worst-case latency of a revoke
  or disarm is therefore one in-flight deadline (≤ 3 s, or 1.5 s for a
  `links`) plus 1.5 s; a kill removes every Mixyard link at once.
- **Grants only on the applied config.** The runtime accepts a grant or an
  arm only while `appliedRevision == desiredRevision`; otherwise it returns
  `apply-pending` and sends nothing. Clients may retry `apply-pending`.
- **After a failed apply.** An `apply-timeout` restarts the worker (see
  runtime deadlines), so there is never a second host to reason about. A
  rejection (`ok:false` with any other code) does not kill: the worker
  keeps running what it ran before and `appliedRevision` stays at that
  revision. In both cases grants, arms and `audio-set` return
  `apply-pending` until an apply succeeds (the restart re-apply counts);
  `audio-apply`, `audio-stop`, revoke and disarm stay available. A
  `control` always targets the host the worker is running.
- Consent and arming are bound to the device, not to what flows: a config
  that changes which mix an armed output plays, or where a consented mic is
  routed, keeps them. That risk is carried by the sensitive-path review of
  `audio-apply`.
  Without valid arming no link to a real sink exists; the mix still runs.
  Disarming removes the link before the reply.
- Grant, revoke, arm and disarm all use the worker's `links` op. The worker
  handles it before anything queued, also while an `apply` waits for its
  audio acknowledgement, and replies once the server confirmed every
  removal and creation. A link that cannot be created is reported per key
  (`binding-mismatch`, `unsupported-layout` or `error`) in the reply; the
  rest of the set still applies. A device that is already gone when the
  link is created reports `missing`. If the reply to any `links` does not
  arrive within 1.5 s, the runtime kills the worker (its links die with its
  connection), treats every pending grant or arm as not given, then
  replies. That deliberate kill restarts the worker with consent and arming
  cleared and does not count toward the crash budget. If a `stop` times out,
  the runtime kills the worker and does **not** restart it; status becomes
  `stopped`.
- **Voiding happens before apply.** Whenever accepting a new config voids a
  grant or an arming (the output is retargeted, the source's selector or
  device changes, or the key disappears), the runtime first sends the
  reduced `links` and waits for its reply (or kills the worker) and only
  then sends the `apply`. As a second guard the worker checks every
  `links` and every `apply` against the plan it runs and drops a capture
  entry whose key is not a non-virtual-sink source of `PLAN.host`, a
  playback entry whose key is not a non-virtual-mic output of `PLAN.host`,
  and any key absent from the plan.
- A mic source without valid consent reports `needs-consent`, and a device
  output without valid arming reports `disarmed`, even if its device is
  also missing, ambiguous or has an unsupported layout (that detail is in
  `reason`). Only consented or armed endpoints can make `audioApplied`
  false through binding problems.
- **Apply review**: `audio-apply` carries `reviewedSensitivePaths`, which is
  `sha256:` + lowercase hex of SHA-256 over the compact `serde_json` bytes of
  `profiles::sensitive_paths(&draft)`. Preview exposes the same digest,
  computed over its candidate, as `sensitivePathsDigest`. The runtime
  recomputes it from the draft it reads and rejects a mismatch with
  `review-required`.

### Status truth

| Field | Meaning |
| --- | --- |
| `backend` | The build's backend kind: `"pipewire-session"` on Linux, `"unavailable"` elsewhere. |
| `backendAvailable` | The worker is running, connected to the session and passed the probe. |
| `backendReason` | When not available: `idle`, `starting`, `stopped`, `restarting`, `failed`, `buggy-libpipewire`, `unsupported-rate`, `no-session`, `not-available-in-preview`. |
| `desiredRevision` | Config revision the runtime **accepted** for apply. |
| `appliedRevision` | Config revision the worker acknowledged as processed by the audio thread, through an `apply` or a `control` reply; null when not running. |
| `audioApplied` | Running, `appliedRevision == desiredRevision`, and no endpoint is `binding-mismatch`, `ambiguous`, `unsupported-layout` or `error`. Endpoints that are intentionally silent (`needs-consent`, `disarmed`) or `missing` do not make it false; they are listed per endpoint. |
| `endpointCounts` | Counts per endpoint state (fits the 8 KiB frame). |
| `micCaptureActive` | A capture link from a real mic exists. |
| `foreignLinkRemovals` | Foreign links the worker removed since it started. |
| `capabilities` | What the build supports, not whether it runs now: `apply` = `audio-apply` supported, `mute` = `audio-set` (live gain/mute) supported, `nativeActionDispatch` always false. |
| `audioRevision` | Deprecated: always equal to `appliedRevision`. |
| `nativeAudioProof` | Deprecated: always `"unverified"`. |

`audio-status` returns the full per-endpoint list (`ready`, `missing`,
`needs-consent`, `disarmed`, `binding-mismatch`, `ambiguous`,
`unsupported-layout`, `error`, each with an optional `reason` such as
`foreign-link` or `apply-timeout`) plus consent and arming state, in a bounded
frame of at most 1 MiB like inventory. The typed clients
(`src/runtime/client.rs`, `apps/web`, `apps/desktop`) accept these fields and
still reject contradictions such as `audioApplied: true` with a null
`appliedRevision`. The legacy `apply`/`mute` IPC commands are retired
(`unsupported-command`). Until the W3 core PR, every build still reports
`backend: "unavailable"` with reason `not-available-in-preview`, because the
desktop client and its native harness accept only that value. The core PR
switches Linux to `pipewire-session`, removes `audioRevision` and
`nativeAudioProof`, and lands with the desktop/web client update.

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
  when stdin closes and sets `PR_SET_PDEATHSIG` (which fires when the
  spawning *thread* exits, so the runtime spawns it from a long-lived thread).
  The runtime finds it next to its own executable unless `--worker /ABS` is
  given.

Lifecycle:

- Serving IPC does not start audio. The first `audio-apply` starts the
  worker (`backendReason: starting`, then available).
- `audio-stop` stops the worker after it removed every owned object;
  status becomes `backendAvailable: false`, `backendReason: stopped`. It
  cancels any pending restart or re-apply; nothing starts the worker again
  until the next `audio-apply`. Runtime `shutdown` performs `audio-stop`
  first.
- If the worker crashes, the runtime restarts it with backoff (at most 3
  crashes in 60 s, then `failed`) and re-applies the last accepted config,
  including values accepted through `audio-set`,
  held in runtime memory (never a re-read of the draft, which may contain
  unreviewed routing by then)
  with consent and arming cleared. Status is not available until that apply
  is acknowledged. A new `audio-apply` resets `failed`.
- A rejected apply leaves `appliedRevision` unchanged and marks the
  endpoints `error` (with the code as `reason`) until a later apply
  succeeds; the runtime does not retry automatically. An `apply-timeout`
  restarts the worker instead.

### Desired state and live controls

The configuration never travels over IPC. `audio-apply` names the store
revision and the runtime reads the current draft from the profile store.

Gain and mute changes use `audio-set`: explicit values (never toggles) for
existing sends, mixes and outputs at an expected store revision. The runtime
accepts it only when the draft at `storeRevision` equals the **accepted**
config (the one behind `desiredRevision`) except for gain and mute values of
existing entries. Otherwise it returns `review-required`: the draft contains
routing changes that need `audio-apply` with review first. A send, mix or
output that does not exist is `unknown-endpoint`; `audio-set` never creates
a send. When accepted, the runtime writes the draft once (read, modify,
validate, write), records the new revision as accepted, and sends a
`control` to the worker. When a config has been accepted but the worker
is not running (`stopped`, `restarting` or `failed`), `audio-set` writes the
draft and accepts it without starting the worker; the next start applies
it. When nothing has been accepted yet (fresh runtime, or after a runtime
restart), `audio-set` returns `review-required`. `storeRevision` is the profile
store's revision; the accepted `configRevision` is the config's own
revision from the same store (see [profiles](profiles.md)); they are
separate counters.

CLI and web act on the same desired state; a concurrent writer gets
`stale-revision` with the current revision and re-sends its absolute values.
Clients commit at most one `audio-set` per control per 100 ms during a drag
and always the final value; the store's single-step undo therefore reverts
the last committed value only.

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
`apply-pending`, `needs-consent`, `binding-mismatch`, `worker-failed`,
`no-draft`, `unknown-endpoint`, `duplicate-endpoint`, `unsupported-rate`,
`unsupported-config` (a config the session plan cannot express, for
example too large for one request; the message names the detail),
`busy` (a mutation still queued when its request budget ended; retry),
`malformed-request`.

### Worker protocol v1 (W1 ⇄ W3)

Newline-delimited JSON, one object per line, at most 2 MiB, stdin/stdout.
stderr is free-form log. Unknown fields or ops fail closed with an error
reply. The worker handles ops in order, except `links`, which runs before
anything queued. Real-device links (consented mics, armed sinks) are carried
**only** by `links`, never by `apply`: every consent grant or revoke and
every arm or disarm sends a new `links` with the complete set. The set
starts empty when the worker starts (so a restart re-apply has no
real-device links) and persists across `apply`; after an `apply` that
rebuilt the filter the worker re-creates the current set on the new filter.

Runtime → worker:

- `{"op":"apply","id":N,"revision":R,"plan":PLAN}` builds a new engine host
  from `PLAN.host` (an `mx_host_create` request JSON built by the runtime,
  ≤ 1 MiB, with `"missingInput":"silence"`), creates or removes Mixyard
  nodes and links to match `PLAN`, and swaps the host at a cycle boundary
  (or rebuilds the filter if ports changed). Nodes whose key is unchanged
  survive, so connected apps stay connected.
- `{"op":"control","id":N,"revision":R,"sends":[{"source":S,"mix":M,"gain":G,"mute":B}],"mixes":[{"mix":M,"gain":G,"mute":B}],"outputs":[{"output":O,"gain":G,"mute":B}]}`
  sets the listed values (absolute, only the changed entries) on the running
  host without a rebuild, using config ids. The worker passes only the
  `{"sends","mixes","outputs"}` object (without `op`, `id` and `revision`)
  to the engine's `mx_host_control_v1`, which rejects unknown fields and
  empty batches and validates all-or-nothing against the admitted plan
  (gain in [0, 1], headroom, output peak). The runtime never sends an empty
  `control`.
- `{"op":"links","id":N,"captures":[{key,nodeSerial,nodeName}],"playbacks":[{key,nodeSerial,nodeName}]}`
  replaces the set of real-device links. It is handled immediately, even
  while an `apply` waits for its audio acknowledgement. The reply comes once
  the server confirmed every removal and creation (core sync), not after an
  audio cycle.
- `{"op":"levels","id":N}`
- `{"op":"stop","id":N}` removes every owned node and link, replies, exits 0.

`PLAN` = `{virtualSinks:[{key,name,description}], virtualMics:[{key,name,description}],
host:{...}}`. `key` is `source:<id>` or `output:<id>`; the engine host's
source/output `observedId` equals the key; `name` is only the last
node-name component defined under "Owned objects" (the source id or the
`endpointId`, or its `h…` hash form), matching `[A-Za-z0-9_-]{1,64}`: the
worker builds `node.name` as `mixyard.<instance>.sink.<name>` or
`mixyard.<instance>.mic.<name>`, so `name` never contains `sink.`, `mic.`
or dots. Port count and channels come from
`PLAN.host` (see "Channel mapping").

Worker → runtime:

- `{"event":"ready","protocol":1,"libpipewire":V,"server":V,"rate":HZ,"quantum":Q,"quantumLimit":L}`
  once connected and probed, or `{"event":"fatal","code":C,"message":M}` then exit.
- `{"reply":N,"ok":true,"revision":R,"frame":F}` for `apply`/`control`, sent
  only after the audio thread processed its first cycle with the change
  (for `control`: `mx_host_control_applied_v1` reached the batch's sequence).
  `F` is the engine frame of the first block with the change: always 0 for
  `apply` (a new host starts at frame 0), the block's `first_frame` for
  `control`. If that does not happen within 2 s of the worker dequeuing the
  op: `{"reply":N,"ok":false,"code":"apply-timeout"}`. The worker then keeps
  running; it does not withdraw the pending host or control batch
  (`mx_host_control_v1` has no cancel) and expects the runtime to kill and
  restart it.
- `{"reply":N,"ok":true,"failed":[{"key":K,"code":C}]}` for `links`
  (`failed` lists keys whose link could not be created, with code
  `missing`, `binding-mismatch`, `unsupported-layout` or `error`; may be
  empty).
- `{"reply":N,"ok":true}` for `stop`.
- `{"reply":N,"ok":true,"levels":[{"key":K,"peak":P,"rms":R}]}`.
- `{"reply":N,"ok":false,"code":C,"message":M}` with `C` one of:
  `malformed-request` (unparsable line, unknown field, line over 2 MiB, a
  key listed twice in one `links`, an integer that is not an exact
  unsigned 64-bit value; `reply` is null when no id could be read),
  `unknown-op`, `plan-invalid`
  (bad PLAN field, a key or node name listed twice, an endpoint without an
  engine port of its direction, a host source that is not f32-le at the
  graph rate, a virtual-sink source that is not stereo FL/FR, a changed
  `clockId`, missing `"missingInput":"silence"`), `host-rejected`
  (`mx_host_create` refused `PLAN.host`), `apply-failed` (PipeWire refused
  a node or link), `apply-timeout`, `control-invalid` (worker check or
  engine `MX_INVALID`), `control-policy` (engine `MX_POLICY`),
  `engine-inactive` (revoked host), `not-applied` (`control` before any
  `apply`), `busy` (more than 256 queued ops or 16 `links` in flight).
  `fatal` codes: `no-session`, `buggy-libpipewire`, `unsupported-rate`,
  `engine-failed`, `filter-failed`, `out-of-memory`.
- `{"event":"endpoint","key":K,"state":S,"reason":R}` (`reason` optional),
  `{"event":"foreign-link","key":K,"side":"input"|"output","removals":N,"silenced":B}`
  (`side`: the link ended at a Mixyard input or started at a Mixyard output;
  `removals`: removals at that port group in the current 10 s window; a
  link that touches two Mixyard endpoints, such as a filter output into a
  virtual sink, counts at both and produces one event per key),
  `{"event":"rate","rate":HZ}`, `{"event":"xruns","count":C}`.

## Real-time rules (W1, W2)

- The host request sets `"missingInput":"silence"` (W2, additive to ABI v1;
  the default stays terminal for other platforms' adapters). A missing input
  (NULL/0) is then silence for that cycle; it never revokes the host or marks
  the source lost (finding R2: inputs have no buffer for 3–10 cycles during
  link setup). The worker turns an `EMPTY`, corrupt or short chunk into
  NULL/0 itself and never passes a partial chunk; malformed non-NULL input
  still revokes the host.
- Chunk sizes are clamped to `maxsize - offset` and to the cycle's frames.
  Buffers follow the session's `quantum-limit` (8192 frames by default); the
  worker sizes for the limit it reads at startup. Its own PipeWire context
  takes the server's `quantum-limit` (read through a short first
  connection), because `pw_filter` sizes its DSP port buffers from its own
  context's limit, not the server's: with the client default of 8192, a
  cycle above 8192 frames could never arrive complete.
- A cycle longer than `PLAN.host.maxFrames` (a `quantum-limit` above the
  engine cap) runs as consecutive engine blocks of at most `maxFrames`
  frames, at most 8 per cycle: each block advances `sequence` and
  `first_frame`, its `captured_ns` is the cycle start plus the block offset,
  its deadline the end of the cycle, and its output lands at that offset in
  the port buffers. Longer cycles are written as silence. Capture times
  given to the engine never go backwards: when the graph clock does, the
  worker holds the last one.
- Non-finite samples from an app are replaced by 0 before the engine sees
  them (the engine would revoke the host on them).
- The worker owns the engine stamps: one generation per host, one fixed
  `clock_id` per worker, monotonic sequence and frame position per cycle, the
  host's config revision, and `captured_ns`/`now_ns`/`deadline_ns` from the
  graph clock in the filter's `spa_io_position` (deadline = cycle start plus
  one cycle duration). The worker README documents the exact derivation. A
  `control` does not change the host's revision or generation, so it can
  never make input look stale.
- Gain changes ramp linearly over max(1, rate/200) frames (5 ms) and end
  exactly on target; mute ends at exact 0.0, unmute returns exactly to the
  stored gain. `mx_host_control_applied_v1` reports which control batch the
  audio thread has used. W2 owns the header and README changes.
- No allocation, locks or I/O on the audio thread. Host swap hands over
  through atomics; the old host is destroyed on the control thread after the
  audio thread released it. `mx_host_control_v1` runs on the control thread.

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
   a restart comes back disarmed and without mic consent; where apps that
   played into Mixyard sinks went is recorded.
6. A mic needs fresh consent and revocation unlinks it; Mixyard never
   creates a link to a real sink unarmed, including after the output is
   retargeted; foreign links from a filter output or a virtual mic to a real
   sink, into the filter or a virtual mic, and Mixyard-to-Mixyard feedback
   links are destroyed on sight, and one removed 3 times within 10 s at a
   filter port, a virtual-mic output or a virtual sink silences that key
   (virtual-mic inputs are removed on sight only); a new config that
   retargets an armed output or changes a consented source removes the old
   link before the apply; a grant, an arm or an `audio-set` while an apply
   is pending, rejected or timed out returns `apply-pending`;
   an `audio-apply` sent while an arm or a mic grant is in flight leaves no
   link to the old device; a hung worker is killed within the runtime
   deadlines;
   `audio-set` on a draft with routing changes returns `review-required`;
   while non-Mixyard hardware exists, no Mixyard node becomes the default sink
   or source.
7. A 30–60 min soak with bounded xruns and memory.
8. Version matrix: 1.0.5, 1.4.2 and ≥ 1.4.8.
