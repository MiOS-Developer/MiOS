// AI-hint: The dock's tunables, resolved from SSOT [desktop.dock] (and its osk / previews / targets sub-tables) with the
// layered vendor/host/user resolver (mios-toml-get --section), the way Glass.qml reads its tables. Every size, delay and
// behaviour of the expanded dock (grows UPWARD from its bar at the bar's own width), the nested on-screen keyboard, the
// window previews, the app labels and the window-portability targets comes from here; the literals below are only the
// degrade-open fallback until the resolver answers and mirror the vendor defaults (src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs checks that).
// Reloads with the theme bridge (an SSOT change re-syncs it). MIOS_TOML_GET overrides the resolver (tests: a fixture).
// AI-related: usr/share/mios/mios.toml [desktop.dock], usr/share/mios/quickshell/Sidebar.qml, DockExpanded.qml,
// DockPreview.qml, DockPopup.qml, usr/share/mios/configurator/mios.html, tools/native/mios-gen/src/dock.rs
pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

Singleton {
    id: cfg
    property Theme theme: Theme {}
    property var table: ({})
    property bool loaded: false
    function sub(name) { return (cfg.table[name] && typeof cfg.table[name] === "object") ? cfg.table[name] : ({}) }
    function num(t, k, d) { const v = t[k]; return typeof v === "number" && isFinite(v) ? v : d }
    function bool(t, k, d) { const v = t[k]; return typeof v === "boolean" ? v : d }
    function str(t, k, d) { const v = t[k]; return typeof v === "string" && v !== "" ? v : d }

    // ---- expansion: the panel grows upward from the bar and keeps the bar's width -----------------------------------
    readonly property real expandHeightFraction: num(table, "expand_height_fraction", 0.62)
    readonly property int expandMinHeight: num(table, "expand_min_height_px", 260)
    readonly property int expandMaxHeight: num(table, "expand_max_height_px", 760)
    readonly property int expandMs: Math.max(0, Math.min(2000, num(table, "expand_ms", 260)))
    readonly property int collapseMs: Math.max(0, Math.min(2000, num(table, "collapse_ms", 220)))
    // Same cubic Bezier convention as Hyprland [desktop.hyprland].curves: fixed endpoints (0,0), (1,1).
    // Only monotone, bounded controls for this interactive surface: no overshoot or reversed time/geometry.
    function spline(t, key, fallback) {
        const p = t[key]
        if (Array.isArray(p) && p.length === 2 && p.every(a => Array.isArray(a) && a.length === 2
                && a.every(n => typeof n === "number" && isFinite(n) && n >= 0 && n <= 1))
                && p[0][0] <= p[1][0] && p[0][1] <= p[1][1])
            return [p[0][0], p[0][1], p[1][0], p[1][1], 1, 1]
        return fallback
    }
    readonly property var expandSpline: spline(table, "expand_curve", [0.22, 0.61, 0.36, 1.0, 1, 1])
    readonly property var collapseSpline: spline(table, "collapse_curve", [0.64, 0.0, 0.78, 0.39, 1, 1])
    function motionDuration(ms) { return Mobile.animationsEnabled ? Math.round(ms) : 0 }
    readonly property int expandMinWidth: num(table, "expand_min_width_px", 0)
    // The expanded height on an output of logical height h with `reserved` px above (top bar + gaps): the SSOT fraction,
    // clamped to [min, max] and never past the reserved rows -- the dock never takes the whole display.
    function expandedHeight(h, reserved) {
        const want = Math.round(h * expandHeightFraction)
        return Math.max(0, Math.min(Math.max(expandMinHeight, Math.min(expandMaxHeight, want)), h - reserved))
    }

    // ---- app labels -------------------------------------------------------------------------------------------------
    readonly property int labelLines: Math.max(1, num(table, "label_lines", 2))
    readonly property int labelMinFont: Math.max(1, num(table, "label_min_font_px", 9))
    readonly property int tooltipDelay: num(table, "tooltip_delay_ms", 450)
    readonly property real hoverScale: Math.max(1, num(table, "hover_scale", 1.15))   // icon only, never the tile
    readonly property int hoverMs: Math.max(0, Math.min(1000, num(table, "hover_ms", 145)))
    readonly property int hoverOutMs: Math.max(0, Math.min(1000, num(table, "hover_out_ms", 120)))
    readonly property int pinsSyncMs: num(table, "pins_sync_ms", 30000)
    readonly property int reorderIdleMs: num(table, "reorder_idle_ms", 8000)

    // ---- Native virtual application folders (expanded grid only) ----------------------------------------------------
    readonly property var appFolders: sub("app_inventory")
    readonly property bool appFoldersEnabled: bool(appFolders, "enabled", false)
    readonly property var appFolderGroups: Array.isArray(appFolders.groups) ? appFolders.groups : []
    readonly property string folderIcon: str(appFolders, "folder_icon", "folder-symbolic")
    readonly property string folderBackIcon: str(appFolders, "back_icon", "go-previous-symbolic")
    readonly property int folderPreviewColumns: Math.max(2, Math.min(3, num(appFolders, "preview_columns", 2)))
    readonly property int inventoryIntervalMs: Math.max(10000, num(appFolders, "inventory_interval_ms", 60000))

    // ---- window previews ([desktop.dock.previews]) ------------------------------------------------------------------
    readonly property var previews: sub("previews")
    readonly property bool previewsEnabled: bool(previews, "enabled", true)
    readonly property string previewsInclude: str(previews, "include", "all")      // all | minimized
    readonly property int previewHeight: num(previews, "height_px", 96)
    readonly property bool previewLive: bool(previews, "live", true)                // false: the last frame only
    readonly property int previewMax: num(previews, "max", 16)
    readonly property int previewCardWidth: num(previews, "card_width_px", 300)     // hover preview card (DockPopup.qml)
    readonly property int previewDismissMs: num(previews, "dismiss_ms", 220)

    // ---- nested on-screen keyboard ([desktop.dock.osk]) -------------------------------------------------------------
    readonly property var osk: sub("osk")
    readonly property bool oskEnabled: bool(osk, "enabled", true)
    readonly property string oskShow: str(osk, "show", "expanded+touch")           // expanded | touch | expanded+touch
    readonly property int oskHeight: num(osk, "height_px", 220)
    readonly property bool oskOnExpand: oskEnabled && oskShow.split("+").indexOf("expanded") >= 0
    readonly property bool oskOnTouch: oskEnabled && oskShow.split("+").indexOf("touch") >= 0
    // The dock keyboard over a focused text field (Sidebar.qml): opened automatically only with `auto` (and no typing keyboard).
    readonly property bool oskAuto: oskEnabled && bool(osk, "auto", true)
    readonly property var oskRepeat: {
        const v = osk.nav_repeat_ms
        return Array.isArray(v) && v.length === 2 && v.every(n => typeof n === "number" && n > 0) ? v : [450, 45]
    }

    // ---- window portability targets ([desktop.dock.targets]) --------------------------------------------------------
    readonly property var targets: sub("targets")
    readonly property bool targetsEnabled: bool(targets, "enabled", true)
    readonly property int targetsPollMs: num(targets, "poll_ms", 3000)

    // The dock backend (tools/native/mios-gen/src/dock.rs); MIOS_DOCK_BACKEND points a test session at a candidate build.
    readonly property string backend: Quickshell.env("MIOS_DOCK_BACKEND") || "/usr/bin/mios-gen"

    // The MiOS service on this machine, for the account's pins (DockLamp.qml); "" until its port is known.
    property PortalData portal: PortalData {}
    readonly property string serviceUrl: portal.baseUrl

    // ---- loading ----------------------------------------------------------------------------------------------------
    property string resolver: Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get"
    property Process reader: Process {
        command: [cfg.resolver, "--section", "desktop.dock"]
        stdout: StdioCollector {
            onStreamFinished: {
                try { const t = JSON.parse(text); if (t && typeof t === "object") { cfg.table = t; cfg.loaded = true } }
                catch (e) { /* unreadable: stay on the fallback */ }
            }
        }
    }
    function reload() { if (!reader.running) reader.running = true }
    Component.onCompleted: reload()
    property Connections bridgeWatch: Connections {
        target: cfg.theme.bridge
        function onFileChanged() { cfg.reload() }
    }
}
