// AI-hint: Bottom-edge strip of the dock. Pointer contact on its lowest [theme.shell].dock_reveal_px reveals the
// auto-hidden dock, and while that is its job it holds one edge margin of exclusive zone so tiled windows stop the
// same distance from the bottom as from the top bar. It is also the SENSOR of the touchscreen gesture
// touch:edge:bottom:up (one contact that starts on the strip and ends at least swipeDistance above it): it emits
// edgeSwipe() and decides nothing else. Which row that gesture runs, and in which input context, is the
// compositor's policy (MIOS_INPUT_POLICY.gesture in the generated hyprland.lua); Sidebar.qml arms the sensor only
// when a [[keybindings.global.bindings]] row's `touch` column states the gesture, so "none" leaves no touch strip.
// AI-related: usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/mios.toml [theme.shell].dock_reveal_px,
// usr/share/mios/mios.toml [[keybindings.global.bindings]], tools/native/mios-gen/src/global_bindings.rs
import QtQuick
import Quickshell as QS
import Quickshell.Wayland

QS.PanelWindow {
    id: zone
    required property QtObject theme
    // Pointer reveal (auto-hide, or the reveal over a fullscreen window).
    property bool active: true
    property bool hovered: false
    // Over a fullscreen window: no exclusive zone (the fullscreen window keeps its size). The strip always
    // sits on the overlay layer, above fullscreen windows: a layer switch at the moment it maps is not
    // reliably applied, and a 2 px transparent input strip loses nothing by being on top.
    property bool overlay: false
    // Touch sensor. The strip is then touchHeight tall (the gap under the dock), except over a fullscreen
    // window, where it stays the reveal height so the window keeps every other pixel of its bottom edge.
    property bool touchEdge: false
    property real touchHeight: theme.edgeMargin
    property real swipeDistance: theme.dockHeight
    signal edgeSwipe()
    readonly property int revealHeight: Math.max(1, theme.dockRevealPx)
    WlrLayershell.namespace: "mios-dock-hotzone"
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.layer: WlrLayer.Overlay
    anchors.bottom: true
    anchors.left: true
    anchors.right: true
    implicitHeight: touchEdge && !overlay ? Math.max(revealHeight, Math.round(touchHeight)) : revealHeight
    // Reveal strip: one edge margin (none over a fullscreen window). Touch sensor alone: -1, so the strip
    // reserves nothing and sits at the screen edge, under the dock's own reserved row, instead of above it.
    exclusiveZone: active ? (overlay ? 0 : theme.edgeMargin) : -1
    visible: active || touchEdge
    color: "transparent"
    onVisibleChanged: if (!visible) hovered = false
    onActiveChanged: if (!active) hovered = false
    // Fully transparent but still a real input region: the compositor delivers pointer enter and touch down here.
    Item {
        anchors.fill: parent
        Item {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            height: zone.revealHeight
            HoverHandler {
                enabled: zone.active
                onHoveredChanged: zone.hovered = zone.active && hovered
            }
        }
        MultiPointTouchArea {
            id: touch
            anchors.fill: parent
            enabled: zone.touchEdge
            mouseEnabled: false
            minimumTouchPoints: 1
            maximumTouchPoints: 5
            property int down: 0         // contacts on the strip now
            property bool single: false  // this gesture has been one contact since its first touch down
            function reset() { down = 0; single = false }
            onEnabledChanged: reset()
            onPressed: (points) => {
                single = down === 0 && points.length === 1
                down += points.length
            }
            // A cancelled sequence (the compositor took the touch, or the grab was lost) is never a swipe.
            onCanceled: (points) => reset()
            onReleased: (points) => {
                down = Math.max(0, down - points.length)
                if (down !== 0) return
                const one = single && points.length === 1
                single = false
                if (!one) return
                const up = points[0].startY - points[0].y
                const across = Math.abs(points[0].x - points[0].startX)
                if (up >= zone.swipeDistance && up > across) zone.edgeSwipe()
            }
        }
    }
}
