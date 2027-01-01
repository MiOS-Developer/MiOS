// AI-hint: Return ordinary windows to their measured dock icons on a real close.
// AI-related: DockLamp.qml, Mobile.qml, Config.qml, [desktop.hyprland.lamp], src/mios-rs/mios-tests/src/hyprland_and_3d/lamp.rs
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Hyprland

QtObject {
    id: returns
    // The native lamp owns launch, minimize and restore. WindowShade alone
    // draws a close, after the client consents to unmapping. No close intercept,
    // capture, focus change, workspace move or process per window event.
    property var compositor: Hyprland
    readonly property var bridge: DockLamp
    readonly property var settings: Mobile
    property var policy: settings.lamp
    property bool motion: settings.animationsEnabled
    property var outputs: bridge.outputs
    property var clients: Array.from(compositor.toplevels.values, t => t.lastIpcObject)
    property var monitors: Array.from(compositor.monitors.values, m => ({id:m.id, name:m.name}))
    readonly property string display: Quickshell.env("WAYLAND_DISPLAY") || ""
    readonly property string runtime: Quickshell.env("XDG_RUNTIME_DIR") || ""
    readonly property string prefix: /^\/[a-zA-Z0-9_./-]+$/.test(runtime) && !runtime.includes("..")
        && /^[a-zA-Z0-9_-]+$/.test(display) ? runtime + "/mios-window-return-" + display + "-" : ""
    readonly property int duration: motion && policy && policy.enabled === true
        && Number.isInteger(policy.duration_close_ms) && policy.duration_close_ms > 0
        && policy.duration_close_ms <= 5000 ? Math.max(50, policy.duration_close_ms) : 0
    readonly property var curve: {
        const a = policy && policy.curve
        const c = typeof a === "string" ? settings.curve(a) :
            Array.isArray(a) && a.length === 2 && a.every(p => Array.isArray(p) && p.length === 2)
                ? a[0].concat(a[1]) : []
        return c.length === 4 && c.every(x => typeof x === "number" && isFinite(x) && x >= 0 && x <= 1)
            && c[0] <= c[2] && c[1] <= c[3] ? c : []
    }
    readonly property int rows: Number.isInteger(policy && policy.mesh_rows) ? Math.max(2,Math.min(256,policy.mesh_rows)) : 32
    readonly property int columns: Number.isInteger(policy && policy.mesh_columns) ? Math.max(1,Math.min(128,policy.mesh_columns)) : 8
    function target(o, w) {
        if (!o || o.edge !== "bottom" || !Array.isArray(o.icons)) return null
        const keys = [w.class, w.initialClass].filter(s => typeof s === "string" && s).map(s => s.toLowerCase())
        const item = o.icons.find(i => i && [i.app_id, i.desktop_id].concat(i.classes || []).some(k =>
            typeof k === "string" && keys.indexOf(bridge.stripDesktop(k.toLowerCase())) >= 0))
        if (!item) return null
        const rect = a => Array.isArray(a) && a.length === 4
            && a.every(n => typeof n === "number" && isFinite(n)) && a[2] > 0 && a[3] > 0
        const b = o.output_rect, r = item.rect
        if (!rect(b) || !rect(r)) return null
        const e = !o.visible && policy.hidden_dock === "edge" ? o.edge_rect : r
        if (!rect(e)) return null
        const v = [(r[0] - b[0]) / b[2], (e[1] - b[1]) / b[3], r[2] / b[2], e[3] / b[3]]
        return v[0] >= 0 && v[1] >= 0 && v[0]+v[2] <= 1.000001 && v[1]+v[3] <= 1.000001 ? v : null
    }
    function owned(tag) {
        const stem = "shader_close:" + prefix
        return prefix && tag.startsWith(stem) && /^[0-9]+\.glsl$/.test(tag.slice(stem.length))
    }
    function destination(w, tags) {
        if (!duration || !prefix || !curve.length || !w.mapped || w.hidden
                || !w.workspace || String(w.workspace.name || "").startsWith("special:")) return null
        // Explicit effects (including none for portals, modals and picture-in-picture)
        // and a different user-selected default take precedence.
        if (!tags.some(t => t.startsWith("shader_close_default:") && /\/mios-shader-glass-dissolve-close\.glsl\*?$/.test(t))
                || tags.some(t => (t.startsWith("shader_close:") && !owned(t)) || t.replace(/\*$/, "") === "mios-nowobbly")) return null
        const mon = monitors.find(m => m.id === w.monitor)
        return mon ? target(outputs[mon.name], w) : null
    }

    // WindowShade reads scalar uniforms from the closing compositor snapshot.
    // Its only shader parameter is the path. Reuse a small pool of atomic files
    // by numeric slot, with no app identifiers or user-provided shader text.
    property var pool: []
    property bool committed: false
    property FileView writer: FileView {
        preload: false
        atomicWrites: true
        blockWrites: true
        printErrors: false
        onSaved: returns.committed = true
    }
    function shaderTag(values, now) {
        const key = [duration,rows,columns].concat(curve, values).join(",")
        let slot = pool.findIndex(p => p.key === key)
        if (slot < 0) {
            slot = pool.findIndex(p => !p.held && !p.used && p.until < now)
            if (slot < 0) slot = pool.length
            writer.path = prefix + slot + ".glsl"
            committed = false
            writer.setText(shader(values))
            if (!committed) return ""
            pool[slot] = {key:key, held:false, until:0, duration:duration}
        }
        pool[slot].used = true
        return "shader_close:" + prefix + slot + ".glsl"
    }
    function setTag(address, op, tag) {
        if (!/^0x[0-9a-f]+$/.test(address) || !owned(tag) || (op !== "+" && op !== "-")) return
        compositor.dispatch('hl.dsp.window.tag({window="address:' + address + '",tag="' + op + tag + '"})')
    }
    function reconcile() {
        if (!prefix) return
        const now = Date.now()
        for (const p of pool) p.used = false
        for (const w of clients) {
            const address = w && bridge.validAddr(w.address) && bridge.normAddress(w.address)
            if (!address || !w.tags) continue
            // Hyprland supplies a QVariantList on some Quickshell builds.
            const tags = Array.from(w.tags).filter(t => typeof t === "string")
            const rect = destination(w, tags)
            const tag = rect ? shaderTag(rect, now) : ""
            for (const old of tags) if (owned(old) && old !== tag) setTag(address, "-", old)
            if (tag && !tags.includes(tag)) setTag(address, "+", tag)
        }
        for (const p of pool) {
            // An unmapped window can still be fading behind the next dock layout.
            if (p.held && !p.used) p.until = now + p.duration
            p.held = p.used
        }
    }
    function queue() { Qt.callLater(returns.reconcile) }
    onOutputsChanged: queue()
    onClientsChanged: queue()
    onMonitorsChanged: queue()
    onPolicyChanged: queue()
    onDurationChanged: queue()
    onCurveChanged: queue()
    Component.onCompleted: queue()

    function shader(values) {
        const points = curve.map(n => n.toFixed(8)).join(", ")
        const where = values.map(n => n.toFixed(10)).join(", ")
        return `#version 320 es
// MiOS. Sample only the closing application's own compositor fadeout.
// @duration ${(duration / 1000).toFixed(3)}
precision highp float;
in vec2 v_texcoord;
out vec4 fragColor;
uniform sampler2D tex;
uniform float progress;
uniform vec4 window_rect;
uniform vec2 surface_size;
const vec4 dock = vec4(${where});
const float rows = ${rows.toFixed(1)}, cols = ${columns.toFixed(1)};
const vec4 easing = vec4(${points});
float bezier(float u, float a, float b) {
    float r = 1.0 - u;
    return u * (3.0 * r * (a * r + b * u) + u*u);
}
float amount(float x) {
    float v = x;
    for (int it=0; it<4; it++) {
        float r=1.0-v;
        float slope=3.0*(r*r*easing.x + 2.0*v*r*(easing.z-easing.x) + v*v*(1.0-easing.z));
        v=clamp(v-(bezier(v,easing.x,easing.z)-x)/max(slope,0.001),0.0,1.0);
    }
    return bezier(v,easing.y,easing.w);
}
// Invert the native lamp grid (lampmath.hpp, buildMesh). The nearest row
// arrives at the icon first, then the far edge follows through that neck.
float yAt(float v, float slide) {
    return mix(window_rect.y + window_rect.w*v, dock.y + dock.w*v, clamp(slide + v, 0.0, 1.0));
}
vec2 spanAt(float y, float bend) {
    float d = (dock.y - y) / max(dock.y - window_rect.y, 1.0/max(1.0, surface_size.y));
    float f = bend * (1.0 - smoothstep(0.0, 1.0, d));
    return mix(window_rect.xz, dock.xz, f);
}
void main() {
    vec4 w = window_rect;
    vec2 p = v_texcoord;
    float phase = clamp(progress, 0.0, 1.0);
    if (phase >= 1.0 || min(w.z,w.w) <= 0.0 || p.x < min(w.x,dock.x) || p.x > max(w.x+w.z,dock.x+dock.z)) {
        fragColor = vec4(0.0);
        return;
    }
    float t = amount(phase);
    float slide = 2.0 * clamp((t-0.12)/0.88, 0.0, 1.0) - 1.0;
    float lo = 0.0, hi = rows;
    float top = yAt(0.0,slide), bottom = yAt(1.0,slide);
    if (p.y < top || p.y > bottom) { fragColor = vec4(0.0); return; }
    // At most 256 rows. Find the bracketing pair, then interpolate linearly
    // between the same vertices the compositor draws on launch and restore.
    for (int i = 0; i < 8; ++i) {
        if (hi-lo <= 1.0) break;
        float k = floor(0.5*(hi+lo));
        float y = yAt(k/rows,slide);
        if (y < p.y) { lo = k; top = y; } else { hi = k; bottom = y; }
    }
    float f = clamp((p.y-top)/max(0.000001,bottom-top),0.0,1.0);
    float v = (lo+f)/rows;
    float bend = smoothstep(0.0,0.4,t);
    vec2 a = spanAt(top,bend), b = spanAt(bottom,bend);
    vec2 span = mix(a,b,f);
    float u = (p.x - span.x) / max(span.y, 0.000001);
    if (u < 0.0 || u > 1.0) { fragColor = vec4(0.0); return; }
    // Match the triangle split (top right to bottom left) in lamp.cpp.
    float cell = min(floor(u*cols),cols-1.0);
    float x = (p.x-span.x)*cols - cell*span.y;
    float pivot = (1.0-f)*a.y;
    float local = x <= pivot ? x/a.y : (1.0-f)+(x-pivot)/b.y;
    u = (cell+local)/cols;
    vec2 inset = 0.5 / max(surface_size, vec2(1.0));
    vec2 uv = clamp(w.xy + w.zw * vec2(u,v), w.xy + inset, w.xy + w.zw - inset);
    fragColor = texture(tex,uv) * (1.0 - smoothstep(0.86,1.0,t));
}
`
    }
}
