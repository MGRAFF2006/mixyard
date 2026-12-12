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

- the affected component (`mixyard-daemon` and its web UI or API, the
  `mixyard` CLI, `mixyard-client`, the core library)
- the commit or version, your OS, and steps or a proof of concept
- the impact you expect (for example, access from another local user or from
  the network)

You should receive an acknowledgement within 7 days. We will keep you updated
while we investigate and credit you in the advisory unless you prefer
otherwise.

## Security model in brief

- **The engine's control API listens on loopback (`127.0.0.1:6498`) only.**
  Its `Host` and `Origin` checks defend against DNS rebinding and cross-site
  requests from web pages. They are **not** user authentication: any local
  process can use the API until the API requires an access token (see the
  [roadmap](docs/ROADMAP.md)). Do not expose the port to other machines
  through a reverse proxy, port forward or tunnel.
- The engine's local socket (`$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket`)
  is restricted to the current user; `mixyard stop` works only there.
- Real microphones are captured only after consent and real outputs play only
  while armed, per device and per engine session.
- No release binaries have been published yet. Build from source as described
  in the [README](README.md); when releases exist, verify downloads against the
  `SHA256SUMS` file attached to the release. Binaries are not code-signed yet.

Reports showing that one of these boundaries can be crossed are especially
welcome.
