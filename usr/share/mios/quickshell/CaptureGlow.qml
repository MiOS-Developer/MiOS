// AI-hint: One padded rounded-window exterior halo; input-transparent surface is owned by Config.qml.
// No window content or overlay controls are painted by this shader.
import QtQuick

ShaderEffect {
    id: halo
    required property real windowWidth
    required property real windowHeight
    required property real rounding
    required property real glowWidth
    required property real bloomWidth
    required property real shadowOpacity
    required property real phase
    required property var paletteStops

    width: windowWidth + 2 * bloomWidth
    height: windowHeight + 2 * bloomWidth
    blending: true
    property vector2d u_windowSize: Qt.vector2d(windowWidth, windowHeight)
    property real u_bloom: bloomWidth
    property real u_width: glowWidth
    property real u_radius: rounding
    property real u_phase: phase
    property real u_shadowOpacity: shadowOpacity
    property vector4d u_color: paletteColor(paletteStops, phase)
    fragmentShader: Qt.resolvedUrl("shaders/capture-glow-soft.frag.qsb")

    // Same SSOT stop order as NanoKVM; close the loop without a colour discontinuity.
    function paletteColor(stops, turn) {
        if (!Array.isArray(stops) || stops.length < 2 || !isFinite(turn)) return Qt.vector4d(0, 0, 0, 0)
        const n = stops.length, t = (turn - Math.floor(turn)) * n
        const first = stops[Math.floor(t)], second = stops[(Math.floor(t) + 1) % n]
        const f = t - Math.floor(t)
        function rgba(hex) {
            if (typeof hex !== "string" || !/^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/.test(hex)) return null
            return [parseInt(hex.slice(1, 3), 16) / 255, parseInt(hex.slice(3, 5), 16) / 255,
                    parseInt(hex.slice(5, 7), 16) / 255, hex.length === 9 ? parseInt(hex.slice(7, 9), 16) / 255 : 1]
        }
        const a = rgba(first), b = rgba(second)
        if (!a || !b) return Qt.vector4d(0, 0, 0, 0)
        return Qt.vector4d(...a.map((v, i) => v + (b[i] - v) * f))
    }
}
