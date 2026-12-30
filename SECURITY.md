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

- **The engine's control API listens on loopback only (`127.0.0.1`, port
  6498 unless you choose another).**
  On `[::1]` it only sends an opened page to that address.
  Its `Host` and `Origin` checks defend against DNS rebinding and cross-site
  requests from web pages. It answers only connections that the kernel lists
  as owned by the user who runs the daemon; every process of that user can use
  it. Root and container users that stand for another user of the host are
  refused. Not covered:
  - Another local user who takes port 6498 while the daemon is stopped can
    serve a false page to your browser. An open Mixyard tab connects to it by
    itself, and once the daemon runs again that page can control it. On a
    computer you share, close Mixyard's tabs before you stop the daemon.
  - A reverse proxy, port forward or tunnel that you run (`ssh -L`, `ssh -D`)
    connects as you, for whoever uses it. Do not expose the port that way.
  - Another local user can still slow the daemon down with many connections.
- The engine's local socket (`$XDG_RUNTIME_DIR/mixyard-daemon/daemon.socket`)
  is restricted to the current user; `mixyard stop` works only there.
- Real microphones are captured only after consent and real outputs play only
  while armed, per device and per engine session. A start of the audio engine
  begins without any. Mixyard then allows a device by itself only if all of
  this holds:
  - You allowed that device before, and "Allow at every start" is on for it.
    For outputs it is on from the first time you arm one. For microphones it is
    off until you switch it on; Mixyard then listens from every start on.
  - It is for certain the same device: its node name and direction, and its
    Bluetooth address or its USB port with vendor, product and serial number
    (built-in cards: their place in the computer, and their ids if they have
    any). Two devices of one name, other hardware under the name, a USB
    device at another port and a device that tells nothing about itself are not
    used until you say so.
  - It is the same computer. A profile copied to another one brings no device.

  Revoking, disarming or detaching a device ends this for it, and is on disk
  before the command answers; if saving fails, the answer says so. `mixyard
  status` and the web UI name the devices in use without a question.
  This protects from mix-ups, not from your own programs: PipeWire reports the
  identity, any program of yours can make a node with the same one, and can
  use the control API as you do.
- Mixyard opens an input device only while you let it handle the buttons of an
  output (`mixyard media-keys`, off at first), only the one that belongs to the
  attached headset or speaker, and never one with letter keys. It logs which
  of its buttons did what, and nothing about other keys. The group `input`,
  which this needs on most systems, lets all of your programs read every
  keyboard; Mixyard does not add you to it.
- No release binaries have been published yet. Build from source as described
  in the [README](README.md); when releases exist, verify downloads against the
  `SHA256SUMS` file attached to the release. Binaries are not code-signed yet.

Reports showing that one of these boundaries can be crossed are especially
welcome.
