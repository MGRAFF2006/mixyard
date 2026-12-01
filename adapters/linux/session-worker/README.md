# mixyard-pw-worker

The Linux preview 0.1 audio worker. It hosts the Mixyard engine
(`libmixyard_host.a`, [`mixyard_host.h`](../../engine/include/mixyard_host.h))
inside one synchronous Float32 DSP `pw_filter` on the user's PipeWire session.
It also creates and owns the Mixyard virtual sinks, virtual microphones and
links. The contract is [docs/linux-preview.md](../../../docs/linux-preview.md):
"Owned objects", "Allowed links", "Channel mapping", "Worker protocol v1" and
"Real-time rules". This file explains how the worker meets it.

```bash
cargo build --release --manifest-path adapters/engine/Cargo.toml
adapters/linux/session-worker/build.sh OUT_DIR       # needs libpipewire-0.3 headers, cc, pkg-config
adapters/linux/session-worker/build.sh --check OUT_DIR  # unit tests (ASan/UBSan), no PipeWire needed
OUT_DIR/mixyard-pw-worker --instance default         # NDJSON on stdin/stdout, log on stderr
```

The runtime starts the worker; it is not a user command. It connects to the
default PipeWire remote and honours `PIPEWIRE_REMOTE` and `XDG_RUNTIME_DIR`. It
exits when stdin closes and sets `PR_SET_PDEATHSIG`. Every object it creates
has `object.linger = false`, so a crash removes them along with its connection.

## Layout

| File | What |
| --- | --- |
| `src/json.c` | Strict RFC 8259 reader (duplicate keys, bad UTF-8, lone surrogates, trailing data and depth > 64 are rejected). Each value keeps its raw span, so `PLAN.host` reaches `mx_host_create` byte for byte. |
| `src/protocol.c` | Parses ops and `PLAN` (unknown fields fail closed), checks a plan against the engine's port specs, splits long cycles into engine blocks, and clamps R2 chunks. Pure code. |
| `src/worker.c` | PipeWire side: registry cache, filter generations, virtual nodes, links, link policing, and the real-time hand-over. |
| `tests/unit.c` | Unit tests for the pure parts. |
| `tests/wctl.py`, `tests/worker-case.sh` | Driver for the CI cases in `verification/linux-preview/cases/worker-*.sh`, which run on the headless harness. |

## Threads and hand-over

Everything except `on_process` runs on the main loop, the control thread.
`on_process` runs on PipeWire's data thread (`PW_FILTER_FLAG_RT_PROCESS`). It
only touches the `graph` it took over and never allocates, locks or logs.

- **Host swap.** The control thread stores the new graph in `pending`. At the
  start of its next cycle the data thread moves `current` to `retired` and
  adopts `pending`. The control thread destroys `retired` after the data
  thread has processed a cycle with the new graph. That cycle is also the
  point at which `apply` replies.
- **Filter rebuild.** The worker never adds or removes ports on a live filter.
  In 1.0.5 and 1.4.2, `pw_filter_add_port`/`remove_port` edit the port list
  on the main thread while the data thread walks it in `impl_node_process`.
  When an apply changes the port layout (keys, channels or order), the worker
  builds a new filter with the new host as its first graph and links it. Once
  that filter has processed a cycle, `pw_filter_destroy` removes the old one,
  after which `on_process` no longer runs for it. The new filter's outputs
  stay silent until then, so the two never play into a shared input at the
  same time. Virtual nodes with an
  unchanged key, name, description and layout survive, so apps stay
  connected. A replaced node is released only at commit, so a failed apply
  keeps it. Outputs are silent for the few cycles the new links need.
- **`control`.** The worker passes `{sends,mixes,outputs}` to
  `mx_host_control_v1` on the running host. It replies once
  `mx_host_control_applied_v1` reports the batch's sequence, with
  `frame` = that block's engine `first_frame`.
- **`apply-timeout`.** The 2 s budget of `apply` and `control` starts when the
  op is dequeued. When it runs out, the worker replies `apply-timeout` and
  keeps running. The runtime kills and restarts it on any timeout (contract).
  - A `control` batch is not withdrawn; the engine has no cancel.
  - An `apply` that has not committed yet is rolled back as far as possible:
    new nodes, links and filter are removed. On a rebuild the old filter and
    host simply keep running. Without a rebuild the new host is published
    once its links exist and the audio thread adopts it within one cycle,
    so a timeout while waiting for that cycle's acknowledgement usually
    leaves the new host running with the previous nodes and links. The
    runtime restarts the worker either way.
  - After commit, nothing is rolled back.
- **`links`.** Handled on receipt, ahead of queued ops and also while an
  `apply` waits. It replaces the real-device set, which starts empty, persists
  across applies and moves to a rebuilt filter. Every `links` and every
  `apply` drops entries the plan does not allow. The reply comes after a core
  round trip has confirmed the removals and creations.

## Stamps

The worker owns every `mx_stamp` field:

| Field | Value |
| --- | --- |
| `generation`, `revision`, `clock_id` | `PLAN.host.generation`, `PLAN.host.config.revision`, `PLAN.host.clockId`. The first apply fixes `clockId` for the worker's lifetime; a different one is `plan-invalid`. `control` changes none of them. |
| `sequence`, `first_frame` | 0 for a new host, then +1 and +frames for every successfully processed engine block. |
| `captured_ns`, and `now_ns` for `mx_host_process` | `spa_io_position.clock.nsec` (the graph clock at the cycle start) plus the block's offset. |
| `deadline_ns` | `clock.nsec + clock.duration * 1e9 / clock.rate.denom`, the cycle start plus one cycle. |

Capture times never go backwards: when the graph clock does (seen on 1.0.5
with 16384-frame cycles, where the next cycle started before the previous
second block's capture time), the capture time is held at the last one given
to the engine, and the deadline is never before it. All sources of a cycle
share one stamp per block. A cycle longer than `PLAN.host.maxFrames` runs
as consecutive engine blocks (at most 8), each advancing `sequence` and
`first_frame`. A longer cycle, or one whose rate is 0, is written as silence
and never reaches the engine.

## Real-time input rules (R2)

Each cycle the worker takes a port's newest queued input buffer and
recycles older ones. A synchronous DSP port normally holds one. A backlog
left from cycles the filter did not process would otherwise keep that one
channel behind for good. Skipped buffers are logged to stderr.

For each source, every channel port must deliver a complete chunk:
`offset ≤ maxsize`, at least the cycle's frames within `maxsize - offset`, and
neither `EMPTY` nor `CORRUPTED`. Oversized chunks are clamped to the cycle. If
any channel is missing or short, the whole source is passed as NULL/0, which is
silence for this cycle in the host's `missingInput: "silence"` mode. A partial
chunk is never passed. Non-finite samples from an app are replaced by 0 before
the engine sees them, because the engine would otherwise revoke the host. Output
chunks are clamped to the port buffer's `maxsize`.

## Startup probe (`buggy-libpipewire`)

The probe checks the runtime library (`pw_get_library_version()`), not the
headers:

1. Below 1.0.5 (the qualified floor), the worker refuses with `fatal buggy-libpipewire`.
2. From 1.4.8 on (the release with upstream's fix 0b08468/08dcd3a), it trusts the library.
3. Between those, it runs upstream's #4884 regression check against the
   library. It maps two overlapping windows of one memfd block through
   `pw_mempool` and verifies the second pointer. On 1.0.5 and 1.4.2 this
   reports the bug, as expected. The worker keeps running, because #4884 needs
   a third buffer packed into an earlier multi-page mapping of the same port,
   and the worker's ports request no buffer count or size (the spike saw one
   buffer per input port and one or two per output port). Instead it arms a
   guard: if any filter port receives three or more buffers, or two buffers
   whose mappings overlap, it emits `fatal buggy-libpipewire` and exits.

What the probe **does not prove**:
- It does not prove the server allocates the same buffer layout as in the
  spike in every configuration. The guard only notices a bad layout when the
  buffers arrive, after `ready`.
- It does not detect corruption that the overlap check misses (for example a
  wrong pointer into a non-overlapping region).
- It only tests the libpipewire in the worker's process. The server's own copy
  is not checked; the server version is reported in `ready`.

## Owned nodes and defaults

Every node and link carries `mixyard.owner = <instance>`. Node names are
`mixyard.<instance>.filter`, `.sink.<name>` and `.mic.<name>`, where `name`
comes from the PLAN. Every owned node sets `priority.session = -1000` and
`priority.driver = 1`. WirePlumber 0.4 (`module-default-nodes.c`) and 0.5
(`find-best-default-node.lua`) pick the highest `priority.session`, counting an
unset one as -1 or 0, so any other sink or source wins. Neither version has an
exclusion property, and the worker never writes default metadata. Virtual sinks
set `monitor.channel-volumes = true`.

## Link policing

The worker watches the registry. Any link in a policed category (see the
contract) that it did not create is destroyed. A link's global can arrive
before the bound event of the worker's own proxy, so the decision waits for one
core round trip. The worker re-checks every policed link after each `apply`
and `links`.

- **Recurrence latch.** 3 removals within 10 s at a port group latches the
  group until it has been clean for 1 s:
  - filter output, or virtual mic output: the filter output's ports are
    written as silence;
  - filter input, or virtual sink input: the source is treated as missing;
  - virtual mic input: report only.
- **Attribution.** A link touching two Mixyard groups counts at both and emits
  one event per key.
- **Monitor ports.** Monitor ports are recognised by `port.monitor` or a
  `monitor_` name prefix.

## Not covered here

- Behaviour under real hardware (W9).
- WirePlumber's reaction to a user who explicitly picks a Mixyard node as the
  default.
- `apply-timeout` paths: CI cannot stall the graph on demand.
- The xrun count. It counts graph clock positions the filter did not see, so a
  driver change (for example when links appear) can add to it.
