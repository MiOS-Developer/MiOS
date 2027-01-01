// AI-hint: HDR probe: transparent click-through window drawn into a 16-bit float surface.
import QtQuick
import org.kde.layershell as LayerShell
// Transparent, click-through, noninteractive, no focus nor reservation. Color
// values remain within nominal SDR range until true HDR encoding is proved.
Window {
    id: win
    visible: false
    width: 8; height: 8
    color: "transparent"
    flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput | Qt.WindowDoesNotAcceptFocus
    LayerShell.Window.scope: "mios-fp16-alpha-proof"
    LayerShell.Window.layer: LayerShell.Window.LayerBackground
    LayerShell.Window.anchors: LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorRight
    LayerShell.Window.exclusionZone: 0
    LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
    // Not an HDR luminance test. Fine alpha steps distinguish float alpha from
    // the four representable 2-bit alpha values of HDR10 render targets.
    Repeater {
        model: 8
        Rectangle {
            required property int index
            x: index; width: 1; height: 8
            color: Qt.rgba(0.5, 0.25, 0.125, index / 7)
        }
    }
    Component.onCompleted: {
        if (fp16Bridge.prepare(win)) win.visible=true
        else Qt.quit()
    }
    Timer { interval: 2500; running: true; onTriggered: Qt.quit() }
}
