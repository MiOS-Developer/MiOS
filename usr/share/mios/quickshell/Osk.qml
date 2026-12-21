// AI-hint: The MiOS glass keyboard over a focused text field: one bottom overlay per output, shown on the focused output
// while the shell's keyboard state (Config.qml: auto on text-field focus without a typing keyboard, or the manual
// toggle) says so. It never takes keyboard focus, so the text field keeps it and typed text goes through the seat's
// input method (OskBridge.qml). A controller drives its highlight only through OskBridge's control signal, i.e. the
// presses mios-inputd routed to the keyboard; nothing here sends arrow keys to the window behind it.
// AI-related: usr/share/mios/quickshell/OskBridge.qml, KeyboardLayout.qml, VirtualKeyboard.qml, Config.qml,
// tools/native/mios-inputd/src/osk.rs, usr/share/mios/mios.toml [desktop.dock.osk]
import QtQuick
import Quickshell as QS
import Quickshell.Wayland
import Quickshell.Hyprland
import "." as MiOS

QS.PanelWindow {
    id: win
    property QtObject bridge: null
    property bool shown: false
    signal closeRequested()
    readonly property bool focusedOutput: !!(screen && Hyprland.focusedMonitor && Hyprland.focusedMonitor.name === screen.name)
    visible: shown && focusedOutput
    anchors.bottom: true
    anchors.left: true
    anchors.right: true
    implicitHeight: Math.max(160, Math.round((screen ? screen.height : 720) * MiOS.DockConfig.oskOverlayFraction))
    color: "transparent"
    // Windows make room above the keyboard, so the field being typed into stays visible ([desktop.dock.osk]).
    exclusiveZone: MiOS.DockConfig.oskOverlayReserves ? implicitHeight : 0
    WlrLayershell.namespace: "mios-osk"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None

    MiOS.VirtualKeyboard {
        id: keys
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: MiOS.Glass.gap
        width: Math.min(parent.width - 2 * MiOS.Glass.gap, MiOS.DockConfig.oskOverlayMaxWidth)
        height: parent.height - 2 * MiOS.Glass.gap
        imBridge: win.bridge
        navActive: win.visible && !!win.bridge && win.bridge.routed
    }

    // Held directions and Backspace repeat with [desktop.dock.osk].nav_repeat_ms; a release or hiding stops them.
    property string held: ""
    function step(name) {
        if (name === "backspace") keys.backspace()
        else keys.navigate(name)
    }
    Timer {
        id: repeater
        repeat: true
        onTriggered: {
            if (!win.visible || !win.held) { stop(); win.held = ""; return }
            win.step(win.held)
            interval = MiOS.DockConfig.oskRepeat[1]
        }
    }
    onVisibleChanged: if (!visible) { repeater.stop(); held = "" }
    Connections {
        target: win.bridge
        function onControl(name, pressed) {
            if (!win.visible) return
            if (!pressed) {
                if (name === win.held) { repeater.stop(); win.held = "" }
                return
            }
            if (["up", "down", "left", "right", "backspace"].indexOf(name) >= 0) {
                win.step(name)
                win.held = name
                repeater.interval = MiOS.DockConfig.oskRepeat[0]
                repeater.restart()
            } else if (name === "activate") keys.activateFocused()
            else if (name === "space") keys.character(" ", "space")
            else if (name === "close") win.closeRequested()
        }
    }
}
