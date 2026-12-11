# Mixyard desktop

The Tauri 2 shell mounts the current `apps/web` Vue console and its routing,
profiles, inspection and DSP/channel/delay workflows. There is no second desktop
mixer model. The desktop supplies a bounded native transport to the local service
through `Api(fetcher)`; the console owns its session epochs, revisions and
stored-intent guards.

## Run

Build/launch the independent `mixyard-web` service separately, using the built web
or desktop assets, then run `pnpm tauri dev` or the packaged desktop executable.
The default native transport connects only to `127.0.0.1:6499`. To use another
explicit local service port, set `MIXYARD_WEB_PORT` to a nonzero numeric port before
starting the desktop. The app never starts or stops a runtime or service.
Browser-only Vite preview requires its own same-origin API; it does not substitute
fixture state when the service is absent.

The native bridge permits exact local console API routes, bounded JSON strings
and the local CSRF token. It rejects arbitrary origins, redirects, bearer headers,
other routes, shell commands and filesystem paths. Request serialization
is preserved, including DSP integer precision. At most four blocking operations
are admitted, with bounded response/header sizes and a ten-second transport
deadline. A timeout or cancelled completion never causes an automatic write retry;
refresh and review the owning store first.

The shell manages only the local service; there is no remote or paired device
control. Live native audio mute is disabled; all editable routing/profile levels
are stored intent, not applied audio.

## Windows, macOS and Linux lifecycle

The tray/menu bar offers a local service status label, Open Mixer, a compact
window, Profiles (opening the same shared console), unavailable live mute, Close
and Quit UI. Compact/full use the same webview, preserving the draft.
Closing or quitting is checked against unsaved drafts before the UI exits.
A separate read-only local lifecycle diagnostics subscription never retargets
console edits or grants audio control.

On Windows and Linux, Close exits the UI, leaving services/runtime independent.
On macOS, Close hides the window; Dock reopen and Open Mixer restore it. Quit UI
exits the interface on all three platforms. Tray object creation does not prove
visibility, Explorer recovery, Dock behavior or assistive technology support.

Linux uses Tauri's StatusNotifier/AppIndicator menu where a host is available.
KDE, GNOME, Wayland and X11 need separate host qualification. No GNOME extension
is assumed or installed. Linux tray mouse events are not used for anchored panels;
Open compact controls opens the same ordinary window in compact mode. Without a tray,
full/compact windows and the headless CLI remain usable. Launch with
`MIXYARD_DESKTOP_NO_TRAY=1` to explicitly disable tray construction. There is no
autostart, OS-default, service installation or runtime shutdown side effect.

## Build and installer qualification

Install locked dependencies in both `apps/desktop` and `apps/web` before running
`pnpm check` in the desktop directory; shared Node regressions resolve Vue from
the web package. Hosted checks install both locks without downloading browsers.

Pull-request CI (`consoles` job) runs `pnpm check`/`pnpm build` here and the
std-only native HTTP boundary tests. The nightly `desktop-native` job builds the
locked release shell on Ubuntu 24.04, runs the owned Xvfb/WebKit shared-console
and runtime-survival harness in [`tests/desktop-native`](../../tests/desktop-native/README.md),
and generates unsigned deb/AppImage packages with
`tauri bundle --no-sign --no-binary-patching`; `packages.py` records their sizes
and SHA-256 in `package-manifest.json`, uploaded with the job's results. These
are CI checks, not published releases. Windows and macOS shell builds are not
run until those platforms return to the roadmap.

Still unverified: physical SNI hosts, Wayland/X11 desktops, installation,
upgrade and rollback, assistive technology, native audio, and gap-free runtime
survival under load.

The local loopback console session and the independent lifecycle diagnostics stay
separate.
