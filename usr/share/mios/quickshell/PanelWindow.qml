// AI-hint: MiOS top bar, the ONE bar of every output ([desktop.topbar.layout]): the monitor, a remote or phone display,
// a desktop of one's own and a nested session run this same bar with the same modules and glass; only its size follows
// the output. Each window carries its own controls (its hyprbars tab; on a mobile output the hyprbars mobile tabs, and
// the bar sits in the room between them); the bar is as wide as its content and one bar row tall. With no window on
// the output it grows (grown_width_ratio / _portrait, grown_height_ratio, grown_items) where grow_when_empty allows it:
// "narrow" = only on a small output (the [desktop.mobile] verdict), "always", "never" -- a desktop monitor keeps the
// thin bar. Modules that do not fit drop out in drop_order (clock, settings and fps never do; only the fps item's
// window part may, "window_fps"). The frames per second show on every output: the output's own rate (a monitor icon)
// or, on a remote output with a client, the frames the client gets (a remote-desktop icon), beside the focused
// window's rate (a window icon). The connected remote device is the "remote" module, an icon. Optional
// (layout.window_controls): the focused window's controls ride at the bar's start instead (the hyprbars buttons and
// the window menu; collapsed to close + menu per controls_collapse; on a mobile output the row is then the hyprbars
// touch_target tall).
// The status island. Width follows its live contents: drawer mark, workspace, network/sound/battery, system
// monitor (Sysmon.qml: CPU, RAM, GPU, hottest temperature, network rate, [desktop.topbar.sysmon]; hover or tap opens
// its details), frames per second ("<monitor icon> 60 FPS  <window icon> 0 FPS"; fpsText), brief date (opens a native calendar),
// SSOT 12/24-hour clock, and a power menu with settings and account. Every command and format
// resolves from [desktop.topbar] through the SSOT bridge. Popups grow out of their trigger and melt
// back into it (MeltPopup.qml, [desktop.topbar] popup_ms); IPC target "topbar" opens them headlessly.
// Mobile layout profile ([desktop.mobile], Mobile.qml): on a portrait or phone-sized output the surface spans the
// output's top row and the island fills the room between the window-controls tabs of the windows shown there, one
// global edge margin clear of each tab ([theme.shell] edge_margin_px), at the global top margin and bar height, with
// the desktop island's glass and corner rule. The tab boxes follow the hyprbars mobile rule from the same SSOT keys
// (Glass.mobileTabWidth / mobileTabInset, bar_height) on each window's goal geometry (Mobile.qml refreshes it); with
// no window there the island spans the row between the edge margins. When tabs come, the island moves out of their
// way at once on the [desktop.mobile] island_motion leaf of [desktop.hyprland] animations (the curve the tabs rise
// on); when they go, it widens on the same curve once the island_hold leaves (the window and its tabs melting) have
// run, so it never runs under a tab. Under a window the window's controls are the desktop controls
// tab split in two around the island: a narrow tab rising from the window's top-left (window menu, incl. the app's
// exported menu) and one from its top-right (close), always shown, focused or not, bar_height tall and hit as a
// [desktop.hyprland.hyprbars.mobile] touch_target. The row is the bar height at the global top margin and reserves
// one edge margin above the windows, so each tab rises from its window's top edge beside the island. When the projection put hyprbars' mobile tabs on the
// window (Mobile.hyprbarsTabs), the compositor draws them -- the same renderer, glass and buttons as the desktop
// tab -- and the shell only anchors their popups; otherwise ControlsTab.qml draws them from the same keys and
// rules (fallback). Mobile.uiScale(screen.name) > 1 (the compositor left the output below the
// [desktop.scaling] policy scale) scales the whole row -- window size, margins, exclusive zone and contents.
// Glass parity (Glass.qml): the island and the tabs are the desktop window controls' material and buttons
// ([desktop.hyprland.hyprbars] + its hyprglass preset, global rounding); nothing here hand-types a colour or
// radius. The input region on mobile is the island (and the shell-drawn tabs): taps on compositor tabs reach hyprbars.
// AI-related: usr/share/mios/quickshell/Theme.qml, usr/share/mios/quickshell/MeltPopup.qml,
// usr/share/mios/quickshell/Emerge.qml, usr/share/mios/quickshell/Mobile.qml, usr/share/mios/quickshell/Glass.qml,
// usr/share/mios/quickshell/ControlsTab.qml, usr/share/mios/quickshell/ControlDot.qml,
// usr/share/mios/quickshell/Sysmon.qml, usr/share/mios/quickshell/SysmonItems.qml, usr/share/mios/quickshell/SysmonDetails.qml,
// usr/share/mios/mios.toml [desktop.topbar] [desktop.topbar.sysmon] [desktop.mobile] [desktop.hyprland.hyprbars],
// tests/test-island-sysmon.py
import QtQuick
import QtQuick.Controls
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Networking
import Quickshell.Services.Pipewire
import Quickshell.Services.UPower

QS.PanelWindow {
    id: pill
    required property QtObject shellState
    property real viewportWidth: 0 // optional native nested output width while Qt screen metadata catches up
    readonly property real outputWidth: viewportWidth > 0 ? viewportWidth : (screen ? screen.width : 0)
    property QtObject theme: Theme {}
    readonly property var bar: theme.topbar || ({})
    readonly property var commands: bar.commands || ({})
    property string popup: ""   // "", "calendar" or "power"
    readonly property int popupMs: bar.popup_ms !== undefined ? bar.popup_ms : 200
    readonly property bool onFocusedScreen: !Hyprland.focusedMonitor || Hyprland.focusedMonitor.name === screen.name
    function shown(key) {
        return typeof shellState.topbarShown === "function" ? shellState.topbarShown(key) : (!bar.visibility || bar.visibility[key] !== false)
    }
    // Frames per second, on every output (owner 2026-12-05 14:55: "FPS shows on all desktops"): what this output shows
    // per second -- the compositor's rate for it (mios-pacing), or on a remote output with a client attached the frames
    // that client gets (remoteFrames) -- and the focused window's own committed rate beside it when that window is on
    // this output (mios-pacing's focused-window meter; 0 = the window drew nothing, hidden when unknown). Each part
    // names its source by an icon, so "60 / 0" never reads as a missing remote client.
    readonly property real outputFps: typeof shellState.fpsFor === "function" ? shellState.fpsFor(screen.name) : -1
    readonly property real windowFps: typeof shellState.windowFpsFor === "function" ? shellState.windowFpsFor(screen.name) : -1
    readonly property bool remoteFrames: typeof shellState.fpsDelivered === "function" && shellState.fpsDelivered(screen.name)
    readonly property string fpsOutputText: (remoteFrames ? "\u{f08b9} " : "\u{f0379} ")
                                            + (outputFps < 0 ? "—" : remoteFrames ? outputFps.toFixed(1) : String(Math.round(outputFps))) + " FPS"
    readonly property string fpsWindowText: windowFps >= 0 ? "  \u{f08c6} " + windowFps + " FPS" : ""
    // The item itself never drops; where the row is short (a phone between its windows' tabs) the window's part gives
    // way at its place in drop_order ("window_fps", before remote and power), so the output's rate and the remote icon
    // keep their place.
    readonly property bool fpsWindowShown: fpsWindowText !== "" && dropped.indexOf("window_fps") < 0
    readonly property string fpsText: fpsOutputText + (fpsWindowShown ? fpsWindowText : "")
    readonly property string fpsName: (remoteFrames ? "Frames the remote device gets: " : "Frames this display shows: ")
                                      + (outputFps < 0 ? "unknown" : (remoteFrames ? outputFps.toFixed(1) : String(Math.round(outputFps))) + " per second")
                                      + (windowFps >= 0 ? "; focused window: " + windowFps + " per second" : "")
    property bool batteryHoverOpen: false
    property bool batteryPanelHovered: false
    readonly property bool batteryHovering: batteryItemsHover.hovered || batteryPanelHovered
    onBatteryHoveringChanged: {
        if (batteryHovering) { batteryLeave.stop(); batteryEnter.restart() }
        else { batteryEnter.stop(); batteryLeave.restart() }
    }
    Timer { id: batteryEnter; interval: Math.max(1, pill.popupMs); onTriggered: pill.batteryHoverOpen = true }
    Timer { id: batteryLeave; interval: Math.max(1, pill.popupMs); onTriggered: pill.batteryHoverOpen = false }
    // Extra shell scale for this output (Mobile.uiScale: policy scale / scale the compositor applied; 1
    // when the compositor scaled it). Window geometry is in compositor px, the row's contents in shell
    // units (`content` below).
    readonly property real ui: screen ? Mobile.uiScale(screen.name) : 1

    // ---- mobile layout profile (Mobile.qml) ------------------------------------------------------
    readonly property bool mobile: !!screen && Mobile.isMobile(screen.name)
    readonly property var mobileCfg: Mobile.config || ({})
    readonly property var hyprMonitor: screen ? Hyprland.monitorFor(screen) : null
    readonly property var screenWindows: hyprMonitor && hyprMonitor.activeWorkspace ? hyprMonitor.activeWorkspace.toplevels.values : []
    // A special workspace shown on this output: Hyprland draws its windows over the active workspace's, so they count
    // as shown here too (the monitor's specialWorkspace, as EdgeReveal.qml reads it).
    readonly property int specialId: {
        const mo = hyprMonitor && hyprMonitor.lastIpcObject ? hyprMonitor.lastIpcObject : null
        const id = mo && mo.specialWorkspace ? Number(mo.specialWorkspace.id) : 0
        return isFinite(id) ? id : 0
    }
    readonly property var specialWindows: specialId === 0 ? [] : Hyprland.toplevels.values.filter(t => {
        const o = t.lastIpcObject
        const ws = t.workspace ? t.workspace.id : (o && o.workspace ? o.workspace.id : null)
        return ws === specialId
    })
    // The window the controls (bar or shoulders) belong to: the focused one when it is on this output, else the one
    // last focused on this output, else the last one shown there (the one-window layout shows one at a time). Never a
    // window of another output: each output's bar acts on its own window.
    property string lastFocused: ""
    readonly property var target: {
        const list = shownWindows
        if (!list.length) return null
        for (const t of list) if (t.activated) return t
        for (const t of list) if (String(t.address) === lastFocused) return t
        return list[list.length - 1]
    }
    function rememberFocus() {
        const a = Hyprland.activeToplevel
        if (a && shownWindows.indexOf(a) >= 0) lastFocused = String(a.address)
    }
    Connections { target: Hyprland; function onActiveToplevelChanged() { pill.rememberFocus() } }
    onShownWindowsChanged: rememberFocus()
    readonly property string targetAddress: {
        if (!target || !target.address) return ""
        const a = String(target.address)
        const full = a.startsWith("0x") ? a : "0x" + a
        return /^0x[0-9a-fA-F]+$/.test(full) ? full : ""
    }
    // The window menu has a window: the bar's controls (layout.window_controls), else the mobile tabs.
    readonly property bool shoulders: controlsInBar ? controlsShown : (mobile && target !== null && !(reveal && reveal.fullscreen))
    // The compositor draws the tabs (hyprbars mobile mode) when the projection says it applied them.
    readonly property bool barsTabs: mobile && Mobile.hyprbarsTabs
    // The window's own top-corner rounding on this output: the global rounding unless [desktop.mobile]
    // window_rounding = false keeps mobile windows square. The tabs' corner/fillet rules follow it.
    readonly property real windowRadius: mobile && mobileCfg.window_rounding !== false ? Glass.rounding : 0
    // Mobile: the row is one touch target tall (the tabs' height); desktop: the bar height.
    readonly property real rowHeight: controlsInBar && mobile ? Math.max(Glass.bar, Glass.touchTarget) : Glass.bar
    // Remote effects profile for this output (Glass.profileFor): "lite" where [desktop.mobile.remote_effects]
    // applies (the layer namespace below then selects the cheaper hyprglass preset), else "full". Published in
    // the "mobile" IPC state.
    readonly property string effects: screen ? Glass.profileFor(screen.name) : "full"
    readonly property bool dotHover: leftTab.dot.hovered || rightTab.dot.hovered
    readonly property bool dotIcons: !Glass.iconOnHover || dotHover
    // The window's left/right inset on a mobile output (workspace gaps_out); the tabs line up with it.
    readonly property int windowInset: mobileCfg.gaps_out_px !== undefined ? mobileCfg.gaps_out_px : Glass.gap
    readonly property var controls: Array.isArray(mobileCfg.window_controls) ? mobileCfg.window_controls : []

    // ---- the one bar ([desktop.topbar.layout]) -------------------------------------------------------------------
    readonly property var layout: bar.layout || ({})
    // Optional: the focused window's controls ride in the bar (window_controls; the vendor keeps them on each window).
    readonly property bool controlsInBar: layout.window_controls === true
    // The windows' own mobile tabs share this output's row: the bar sits in the room between them.
    readonly property bool tabsInRow: mobile && !controlsInBar
    // grow_when_empty: "narrow" (the default) = only on a small output -- the [desktop.mobile] verdict (Mobile.qml: a
    // phone, a portrait or narrow remote display) --, "always", "never"; true / false as "always" / "never".
    readonly property string growMode: {
        const g = layout.grow_when_empty
        if (g === true) return "always"
        if (g === false) return "never"
        return g === "always" || g === "never" ? g : "narrow"
    }
    readonly property bool growsHere: growMode === "always" || (growMode === "narrow" && mobile)
    // The surface spans the output's top row and the bar moves and resizes inside it (mobile, the controls in the bar,
    // or an output the bar may grow on); elsewhere it is the bar itself, centred.
    readonly property bool spanRow: mobile || controlsInBar || growsHere
    readonly property bool portrait: !!screen && screen.height > screen.width
    // Windows shown on this output now (its active workspace and a special workspace shown over it; hidden / unmapped
    // ones do not count).
    readonly property var shownWindows: Array.from(screenWindows || []).concat(specialWindows).filter(t => {
        const o = t ? t.lastIpcObject : null
        return !!t && !(o && (o.hidden === true || o.mapped === false))
    })
    readonly property bool hasWindow: shownWindows.length > 0
    readonly property bool grown: growsHere && spanRow && !hasWindow && !overFullscreen
    function ratio(v, d) { const n = Number(v); return isFinite(n) && n > 0 ? n : d }
    // grown_width_ratio(_portrait) / grown_height_ratio from the SSOT; unset = no growth (the content's width, the row's
    // height): the shell types no ratio of its own.
    readonly property real grownWidthRatio: Math.min(1, ratio(mobile || portrait ? layout.grown_width_ratio_portrait : layout.grown_width_ratio, 0))
    readonly property real grownHeightRatio: Math.max(1, ratio(layout.grown_height_ratio, 1))
    readonly property var grownItems: Array.isArray(layout.grown_items) ? layout.grown_items : []
    // The window controls in the bar: they belong to the target window (the focused one on this output, else the one
    // last focused there) and collapse out of the bar when the output has none.
    readonly property bool controlsShown: controlsInBar && target !== null
    readonly property bool controlsCollapsed: {
        const c = String(layout.controls_collapse || "narrow")
        return c === "always" || (c === "narrow" && (mobile || controlsOverflow))
    }
    // One hit target per item: the row height (the hyprbars touch_target on a mobile output).
    readonly property real hitSize: rowHeight
    readonly property var controlButtons: {
        if (!controlsShown) return []
        const close = Glass.closeButton
        const out = []
        for (const b of Glass.buttons) if (!controlsCollapsed || b === close) out.push({ kind: "button", button: b })
        out.push({ kind: "menu", button: Glass.menuButton })
        return out
    }
    function runButton(b) {
        const address = pill.targetAddress
        pill.popup = ""
        if (!b || !b.action || !address) return
        // hyprbars actions act on the active window: focus the target first unless it is the focused window
        const focus = target && target.activated ? "" : "hyprctl dispatch 'hl.dsp.focus({window = \"address:" + address + "\"})' >/dev/null; "
        QS.Quickshell.execDetached(["sh", "-c", focus + String(b.action).split("{address}").join(address)])
    }
    // Fitting: the modules wanted on this output (visibility, plus grown_items while grown) in row order, and the ones
    // that drop out in drop_order until the rest fits the row. Widths are the items' own (independent of visibility).
    readonly property var dropOrder: Array.isArray(layout.drop_order) ? layout.drop_order : []
    function wanted(key) { return shown(key) || (grown && grownItems.indexOf(key) >= 0) }
    // The room the bar may take (shell units, the bar's own end padding off): the row between the edge margins, or on a
    // mobile output the room the windows' tabs leave.
    readonly property real rowMaxWidth: Math.max(0, (tabsInRow ? tabsGoal.w : outputWidth - 2 * islandMargin) / ui - Glass.bar)
    readonly property var dropped: {
        const items = moduleWidths()
        // the window's part of the fps item (window_fps) is part of that item: no gap of its own
        const own = k => k !== "window_fps"
        let total = 0, n = 0
        for (const k in items) { total += items[k]; if (own(k)) n++ }
        const room = rowMaxWidth
        const out = []
        for (const k of dropOrder) {
            if (total + Math.max(0, n - 1) * Glass.gap <= room) break
            if (items[k] === undefined) continue
            total -= items[k]; if (own(k)) n--; out.push(k)
        }
        return out
    }
    // "No room for every button": the full set (every hyprbars button and the window menu at their own sizes and
    // spacing, and the separator after them) beside what always stays (the settings item, the clock) is wider than the
    // row. Measured from the items themselves, no hand-typed share of the row.
    readonly property bool controlsOverflow: controlsInBar && Glass.buttons.length > 1 && fullControlsWidth + keptWidth > rowMaxWidth
    readonly property real fullControlsWidth: {
        let w = Glass.menuButton.size + Glass.buttons.length * Glass.inset + Glass.hairline + 2 * Glass.gap
        for (const b of Glass.buttons) w += b.size
        return w
    }
    readonly property real keptWidth: settingsGlyph.width + 2 * (Glass.hairline + Glass.gap) + (shown("clock") ? timeGlyph.width + Glass.gap : 0)
    function fits(key) { return wanted(key) && dropped.indexOf(key) < 0 }
    // A module is there at all (its source exists): only those take room.
    function avail(key) {
        if (key === "remote") return shellState.remoteAttached === true
        if (key === "sound") return !!sink && !!sink.audio
        if (key === "sysmon") return sysmonItems.available.length > 0
        if (key === "workspaces") return !!Hyprland.focusedWorkspace
        return true
    }
    // the system monitor fits itself into what is left (SysmonItems maxWidth): it needs room for its first item only
    readonly property real sysmonMinWidth: sysmonItems.available.length ? Math.ceil(sysmonItems.cellsFor(sysmonItems.available[0], false) * sysmonItems.cellWidth) : 0
    function moduleWidths() {
        const m = { workspaces: wsGlyph.width, network: netGlyph.width, remote: remoteGlyph.width, sound: soundGlyph.width,
                    batteries: batteryItems.implicitWidth, sysmon: pill.sysmonMinWidth, fps: fpsOutputMetrics.advanceWidth,
                    date: dateGlyph.width, clock: timeGlyph.width, notifications: notificationsGlyph.width, power: powerGlyph.width }
        // the settings item, the separators and the window controls always take their room
        const out = { settings: settingsGlyph.width + 2 * (Glass.hairline + Glass.gap) }
        if (controlsShown) out.controls = controlsGroup.implicitWidth
        for (const k in m) if (wanted(k) && avail(k)) out[k] = m[k]
        // the fps item measured in its two parts (from the text, not the glyph whose text depends on the fit)
        if (out.fps !== undefined && fpsWindowText !== "") out.window_fps = fpsWindowMetrics.advanceWidth
        return out
    }
    // The remote module: an icon like every element of the bar (the owner's decision of 5 December 03:50). Who is
    // connected (the RDP client's address, without IPv4-mapped prefix and port) is its accessible name and in the
    // device's controls (click); the frames per second are the fps module's, on the output they are delivered to.
    readonly property var rdp: shellState.rdpStats || ({})
    readonly property string remoteHost: {
        let p = String(((rdp.client || {}).peer) || "")
        const v6 = /^\[(.*)\]:\d+$/.exec(p)
        if (v6) p = v6[1]
        else if (/^[^:]+:\d+$/.test(p)) p = p.replace(/:\d+$/, "")
        return p.replace(/^::ffff:/i, "")
    }
    readonly property string remoteText: "\u{f011c}"
    readonly property bool controlIcons: mobile || !Glass.iconOnHover || controlsHover.hovered

    // ---- mobile island geometry (output-local compositor px) -------------------------------------------------------
    readonly property real islandMargin: Glass.gap * ui         // the global edge margin, as everywhere
    // margins.top: one gap above a window's raised controls tab -- and flush with the top edge over a fullscreen window,
    // whose controls tab hangs from the screen's top edge (hyprbars inset tab): the row keeps the tab's centre line.
    readonly property real islandTop: Math.round((overFullscreen ? 0 : Glass.gap) * ui)
    readonly property real islandHeight: Math.round(rowHeight * ui)
    readonly property real tabBarHeight: Glass.barHeight
    // The controls-tab boxes (fillets excluded) of a window from its goal geometry, by the plugin's own rule
    // (hyprbars-overlay.patch mobileTabs/computeInset): bar_height tall, button + 2 x pill_padding wide, one rounding
    // plus one fillet in from each side, rising from the top edge -- or hanging inside it when there is no room above.
    // The shell-drawn fallback tabs sit in the island's row.
    function tabsOf(t) {
        const o = t ? t.lastIpcObject : null
        // (at/size arrive as sequence wrappers, not JS arrays: test the length)
        if (!o || !o.at || !o.size || !(o.at.length >= 2) || !(o.size.length >= 2) || o.hidden === true || o.mapped === false) return []
        const ox = hyprMonitor && typeof hyprMonitor.x === "number" ? hyprMonitor.x : (screen ? screen.x : 0)
        const oy = hyprMonitor && typeof hyprMonitor.y === "number" ? hyprMonitor.y : (screen ? screen.y : 0)
        const H = tabBarHeight, w = Glass.mobileTabWidth
        const inset = Glass.mobileTabInset(H, windowRadius)
        const x = Number(o.at[0]) - ox, y = Number(o.at[1]) - oy, ww = Number(o.size[0])
        if (!isFinite(x) || !isFinite(y) || !(ww > 0)) return []
        const top = !barsTabs ? islandTop : (y - H < 0 ? y : y - H)
        return [{ x: x + inset, y: top, w: w, h: barsTabs ? H : islandHeight, side: "left", address: String(o.address || "") },
                { x: x + ww - inset - w, y: top, w: w, h: barsTabs ? H : islandHeight, side: "right", address: String(o.address || "") }]
    }
    // every tab on this output's shown workspace (each window carries its own pair)
    readonly property var tabRects: {
        if (!mobile || overFullscreen || controlsInBar) return []
        let out = []
        for (const t of (screenWindows || [])) out = out.concat(tabsOf(t))
        return out
    }
    readonly property var islandGoal: barGoal
    // The one bar: collapsed to its content with a window on the output, grown with none where it may grow. Its room is
    // the row between the edge margins, or on a mobile output the largest room the windows' tabs leave (tabsGoal); it is
    // centred on the output when it fits there, else centred in its room.
    readonly property real contentWidth: (row.implicitWidth + Glass.bar) * ui
    readonly property var barGoal: {
        const W = outputWidth
        const room = tabsInRow ? tabsGoal : ({ x: islandMargin, w: Math.max(0, W - 2 * islandMargin) })
        const h = Math.round(rowHeight * (grown ? grownHeightRatio : 1) * ui)
        if (!(room.w > 0)) return ({ x: room.x, w: 0, h: h })
        const w = Math.round(Math.min(room.w, Math.max(contentWidth, grown ? room.w * grownWidthRatio : 0)))
        let x = Math.round((W - w) / 2)
        if (x < room.x || x + w > room.x + room.w) x = Math.round(room.x + (room.w - w) / 2)
        return ({ x: x, w: w, h: h })
    }
    // The room between the windows' tabs: the largest contiguous free horizontal segment between [islandMargin,
    // W - islandMargin] that keeps at least islandMargin clear of every tab on its row (1D free-span interval algorithm).
    readonly property var tabsGoal: {
        const W = screen ? screen.width : 0
        if (W <= 2 * islandMargin) return ({ x: 0, w: 0 })

        const top = islandTop, bottom = islandTop + islandHeight
        const mid = W / 2

        // 1. Collect horizontal blocked intervals [r.x - islandMargin, r.x + r.w + islandMargin] for all tabs vertically intersecting the row
        let blocked = []
        for (const r of tabRects) {
            if (r.y >= bottom + islandMargin || r.y + r.h <= top - islandMargin) continue   // clear of the island's row
            const bStart = Math.max(islandMargin, r.x - islandMargin)
            const bEnd = Math.min(W - islandMargin, r.x + r.w + islandMargin)
            if (bEnd > bStart) blocked.push({ start: bStart, end: bEnd })
        }

        // 2. Sort and merge overlapping / adjacent blocked intervals
        blocked.sort((a, b) => a.start - b.start)
        let merged = []
        for (const b of blocked) {
            if (!merged.length) {
                merged.push({ start: b.start, end: b.end })
            } else {
                let prev = merged[merged.length - 1]
                if (b.start <= prev.end) {
                    prev.end = Math.max(prev.end, b.end)
                } else {
                    merged.push({ start: b.start, end: b.end })
                }
            }
        }

        // 3. Compute complementary free intervals within [islandMargin, W - islandMargin]
        let free = []
        let cur = islandMargin
        for (const m of merged) {
            if (m.start > cur) {
                free.push({ start: cur, end: m.start, len: m.start - cur })
            }
            cur = Math.max(cur, m.end)
        }
        if (cur < W - islandMargin) {
            free.push({ start: cur, end: W - islandMargin, len: (W - islandMargin) - cur })
        }

        if (!free.length) return ({ x: mid, w: 0 })

        // 4. Select optimal free interval (maximize length; tie-breaker: closest to screen midpoint W / 2)
        let best = null
        for (const f of free) {
            if (!best) {
                best = f
            } else if (f.len > best.len + 0.001) {
                best = f
            } else if (Math.abs(f.len - best.len) <= 0.001) {
                const fCenter = (f.start + f.end) / 2
                const bestCenter = (best.start + best.end) / 2
                if (Math.abs(fCenter - mid) < Math.abs(bestCenter - mid)) {
                    best = f
                }
            }
        }

        // 5. Inward snapping for integer pixel precision and safety invariant preservation
        const left = Math.ceil(best.start)
        const right = Math.floor(best.end)
        const w = Math.max(0, right - left)

        // 6. If available span w < islandHeight (28 px), collapse to width 0 at gap center
        if (w < islandHeight) {
            const c = (best.start + best.end) / 2
            return ({ x: c, w: 0 })
        }

        return ({ x: left, w: w })
    }
    // The drawn island (animated toward islandGoal).
    property real islandX: 0
    property real islandW: 0
    property real islandH: islandHeight
    property bool islandPlaced: false
    property var islandTarget: ({ x: 0, w: 0 })
    // Between the windows' tabs the bar moves on the tabs' leaf ([desktop.mobile] island_motion / island_hold); elsewhere
    // on the layout's (motion / motion_hold).
    readonly property var islandMotion: !tabsInRow ? Mobile.motion(typeof layout.motion === "string" ? layout.motion : "fadeIn")
                                                   : Mobile.motion(typeof mobileCfg.island_motion === "string" ? mobileCfg.island_motion : "fadeIn")
    readonly property int islandHoldMs: {
        const leaves = !tabsInRow && Array.isArray(layout.motion_hold) ? layout.motion_hold
                     : Array.isArray(mobileCfg.island_hold) ? mobileCfg.island_hold : ["windowsOut", "fadeOut"]
        let ms = 0
        for (const l of leaves) { const m = Mobile.motion(String(l)); if (m) ms = Math.max(ms, m.duration) }
        return ms
    }
    onIslandGoalChanged: placeIsland()
    function placeIsland() {
        const g = islandGoal
        if (!g) return
        const gh = g.h !== undefined ? g.h : islandHeight
        if (!spanRow || !islandPlaced || !visible || !islandMotion || islandMotion.duration <= 0) {
            islandAnim.stop(); islandHold.stop()
            islandX = g.x; islandW = g.w; islandH = gh; islandTarget = g
            islandPlaced = spanRow
            return
        }
        if (Math.abs(g.x - islandTarget.x) < 0.5 && Math.abs(g.w - islandTarget.w) < 0.5 && Math.abs(gh - (islandTarget.h !== undefined ? islandTarget.h : islandHeight)) < 0.5) return
        // an edge moving inward = a tab (or a window) arrived: out of its way now; only outward = it left: after it melted
        const inward = g.x > islandX + 0.5 || g.x + g.w < islandX + islandW - 0.5 || gh < islandH - 0.5
        // the bar waits only to grow (the last window closing) or, between tabs, to widen (a tab left); the rest follows
        // at once
        if (tabsInRow ? inward : !(gh > islandH + 0.5)) { islandHold.stop(); animateIsland() }
        else islandHold.restart()
    }
    function animateIsland() {
        const g = islandGoal, m = islandMotion
        if (!g || !m) return
        islandAnim.stop()
        islandTarget = g
        const curve = [m.bezier[0], m.bezier[1], m.bezier[2], m.bezier[3], 1, 1]
        for (const a of [islandAnimX, islandAnimW, islandAnimH]) {
            a.duration = Math.round(m.duration)
            a.easing.type = Easing.BezierSpline
            a.easing.bezierCurve = curve
        }
        islandAnimX.from = islandX; islandAnimX.to = g.x
        islandAnimW.from = islandW; islandAnimW.to = g.w
        islandAnimH.from = islandH; islandAnimH.to = g.h !== undefined ? g.h : islandHeight
        islandAnim.start()
    }
    ParallelAnimation {
        id: islandAnim
        NumberAnimation { id: islandAnimX; target: pill; property: "islandX" }
        NumberAnimation { id: islandAnimW; target: pill; property: "islandW" }
        NumberAnimation { id: islandAnimH; target: pill; property: "islandH" }
    }
    Timer { id: islandHold; interval: Math.max(1, pill.islandHoldMs); onTriggered: pill.animateIsland() }
    // The focused window's tabs anchor the window-menu popups (and are drawn here in the fallback).
    readonly property var targetTabs: tabsOf(target)
    // Width of the row's other visible items and their gaps (mobile: what the monitor items must leave room for).
    readonly property real rowFixedWidth: {
        let w = 0, n = 0
        for (const c of row.children) {
            if (c === sysmonItems || !c.visible) continue
            w += c.width; n++
        }
        return w + n * row.spacing
    }
    // Desktop: hovering the monitor items opens their details (no focus grab) after one popup_ms of intent; leaving
    // both the items and the popup closes them. A tap or click pins them (popup "sysmon", dismissed like the others).
    readonly property bool sysmonHovering: sysmonItems.hovered || sysmonPanelHover.hovered
    property bool sysmonHoverOpen: false
    onSysmonHoveringChanged: {
        if (sysmonHovering) { sysmonLeave.stop(); if (!mobile && Sysmon.hoverDetails) sysmonEnter.restart() }
        else { sysmonEnter.stop(); sysmonLeave.restart() }
    }
    Timer { id: sysmonEnter; interval: Math.max(1, pill.popupMs); onTriggered: pill.sysmonHoverOpen = true }
    Timer { id: sysmonLeave; interval: Math.max(1, pill.popupMs); onTriggered: pill.sysmonHoverOpen = false }
    onShouldersChanged: if (!shoulders && (popup === "controls" || popup === "appmenu")) popup = ""
    onMobileChanged: { popup = ""; islandPlaced = false; placeIsland(); publishIsland() }
    onSpanRowChanged: { islandPlaced = false; placeIsland(); publishIsland() }
    onUiChanged: publishIsland()
    // `{address}` in a [desktop.mobile].window_controls action is the target window; only a 0x-hex
    // address is ever substituted, so the shell command cannot be widened by a window.
    // [desktop.mobile].close_action, else the window_controls entry labelled "Close".
    readonly property string closeAction: {
        if (mobileCfg.close_action) return String(mobileCfg.close_action)
        for (let i = 0; i < controls.length; i++)
            if (String(controls[i].label || "").toLowerCase() === "close") return String(controls[i].action || "")
        return ""
    }
    function closeTarget(): void { runWindowControl(closeAction) }
    function toggleControls(): void { popup = (popup === "controls" || popup === "appmenu") ? "" : "controls" }

    function runWindowControl(action) {
        const address = pill.targetAddress
        pill.popup = ""
        if (!action || !address) return
        QS.Quickshell.execDetached(["sh", "-c", String(action).split("{address}").join(address)])
    }
    // Focused app's exported menu, the appmenu-exporter contract AppMenu.qml reads.
    property var menuSnap: ({})
    FileView {
        path: QS.Quickshell.env("MIOS_APPMENU_JSON") || ((QS.Quickshell.env("XDG_RUNTIME_DIR") || "/run/user/1000") + "/mios/appmenu.json")
        watchChanges: true
        preload: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: { try { pill.menuSnap = JSON.parse(text()) || ({}) } catch (e) { pill.menuSnap = ({}) } }
        onLoadFailed: pill.menuSnap = ({})
    }
    readonly property string targetAppId: target && target.wayland ? target.wayland.appId : ""
    readonly property var targetEntry: targetAppId ? QS.DesktopEntries.heuristicLookup(targetAppId) : null
    readonly property string targetName: !targetAppId ? "" : (targetEntry ? targetEntry.name : targetAppId)
    // Menus flattened: each menu's label as a header, its items (submenus inline, two levels) below.
    readonly property var appMenuRows: {
        const s = menuSnap, out = []
        if (!targetAppId || !s || s.app_id !== targetAppId || s.address !== targetAddress || !Array.isArray(s.menus)) return out
        function walk(items, depth) {
            for (const it of items) {
                if (!it || !it.label || out.length >= 80) continue
                out.push({ item: it, depth: depth, header: false })
                if (depth < 3 && Array.isArray(it.submenu) && it.submenu.length) walk(it.submenu, depth + 1)
            }
        }
        for (const m of s.menus) {
            if (!m || !m.label) continue
            if (m.action) {
                out.push({ item: { id: m.action, label: m.label, enabled: m.enabled !== false }, depth: 0, header: false })
                continue
            }
            if (!Array.isArray(m.items) || !m.items.length) continue
            out.push({ item: m, depth: 0, header: true })
            walk(m.items, 1)
        }
        return out
    }

    // Fullscreen edge reveal (EdgeReveal.qml): under a fullscreen window the island hides, reserves
    // nothing, and comes back on the overlay layer above it while the pointer is at the top edge.
    property QtObject reveal: null
    readonly property bool overFullscreen: !!reveal && reveal.topActive
    readonly property string hudAlignment: "center"
    readonly property real hudScreenX: spanRow ? 0 : (outputWidth - width) / 2
    // "mios-topbar-remote" where [desktop.mobile.remote_effects] applies (Mobile.layerNamespace): the
    // compositor draws this layer's glass with the remote preset.
    WlrLayershell.namespace: Mobile.layerNamespace("mios-topbar", screen ? screen.name : "")
    WlrLayershell.layer: WlrLayer.Overlay
    anchors.top: true
    // Desktop: a centred island as wide as its contents. Mobile: the surface spans the row and the island inside it
    // fills the room between the window tabs (islandGoal); the rest of the surface is transparent and takes no input.
    anchors.left: spanRow
    anchors.right: spanRow
    margins.top: islandTop
    implicitWidth: spanRow ? outputWidth
                           : Math.min(Math.ceil((row.implicitWidth + Glass.bar) * ui), outputWidth - Math.round(2 * Glass.gap * ui))
    // the bar row tall; on an output the bar may grow on, as tall as the grown bar (the reserved zone stays the collapsed
    // row's: windows never move)
    implicitHeight: Math.round(rowHeight * (growsHere ? grownHeightRatio : 1) * ui)
    // Design language ([theme.shell]): the zone is the bar row itself and the compositor adds margins.top, so a window
    // under the row starts at edge margin + bar -- its controls tab (bar tall, hyprbars) rises exactly into the row and
    // shares the island's and the app-menu pills' vertical centre (Glass.barCentre); desktop and mobile alike. Under a fullscreen window the zone is 0 (nothing
    // reserved). The mode stays Normal: Quickshell sets it to Normal whenever exclusiveZone is written, so a second
    // binding switching it to Ignore races that write and could leave the zone ignored. EdgeReveal's guard re-asserts
    // the zone (reserveNudge, reserveRebuild) when the compositor lost it.
    exclusiveZone: zoneFor(overFullscreen, rowHeight, Glass.gap, ui) + (overFullscreen ? 0 : reserveNudge)
    exclusionMode: QS.ExclusionMode.Normal
    function zoneFor(fs, row, margin, scale) { return fs ? 0 : Math.round((row + margin) * scale) }
    property int reserveNudge: 0
    property bool reserveRebuild: false
    // What the compositor then reserves on the top edge (the zone plus margins.top), from the current inputs.
    function reserveExpectedNow() {
        const z = zoneFor(overFullscreen, rowHeight, Glass.gap, ui)
        return z > 0 ? z + Math.round(Glass.gap * ui) : 0
    }
    function reserveDiag() {
        return { zone: exclusiveZone, mode: exclusionMode, layer: WlrLayershell.layer, visible: visible,
                 nudge: reserveNudge, over_fullscreen: overFullscreen, ui: ui, row: rowHeight, margin: Glass.gap }
    }
    function nudgeReserve() { reserveNudge = 1; reserveNudgeBack.restart() }
    function recreateReserve() { reserveRebuild = true; Qt.callLater(() => { pill.reserveRebuild = false }) }
    Timer { id: reserveNudgeBack; interval: 250; onTriggered: pill.reserveNudge = 0 }
    onRevealChanged: if (reveal) reveal.topSurface = pill
    Component.onDestruction: if (reveal && reveal.topSurface === pill) reveal.topSurface = null
    // islandShown: the top row's reveal, or a notification growing out of the island (EdgeReveal.qml).
    visible: (!overFullscreen || reveal.islandShown) && !reserveRebuild
    color: "transparent"
    // Input: desktop, the row; mobile, the pill and the shell-drawn tabs only -- the compositor's tabs under this
    // transparent surface must receive their own taps (hyprbars ignores input under a layer surface).
    mask: QS.Region {
        item: pill.spanRow ? island : rowMask
        QS.Region { item: pill.mobile && pill.shoulders && !pill.barsTabs && !pill.controlsInBar ? leftTab.box : null }
        QS.Region { item: pill.mobile && pill.shoulders && !pill.barsTabs && !pill.controlsInBar ? rightTab.box : null }
    }
    Item { id: rowMask; width: pill.width; height: Math.round(pill.rowHeight * pill.ui) }
    onPopupChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onSysmonHoverOpenChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onBatteryHoverOpenChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onVisibleChanged: if (!visible && reveal && reveal.islandHovered) Qt.callLater(() => { if (!pill.visible && pill.reveal) pill.reveal.islandHovered = false })

    // Publish the island's rectangle so the top-left app menus (AppMenu.qml) never run under it.
    function publishIsland() {
        if (!screen) return
        const h = Math.round(rowHeight * ui)
        const g = islandGoal
        if (spanRow && g) ShellGeometry.setIsland(screen.name, Math.round(g.x), islandTop, Math.round(g.w), g.h !== undefined ? g.h : h)
        else ShellGeometry.setIsland(screen.name, Math.round(hudScreenX), islandTop, width, h)
    }
    onIslandTargetChanged: publishIsland()
    onWidthChanged: publishIsland()
    onHeightChanged: publishIsland()
    onHudScreenXChanged: publishIsland()
    Component.onCompleted: { placeIsland(); publishIsland(); if (reveal) reveal.topSurface = pill }
    // The island as drawn now (mobile: animated between the tabs), its radius and whether it is mapped: the
    // notification blob (Notifications.qml) starts as this rectangle and melts back into it.
    readonly property var drawnIsland: !screen ? null : ({
        x: spanRow ? islandX : hudScreenX, y: islandTop,
        width: spanRow ? Math.max(0, islandW) : width, height: spanRow ? Math.round(islandH) : Math.round(rowHeight * ui),
        radius: island.radius * ui, shown: visible && backingWindowVisible })
    onDrawnIslandChanged: if (drawnIsland) ShellGeometry.setDrawnIsland(screen.name, drawnIsland)

    function run(key) {
        const command = pill.commands[key]
        pill.popup = ""
        if (command) QS.Quickshell.execDetached(["sh", "-c", command])
    }

    readonly property var focusedEntry: {
        const top = ToplevelManager.activeToplevel
        return top ? QS.DesktopEntries.heuristicLookup(top.appId) : null
    }
    readonly property string focusedName: {
        const top = ToplevelManager.activeToplevel
        if (!top) return ""
        return focusedEntry ? focusedEntry.name : top.appId
    }

    PwObjectTracker { objects: [Pipewire.defaultAudioSink] }
    readonly property var sink: Pipewire.defaultAudioSink
    readonly property var battery: UPower.displayDevice
    readonly property bool hasBattery: battery && battery.isPresent && battery.isLaptopBattery
    readonly property var batteryDevices: UPower.devices.values.filter(d => d.ready && d.isPresent
        && d.type !== UPowerDeviceType.LinePower && (d.state !== UPowerDeviceState.Unknown || d.percentage > 0))
    function batteryName(d) { return d.model || UPowerDeviceType.toString(d.type) }
    function batteryKind(d) {
        if (d.type === UPowerDeviceType.Ups) return "UPS"
        if (d.type === UPowerDeviceType.GamingInput) return "Controller"
        if (d.type === UPowerDeviceType.Battery) return "BAT"
        if (d.type === UPowerDeviceType.BluetoothGeneric) return "BT"
        return UPowerDeviceType.toString(d.type)
    }
    function batteryIcon(d) {
        switch (d.type) {
        case UPowerDeviceType.GamingInput: return "\u{f02b4}"
        case UPowerDeviceType.Phone: return "\u{f011c}"
        case UPowerDeviceType.Mouse: return "\u{f037d}"
        case UPowerDeviceType.Keyboard: return "\u{f030c}"
        case UPowerDeviceType.Headphones: return "\u{f02cb}"
        case UPowerDeviceType.Headset: return "\u{f02ce}"
        case UPowerDeviceType.Speakers:
        case UPowerDeviceType.OtherAudio: return "\u{f04c3}"
        case UPowerDeviceType.Tablet:
        case UPowerDeviceType.Pda: return "\u{f04f6}"
        case UPowerDeviceType.Computer: return "\u{f0322}"
        case UPowerDeviceType.Wearable: return "\u{f0589}"
        case UPowerDeviceType.Camera: return "\u{f0100}"
        case UPowerDeviceType.Pen: return "\u{f03eb}"
        case UPowerDeviceType.BluetoothGeneric: return "\u{f00af}"
        case UPowerDeviceType.Ups: return "\u{f06a5}"
        default: return batteryLevelIcon(d)
        }
    }
    // The charge as a battery glyph (md battery-10 .. battery, battery-outline when empty, charging bolt battery while
    // charging). A laptop/system battery is shown by this glyph alone; every other device (controller, mouse, headset,
    // phone ...) by its device glyph followed by this one, so the kind and the level read at a glance.
    function batteryLevelIcon(d) {
        if (d.state === UPowerDeviceState.Charging) return "\u{f0084}"
        const level = Math.max(0, Math.min(10, Math.round(d.percentage * 10)))
        return level >= 10 ? "\u{f0079}" : level <= 0 ? "\u{f008e}" : String.fromCodePoint(0xf007a + level - 1)
    }
    function batteryIsSystem(d) { return d.type === UPowerDeviceType.Battery || d.type === UPowerDeviceType.Unknown }
    function batteryGlyphs(d) { return batteryIsSystem(d) ? batteryLevelIcon(d) : batteryIcon(d) + " " + batteryLevelIcon(d) }

    // ---- scroll volume ([desktop.topbar] volume_scroll*, volume_osd_ms) ------------------------------------------------
    // The wheel anywhere on the island steps the default sink's volume (one step per wheel notch; high-resolution
    // wheels and touchpads accumulate to a notch). Every volume or mute change -- the wheel, a media key, another app --
    // shows the level as a percentage chip in the island for volume_osd_ms, also when the sound item is hidden
    // ([desktop.topbar.visibility] sound = false); while the sound item is shown its own percentage carries it.
    readonly property bool volumeScroll: bar.volume_scroll !== false
    readonly property real volumeStepPct: bar.volume_scroll_step_pct > 0 ? bar.volume_scroll_step_pct : 5
    readonly property real volumeMax: (bar.volume_max_pct > 0 ? bar.volume_max_pct : 100) / 100
    readonly property int volumeOsdMs: bar.volume_osd_ms !== undefined ? bar.volume_osd_ms : 1500
    readonly property int volumePct: sink && sink.audio ? Math.round(sink.audio.volume * 100) : -1
    readonly property bool volumeMuted: !!(sink && sink.audio && sink.audio.muted)
    property bool volumeOsd: false
    property int volumeSeen: -1          // last level seen: the first reading (startup, a sink change) shows nothing
    property string volumeSeenSink: ""
    property real volumeWheelAcc: 0
    Timer { id: volumeOsdHide; interval: Math.max(1, pill.volumeOsdMs); onTriggered: pill.volumeOsd = false }
    function showVolumeOsd() { if (volumeOsdMs > 0) { volumeOsd = true; volumeOsdHide.restart() } }
    function volumeChanged() {
        const id = sink ? String(sink.id) : ""
        if (volumePct >= 0 && volumeSeen >= 0 && id === volumeSeenSink) showVolumeOsd()
        volumeSeen = volumePct
        volumeSeenSink = id
    }
    onVolumePctChanged: volumeChanged()
    onVolumeMutedChanged: volumeChanged()
    function volumeIcon(pct, muted) {
        return muted || pct <= 0 ? "\u{f075f}" : pct < 34 ? "\u{f057f}" : pct < 67 ? "\u{f0580}" : "\u{f057e}"
    }
    readonly property string volumeText: volumePct < 0 ? "" : volumeIcon(volumePct, volumeMuted) + " " + (volumeMuted ? "muted" : volumePct + "%")
    // One wheel event (angleDelta.y, 120 per notch); returns the new level in percent, -1 when nothing changed.
    function volumeWheel(deltaY) {
        if (!volumeScroll || !sink || !sink.audio || !deltaY) return -1
        volumeWheelAcc += deltaY
        const notches = volumeWheelAcc > 0 ? Math.floor(volumeWheelAcc / 120) : Math.ceil(volumeWheelAcc / 120)
        if (notches === 0) return -1
        volumeWheelAcc -= notches * 120
        // Wheel-up never lowers the level: a sink another app set above volume_max_pct stays where it is (up only
        // unmutes it); wheel-down steps down from wherever it is.
        const current = sink.audio.volume
        const stepped = Math.round(current * 100 + notches * volumeStepPct) / 100
        const next = notches > 0 ? Math.max(current, Math.min(volumeMax, stepped)) : Math.max(0, Math.min(current, stepped))
        if (sink.audio.muted && notches > 0) sink.audio.muted = false
        if (next !== current) sink.audio.volume = next
        showVolumeOsd()
        return Math.round(next * 100)
    }
    readonly property bool online: Networking.devices.values.some(d => d.connected)

    property date now: new Date()
    Timer {
        interval: pill.bar.show_seconds ? 1000 : 10000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: pill.now = new Date()
    }
    readonly property string timeText: {
        const h24 = pill.bar.clock_24h !== false
        const secs = pill.bar.show_seconds ? ":ss" : ""
        return Qt.formatDateTime(now, h24 ? "HH:mm" + secs : "h:mm" + secs + " AP")
    }

    component Glyph: Text {
        color: pill.theme.fg
        font.family: pill.theme.fontFamily
        font.pixelSize: pill.theme.fontSize
        verticalAlignment: Text.AlignVCenter
        height: pill.rowHeight
    }
    component Hit: MouseArea {
        anchors.fill: parent
        cursorShape: Qt.PointingHandCursor
        acceptedButtons: Qt.LeftButton | Qt.RightButton
    }

    // ---- mobile tabs: the desktop controls tab split around the pill ------------------------------
    // ControlsTab: the hyprbars tab's silhouette rules, material and one hyprbars button, all bound to Glass.qml
    // (SSOT). Drawn by the compositor when barsTabs (then only the popup anchor), by the shell otherwise.
    component Tab: ControlsTab {
        visible: pill.shoulders && !pill.controlsInBar
        drawn: !pill.barsTabs
        rowHeight: pill.rowHeight
        tabWidth: Glass.mobileTabWidth
        windowRadius: pill.windowRadius
        showIcon: pill.dotIcons
    }
    // window edges and the tabs' box inset from them, in shell units
    readonly property real windowLeft: windowInset / ui
    readonly property real windowRight: (width - windowInset) / ui
    readonly property real tabInset: Glass.mobileTabInset(rowHeight, windowRadius)
    // Everything on the row is laid out in shell units and scaled by `ui` (Mobile.uiScale): where the
    // compositor could not apply the [desktop.scaling] policy scale to this output (e.g. a remote output
    // left at scale 1), the pill, shoulders and dots are still drawn at the policy's size.
    Item {
        id: content
        width: pill.width / pill.ui
        height: pill.height / pill.ui
        scale: pill.ui
        transformOrigin: Item.TopLeft

        GlassSurface {
            id: island
            // Desktop: the whole surface. Mobile: the room between the window tabs (islandX/islandW, animated).
            anchors.top: parent.top
            height: pill.spanRow ? pill.islandH / pill.ui : pill.rowHeight
            x: pill.spanRow ? pill.islandX / pill.ui : 0
            width: pill.spanRow ? Math.max(0, pill.islandW / pill.ui) : parent.width
            clip: pill.spanRow
            // The window-control tab's material and corner rule (Glass.qml); no outline: the tab has none,
            // its rim is the compositor's hyprglass fresnel.
            HoverHandler { onHoveredChanged: if (pill.reveal) pill.reveal.islandHovered = hovered }
            // The wheel anywhere on the island steps the volume (items with their own wheel action keep it).
            WheelHandler {
                enabled: pill.volumeScroll
                acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
                onWheel: event => { event.accepted = pill.volumeWheel(event.angleDelta.y) >= 0 || !!pill.sink }
            }

            Row {
                id: row
                anchors.centerIn: parent
                spacing: Glass.gap

                // The focused window's controls (layout.window_controls): the hyprbars buttons and the window menu.
                Row {
                    id: controlsGroup
                    visible: pill.controlsShown
                    spacing: pill.mobile ? 0 : Glass.inset
                    height: pill.rowHeight
                    HoverHandler { id: controlsHover }
                    Repeater {
                        model: pill.controlButtons.filter(c => c.kind === "button")
                        delegate: Item {
                            required property var modelData
                            width: pill.mobile ? Math.max(pill.hitSize, modelData.button.size) : modelData.button.size
                            height: pill.rowHeight
                            ControlDot {
                                anchors.centerIn: parent
                                button: parent.modelData.button
                                showIcon: pill.controlIcons
                                hitWidth: parent.width + (pill.mobile ? 0 : Glass.inset)
                                hitHeight: parent.height
                                Accessible.name: parent.modelData.button.closes ? "Close window" : "Window button"
                                onTapped: pill.runButton(parent.modelData.button)
                            }
                        }
                    }
                    Item {
                        width: pill.mobile ? Math.max(pill.hitSize, Glass.menuButton.size) : Glass.menuButton.size
                        height: pill.rowHeight
                        ControlDot {
                            id: menuDot
                            anchors.centerIn: parent
                            button: Glass.menuButton
                            showIcon: pill.controlIcons
                            hitWidth: parent.width + (pill.mobile ? 0 : Glass.inset)
                            hitHeight: parent.height
                            Accessible.name: "Window menu"
                            onTapped: pill.toggleControls()
                        }
                    }
                }
                Rectangle {
                    visible: controlsGroup.visible
                    width: Glass.hairline; height: Glass.control; y: (pill.rowHeight - height) / 2
                    color: pill.theme.outlineColor
                }
                Glyph {
                    id: wsGlyph
                    visible: pill.fits("workspaces")
                    text: Hyprland.focusedWorkspace ? "\u{f0570} " + Hyprland.focusedWorkspace.id : ""
                    color: pill.theme.subtle
                }
                Glyph {
                    id: netGlyph
                    visible: pill.fits("network")
                    text: pill.online ? "\u{f06f3}" : "\u{f06f4}"
                    color: pill.online ? pill.theme.fg : pill.theme.muted
                    Hit { onClicked: pill.togglePopup("network", "network") }
                }
                // Inbound: a remote device attached to this session (RDP). Moved here from the dock (the dock is
                // localhost/sessions, the topbar inbound/external/systems); the click opens the device's controls.
                Glyph {
                    id: remoteGlyph
                    visible: pill.fits("remote") && pill.shellState.remoteAttached === true
                    text: pill.remoteText
                    textFormat: Text.PlainText
                    color: pill.theme.success
                    Accessible.name: "Remote device connected: " + pill.remoteHost
                    Hit { onClicked: if (typeof pill.shellState.phoneRequested === "function") pill.shellState.phoneRequested() }
                }
                Glyph {
                    id: soundGlyph
                    visible: pill.fits("sound") && !!pill.sink && !!pill.sink.audio
                    text: pill.volumeText
                    font.bold: pill.volumeOsd
                    Accessible.name: !pill.sink || !pill.sink.audio ? "Sound" : "Volume " + Math.round(pill.sink.audio.volume * 100) + "%"
                    Hit {
                        onClicked: mouse => {
                            if (mouse.button === Qt.RightButton && pill.sink.audio) pill.sink.audio.muted = !pill.sink.audio.muted
                            else pill.togglePopup("sound", "sound")
                        }
                        onWheel: wheel => pill.volumeWheel(wheel.angleDelta.y)
                    }
                }
                Row {
                    id: batteryItems
                    spacing: Glass.gap
                    HoverHandler { id: batteryItemsHover }
                    Repeater {
                        model: pill.wanted("batteries") ? pill.batteryDevices : []
                        delegate: Glyph {
                            required property var modelData
                            text: pill.batteryGlyphs(modelData) + " " + Math.round(modelData.percentage * 100) + "%"
                            textFormat: Text.PlainText
                            Accessible.name: pill.batteryName(modelData) + ", " + Math.round(modelData.percentage * 100) + "%"
                            color: modelData.state === UPowerDeviceState.Charging ? pill.theme.success : pill.theme.fg
                            Hit { onClicked: pill.popup = pill.popup === "batteries" ? "" : "batteries" }
                        }
                    }
                }
                SysmonItems {
                    id: sysmonItems
                    visible: pill.fits("sysmon") && fitted.length > 0
                    theme: pill.theme
                    keys: pill.mobile ? Sysmon.mobileItems : Sysmon.items
                    compact: pill.mobile
                    // what is left of the bar's room (the row, or between the windows' tabs) after the other items
                    maxWidth: Math.max(0, pill.rowMaxWidth - pill.rowFixedWidth)
                    onTapped: pill.popup = pill.popup === "sysmon" ? "" : "sysmon"
                }
                Glyph {
                    id: fpsGlyph
                    // on every output (never dropped for room, never tied to a remote client; only its window part
                    // gives way, window_fps in drop_order)
                    visible: pill.fits("fps")
                    text: pill.fpsText
                    textFormat: Text.PlainText
                    Accessible.name: pill.fpsName
                    Hit { onClicked: pill.popup = pill.popup === "sysmon" ? "" : "sysmon" }
                    TextMetrics { id: fpsOutputMetrics; font: fpsGlyph.font; text: pill.fpsOutputText }
                    TextMetrics { id: fpsWindowMetrics; font: fpsGlyph.font; text: pill.fpsWindowText }
                }

                Rectangle {
                    visible: (dateGlyph.visible || timeGlyph.visible) && (netGlyph.visible || remoteGlyph.visible || soundGlyph.visible || batteryItems.width > 0 || sysmonItems.visible || fpsGlyph.visible)
                    width: Glass.hairline; height: Glass.control; y: (pill.rowHeight - height) / 2
                    color: pill.theme.outlineColor
                }
                Glyph {
                    id: dateGlyph
                    visible: pill.fits("date")
                    text: Qt.formatDateTime(pill.now, pill.bar.date_format || "ddd d MMM")
                    color: pill.theme.subtle
                    Hit { onClicked: pill.popup = pill.popup === "calendar" ? "" : "calendar" }
                }
                Glyph {
                    id: timeGlyph
                    visible: pill.shown("clock")
                    text: pill.timeText
                    font.bold: true
                    Hit { onClicked: pill.popup = pill.popup === "calendar" ? "" : "calendar" }
                }
                Rectangle {
                    visible: dateGlyph.visible || timeGlyph.visible || batteryItems.width > 0 || netGlyph.visible || soundGlyph.visible || sysmonItems.visible || fpsGlyph.visible
                    width: Glass.hairline; height: Glass.control; y: (pill.rowHeight - height) / 2
                    color: pill.theme.outlineColor
                }
                Glyph {
                    id: notificationsGlyph
                    visible: pill.fits("notifications")
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: NotifModel.dnd ? "\u{f009b}" : NotifModel.historyList.length > 0 ? "\u{f009a}" : "\u{f009c}"
                    Accessible.name: NotifModel.historyList.length + " notifications" + (NotifModel.dnd ? ", do not disturb" : "")
                    Hit { onClicked: pill.popup = pill.popup === "notifications" ? "" : "notifications" }
                }
                Glyph {
                    id: settingsGlyph
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f0493}"
                    Accessible.name: "HUD appearance"
                    Hit { onClicked: pill.popup = pill.popup === "settings" ? "" : "settings" }
                }
                Glyph {
                    id: powerGlyph
                    visible: pill.fits("power")
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f0425}"
                    Accessible.name: "This computer: power and session"
                    Hit { onClicked: pill.popup = pill.popup === "power" ? "" : "power" }
                }

            }
            // The scroll-volume percentage: a chip of the island's own glass centred over the row, shown for
            // volume_osd_ms after every volume or mute change while the sound item (which carries the level itself)
            // is hidden or the island is too narrow for it (mobile). Above the row so a crowded row never hides it.
            GlassSurface {
                id: volumeChip
                visible: pill.volumeOsd && pill.volumePct >= 0 && (!soundGlyph.visible || pill.mobile)
                anchors.centerIn: parent
                height: Glass.control   // a chip inside the bar: concentric with the island (inset all round)
                width: Math.min(parent.width - 2 * Glass.inset, volumeChipText.implicitWidth + 2 * Glass.inset)
                color: pill.theme.withAlpha(Glass.fillHex, pill.theme.notificationOpacity)
                Glyph {
                    id: volumeChipText
                    anchors.centerIn: parent
                    text: pill.volumeText
                    font.bold: true
                    color: pill.theme.fg
                    Accessible.name: "Volume " + (pill.volumeMuted ? "muted" : pill.volumePct + "%")
                }
                Hit { onClicked: pill.togglePopup("sound", "sound") }
            }
        }
        Tab {
            id: leftTab
            button: Glass.menuButton
            x: (pill.targetTabs.length ? pill.targetTabs[0].x / pill.ui : pill.windowLeft + pill.tabInset) - rf
            y: pill.targetTabs.length && pill.barsTabs ? (pill.targetTabs[0].y - pill.islandTop) / pill.ui : 0
            // Left tab: the window's menu (window controls + the app's exported menu).
            onTapped: pill.toggleControls()
        }
        Tab {
            id: rightTab
            button: Glass.closeButton
            x: (pill.targetTabs.length ? pill.targetTabs[1].x / pill.ui : pill.windowRight - pill.tabInset - tabWidth) - rf
            y: pill.targetTabs.length && pill.barsTabs ? (pill.targetTabs[1].y - pill.islandTop) / pill.ui : 0
            // Right tab: close the tabs' window (always visible, focused or not).
            onTapped: { pill.popup = ""; pill.closeTarget() }
        }
    }

    // Window controls ([desktop.mobile].window_controls), grown out of the left dot.
    MeltPopup {
        id: controlsPanel
        anchor.window: pill
        theme: pill.theme
        trigger: pill.controlsInBar ? menuDot : leftTab.box
        align: "left"
        open: pill.popup === "controls" && pill.shoulders
        duration: pill.popupMs
        panelWidth: 220
        panelHeight: Math.max(controlsColumn.implicitHeight,
                              ((pill.mobileCfg.app_menu !== false && pill.appMenuRows.length > 0 ? 1 : 0) + pill.controls.length) * Glass.bar) + 2 * Glass.panelPad
        Item {
            anchors.fill: parent
            Column {
                id: controlsColumn
                x: Glass.panelPad
                y: Glass.panelPad
                width: parent.width - 2 * Glass.panelPad
                GlassSurface {
                    // Entry into the app's exported menu (appmenu.json), shown when it has one.
                    visible: pill.mobileCfg.app_menu !== false && pill.appMenuRows.length > 0
                    width: controlsColumn.width
                    height: visible ? Glass.bar : 0
                    color: appMenuHit.containsMouse ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
                    Row {
                        anchors.verticalCenter: parent.verticalCenter
                        x: Glass.gap
                        spacing: Glass.gap
                        Glyph { text: "\u2630"; textFormat: Text.PlainText; height: parent.parent.height }
                        Glyph { text: "App menu"; textFormat: Text.PlainText; height: parent.parent.height }
                    }
                    MouseArea {
                        id: appMenuHit
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: pill.popup = "appmenu"
                    }
                }
                Repeater {
                    model: pill.controls
                    delegate: GlassSurface {
                        required property var modelData
                        width: controlsColumn.width
                        height: Glass.bar
                        color: controlHit.containsMouse ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
                        Row {
                            anchors.verticalCenter: parent.verticalCenter
                            x: Glass.gap
                            spacing: Glass.gap
                            Glyph { text: modelData.icon || ""; textFormat: Text.PlainText; height: parent.parent.height }
                            Glyph { text: modelData.label || ""; textFormat: Text.PlainText; height: parent.parent.height }
                        }
                        MouseArea {
                            id: controlHit
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: pill.runWindowControl(modelData.action)
                        }
                    }
                }
            }
        }
    }

    // The target app's exported menu (appmenu.json), grown out of the right dot.
    MeltPopup {
        id: appMenuPanel
        anchor.window: pill
        theme: pill.theme
        trigger: pill.controlsInBar ? menuDot : leftTab.box
        align: "left"
        open: pill.popup === "appmenu" && pill.shoulders
        duration: pill.popupMs
        panelWidth: Math.min(280, pill.width - 2 * Glass.gap)
        panelHeight: Math.min(appMenuColumn.implicitHeight, Math.round(pill.screen.height * pill.theme.drawerHeightFraction)) + 2 * Glass.panelPad
        Flickable {
            anchors.fill: parent
            anchors.margins: Glass.panelPad
            contentHeight: appMenuColumn.implicitHeight
            clip: true
            Column {
                id: appMenuColumn
                width: parent.width
                Glyph {
                    width: parent.width
                    text: pill.targetName
                    textFormat: Text.PlainText // app-supplied: never markup
                    font.bold: true
                    elide: Text.ElideRight
                    height: Glass.bar
                    leftPadding: Glass.gap
                }
                Glyph {
                    visible: pill.appMenuRows.length === 0
                    text: "No app menu"
                    color: pill.theme.muted
                    height: visible ? Glass.bar : 0
                    leftPadding: Glass.gap
                }
                Repeater {
                    model: pill.appMenuRows
                    delegate: GlassSurface {
                        id: menuRow
                        required property var modelData
                        readonly property var it: modelData.item
                        readonly property bool hasSub: !modelData.header && Array.isArray(it.submenu) && it.submenu.length > 0
                        readonly property bool active: !modelData.header && !hasSub && it.enabled !== false
                        width: appMenuColumn.width
                        height: Glass.bar
                        color: menuHit.containsMouse && active ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
                        Glyph {
                            x: Glass.gap + Math.max(0, menuRow.modelData.depth - 1) * Glass.panelPad
                            width: parent.width - x - Glass.gap
                            height: parent.height
                            text: menuRow.it.label
                            textFormat: Text.PlainText // app-supplied: never markup
                            elide: Text.ElideRight
                            font.bold: menuRow.modelData.header
                            color: menuRow.modelData.header || menuRow.hasSub ? pill.theme.subtle
                                 : menuRow.it.enabled === false ? pill.theme.muted : pill.theme.fg
                        }
                        MouseArea {
                            id: menuHit
                            anchors.fill: parent
                            hoverEnabled: true
                            enabled: menuRow.active
                            cursorShape: Qt.PointingHandCursor
                            onClicked: {
                                QS.Quickshell.execDetached(["/usr/bin/miosd", "appmenu", "activate", pill.menuSnap.app_id, String(menuRow.it.id), "--window", pill.menuSnap.address])
                                pill.popup = ""
                            }
                        }
                    }
                }
            }
        }
    }

    // Scripted access to the mobile row (one live handler: the focused monitor's, when it is mobile).
    IpcHandler {
        target: "mobile"
        enabled: pill.mobile && pill.onFocusedScreen
        function openControls(): void { if (pill.shoulders) pill.popup = "controls" }
        // the compositor's left tab (hyprbars mobile_menu_action) toggles the window menu
        function toggleControls(): void { if (pill.shoulders) pill.toggleControls() }
        function openAppMenu(): void { if (pill.shoulders) pill.popup = "appmenu" }
        function close(): void { pill.popup = "" }
        function state(): string {
            return JSON.stringify({ output: pill.screen ? pill.screen.name : "", mobile: pill.mobile, shoulders: pill.shoulders,
                                    target: pill.targetAddress, app_id: pill.targetAppId, popup: pill.popup,
                                    island: { x: island.x, width: island.width, height: island.height, top: pill.islandTop,
                                              px: { x: pill.islandX, width: pill.islandW, y: pill.islandTop, height: pill.islandHeight },
                                              goal: pill.islandGoal, margin: pill.islandMargin, animating: islandAnim.running || islandHold.running,
                                              motion: pill.islandMotion, hold_ms: pill.islandHoldMs },
                                    tab_rects: pill.tabRects, surface: { width: pill.width, height: pill.height },
                                    windows: (pill.screenWindows || []).map(t => { const o = t.lastIpcObject || {}; return { address: o.address || "", at: o.at || null, size: o.size || null, hidden: o.hidden === true } }),
                                    sysmon: { keys: sysmonItems.fitted, width: sysmonItems.width, max_width: sysmonItems.maxWidth },
                                    tabs: { renderer: pill.barsTabs ? "hyprbars" : "shell", height: pill.rowHeight, width: Glass.mobileTabWidth,
                                            touch_target: Glass.touchTarget, left_x: leftTab.x + leftTab.rf, right_x: rightTab.x + rightTab.rf,
                                            window_left: pill.windowLeft, window_right: pill.windowRight },
                                    controls: pill.controls.length, menu_rows: pill.appMenuRows.length,
                                    ui: pill.ui, effects: pill.effects, namespace: pill.WlrLayershell.namespace, glass_loaded: Glass.loaded,
                                    glass: { fill: String(Glass.fill), island_radius: island.radius,
                                             tab_corner: leftTab.rc, tab_fillet: leftTab.rf, window_radius: pill.windowRadius,
                                             menu_dot: { color: String(leftTab.dot.button.color), size: leftTab.dot.width },
                                             close_dot: { color: String(rightTab.dot.button.color), size: rightTab.dot.width } } })
        }
    }

    // The one bar of this output, scripted (tests, mios-shot): its state, and its window controls and menu by name.
    IpcHandler {
        target: "bar-" + (pill.screen ? pill.screen.name : "")
        function state(): string {
            const rowItems = []
            for (const c of row.children) if (c.visible && c.width > 0) rowItems.push({ x: Math.round(c.x), w: Math.round(c.width) })
            return JSON.stringify({ output: pill.screen ? pill.screen.name : "", mobile: pill.mobile, portrait: pill.portrait,
                                    span: pill.spanRow, controls_in_bar: pill.controlsInBar, grown: pill.grown,
                                    grow: pill.growMode, grows_here: pill.growsHere, tabs_in_row: pill.tabsInRow,
                                    has_window: pill.hasWindow, windows: pill.shownWindows.length,
                                    target: pill.targetAddress, focused: !!(pill.target && pill.target.activated),
                                    controls: pill.controlButtons.map(c => c.kind === "menu" ? "menu" : (c.button.closes ? "close" : c.button.icon)),
                                    controls_collapsed: pill.controlsCollapsed, controls_width: controlsGroup.visible ? controlsGroup.width : 0,
                                    goal: pill.islandGoal, drawn: { x: pill.islandX, width: pill.islandW, height: pill.islandH, top: pill.islandTop },
                                    surface: { width: pill.width, height: pill.height }, zone: pill.exclusiveZone,
                                    row_height: pill.rowHeight, hit: pill.hitSize, touch_target: Glass.touchTarget, ui: pill.ui,
                                    content_width: pill.contentWidth, row_max: pill.rowMaxWidth,
                                    modules: { workspaces: wsGlyph.visible, network: netGlyph.visible, remote: remoteGlyph.visible,
                                               sound: soundGlyph.visible, batteries: batteryItems.width > 0, sysmon: sysmonItems.visible,
                                               fps: fpsGlyph.visible, date: dateGlyph.visible, clock: timeGlyph.visible,
                                               notifications: notificationsGlyph.visible, settings: settingsGlyph.visible,
                                               power: powerGlyph.visible },
                                    dropped: pill.dropped, remote_text: remoteGlyph.visible ? remoteGlyph.text : "",
                                    fps_text: fpsGlyph.visible ? fpsGlyph.text : "", fps_source: pill.remoteFrames ? "rdp-delivered" : "compositor",
                                    fps_window_shown: pill.fpsWindowShown,
                                    glass: { fill: String(Glass.fill), radius: island.radius, namespace: pill.WlrLayershell.namespace,
                                             loaded: Glass.loaded },
                                    items: rowItems, popup: pill.popup })
        }
        function openMenu(): void { if (pill.shoulders) pill.popup = "controls" }
        function close(): void { pill.popup = "" }
    }

    // Scripted access to the island's popups (one live handler: the focused monitor's island).
    IpcHandler {
        target: "topbar"
        enabled: pill.onFocusedScreen
        function openCalendar(): void { pill.popup = "calendar" }
        function openPower(): void { pill.popup = "power" }
        function openSound(): void { pill.popup = "sound" }
        function openNetwork(): void { pill.popup = "network" }
        function openSysmon(): void { pill.popup = "sysmon" }
        function openSettings(): void { pill.popup = "settings" }
        function openBatteries(): void { pill.popup = "batteries" }
        function openNotifications(): void { pill.popup = "notifications" }
        // The island's wheel handler, headlessly (angleDelta.y; 120 = one notch up): returns the new level or -1.
        function volumeWheel(deltaY: int): int { return pill.volumeWheel(deltaY) }
        function reloadSettings(): void { if (typeof pill.shellState.saveNextTopbar === "function") pill.shellState.saveNextTopbar() }
        function showItem(key: string, shown: bool): void { if (typeof pill.shellState.setTopbarShown === "function") pill.shellState.setTopbarShown(key, shown) }
        function close(): void { pill.popup = "" }
        function state(): string {
            return JSON.stringify({ popup: pill.popup, calendar: calendarPanel.progress, power: powerPanel.progress,
                                    sysmon: sysmonPanel.progress, sysmon_hover: pill.sysmonHoverOpen,
                                    sysmon_items: sysmonItems.fitted, island_width: pill.width, fps: pill.outputFps,
                                    window_fps: pill.windowFps, fps_text: fpsGlyph.visible ? fpsGlyph.text : "",
                                    fps_source: pill.remoteFrames ? "rdp-delivered" : "compositor",
                                    visibility: pill.shellState.topbarConfig ? pill.shellState.topbarConfig.visibility : ({}),
                                    batteries: pill.batteryDevices.map(d => ({name: pill.batteryName(d), kind: pill.batteryKind(d), icon: pill.batteryIcon(d),
                                                                               level_icon: pill.batteryLevelIcon(d), glyphs: pill.batteryGlyphs(d),
                                                                               percentage: Math.round(d.percentage * 100)})),
                                    volume: { percent: pill.volumePct, muted: pill.volumeMuted, osd: pill.volumeOsd, text: pill.volumeText,
                                              chip: volumeChip.visible, sound_item: soundGlyph.visible, scroll: pill.volumeScroll,
                                              step_pct: pill.volumeStepPct, osd_ms: pill.volumeOsdMs, sink: pill.sink ? String(pill.sink.name) : "" },
                                    batteries_rect: batteriesPanel.toScreenRect,
                                    hud: { x: pill.hudScreenX, width: pill.width, alignment: pill.hudAlignment, shown: pill.visible,
                                           autohide: !!pill.reveal && pill.reveal.topActive, layer: pill.WlrLayershell.layer,
                                           settings: settingsPanel.fromScreenRect, power: powerPanel.fromScreenRect },
                                    settings_rect: settingsPanel.fromScreenRect })
        }
    }
    // A click anywhere outside the island and its open popup dismisses the popup.
    HyprlandFocusGrab {
        windows: [pill, calendarPanel, powerPanel, soundPanel, networkPanel, controlsPanel, appMenuPanel, sysmonPanel, settingsPanel, batteriesPanel, notificationsPanel]
        active: pill.popup !== ""
        onCleared: pill.popup = ""
    }

    component SettingsAction: GlassSurface {
        id: action
        property string label: ""
        property bool selected: false
        signal triggered()
        width: parent.width
        height: Glass.bar
        color: actionHit.containsMouse ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
        Text {
            anchors.fill: parent
            anchors.margins: Glass.gap
            verticalAlignment: Text.AlignVCenter
            text: action.label
            textFormat: Text.PlainText
            color: action.enabled ? pill.theme.fg : pill.theme.muted
            font.family: pill.theme.fontFamily
            font.pixelSize: pill.theme.fontSize
            elide: Text.ElideRight
        }
        MouseArea { id: actionHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: action.triggered() }
    }
    MeltPopup {
        id: settingsPanel
        anchor.window: pill
        theme: pill.theme
        trigger: settingsGlyph
        open: pill.popup === "settings"
        duration: pill.popupMs
        panelWidth: 280
        panelHeight: settingsRows.implicitHeight + 2 * Glass.panelPad
        Column {
            id: settingsRows
            x: Glass.panelPad; y: x
            width: settingsPanel.panelWidth - 2 * x
            spacing: 0
            Glyph { text: "HUD appearance · all outputs"; font.bold: true }
            Repeater {
                model: pill.shellState.topbarOptions || []
                delegate: SettingsAction {
                    required property var modelData
                    label: (pill.shown(modelData.key) ? "✓  " : "○  ") + modelData.label
                    onTriggered: pill.shellState.setTopbarShown(modelData.key, !pill.shown(modelData.key))
                }
            }
            Text {
                width: parent.width; wrapMode: Text.Wrap; textFormat: Text.PlainText
                text: pill.shellState.topbarError || ""; visible: text !== ""
                color: pill.theme.error; font.pixelSize: pill.theme.smallFontSize
            }
        }
    }
    // What the pop-ups said, kept until it is cleared, and do not disturb.
    MeltPopup {
        id: notificationsPanel
        anchor.window: pill
        theme: pill.theme
        trigger: notificationsGlyph
        open: pill.popup === "notifications"
        duration: pill.popupMs
        panelWidth: Math.min(notificationCenter.implicitWidth, pill.outputWidth - 2 * Glass.gap)
        panelHeight: notificationCenter.implicitHeight
        NotificationCenter {
            id: notificationCenter
            theme: pill.theme
            width: notificationsPanel.panelWidth
            height: notificationsPanel.panelHeight
        }
    }
    MeltPopup {
        id: batteriesPanel
        anchor.window: pill
        theme: pill.theme
        trigger: batteryItems
        open: pill.popup === "batteries" || pill.batteryHoverOpen
        duration: pill.popupMs
        panelWidth: Math.min(340, pill.outputWidth - 2 * Glass.gap)
        panelHeight: batteryRows.implicitHeight + 2 * Glass.panelPad
        Column {
            id: batteryRows
            x: Glass.panelPad; y: x; width: batteriesPanel.panelWidth - 2 * x
            HoverHandler { onHoveredChanged: pill.batteryPanelHovered = hovered }
            Glyph { text: "Device batteries"; font.bold: true }
            Repeater {
                model: pill.batteryDevices
                delegate: Item {
                    id: batteryRow
                    required property var modelData
                    width: batteryRows.width
                    height: Math.max(Glass.bar, batteryDetails.implicitHeight + 2 * Glass.inset)
                    GlassSurface {
                        anchors.fill: parent
                        color: batteryHit.containsMouse ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
                    }
                    Glyph {
                        id: deviceIcon
                        x: Glass.gap
                        anchors.verticalCenter: parent.verticalCenter
                        width: Math.max(Glass.bar, implicitWidth + Glass.gap)
                        text: pill.batteryGlyphs(batteryRow.modelData)
                        color: batteryRow.modelData.state === UPowerDeviceState.Charging ? pill.theme.success : pill.theme.fg
                    }
                    Column {
                        id: batteryDetails
                        anchors.left: deviceIcon.right
                        anchors.right: parent.right
                        anchors.rightMargin: Glass.gap
                        anchors.verticalCenter: parent.verticalCenter
                        Text {
                            width: parent.width
                            text: pill.batteryName(batteryRow.modelData)
                            textFormat: Text.PlainText
                            wrapMode: Text.Wrap
                            font.family: pill.theme.fontFamily
                            font.pixelSize: pill.theme.fontSize
                            color: pill.theme.fg
                        }
                        Text {
                            width: parent.width
                            text: pill.batteryKind(batteryRow.modelData) + " · " + Math.round(batteryRow.modelData.percentage * 100) + "% · "
                                + UPowerDeviceState.toString(batteryRow.modelData.state)
                            textFormat: Text.PlainText
                            wrapMode: Text.Wrap
                            font.family: pill.theme.fontFamily
                            font.pixelSize: pill.theme.smallFontSize
                            color: pill.theme.muted
                        }
                    }
                    MouseArea {
                        id: batteryHit
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: pill.run("power_settings")
                    }
                }
            }
        }
    }




    // System monitor details (SysmonDetails.qml), grown out of the monitor items.
    MeltPopup {
        id: sysmonPanel
        anchor.window: pill
        theme: pill.theme
        trigger: sysmonItems
        open: (pill.popup === "sysmon" || pill.sysmonHoverOpen) && sysmonItems.visible
        duration: pill.popupMs
        panelWidth: Math.min(sysmonDetails.implicitWidth + 2 * Glass.panelPad, pill.outputWidth - 2 * Glass.gap)
        panelHeight: sysmonDetails.implicitHeight + 2 * Glass.panelPad
        // hover anywhere the popup takes the pointer (its glass: over the trigger as it grows, then the panel)
        Item {
            parent: sysmonPanel.contentItem
            anchors.fill: parent
            HoverHandler { id: sysmonPanelHover }
        }
        Item {
            anchors.fill: parent
            SysmonDetails {
                id: sysmonDetails
                theme: pill.theme
                live: sysmonPanel.open || sysmonPanel.visible
                x: Glass.panelPad
                anchors.verticalCenter: parent.verticalCenter
            }
        }
    }

    // Native month calendar, grown out of the date.
    MeltPopup {
        id: calendarPanel
        anchor.window: pill
        theme: pill.theme
        trigger: dateGlyph.visible ? dateGlyph : timeGlyph
        open: pill.popup === "calendar"
        duration: pill.popupMs
        panelWidth: calendar.implicitWidth + 2 * Glass.panelPad
        panelHeight: calendar.implicitHeight + 2 * Glass.panelPad
        Item {
            anchors.fill: parent
            Column {
                id: calendar
                anchors.centerIn: parent
                spacing: Glass.inset
                property date shown: new Date(pill.now.getFullYear(), pill.now.getMonth(), 1)
                readonly property var locale: (pill.bar.week_starts_on === 0) ? Qt.locale("en_US") : Qt.locale("en_GB")
                Row {
                    spacing: Glass.gap
                    anchors.horizontalCenter: parent.horizontalCenter
                    Glyph {
                        text: "\u{f0141}"
                        Hit { onClicked: calendar.shown = new Date(calendar.shown.getFullYear(), calendar.shown.getMonth() - 1, 1) }
                    }
                    Glyph {
                        text: Qt.formatDate(calendar.shown, "MMMM yyyy")
                        font.bold: true
                        width: grid.width - 2 * (Glass.bar + Glass.gap)
                        horizontalAlignment: Text.AlignHCenter
                        Hit { onClicked: calendar.shown = new Date(pill.now.getFullYear(), pill.now.getMonth(), 1) }
                    }
                    Glyph {
                        text: "\u{f0142}"
                        Hit { onClicked: calendar.shown = new Date(calendar.shown.getFullYear(), calendar.shown.getMonth() + 1, 1) }
                    }
                }
                DayOfWeekRow {
                    locale: calendar.locale
                    width: grid.width
                    delegate: Text {
                        text: shortName
                        color: pill.theme.subtle
                        font.family: pill.theme.fontFamily
                        font.pixelSize: pill.theme.smallFontSize
                        horizontalAlignment: Text.AlignHCenter
                    }
                }
                MonthGrid {
                    id: grid
                    month: calendar.shown.getMonth()
                    year: calendar.shown.getFullYear()
                    locale: calendar.locale
                    width: 7 * Glass.bar
                    delegate: GlassSurface {
                        required property var model
                        implicitWidth: Glass.bar
                        implicitHeight: Glass.bar
                        color: model.today ? pill.theme.withAlpha(pill.theme.accent, pill.theme.selectionOpacity) : "transparent"
                        Text {
                            anchors.centerIn: parent
                            text: model.day
                            color: model.month === grid.month ? pill.theme.fg : pill.theme.muted
                            font.family: pill.theme.fontFamily
                            font.pixelSize: pill.theme.fontSize
                            font.bold: model.today
                        }
                    }
                }
            }
        }
    }

    // ---- the island's modular popups (sound, network, power): [desktop.topbar.popups.<name>.modules] -----------------
    // Each popup is its SSOT modules, enabled ones only, in their `order`, separated by a hairline; every row is bar tall
    // (the design language), so the popups are no taller per row than the island and the app-menu pills.
    function modulesOf(name) {
        const m = (((bar.popups || {})[name]) || {}).modules || {}
        return Object.keys(m).filter(k => m[k] && m[k].enabled !== false)
                     .sort((a, b) => (Number(m[a].order) || 0) - (Number(m[b].order) || 0))
    }
    // Opens a modular popup, or runs its settings command when every module is switched off.
    function togglePopup(name, fallback) {
        if (!modulesOf(name).length) { run(fallback); return }
        popup = popup === name ? "" : name
    }
    PwObjectTracker { objects: [Pipewire.defaultAudioSource] }
    readonly property var source: Pipewire.defaultAudioSource
    function nodeName(n) { return !n ? "" : (n.description || n.nickname || n.name || "") }

    component ActionRow: GlassSurface {
        id: actionRow
        property string key: ""
        property string icon: ""
        property string label: ""
        property bool current: false   // the active choice of a list
        property var act: () => pill.run(key)
        width: parent ? parent.width : 0
        height: Glass.bar
        color: current ? pill.theme.withAlpha(pill.theme.accent, pill.theme.selectionOpacity) : actionHit.containsMouse ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
        Row {
            anchors.verticalCenter: parent.verticalCenter
            x: Glass.gap
            spacing: Glass.gap
            Glyph { text: actionRow.icon }
            Glyph { text: actionRow.label; font.bold: actionRow.current }
        }
        MouseArea { id: actionHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: actionRow.act() }
    }
    component ActionList: Column {
        id: actionList
        property var items: []
        width: parent ? parent.width : 0
        Repeater {
            model: actionList.items.filter(it => !!pill.commands[it.key])
            delegate: ActionRow { required property var modelData; key: modelData.key; icon: modelData.icon; label: modelData.label }
        }
    }
    // A level track for a PipeWire node (sink or source): mute toggle, a capsule track (click / drag / wheel, capped at
    // [desktop.topbar] volume_max_pct) and the percentage.
    component VolumeRow: Item {
        id: vr
        property var node: null
        readonly property var audio: node ? node.audio : null
        width: parent ? parent.width : 0
        height: Glass.bar
        Glyph {
            id: muteGlyph
            x: Glass.gap
            width: Glass.bar
            text: !vr.audio ? "" : vr.audio.muted ? "\u{f075f}" : "\u{f057e}"
            color: vr.audio && vr.audio.muted ? pill.theme.muted : pill.theme.fg
            Hit { onClicked: if (vr.audio) vr.audio.muted = !vr.audio.muted }
        }
        Glyph {
            id: pctGlyph
            anchors.right: parent.right
            anchors.rightMargin: Glass.gap
            width: Glass.bar + Glass.gap
            horizontalAlignment: Text.AlignRight
            text: vr.audio ? Math.round(vr.audio.volume * 100) + "%" : ""
        }
        GlassSurface {
            id: track
            anchors.left: muteGlyph.right
            anchors.right: pctGlyph.left
            anchors.leftMargin: Glass.inset
            anchors.rightMargin: Glass.inset
            anchors.verticalCenter: parent.verticalCenter
            height: Glass.inset
            color: pill.theme.outlineColor
            GlassSurface {
                height: parent.height
                width: parent.width * Math.max(0, Math.min(1, vr.audio ? vr.audio.volume / pill.volumeMax : 0))
                color: vr.audio && vr.audio.muted ? pill.theme.muted : pill.theme.accent
            }
            MouseArea {
                anchors.fill: parent
                anchors.topMargin: -Glass.gap
                anchors.bottomMargin: -Glass.gap
                cursorShape: Qt.PointingHandCursor
                function setAt(x) { if (vr.audio) vr.audio.volume = Math.max(0, Math.min(pill.volumeMax, x / Math.max(1, width) * pill.volumeMax)) }
                onPressed: mouse => setAt(mouse.x)
                onPositionChanged: mouse => { if (pressed) setAt(mouse.x) }
                onWheel: wheel => { if (vr.audio) vr.audio.volume = Math.max(0, Math.min(pill.volumeMax, vr.audio.volume + (wheel.angleDelta.y > 0 ? 1 : -1) * pill.volumeStepPct / 100)) }
            }
        }
    }
    component NodeModule: Column {
        id: nm
        property var node: null
        property string title: ""
        width: parent ? parent.width : 0
        Glyph {
            x: Glass.gap
            width: parent.width - 2 * Glass.gap
            text: nm.title + (nm.node ? " · " + pill.nodeName(nm.node) : " · none")
            textFormat: Text.PlainText   // device names come from PipeWire: never markup
            elide: Text.ElideRight
            color: pill.theme.subtle
        }
        VolumeRow { node: nm.node; visible: !!nm.node }
    }
    // Every enabled module of one popup, in order, a hairline between modules.
    component ModuleColumn: Column {
        id: mc
        property string popupName: ""
        property var builders: ({})
        Repeater {
            model: pill.modulesOf(mc.popupName)
            delegate: Column {
                required property var modelData
                required property int index
                width: mc.width
                Item {
                    visible: index > 0
                    width: parent.width
                    height: visible ? Glass.gap : 0
                    Rectangle { anchors.centerIn: parent; width: parent.width - 2 * Glass.gap; height: Glass.hairline; color: pill.theme.outlineColor }
                }
                Loader { width: parent.width; sourceComponent: mc.builders[modelData] || null }
            }
        }
    }
    component ModularPopup: MeltPopup {
        id: mpop
        property string name: ""
        property var builders: ({})
        anchor.window: pill
        theme: pill.theme
        open: pill.popup === name
        duration: pill.popupMs
        panelWidth: 280
        panelHeight: modules.implicitHeight + 2 * Glass.panelPad
        ModuleColumn {
            id: modules
            x: Glass.panelPad
            y: Glass.panelPad
            width: mpop.panelWidth - 2 * Glass.panelPad
            popupName: mpop.name
            builders: mpop.builders
        }
    }

    Component { id: soundOutputModule; NodeModule { title: "Output"; node: pill.sink } }
    Component { id: soundInputModule; NodeModule { title: "Input"; node: pill.source } }
    Component { id: soundSettingsModule; ActionList { items: [{ key: "sound", icon: "\u{f0493}", label: "Sound settings" }] } }
    Component {
        id: networkStatusModule
        Column {
            width: parent ? parent.width : 0
            Glyph { x: Glass.gap; text: pill.online ? "Online" : "Offline"; font.bold: true; color: pill.online ? pill.theme.fg : pill.theme.muted }
            Repeater {
                model: Networking.devices.values
                delegate: Row {
                    required property var modelData
                    x: Glass.gap
                    spacing: Glass.gap
                    Glyph { text: modelData.connected ? "\u{f06f3}" : "\u{f06f4}"; color: modelData.connected ? pill.theme.fg : pill.theme.muted }
                    Glyph { text: String(modelData.name || "") + " · " + (modelData.connected ? "connected" : "disconnected"); textFormat: Text.PlainText; color: pill.theme.subtle }
                }
            }
        }
    }
    Component { id: networkSettingsModule; ActionList { items: [{ key: "network", icon: "\u{f0493}", label: "Network settings" }] } }
    Component {
        id: powerSettingsModule
        ActionList { items: [
            { key: "settings", icon: "\u{f0493}", label: "Settings" }, { key: "display", icon: "\u{f0379}", label: "Display" },
            { key: "sound", icon: "\u{f057e}", label: "Sound" }, { key: "network", icon: "\u{f06f3}", label: "Network" },
            { key: "power_settings", icon: "\u{f06a5}", label: "Power" }, { key: "account", icon: "\u{f0004}", label: "Account" }] }
    }
    Component {
        id: powerProfileModule
        Column {
            width: parent ? parent.width : 0
            Repeater {
                model: pill.bar.power_profiles || []
                delegate: ActionRow {
                    required property var modelData
                    icon: modelData.icon
                    label: modelData.label
                    current: PowerModes.active === modelData.profile
                    act: () => PowerModes.select(modelData.profile)
                }
            }
        }
    }
    Component { id: powerSessionModule; ActionList { items: [{ key: "lock", icon: "\u{f033e}", label: "Lock" }, { key: "logout", icon: "\u{f0343}", label: "Log out" }] } }
    Component {
        id: powerPowerModule
        ActionList { items: [{ key: "suspend", icon: "\u{f04b2}", label: "Suspend" }, { key: "reboot", icon: "\u{f0709}", label: "Restart" },
                             { key: "poweroff", icon: "\u{f0425}", label: "Shut down" }] }
    }

    ModularPopup {
        id: soundPanel
        name: "sound"
        trigger: soundGlyph
        builders: ({ output: soundOutputModule, input: soundInputModule, settings: soundSettingsModule })
    }
    ModularPopup {
        id: networkPanel
        name: "network"
        trigger: netGlyph
        builders: ({ status: networkStatusModule, settings: networkSettingsModule })
    }
    // Power, session and system settings, grown out of the power glyph.
    ModularPopup {
        id: powerPanel
        name: "power"
        trigger: powerGlyph
        align: "right"
        panelWidth: 240
        builders: ({ profile: powerProfileModule, settings: powerSettingsModule, session: powerSessionModule, power: powerPowerModule })
    }
}
