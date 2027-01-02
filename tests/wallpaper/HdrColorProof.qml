// AI-hint: HDR wallpaper proof: an 8 by 8 surface that draws known colours once the output has an HDR swapchain.
import QtQuick
import org.kde.layershell as LayerShell
Window {
    id: win
    visible: false
    width: 8; height: 8
    color: "black"
    flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput
    LayerShell.Window.scope: "mios-wallpaper-hdr-color-proof"
    LayerShell.Window.layer: LayerShell.Window.LayerBackground
    LayerShell.Window.anchors: LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorRight
    LayerShell.Window.exclusionZone: 0
    LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
    property bool ready: false
    property real reference: 0
    property real peak: 0
    Component.onCompleted: {
        if (hdrBridge.prepare(win)) win.visible = true
        else Qt.quit()
    }
    Connections {
        target: hdrBridge
        function onSwapchainChecked(candidate, ok, reference, peak) {
            if (candidate !== win) return
            if (!ok) { Qt.quit(); return }
            win.reference=reference
            win.peak=peak
            win.ready=true
            win.update()
        }
    }
    ShaderEffect {
        visible: win.ready
        anchors.fill: parent
        blending: false
        property real u_reference: win.reference
        property real u_peak: win.peak
        fragmentShader: Qt.resolvedUrl("hdr-color-proof.frag.qsb")
    }
    Timer {
        interval: 4000
        running: true
        onTriggered: Qt.quit()
    }
}
