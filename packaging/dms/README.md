# Mixyard in the bar of DankMaterialShell

A panel for the bar of [DankMaterialShell](https://github.com/AvengeMedia/DankMaterialShell)
2.1 or newer: every channel with its level, mute, volume and effects switch, a
red microphone while all microphones are muted, and a button that starts or
stops Mixyard. It needs `qt6-websockets`. It talks to Mixyard's local API and
starts nothing by itself. A right click opens the mixer.

```sh
cp -r mixyard ~/.config/DankMaterialShell/plugins/
```

Then enable **Mixyard** in the shell's settings under Plugins and add it to the
bar. Every other desktop has the same mutes and effects switches in the menu
of Mixyard's tray icon.
