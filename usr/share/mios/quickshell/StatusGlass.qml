// AI-hint: The status island's glass on a phone's screen (PanelWindow.qml headerOn): one outline of a full-width band from
// the screen's top edge down past the phone's own clock, signal and battery, and the island's row hanging from it. The row
// keeps its place between the window-controls tabs (rowX / rowWidth, animated by the island), so the outline narrows and
// widens with it: the band's outer corners are convex, the band meets the row in concave fillets, the row's own corners are
// the island's. With the row as wide as the band the shoulders vanish and one panel with round lower corners remains.
// Corner rules from Glass.qml; the fill is the shell's colour layer, the glass behind it the compositor's.
// AI-related: usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Glass.qml,
// usr/share/mios/quickshell/ControlsTab.qml, usr/share/mios/mios.toml [desktop.mobile.status_area]
import QtQuick
import QtQuick.Shapes

Item {
    id: sg
    property real band: 0        // height of the band; the row is the rest of the item
    property real rowX: 0
    property real rowWidth: 0
    readonly property real row: Math.max(0, height - band)
    readonly property bool hasRow: rowWidth > 1 && row > 0
    readonly property real x0: hasRow ? Math.max(0, rowX) : width / 2
    readonly property real x1: hasRow ? Math.min(width, rowX + rowWidth) : width / 2
    readonly property real drop: hasRow ? row : 0
    readonly property real rc: Math.min(Glass.corner(row), (x1 - x0) / 2, drop)
    // a shoulder (left, right): its fillet into the row and its outer corner share the room beside the row
    function fillet(room) { return Math.max(0, Math.min(Glass.tabFillet(row, Glass.rounding), drop - rc, room / 2)) }
    function corner(room) { return Math.max(0, Math.min(Glass.corner(row), room - fillet(room), band)) }
    readonly property real fl: fillet(x0)
    readonly property real fr: fillet(width - x1)
    readonly property real cl: corner(x0)
    readonly property real cr: corner(width - x1)

    Shape {
        anchors.fill: parent
        visible: sg.width > 0 && sg.band > 0
        preferredRendererType: Shape.CurveRenderer
        ShapePath {
            fillColor: Glass.fill
            strokeWidth: -1
            startX: 0; startY: 0
            PathLine { x: sg.width; y: 0 }
            PathLine { x: sg.width; y: sg.band - sg.cr }
            PathArc { x: sg.width - sg.cr; y: sg.band; radiusX: Math.max(0.01, sg.cr); radiusY: Math.max(0.01, sg.cr) }
            PathLine { x: sg.x1 + sg.fr; y: sg.band }
            PathArc { x: sg.x1; y: sg.band + sg.fr; radiusX: Math.max(0.01, sg.fr); radiusY: Math.max(0.01, sg.fr); direction: PathArc.Counterclockwise }
            PathLine { x: sg.x1; y: sg.band + sg.drop - sg.rc }
            PathArc { x: sg.x1 - sg.rc; y: sg.band + sg.drop; radiusX: Math.max(0.01, sg.rc); radiusY: Math.max(0.01, sg.rc) }
            PathLine { x: sg.x0 + sg.rc; y: sg.band + sg.drop }
            PathArc { x: sg.x0; y: sg.band + sg.drop - sg.rc; radiusX: Math.max(0.01, sg.rc); radiusY: Math.max(0.01, sg.rc) }
            PathLine { x: sg.x0; y: sg.band + sg.fl }
            PathArc { x: sg.x0 - sg.fl; y: sg.band; radiusX: Math.max(0.01, sg.fl); radiusY: Math.max(0.01, sg.fl); direction: PathArc.Counterclockwise }
            PathLine { x: sg.cl; y: sg.band }
            PathArc { x: 0; y: sg.band - sg.cl; radiusX: Math.max(0.01, sg.cl); radiusY: Math.max(0.01, sg.cl) }
            PathLine { x: 0; y: 0 }
        }
    }
}
