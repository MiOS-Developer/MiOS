// AI-hint: HDR wallpaper proof: an 8 by 8 surface that goes back to SDR shortly after its HDR swapchain was admitted.
import QtQuick
import org.kde.layershell as LayerShell
Window {
    id: win
    visible: false
    width: 8; height: 8
    color: "black"
    flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput
    LayerShell.Window.scope: "mios-wallpaper-hdr-fallback-proof"
    LayerShell.Window.layer: LayerShell.Window.LayerBackground
    LayerShell.Window.anchors: LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorRight
    LayerShell.Window.exclusionZone: 0
    LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone
    Component.onCompleted: {
        if (hdrBridge.prepare(win)) win.visible = true
        else Qt.quit()
    }
    Connections {
        target: hdrBridge
        function onSwapchainChecked(candidate, ok, reference, peak) {
            if (candidate !== win) return
            if (!ok) { Qt.quit(); return }
            fallbackTimer.start()
        }
    }
    Timer {
        id: fallbackTimer
        interval: 1200
        onTriggered: {
            hdrBridge.fallback(win)
            win.color = "red"
        }
    }
    Timer { interval: 4500; running: true; onTriggered: Qt.quit() }
}
