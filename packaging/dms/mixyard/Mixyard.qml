// Mixyard in the bar of DankMaterialShell: every channel's level, mute and effects.
// It talks to the daemon's local API, the one the web UI uses, and starts nothing by itself.
import QtQuick
import QtQuick.Layouts
import QtWebSockets
import Quickshell
import qs.Common
import qs.DCommon.Widgets
import qs.Modules.Plugins
import qs.Services

PluginComponent {
    id: root

    /** Another port: MIXYARD_PORT in the session, as for the daemon. */
    readonly property string address: `127.0.0.1:${Quickshell.env("MIXYARD_PORT") || 6498}`
    property var status: null
    property bool open: false
    property bool starting: false
    readonly property bool running: api.status === WebSocket.Open && status !== null
    readonly property var profile: status?.audio?.profile ?? null

    /** One line of the panel per channel: sources first, then outputs. */
    readonly property var channels: {
        if (!profile) return [];
        const line = (device, output, physical) => {
            const filters = (device.filters ?? []).map(filter => ({id: filter.id, config: status.audio.filter_config[filter.id]}));
            const effects = filters.find(filter => filter.config?.identifier === "Effects" && filter.config.state === "Running");
            const enabled = effects?.config.parameters.find(parameter => parameter.symbol === "enabled");
            return {
                id: device.description.id,
                name: device.description.name,
                output: output,
                volume: !output && physical ? -1 : device.volume,
                muted: output ? device.mute_state === "Muted" : device.mute_states.mute_state.includes("TargetA"),
                effects: effects ? effects.id : "",
                effectsOn: enabled?.value.Bool === true,
                kept: (status.audio.level_attempts ?? {})[device.description.id] ?? 0
            };
        };
        const {sources, targets} = profile.devices;
        return [
            ...sources.physical_devices.map(device => line(device, false, true)),
            ...sources.virtual_devices.map(device => line(device, false, false)),
            ...targets.physical_devices.map(device => line(device, true, true)),
            ...targets.virtual_devices.map(device => line(device, true, false))
        ];
    }
    readonly property bool microphoneMuted: {
        const microphones = profile?.devices.sources.physical_devices ?? [];
        return microphones.length > 0 && microphones.every(device => device.mute_states.mute_state.includes("TargetA"));
    }

    property int nextRequest: 0
    property var statusRequests: ({})
    signal level(string id, int percent)

    function request(data) {
        if (api.status !== WebSocket.Open) return -1;
        const id = nextRequest++;
        api.sendTextMessage(JSON.stringify({id: id, data: data}));
        return id;
    }
    function refresh() {
        const id = request("GetStatus");
        if (id >= 0) statusRequests[id] = true;
    }
    function change(command) {
        request({Pipewire: command});
    }
    function toggleMute(channel) {
        if (channel.output)
            change({SetTargetMuteState: [channel.id, channel.muted ? "Unmuted" : "Muted"]});
        else
            change({[channel.muted ? "DelSourceMuteTarget" : "AddSourceMuteTarget"]: [channel.id, "TargetA"]});
    }
    function setVolume(channel, volume) {
        change({[channel.output ? "SetTargetVolume" : "SetSourceVolume"]: [channel.id, volume]});
    }
    function toggleEffects(channel) {
        // 0 is the effects' own switch.
        change({SetFilterValue: [channel.effects, 0, {Bool: !channel.effectsOn}]});
    }
    function openInterface() {
        Qt.openUrlExternally("http://" + address + "/");
    }
    function start() {
        starting = true;
        giveUp.restart();
        Quickshell.execDetached(["sh", "-c",
            "systemctl --user start mixyard-daemon.service 2>/dev/null ||" +
            " exec \"$(command -v mixyard-daemon || echo \"$HOME/.local/bin/mixyard-daemon\")\" --background"]);
    }
    function stop() {
        Quickshell.execDetached(["sh", "-c",
            "exec \"$(command -v mixyard || echo \"$HOME/.local/bin/mixyard\")\" stop"]);
    }

    WebSocket {
        id: api
        url: "ws://" + root.address + "/api/websocket"
        active: true
        onStatusChanged: status => {
            if (status === WebSocket.Open) {
                root.refresh();
            } else if (status === WebSocket.Closed || status === WebSocket.Error) {
                root.status = null;
                root.statusRequests = ({});
            }
        }
        onTextMessageReceived: text => {
            const message = JSON.parse(text);
            const answers = root.statusRequests[message.id] === true;
            if (message.data?.Status !== undefined) {
                delete root.statusRequests[message.id];
                root.status = message.data.Status;
                root.starting = false;
            } else if (message.data?.Patch !== undefined) {
                changed.start();
            } else if (answers) {
                // The daemon runs, its audio engine not yet.
                delete root.statusRequests[message.id];
                changed.start();
            } else if (message.data?.Pipewire?.Err !== undefined) {
                ToastService.showError("Mixyard", message.data.Pipewire.Err);
                changed.start();
            }
        }
    }
    Timer {
        id: changed
        interval: 150
        onTriggered: root.refresh()
    }
    Timer {
        // While Mixyard does not run this is one refused local connection.
        interval: root.open || root.starting ? 1000 : 10000
        repeat: true
        running: api.status !== WebSocket.Open && api.status !== WebSocket.Connecting
        onTriggered: {
            api.active = false;
            api.active = true;
        }
    }
    Timer {
        id: giveUp
        interval: 15000
        onTriggered: {
            if (!root.starting) return;
            root.starting = false;
            ToastService.showError("Mixyard", "Mixyard did not start. Run `mixyard-daemon --background` in a terminal to see why.");
        }
    }
    WebSocket {
        // Levels cost the daemon a little work, so only while someone looks.
        url: "ws://" + root.address + "/api/websocket/meter"
        active: root.open && root.running
        onTextMessageReceived: text => {
            const reading = JSON.parse(text);
            if (reading.percent !== undefined) root.level(reading.id, reading.percent);
        }
    }

    popoutWidth: 400
    popoutHeight: 560
    pillRightClickAction: () => root.openInterface()
    horizontalBarPill: Component {
        DIcon {
            name: root.running && root.microphoneMuted ? "mic_off" : "graphic_eq"
            color: !root.running ? Theme.surfaceVariantText : root.microphoneMuted ? Theme.error : Theme.widgetIconColor
            size: root.iconSize
        }
    }
    verticalBarPill: horizontalBarPill

    popoutContent: Component {
        PopoutComponent {
            id: popout
            headerText: "Mixyard"
            headerActions: Component {
                Row {
                    DActionButton {
                        visible: root.running
                        iconName: "power_settings_new"
                        tooltipText: "Stop Mixyard and remove its devices"
                        onClicked: root.stop()
                    }
                    DActionButton {
                        visible: root.running
                        iconName: "open_in_new"
                        tooltipText: "Open the mixer"
                        onClicked: {
                            if (popout.closePopout) popout.closePopout();
                            root.openInterface();
                        }
                    }
                }
            }
            Component.onCompleted: root.open = true
            Component.onDestruction: root.open = false
            Connections {
                target: popout.parentPopout
                function onShouldBeVisibleChanged() {
                    root.open = popout.parentPopout.shouldBeVisible;
                }
            }

            Column {
                visible: !root.running
                width: parent.width
                spacing: Theme.spacingM
                StyledText {
                    width: parent.width
                    text: root.starting ? "Starting…" : "Mixyard is off. Your sound works as it does without it."
                    color: Theme.surfaceVariantText
                    wrapMode: Text.WordWrap
                }
                DButton {
                    text: "Start Mixyard"
                    iconName: "play_arrow"
                    enabled: !root.starting
                    onClicked: root.start()
                }
            }

            DFlickable {
                visible: root.running
                width: parent.width
                height: Math.min(contentHeight, root.popoutHeight - popout.headerHeight)
                contentHeight: list.implicitHeight
                clip: true

                Column {
                    id: list
                    width: parent.width
                    spacing: Theme.spacingM

                    Repeater {
                        // By count, so a line keeps its slider while a value of it changes.
                        model: root.channels.length
                        delegate: Column {
                            id: line
                            required property int index
                            readonly property var channel: root.channels[index] ?? ({name: "", volume: -1, effects: "", kept: 0})
                            property int percent: 0
                            width: list.width
                            spacing: 2

                            StyledText {
                                visible: line.index === 0 || (line.channel.output === true && root.channels[line.index - 1]?.output === false)
                                topPadding: line.index === 0 ? 0 : Theme.spacingM
                                text: line.channel.output ? "Outputs" : "Sources"
                                color: Theme.surfaceVariantText
                                font.pixelSize: Theme.fontSizeSmall
                            }
                            RowLayout {
                                width: parent.width
                                spacing: Theme.spacingS
                                DActionButton {
                                    iconName: line.channel.output ? (line.channel.muted ? "volume_off" : "volume_up")
                                        : line.channel.volume < 0 ? (line.channel.muted ? "mic_off" : "mic")
                                        : (line.channel.muted ? "music_off" : "music_note")
                                    iconColor: line.channel.muted ? Theme.error : Theme.surfaceText
                                    tooltipText: line.channel.muted ? "Unmute" : "Mute"
                                    onClicked: root.toggleMute(line.channel)
                                }
                                Column {
                                    Layout.fillWidth: true
                                    spacing: 4
                                    StyledText {
                                        width: parent.width
                                        text: line.channel.name + (line.channel.kept > 0 ? "  ·  level kept" : "")
                                        color: line.channel.muted ? Theme.surfaceVariantText : Theme.surfaceText
                                        elide: Text.ElideRight
                                    }
                                    Rectangle {
                                        width: parent.width
                                        height: 4
                                        radius: 2
                                        color: Theme.surfaceLight
                                        Rectangle {
                                            width: parent.width * Math.min(100, line.percent) / 100
                                            height: parent.height
                                            radius: 2
                                            color: line.percent > 100 ? Theme.error : Theme.primary
                                            Behavior on width { NumberAnimation { duration: 90 } }
                                        }
                                    }
                                }
                                DActionButton {
                                    visible: line.channel.effects !== ""
                                    iconName: "auto_fix_high"
                                    iconColor: line.channel.effectsOn ? Theme.primary : Theme.surfaceVariantText
                                    tooltipText: line.channel.effectsOn ? "Switch effects off" : "Switch effects on"
                                    onClicked: root.toggleEffects(line.channel)
                                }
                            }
                            DSlider {
                                visible: line.channel.volume >= 0
                                width: parent.width
                                height: 32
                                minimum: 0
                                maximum: 100
                                unit: "%"
                                value: line.channel.volume
                                onSliderValueChanged: volume => root.setVolume(line.channel, volume)
                            }
                            Connections {
                                target: root
                                function onLevel(id, percent) {
                                    if (id === line.channel.id) line.percent = percent;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
