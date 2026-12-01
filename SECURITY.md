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
  desktop app, network transport, a platform adapter)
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
- `mixyard-runtime` exposes a private local IPC endpoint (Unix socket or Windows
  named pipe) restricted to the current user.
- The network audio transport authenticates paired peers; production pairing and
  discovery are still being designed (see [docs/ROADMAP.md](docs/ROADMAP.md)).
- Release binaries are currently **unsigned**. Verify downloads against the
  published `SHA256SUMS`.

Reports showing that one of these boundaries can be crossed are especially
welcome.
