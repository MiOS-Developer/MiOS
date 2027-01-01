// AI-hint: The window-control glass for the shell, resolved from the SAME SSOT keys the desktop window controls
// (hyprbars overlay tab, mios-gen render-hyprland) are projected from, so the mobile shoulders, their dots, the
// status pill and the dock are the desktop tab's material and buttons rather than copies of its values:
//   material  [desktop.hyprland.hyprbars.config] pill_palette at pill_alpha (an SSOT percentage reference such as
//             "theme.opacity"): the window colour layer the tab lays over the glass. The glass itself (frost,
//             tint, specular streak, fresnel rim, lens fringe) is hyprglass' layer pass with glass_preset (the
//             [desktop.hyprland.hyprglass] preset the tab and the window bodies use), drawn by the compositor
//             behind every non-transparent shell pixel -- the shell never draws a second, hand-tuned glass.
//   geometry  [desktop.hyprland.config.decoration] rounding (the global window rounding) and the tab rules of the
//             hyprbars overlay patch: corner = min(rounding, height) / 2, fillet = min(rounding / 2, height / 2).
//   buttons   [[desktop.hyprland.hyprbars.buttons]] palette / icon_palette / size / icon; the close button is the
//             one whose action closes the window. icon_on_hover, pill_padding, bar_button_padding as the tab.
//   lights    the preset's <default_theme> palette_fresnel / fresnel_alpha (rim) for the menu dot fallback.
// Colour names resolve through [colors]. Read with mios-toml-get (the layered vendor/host/user resolver) at
// start and whenever the theme bridge or the mobile projection changes; until then (or if the SSOT cannot be
// read) the Theme.qml bridge values -- themselves SSOT projections -- stand in. MIOS_TOML_GET overrides the
// resolver binary (tests point it at a fixture).
// AI-related: usr/share/mios/mios.toml [desktop.hyprland.hyprbars] [desktop.hyprland.hyprglass] [colors]
// [theme] [desktop.mobile] [desktop.mobile.remote_effects], usr/share/mios/hyprland/patches/hyprbars-overlay.patch,
// tools/native/mios-gen/src/render.rs (hyprbars glass_preset projection), usr/share/mios/quickshell/PanelWindow.qml,
// usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/ControlDot.qml,
// usr/share/mios/quickshell/NotchShoulder.qml, usr/share/mios/quickshell/Mobile.qml
pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Hyprland
import Quickshell.Wayland

Singleton {
    id: glass
    property Theme theme: Theme {}
    // "<section>" -> table, exactly as mios-toml-get --section prints it.
    property var ssot: ({})
    property bool loaded: false
    readonly property var sections: ["desktop.hyprland.hyprbars", "desktop.hyprland.hyprglass",
        "desktop.hyprland.config.decoration", "desktop.hyprland.native_hdr", "colors", "theme", "desktop.mobile", "nanokvm.ai_mode.agent_glow"]

    function table(name) { return glass.ssot[name] || ({}) }
    readonly property var bars: table("desktop.hyprland.hyprbars")
    readonly property var barsCfg: bars.config || ({})
    // [desktop.hyprland.hyprbars.mobile]: the plugin's mobile tabs (touch target, menu button, which button closes)
    readonly property var barsMobile: bars.mobile || ({})
    readonly property var hyprglass: table("desktop.hyprland.hyprglass")
    // Policy permission only, never evidence of a negotiated HDR surface.
    readonly property bool nativeHdrOptIn: loaded && table("desktop.hyprland.native_hdr").enabled === true
    readonly property var palette: table("colors")
    // One palette for both AI input ownership and dock-selected windows, from the layered SSOT.
    readonly property var captureGlowSpec: table("nanokvm.ai_mode.agent_glow")
    readonly property var captureGlowPalette: capturePalette(captureGlowSpec.palette, palette)
    function capturePalette(keys, colours) {
        if (!Array.isArray(keys) || keys.length < 2 || keys.length > 32) return []
        const stops = []
        for (const key of keys) {
            const v = colours[key] || key
            if (typeof v !== "string" || !/^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/.test(v)) return []
            stops.push(v)
        }
        return stops
    }

    readonly property string presetName: barsCfg.glass_preset || ((hyprglass.config || {}).default_preset || "")
    readonly property var preset: (hyprglass.presets || {})[presetName] || ({})
    readonly property var toned: preset[(hyprglass.config || {}).default_theme || "dark"] || ({})

    // "#RRGGBB" of a [colors] key; "" when unknown.
    function colour(name) {
        const c = name ? glass.palette[name] : undefined
        return (typeof c === "string" && /^#[0-9a-fA-F]{6}$/.test(c)) ? c : ""
    }
    // A 0..100 SSOT percentage: a number, or a "<section>.<key>" reference into the loaded tables.
    function percent(v) {
        if (typeof v === "number") return v
        if (typeof v !== "string") return NaN
        const parts = v.split(".")
        let cur = glass.ssot[parts[0]]
        for (let i = 1; i < parts.length && cur && typeof cur === "object"; i++) cur = cur[parts[i]]
        if (typeof cur === "number") return cur
        const dot = v.lastIndexOf(".")
        const t = dot > 0 ? glass.ssot[v.slice(0, dot)] : undefined
        const n = t ? t[v.slice(dot + 1)] : undefined
        return typeof n === "number" ? n : NaN
    }

    // ---- the design language ([theme.shell] in mios.toml, the bridge's "design" table) ----------------------
    // One geometry for every surface (GlassSurface.qml draws it): no surface hard-codes a radius, height, padding,
    // shadow or glass value (src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs). mios-gen render-hyprland projects the same tokens into
    // the controls tab (hyprbars) and the windows (decoration rounding / rounding_power).
    readonly property var design: theme.design || ({})
    function token(k, d) { const v = glass.design[k]; return typeof v === "number" ? v : d }
    readonly property real bar: token("bar_px", theme.topHeight)          // every bar-row element and popup row
    readonly property real inset: token("inset_px", 6)                    // padding inside a bar / panel, button spacing
    readonly property real gap: token("gap_px", theme.edgeMargin)         // outer margins, gaps between groups
    readonly property real control: token("control_px", bar - 2 * inset)  // an element inside a bar (buttons, chips)
    readonly property real panelPad: token("panel_pad_px", inset)         // panel padding: rows concentric with its corner
    readonly property real hairline: token("hairline_px", 1)              // separators and outlines
    readonly property real barCentre: token("bar_centre_px", gap + bar / 2) // the bar row's one vertical centre line
    readonly property real cornerPower: token("corner_power", 2)          // the one corner curve (superellipse exponent)
    // A body h tall: min(R, h / 2) (the layer glass rule, so the colour layer and the glass share one outline).
    function corner(h) { return Math.min(glass.rounding, Math.max(0, h) / 2) }
    // A highlight nested `by` px inside a body of radius `outer`: concentric (inner = outer - inset).
    function inner(outer, by) { return Math.max(0, outer - by) }
    // A panel (popup, menu, card) of rows: corner(min side) -- with panelPad padding its bar rows are concentric.
    function panelRadius(w, h) { return corner(Math.min(w, h)) }
    // A true single-row capsule: unlike panel corners, its rounded ends are always half its resolved short axis.
    function capsule(w, h) { return Math.max(0, Math.min(w, h)) / 2 }

    // ---- geometry -----------------------------------------------------------------------------------
    readonly property real rounding: {
        const r = table("desktop.hyprland.config.decoration").rounding
        return typeof r === "number" ? r : token("radius_px", theme.radius)
    }
    readonly property real radius: rounding
    readonly property real innerRadius: inner(rounding, inset)
    readonly property real pillRadius: corner(bar)
    readonly property real barHeight: bar
    // The hyprbars tab rules, for any surface of height h.
    function cornerFor(h) { return corner(h) }
    function filletFor(h) { return Math.min(glass.rounding / 2, h / 2) }
    // The same rules for a window of rounding r (the hyprbars tab follows its own window's rounding).
    function tabCorner(h, r) { return Math.min(Math.max(0, r), h) / 2 }
    function tabFillet(h, r) { return Math.min(Math.max(0, r) / 2, h / 2) }
    // Mobile tabs (hyprbars mobile mode, ControlsTab.qml): [desktop.hyprland.hyprbars.mobile] touch_target is the
    // minimum hit width and height of each tab (logical px); the drawn tab is barHeight tall and button + 2*pillPadding
    // wide, and its box starts one window rounding plus one fillet in from the window's side.
    readonly property real touchTarget: typeof barsMobile.touch_target === "number" && barsMobile.touch_target > 0
                                        ? barsMobile.touch_target : barHeight
    readonly property real mobileTabWidth: closeButton.size + 2 * pillPadding
    function mobileTabInset(h, r) { return Math.max(0, r) + tabFillet(h, r) }
    // the controls tab's paddings: the inset (mios.toml hyprbars pill_padding / bar_button_padding reference it)
    readonly property real pillPadding: inset
    readonly property real buttonPadding: inset
    readonly property bool iconOnHover: barsCfg.icon_on_hover !== false

    // ---- material -----------------------------------------------------------------------------------
    readonly property string fillHex: colour(barsCfg.pill_palette) || theme.bg
    // ---- glass opacity per window state ([theme.shell.glass_states]) -----------------------------------
    // One global level for the whole shell, from the focused window: fullscreen / maximized (Wayland toplevel state),
    // tiled or floating (Hyprland's client "floating"), "focused" with no window. "vr_passthrough" is reserved.
    readonly property var activeTop: ToplevelManager.activeToplevel
    readonly property string windowState: {
        const t = glass.activeTop
        if (!t) return "focused"
        if (t.fullscreen) return "fullscreen"
        if (t.maximized) return "maximized"
        const h = Hyprland.activeToplevel
        const o = h && h.lastIpcObject ? h.lastIpcObject : null
        return o && o.floating === false ? "tiled" : "focused"
    }
    readonly property real fillAlpha: {
        const s = (theme.glassStates || {})[glass.windowState + "_pct"]
        if (typeof s === "number" && s >= 0 && s <= 100) return s / 100
        const p = percent(barsCfg.pill_alpha)
        return (p >= 0 && p <= 100) ? p / 100 : theme.panelOpacity
    }
    readonly property color fill: theme.withAlpha(fillHex, fillAlpha)
    readonly property string rimHex: colour(toned.palette_fresnel) || theme.subtle

    // ---- buttons ------------------------------------------------------------------------------------
    function button(b) {
        return ({ color: colour(b.palette) || theme.error, iconColor: colour(b.icon_palette) || theme.bg,
                  size: typeof b.size === "number" && b.size > 0 ? b.size : glass.control,
                  icon: typeof b.icon === "string" ? b.icon : "", action: String(b.action || ""),
                  closes: /window\.close\b|killactive/.test(String(b.action || "")) })
    }
    readonly property var buttons: (Array.isArray(bars.buttons) ? bars.buttons : []).map(b => glass.button(b || {}))
    // The right mobile tab's button: [desktop.hyprland.hyprbars.mobile] close_button (the index the plugin uses),
    // else the button whose action closes the window.
    readonly property var closeButton: (typeof barsMobile.close_button === "number" ? buttons[barsMobile.close_button] : undefined)
                                       || buttons.find(b => b.closes) || buttons[0] || button({})
    // The mobile left tab's button opens the window menu: hyprbars' button shape and size (the close button's);
    // colour, icon colour and icon from [desktop.hyprland.hyprbars.mobile] menu_palette / menu_icon_palette /
    // menu_icon -- the keys the plugin's mobile tabs are projected from. Unset colours fall back to the glass rim
    // colour (the preset's palette_fresnel) and the close button's icon colour.
    readonly property var menuButton: ({
        color: colour(barsMobile.menu_palette) || rimHex,
        iconColor: colour(barsMobile.menu_icon_palette) || closeButton.iconColor,
        size: closeButton.size,
        icon: typeof barsMobile.menu_icon === "string" ? barsMobile.menu_icon : "",
        action: String(barsMobile.menu_action || ""), closes: false })

    // ---- remote effects profile -----------------------------------------------------------------------
    // [desktop.mobile.remote_effects] (Mobile.remoteEffects): on outputs it applies to, the shell's layers take
    // the `-remote` namespace the projection maps to remote_effects.preset (hyprglass preset derived from the
    // same base preset: same tint/fresnel/bevel colours, fewer blur passes, no specular/fresnel/fringe). The
    // shell itself draws the same flat fill and circles either way; "lite" names that profile.
    function profileFor(outputName) { return Mobile.remoteEffects(outputName) ? "lite" : "full" }

    // ---- loading ------------------------------------------------------------------------------------
    property string resolver: Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get"
    property Process reader: Process {
        command: ["sh", "-c", "r=$1; shift; for s in \"$@\"; do printf '%s\\t' \"$s\"; \"$r\" --section \"$s\" 2>/dev/null | tr -d '\\n'; printf '\\n'; done",
                  "sh", glass.resolver].concat(glass.sections)
        stdout: StdioCollector {
            onStreamFinished: glass.parse(text)
        }
    }
    function parse(t) {
        const next = {}
        for (const line of String(t).split("\n")) {
            const tab = line.indexOf("\t")
            if (tab <= 0) continue
            try { next[line.slice(0, tab)] = JSON.parse(line.slice(tab + 1)) || ({}) } catch (e) { /* section unreadable: fallback */ }
        }
        if (Object.keys(next).length) { glass.ssot = next; glass.loaded = true }
    }
    function reload() { if (!reader.running) reader.running = true }
    Component.onCompleted: reload()
    // The theme bridge is rewritten by mios-sync-theme and the mobile projection on every Hyprland config
    // load: both follow an SSOT change, so either reloads the glass.
    property Connections bridgeWatch: Connections {
        target: glass.theme.bridge
        function onFileChanged() { glass.reload() }
    }
    property string lastMobile: ""
    property Connections mobileWatch: Connections {
        target: Mobile
        function onConfigChanged() {
            const s = JSON.stringify(Mobile.config || {})
            if (s !== glass.lastMobile) { glass.lastMobile = s; glass.reload() }
        }
    }
}
