# Security policy

## Supported versions

Mixyard has not published a stable release yet. Security fixes land on the
`main` branch; once releases exist, only the latest release is supported.

## Reporting a vulnerability

Please **do not open a public issue** for security problems.

Report privately through GitHub's
[private vulnerability reporting](https://github.com/MGRAFF2006/mixyard/security/advisories/new)
("Report a vulnerability" on the repository's **Security** tab). If that
button is not available, open a public issue that only asks for a private
contact channel, without any vulnerability details. Include in your report:

- the affected component (CLI, `mixyard-runtime`, `mixyard-web`, web console,
  `mixyard-control`, desktop app, network transport, a platform adapter)
- the commit or version, your OS, and steps or a proof of concept
- the impact you expect (for example, access from another local user or from
  the network)

You should receive an acknowledgement within 7 days. We will keep you updated
while we investigate and credit you in the advisory unless you prefer
otherwise.

## Security model in brief

- **`mixyard-web` listens on loopback (`127.0.0.1`) only.** Its per-start
  session token and strict `Origin` checks defend against cross-site requests
  from web pages. They are **not** user authentication: any local process can
  use the service. Do not expose the port to other machines through a reverse
  proxy, port forward or tunnel.
- **`mixyard-control`** (in [`control/`](control/README.md)) is the only
  shipped executable that can listen on a non-loopback address. It is off unless
  started with `serve --enable-control` and an exact, locally provisioned
  loopback, private LAN or Tailscale address; wildcard and public addresses are
  refused. It uses TLS 1.3 with locally issued invitations, per-controller
  bearer credentials and scoped view/control/settings permissions, and edits stored
  intent only. It is experimental and not yet qualified for remote use; see
  [remote control](docs/remote-control.md).
- `mixyard-runtime` exposes a private local IPC endpoint (Unix socket or Windows
  named pipe) restricted to the current user.
- The network audio transport authenticates paired peers; production pairing and
  discovery are still being designed (see [docs/ROADMAP.md](docs/ROADMAP.md)).
- No release binaries have been published yet. Build from source as described
  in the [README](README.md); when releases exist, verify downloads against the
  `SHA256SUMS` file attached to the release. Binaries are not code-signed yet.

Reports showing that one of these boundaries can be crossed are especially
welcome.
