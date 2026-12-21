// AI-hint: Cage has no Hyprland window state. Resolve GlassSurface geometry
// and material from the shared theme projection directly on the login seat.
// AI-related: ../quickshell/Glass.qml, ../quickshell/GlassSurface.qml, Theme.qml
pragma Singleton
import QtQuick
import Quickshell

Singleton {
    id: glass
    property Theme theme: Theme {}
    readonly property var design: theme.design
    readonly property real inset: design.inset_px
    readonly property real gap: design.gap_px
    readonly property real panelPad: design.panel_pad_px
    readonly property real hairline: design.hairline_px
    readonly property real cornerPower: design.corner_power
    readonly property color fill: theme.withAlpha(theme.bg, theme.panelOpacity)
    readonly property string rimHex: theme.subtle
    function corner(h) { return Math.min(design.radius_px, Math.max(0, h) / 2) }
    function cornerFor(h) { return corner(h) }
}
