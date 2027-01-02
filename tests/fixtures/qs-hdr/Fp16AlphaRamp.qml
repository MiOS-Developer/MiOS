// AI-hint: HDR probe: two small known surfaces with an alpha ramp, captured by the operator proof.
import QtQuick
import org.kde.layershell as LayerShell
// Only these two known 32x16 surfaces may be captured by the operator proof.
// No focus, no input region, no reserved geometry, no wallpaper/session change.
QtObject {
    id: proof
    property Window backdrop: Window {
        id: base
        visible: true
        width: 32; height: 16
        color: "black"
        flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput | Qt.WindowDoesNotAcceptFocus
        LayerShell.Window.scope: "mios-fp16-ramp-backdrop"
        LayerShell.Window.layer: LayerShell.Window.LayerTop
        LayerShell.Window.anchors: LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorRight
        LayerShell.Window.exclusionZone: 0
        LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
        Rectangle { y: 8; width: 32; height: 8; color: "white" }
    }
    property Window overlay: Window {
        id: front
        visible: false
        width: 32; height: 16
        color: "transparent"
        flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput | Qt.WindowDoesNotAcceptFocus
        LayerShell.Window.scope: "mios-fp16-ramp-overlay"
        LayerShell.Window.layer: LayerShell.Window.LayerOverlay
        LayerShell.Window.anchors: LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorRight
        LayerShell.Window.exclusionZone: 0
        LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
        Repeater {
            model: 8
            Rectangle {
                required property int index
                x: index * 4; width: 4; height: 16
                color: Qt.rgba(0.25, 0.25, 0.25, index / 7)
            }
        }
    }
    property Timer lifetime: Timer { interval: 8000; running: true; onTriggered: Qt.quit() }
    Component.onCompleted: {
        if (fp16Bridge.prepare(overlay)) overlay.visible = true
        else Qt.quit()
    }
}
