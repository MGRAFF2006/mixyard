# Local HTTP service

`mixyard-web` serves the built browser interface and the API specified in
[web-interface.md](web-interface.md). From the repository root, use
`scripts/run-web.sh` to build the interface and start the service, or run:

```sh
cargo run --locked --bin mixyard-web -- --assets apps/web/dist
```

Build `apps/web` first when running the binary directly. Missing `index.html`
causes startup to fail with the build instruction. The service never starts or
stops `mixyard-runtime`, applies audio, captures audio, or changes native routes.
`audioAvailable` is always false. A disconnected runtime is a normal status
result, with `connected: false`, `snapshot: null`, and an explanatory error.
`runtimeAbsent` is true only when nothing is listening (no endpoint or
connection refused); permission, ownership and timeout failures report false.

Options are `--store DIRECTORY`, `--instance NAME`, `--port PORT`, and
`--assets DIRECTORY`. Defaults are the existing core profile directory, runtime
instance `default`, port `6499`, and `apps/web/dist` relative to the working
directory. `--port 0` requests an available port. Startup prints the actual URL,
for example `Mixyard web: http://127.0.0.1:6499`. Use that exact URL; `localhost`
and alternate Host values are rejected. No listen-address option exists.
If the port is already in use (for example by another console), startup exits
with a message naming the port; choose another with `--port PORT` or `--port 0`.
`--store` must name a dedicated private directory (Unix mode 0700) or a path
that does not exist yet; Mixyard then creates it privately. A shared or foreign
directory stops startup with the reason and, for permissions, a `chmod` hint.

The service uses Hyper for HTTP/1 parsing and framing, Tokio for bounded socket
work, and the operating system random source for a 256-bit process-lifetime
session token. Fetch `GET /api/session`, then use `POST`, JSON content type, and
`X-Mixyard-Token` for every other API endpoint. The token changes after restart.
Requests without Origin work with the token; supplied Origins must exactly
match the service origin. There are no CORS headers or cross-origin preflights.
Duplicate security headers, absolute request targets, unexpected Hosts and
Origins, unknown JSON fields, and caller-supplied paths are rejected.
Responses have `Cache-Control: no-store`, `nosniff`, a restrictive content
security policy, and no referrer. Static content and the API share one origin.

Static assets are loaded once at startup, with at most 2048 files, 16 directory
levels, 16 MiB per file and 64 MiB total. Hidden files are skipped; symlinks and
special files within the asset tree are rejected. Only exact cached file URLs
are served, with `/` mapped to `index.html`. Missing files return 404; there is
no SPA fallback. Percent-encoded or traversal paths cannot escape the cache.
Restart after rebuilding assets. The asset directory is trusted local build
output and must not be modified by an untrusted local process during startup.

Resource limits are 32 concurrent HTTP connections, four concurrent core
operations, 1 MiB per request body, 8 MiB serialized JSON response, and 8 MiB
profile-store preflight/read. Connections close after each response. Excess
connections are closed; excess operations return JSON 503 `service-busy`.
Each connection has a 15-second overall deadline, including incomplete headers
and response writes. Headers use at most a 16 KiB parser buffer and 64 fields.
A body deadline returns JSON 408 after three seconds; the operation deadline
returns JSON 504 after nine seconds. The runtime client also enforces its own
five-second connection/snapshot deadline. Invalid JSON returns 400, policy
rejection 422, missing profile 404, and store conflicts/busy/recovery 409.

Blocking operations retain their slot until they actually finish, even after a
504 or client disconnect. A timed-out write may still complete. Reread the
store, preserve local edits and review before retrying; never automatically
retry edits. Very large accumulated stores may exceed the web limits; use the
existing profiles CLI to inspect/export/manage them. A write can commit before
its response exceeds the serialization limit, so a response error also requires
a fresh read. No store is truncated, migrated, repaired, or unlocked by the web
service. The core's private path checks, expected-revision conflicts, atomic
replacement and manual recovery behavior remain authoritative.

Inspection also checks expansion before constructing the core result: a
conservative cubic work estimate over configuration/inventory entities must not
exceed 50 million. The full request byte length multiplied by the entity/path
expansion count and a factor of 32 must fit 32 MiB. This deliberately charges
all fields, including observation IDs repeated in sends, rather than selecting
specific identities. Requests outside these web-specific budgets return
422 `inspection-too-large`; use the existing inspect CLI for larger graphs.
No routing path is truncated and the core's policy/resource limits are unchanged.

Run focused checks with two build jobs:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --lib --bins --test web_service --test profiles_cli --test diagnostics_cli
cargo fmt --all --check
```

`tests/web_service.rs` launches the actual binary on isolated loopback ports and
uses disposable stores. CI runs these HTTP, persistence and security scenarios
on Linux, Windows and macOS. These checks establish service behavior, not native
audio functionality or browser-interface usability.


## Situation graph API

All three POST routes use the same loopback/token/origin/body/concurrency/deadline
protections as profile operations. They never select or write profiles.

- `/api/automation/validate` accepts `{graph,catalog}` and returns `{valid:true}`
  after the actual bounded format-1 core validator. It invents no known facts.
- `/api/automation/evaluate` accepts the complete format-1 Request and returns
  `{mode:"simulation",evaluation}` from the real evaluator. Client evidence claims,
  clock and revisions remain supplied simulation inputs, even if labeled native.
- `/api/automation/context` accepts only `{}` and returns
  `{mode:"read-only-live-context",snapshot,nowMs,catalog,providers,applicationScope}`.
  The service owns one monotonic collector. Concurrent captures fail promptly with
  `503 context-busy` rather than queuing subprocess work. Initialization/capture
  failures are explicit unavailable responses; other console operations still work.
  No helper paths, application mappings, facts or local declarations are accepted
  over HTTP. Default native observer availability and limitations are described in
  [context.md](context.md). Missing tools/permissions stay unknown.

`applicationScope` is a restricted configured observation domain, never proof of
global application absence. The editor copies such sets as partial because the
format-1 Request cannot encode a restricted domain. Imports, simulations and live
context collection do not grant automatic application authority. Server-owned live
reevaluation, profile preview/expected-store-revision writes and the armed
transition controller are integrated by the [automatic stored-profile service](automation-service.md). Native audio remains unavailable.

Real HTTP tests execute all three fixture decisions, manual override/stale paths,
strict body rejection, bounded oversized predicates and repeated actual collector
captures without changing the profile store. Production-browser tests import and
simulate literal fixtures, collect actual context, and combine a labeled scoped
context fixture with the real evaluator to verify negative unmapped rules stay
unknown. This is application protocol evidence, not native audio qualification.
