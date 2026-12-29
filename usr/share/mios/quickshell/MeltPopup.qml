// AI-hint: A popup that grows from the drawn HUD island or the selected dock tile (Emerge.qml). Rendered as a
// WlrLayershell overlay PanelWindow on NotifModel.layerNamespace so the compositor's hyprglass pass draws
// the global glass material (blur, refraction, fresnel rim, bevel and top specular highlight) across the
// entire morph and at rest. The panel sits directly below the bar, centered on the island. Trigger alignment ("center",
// "left" or "right") is the fallback without a visible island. hostScreenX defaults to a horizontally centred bar (the status
// island); hosts placed elsewhere (the top-left app menus) set it, and hostHeight, themselves.
// AI-related: usr/share/mios/quickshell/Emerge.qml, usr/share/mios/quickshell/PanelWindow.qml,
// usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/NotifModel.qml
import QtQuick
import Quickshell as QS
import Quickshell.Wayland

QS.PanelWindow {
    id: mp
    required property QtObject theme
    required property Item trigger
    property bool open: false
    property bool passive: false   // an informational shade must never capture pointer input
    property string align: "center"
    property real panelWidth: Glass.bar
    property real panelHeight: Glass.bar
    property real gap: Glass.gap                    // one gap below the bar it grows out of (design language)
    property int duration: 200
    property var motionSpline: DockConfig.expandSpline
    property real maxStepMs: 0
    property real triggerRadius: trigger ? Glass.corner(Math.min(trigger.width, trigger.height)) : 0
    property real panelRadius: Glass.panelRadius(panelWidth, panelHeight)
    default property alias content: emerge.content
    readonly property alias progress: emerge.progress
    readonly property alias shown: emerge.shown
    // A preview's options can change the visible height inside a single full-size envelope.
    property real bodyHeight: toScreenRect.height
    readonly property rect glassRect: Qt.rect(emerge.glass.x, emerge.glass.y, emerge.glass.width, emerge.glass.height)

    component AnchorSpec: QtObject {
        property var window: null
    }
    readonly property AnchorSpec anchor: AnchorSpec {}
    property var host: anchor.window
    property real hostHeight: host ? host.height : Glass.bar
    property real hostScreenX: host ? (typeof host.hudScreenX === "number" ? host.hudScreenX
        : (host.mobile ? 0 : (host.screen ? (host.screen.width - host.width) / 2 : 0))) : 0
    property real hostScreenY: host && host.margins ? host.margins.top : Glass.gap
    readonly property real screenWidth: host && host.screen ? host.screen.width : panelWidth + 2 * Glass.gap
    // Trigger rectangle in the bar window's coordinates.
    // mapToItem() is not reactive: touch the geometry that moves the trigger (and `open`, so every
    // opening re-reads it) to keep the mapping current.
    readonly property rect trigRect: {
        if (!trigger) return Qt.rect(0, 0, Glass.bar, Glass.bar)
        const deps = [open, trigger.x, trigger.y, trigger.width, trigger.height,
                      trigger.parent ? trigger.parent.x : 0, trigger.parent ? trigger.parent.width : 0,
                      host ? host.width : 0, host ? host.height : 0]
        if (!deps.length) return Qt.rect(0, 0, Glass.bar, Glass.bar)
        const p0 = trigger.mapToItem(null, 0, 0)
        const p1 = trigger.mapToItem(null, trigger.width, trigger.height)
        return Qt.rect(p0.x, p0.y, Math.max(1, p1.x - p0.x), Math.max(1, p1.y - p0.y))
    }
    readonly property point trig: Qt.point(trigRect.x, trigRect.y)
    readonly property real wantX: align === "right" ? trigRect.x + trigRect.width - panelWidth
                                : align === "left" ? trigRect.x
                                : trigRect.x + trigRect.width / 2 - panelWidth / 2
    readonly property real popupX: Math.max(Glass.gap - hostScreenX,
                                            Math.min(wantX, screenWidth - hostScreenX - panelWidth - Glass.gap))
    readonly property rect fromScreenRect: Qt.rect(Math.round(hostScreenX + trigRect.x), Math.round(hostScreenY + trigRect.y),
                                                   Math.max(1, Math.round(trigRect.width)), Math.max(1, Math.round(trigRect.height)))
    // Retain fromScreenRect as the real control hit box. Use the same output-local
    // island as Notifications for the visual origin and never take input over the bar.
    readonly property var drawn: host && host.screen ? ShellGeometry.drawnIslands[host.screen.name] : null
    readonly property bool fromHud: !!drawn && drawn.shown && drawn.width > 0 && drawn.height > 0
    // A dock tile supplies explicit output-local bounds. The HUD uses the drawn island.
    property rect sourceRect: fromHud
        ? Qt.rect(Math.round(drawn.x), Math.round(drawn.y), Math.round(drawn.width), Math.round(drawn.height))
        : fromScreenRect
    property rect toScreenRect: {
        const w = Math.max(1, Math.round(panelWidth))
        const h = Math.max(1, Math.round(panelHeight))
        const x = fromHud ? drawn.x + (drawn.width - w) / 2 : hostScreenX + popupX
        const y = fromHud ? drawn.y + drawn.height : hostScreenY + hostHeight
        return Qt.rect(Math.round(Math.max(Glass.gap, Math.min(x, screenWidth - w - Glass.gap))), Math.round(y + gap), w, h)
    }
    readonly property rect morphBox: {
        const x0 = Math.min(sourceRect.x, toScreenRect.x)
        const y0 = Math.min(sourceRect.y, toScreenRect.y)
        const x1 = Math.max(sourceRect.x + sourceRect.width, toScreenRect.x + toScreenRect.width)
        const y1 = Math.max(sourceRect.y + sourceRect.height, toScreenRect.y + toScreenRect.height)
        return Qt.rect(x0, y0, Math.max(1, x1 - x0), Math.max(1, y1 - y0))
    }
    readonly property bool atRest: open && emerge.progress >= 1
    // Use the same buffer at rest and in motion. The input region follows only the glass.
    readonly property rect activeBox: morphBox

    screen: host ? host.screen : null
    WlrLayershell.namespace: Mobile.layerNamespace(NotifModel.layerNamespace, screen ? screen.name : "")
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    anchors { top: true; left: true }
    exclusiveZone: 0
    exclusionMode: QS.ExclusionMode.Ignore
    visible: open || emerge.shown
    color: "transparent"
    margins.left: activeBox.x
    margins.top: activeBox.y
    implicitWidth: activeBox.width
    implicitHeight: activeBox.height
    // The glass takes the pointer, except over the trigger it grows out of: covering the trigger took the pointer
    // from the bar, the trigger lost its hover, the popup closed, the trigger got the pointer back and opened it
    // again -- the popup showed and hid over and over under a still cursor.
    mask: QS.Region {
        item: mp.passive ? null : emerge.glass
        QS.Region {
            intersection: QS.Intersection.Subtract
            x: mp.sourceRect.x - mp.activeBox.x; y: mp.sourceRect.y - mp.activeBox.y
            width: mp.sourceRect.width; height: mp.sourceRect.height
        }
    }

    Emerge {
        id: emerge
        open: mp.open
        duration: DockConfig.motionDuration(mp.duration)
        motionSpline: mp.motionSpline
        maxStepMs: mp.maxStepMs
        fromRect: Qt.rect(mp.sourceRect.x - mp.activeBox.x, mp.sourceRect.y - mp.activeBox.y,
                          mp.sourceRect.width, mp.sourceRect.height)
        toRect: Qt.rect(mp.toScreenRect.x - mp.activeBox.x,
                        mp.toScreenRect.y + mp.toScreenRect.height - mp.bodyHeight - mp.activeBox.y,
                        mp.toScreenRect.width, mp.bodyHeight)
        fromRadius: mp.fromHud ? mp.drawn.radius : mp.triggerRadius
        toRadius: mp.panelRadius
        fill: Glass.fill
        fromFill: Glass.fill
        outline: mp.atRest ? "transparent" : mp.theme.outlineColor
    }
}
