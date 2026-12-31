// AI-hint: The wallpaper of the test output HEADLESS-DESK in the 3D room's picture tests: a run from one colour at the left to another at the right.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/room.rs, usr/share/mios/wallpaper/Host.qml
import QtQuick
import org.kde.layershell as LayerShell
Window {
    id: w
    readonly property var colours: Qt.application.arguments[Qt.application.arguments.length - 1].split(",")
    visible: false
    width: 1920; height: 1080
    LayerShell.Window.wantsToBeOnActiveScreen: false
    LayerShell.Window.scope: "mios-wallpaper"
    LayerShell.Window.layer: LayerShell.Window.LayerBackground
    LayerShell.Window.anchors: LayerShell.Window.AnchorTop | LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorLeft | LayerShell.Window.AnchorRight
    LayerShell.Window.exclusionZone: -1
    LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
    Rectangle {
        anchors.fill: parent
        gradient: Gradient {
            orientation: Gradient.Horizontal
            GradientStop { position: 0; color: w.colours[0] }
            GradientStop { position: 1; color: w.colours[1] }
        }
    }
    Component.onCompleted: {
        for (const s of Qt.application.screens) if (s.name === "HEADLESS-DESK") w.screen = s
        w.visible = true
    }
}
