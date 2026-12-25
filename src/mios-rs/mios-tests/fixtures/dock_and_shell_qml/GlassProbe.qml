// AI-hint: Reads what the shell's glass, its mobile window tabs and its output verdicts resolve to, without opening a window, and prints one PROBE line of JSON.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs, usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/Mobile.qml, usr/share/mios/quickshell/ControlsTab.qml
import QtQuick
import Quickshell as QS
import "." as MiOS

QS.ShellRoot {
    id: probe
    Component { id: panel; MiOS.PanelWindow {} }
    Component { id: dock; MiOS.Sidebar {} }
    Component { id: tab; MiOS.ControlsTab { tabWidth: MiOS.Glass.mobileTabWidth; rowHeight: MiOS.Glass.barHeight; windowRadius: MiOS.Glass.rounding } }
    property int settled: 0
    property int waited: 0
    // The first surfaces take their layer name at creation, so the very first read must already be right.
    // A binding would follow a late answer, so this is a copy.
    property var first: null
    Component.onCompleted: first = verdict()
    function verdict() {
        const phone = "HEADLESS-MIOS-RDP", desk = "HDMI-A-1"
        return { phone: MiOS.Mobile.layerNamespace("mios-topbar", phone), dock: MiOS.Mobile.layerNamespace("mios-dock", phone),
                 desk: MiOS.Mobile.layerNamespace("mios-topbar", desk), unknown: MiOS.Mobile.layerNamespace("mios-topbar", "NOPE-1"),
                 effects: MiOS.Glass.profileFor(phone), desk_effects: MiOS.Glass.profileFor(desk),
                 mobile: MiOS.Mobile.isMobile(phone), desk_mobile: MiOS.Mobile.isMobile(desk),
                 controls: (MiOS.Mobile.config.window_controls || []).length }
    }
    function fillOf(dot) { for (const c of dot.children) if (c.objectName === "dotFill") return String(c.color); return "" }
    Timer {
        interval: 20
        running: true
        repeat: true
        onTriggered: {
            if (++probe.waited < 2000 && (MiOS.Glass.reader.running || ++probe.settled < 10)) return
            running = false
            const g = MiOS.Glass, close = tab.createObject(null, { button: g.closeButton }), menu = tab.createObject(null, { button: g.menuButton })
            const cases = JSON.parse(QS.Quickshell.env("PROBE_STATES")) || []
            console.warn("PROBE " + JSON.stringify({ first: probe.first, panel: panel.status === Component.Ready, dock: dock.status === Component.Ready,
                loaded: g.loaded, fill: String(close.fill), corner: close.rc, fillet: close.rf, tab_w: close.box.width, tab_h: close.box.height,
                touch: g.touchTarget, close: fillOf(close.dot), close_size: close.dot.width, menu: fillOf(menu.dot), menu_size: menu.dot.width,
                dot_x: menu.dot.x, icon: String(g.closeButton.iconColor), menu_icon: String(g.menuButton.iconColor), rounding: g.rounding,
                inset: g.mobileTabInset(g.barHeight, g.rounding),
                states: cases.map(s => { MiOS.Mobile.parse(JSON.stringify(s)); return probe.verdict() }) }))
            Qt.quit()
        }
    }
}
