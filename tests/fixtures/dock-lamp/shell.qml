// AI-hint: A window-less shell that reports five made-up outputs and two launches, one too old, to the real DockLamp.qml.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/lamp.rs, usr/share/mios/quickshell/DockLamp.qml
import QtQuick
import Quickshell

ShellRoot {
    function icon(id, name, scale) { return { kind: "icon", app_id: id, desktop_id: id + ".desktop", classes: [id, name], scale: scale || 1 } }
    function output(name, x, w, h, ui, visible, tiles) {
        DockLamp.setOutput(name, DockLamp.computeOutputGeometry({ monX: x, monY: 0, screenLogicalW: w, screenLogicalH: h, ui: ui,
            edgeMargin: 8, dockHeight: 56, dockRevealPx: 2, visible: visible, edge: "bottom", tiles: [{ kind: "drawer", scale: 1 }].concat(tiles) }))
    }
    Component.onCompleted: {
        const desk = scale => [icon("mios-terminal", "Alacritty", scale), icon("mios-zen", "zen"),
            icon("org.gnome.Nautilus", "nautilus"), icon("org.gnome.Software", "software")]
        const phone = [icon("mios-terminal", "Alacritty"), { kind: "minimized", address: "0xdeadbeef01", scale: 1 }]
        output("DESK", 0, 1920, 1080, 1, true, desk(1))
        output("HOVER", 0, 1920, 1080, 1, true, desk(1.15))
        output("HIDDEN", 0, 1920, 1080, 1, false, desk(1))
        output("PHONE", 2000, 432, 936, 1, true, phone)
        output("REMOTE-PHONE", 3000, 1100, 2080, 2.5, true, phone)
        DockLamp.pendingLaunches = [{ id: "old", time_ms: Date.now() - 15000, app_id: "stale.app", desktop_id: "stale.app.desktop",
            classes: ["stale.app"], output: "DESK", rect: [880, 1016, 48, 56] }]
        DockLamp.recordLaunch({ id: "org.gnome.Nautilus.desktop", appId: "org.gnome.Nautilus", startupClass: "nautilus" }, "DESK", [992, 1016, 48, 56])
        DockLamp.flushDockWrite()
    }
}
