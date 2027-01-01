// AI-hint: Shared "emerge from the trigger" morph for every shell popup. The glass body starts as the
// trigger's own rectangle (same radius, same glass) and grows into the popup's final rectangle; closing
// runs the same morph backwards, so the popup melts back into what opened it and never appears
// anywhere else on screen. Coordinates are in this item's parent space; content is laid out at the
// final size and fades in over the second half of the morph.
// AI-related: usr/share/mios/quickshell/MeltPopup.qml, usr/share/mios/quickshell/AppMenu.qml,
// usr/share/mios/quickshell/PanelWindow.qml, mios.toml [desktop.topbar] popup_ms
import QtQuick

Item {
    id: em
    property bool open: false
    property rect fromRect: Qt.rect(0, 0, 0, 0)   // the trigger
    property rect toRect: Qt.rect(0, 0, 0, 0)     // the open popup
    property real fromRadius: 0
    property real toRadius: 0
    property int duration: 200
    // The host can opt in to its shared response curve. Other surfaces keep their own timing.
    property var motionSpline: []
    // A busy output may deliver a late tick. Limit travel on that tick without
    // changing the response curve or slowing a display already meeting its deadline.
    property real maxStepMs: 0
    readonly property bool paced: maxStepMs > 0 && motionSpline && motionSpline.length === 6
    property real phase: 0
    function cubic(t, a, b) {
        const s = 1 - t
        return t * (3 * s * (s * a + t * b) + t * t)
    }
    function valueAt(u) {
        if (u <= 0 || u >= 1) return u <= 0 ? 0 : 1
        const c = motionSpline
        // Configured x controls are monotone. Invert x, then evaluate y at the same point.
        let lo = 0, hi = 1
        for (let i = 0; i < 16; ++i) {
            const mid = (lo + hi) / 2
            if (cubic(mid, c[0], c[2]) < u) lo = mid
            else hi = mid
        }
        return cubic((lo + hi) / 2, c[1], c[3])
    }
    FrameAnimation {
        id: clock
        property real origin: 0
        property real goal: 0
        onTriggered: {
            if (em.duration <= 0) { em.run(); return }
            const span = em.duration
            const elapsed = elapsedTime * 1000
            const distance = Math.abs(goal - origin)
            const covered = Math.abs(em.phase - origin)
            const step = Math.min(em.maxStepMs, span) / span
            const reached = Math.min(distance, elapsed / span, covered + step)
            // A hidden or suspended surface must never replay accumulated time.
            const done = reached >= distance - 1e-6 || elapsed > span * 2
            em.phase = done ? goal : origin + (goal > origin ? reached : -reached)
            em.progress = em.valueAt(em.phase)
            if (done) stop()
        }
    }
    property color fill: "transparent"
    property color fromFill: fill     // the trigger's glass; blends into `fill` as the body grows
    property color outline: "transparent"
    property bool specular: false
    property real progress: 0
    readonly property bool shown: progress > 0
    readonly property alias glass: glass
    default property alias content: body.data

    anchors.fill: parent
    visible: shown

    function lerp(a, b) { return a + (b - a) * progress }
    function run() {
        const to = open ? 1 : 0
        if (duration <= 0) {
            anim.stop()
            clock.stop()
            phase = to
            progress = to
            return
        }
        if (paced) {
            if (clock.running && clock.goal === to) return
            anim.stop()
            clock.stop()
            if (progress === to) { phase = to; return }
            clock.origin = phase
            clock.goal = to
            clock.restart()
            return
        }
        clock.stop()
        if (anim.running && anim.to === to) return
        anim.stop()
        if (progress === to) return
        anim.to = to
        anim.duration = Math.max(1, Math.round(duration * Math.abs(to - progress)))
        if (motionSpline && motionSpline.length === 6) {
            anim.easing.type = Easing.BezierSpline
            anim.easing.bezierCurve = motionSpline
        } else anim.easing.type = open ? Easing.OutCubic : Easing.InCubic
        anim.start()
    }
    onOpenChanged: run()
    onDurationChanged: if (duration <= 0 && anim && clock && (anim.running || clock.running)) run()
    Component.onCompleted: run()

    NumberAnimation { id: anim; target: em; property: "progress" }

    GlassSurface {
        id: glass
        x: em.lerp(em.fromRect.x, em.toRect.x)
        y: em.lerp(em.fromRect.y, em.toRect.y)
        width: Math.max(1, em.lerp(em.fromRect.width, em.toRect.width))
        height: Math.max(1, em.lerp(em.fromRect.height, em.toRect.height))
        radius: Math.min(em.lerp(em.fromRadius, em.toRadius), width / 2, height / 2)
        color: Qt.rgba(em.lerp(em.fromFill.r, em.fill.r), em.lerp(em.fromFill.g, em.fill.g),
                       em.lerp(em.fromFill.b, em.fill.b), em.lerp(em.fromFill.a, em.fill.a))
        hairline: true
        specular: em.specular
        borderColor: em.outline
        clip: true
        Item {
            id: body
            x: em.toRect.x - glass.x
            y: em.toRect.y - glass.y
            width: em.toRect.width
            height: em.toRect.height
            opacity: Math.max(0, (em.progress - 0.5) * 2)
        }
    }
}
