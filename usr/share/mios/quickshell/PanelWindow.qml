// AI-hint: One status island for every output. The user's three HUD groups keep a centered clock and date,
// display mode, volume, frame meter, device status and actions. Overflow opens below the island. A system
// monitor button (or the frame meter) opens the full readings without replacing the HUD with sensor values.
// A named remote stream reports delivered FPS. Other seats report only that output's renderer.
// Commands, formats and visibility resolve through [desktop.topbar]. Popups use MeltPopup.qml and
// [desktop.topbar] popup_ms. The "topbar" IPC target reports the rendered controls and their geometry.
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
// usr/share/mios/quickshell/Sysmon.qml, usr/share/mios/quickshell/SysmonDetails.qml,
// usr/share/mios/mios.toml [desktop.topbar] [desktop.topbar.sysmon] [desktop.mobile] [desktop.hyprland.hyprbars],
// src/mios-rs/mios-tests/src/dock_and_shell_qml/islands.rs
import QtQuick
import QtQuick.Controls
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Networking
import Quickshell.Services.Pipewire
import Quickshell.Services.UPower
import Quickshell.Bluetooth
import Qt.labs.folderlistmodel
import "Brightness.js" as Brightness

QS.PanelWindow {
    id: pill
    required property QtObject shellState
    property real viewportWidth: 0 // optional native nested output width while Qt screen metadata catches up
    readonly property real outputWidth: viewportWidth > 0 ? viewportWidth : (screen ? screen.width : 0)
    property QtObject theme: Theme {}
    readonly property var bar: theme.topbar || ({})
    readonly property var commands: bar.commands || ({})
    property string popup: ""   // the single pinned HUD panel
    readonly property int popupMs: bar.popup_ms !== undefined ? bar.popup_ms : 200
    readonly property bool onFocusedScreen: !Hyprland.focusedMonitor || Hyprland.focusedMonitor.name === screen.name
    readonly property var hudGroups: DockLamp.activeLayout.hud
    readonly property var baseHud: DockLamp.layoutDefaults.hud
    readonly property var baseDock: DockLamp.layoutDefaults.dock
    // One compact layout on every output. A remote client's delivered rate is
    // distinct from the renderer for its virtual monitor and from a local monitor.
    readonly property bool compactHud: true
    readonly property bool sharingMeter: fittedHud.groups.some(keys => keys.includes("fps") && keys.includes("sound"))
    readonly property real meterLoan: sharingMeter ? soundGlyph.width - Glass.bar : 0
    readonly property string compactFps: outputFps < 0 ? "—"
        : sharingMeter && soundGlyph.revealAmount > 0 ? String(Math.round(outputFps))
        : remoteFrames ? outputFps.toFixed(1) : String(outputFps) + (windowFps >= 0 ? "/" + windowFps : " FPS")
    function shown(key) {
        if (editor.editing && typeof editor.hidden[key] === "boolean") return editor.hidden[key]
        if (editor.editing && editor.visibilityPage && typeof editor.seedVisible[key] === "boolean")
            return editor.seedVisible[key]
        return typeof shellState.topbarShown === "function" ? shellState.topbarShown(key) : (!bar.visibility || bar.visibility[key] !== false)
    }
    readonly property bool remoteFrames: !!screen && (typeof shellState.reportsDelivery === "function"
        ? shellState.reportsDelivery(screen.name) : typeof shellState.isRemoteOutput === "function" && shellState.isRemoteOutput(screen.name))
    readonly property bool remoteSeat: remoteFrames || (!!screen && Mobile.outputs[screen.name]?.origin === "remote")
    readonly property bool attachedHere: shellState.remoteAttached === true
        && (!remoteSeat || (!!screen && (shellState.rdpStats || {}).output === screen.name))
    readonly property bool remoteAwake: remoteSeat && hyprMonitor?.lastIpcObject?.dpmsStatus === true
    readonly property string remoteLabel: attachedHere ? qsTr("Remote device connected")
        : remoteAwake ? qsTr("Remote display active") : qsTr("Remote display")
    readonly property real outputFps: screen && typeof shellState.fpsFor === "function" ? shellState.fpsFor(screen.name) : -1
    readonly property real windowFps: !remoteSeat && screen && typeof shellState.windowFpsFor === "function" ? shellState.windowFpsFor(screen.name) : -1
    readonly property string fpsText: (remoteFrames ? (outputFps >= 0 ? outputFps.toFixed(1) + " RDP FPS" : "RDP FPS —")
                                                    : (outputFps >= 0 ? outputFps + " FPS" : "FPS —"))
                                      + (windowFps >= 0 ? "/" + windowFps + " FPS" : "")
    readonly property string fpsLabel: remoteSeat && !remoteFrames ? qsTr("Remote render · %1").arg(fpsText) : fpsText
    readonly property real fpsSlotWidth: Math.max(Math.ceil(fpsMetrics.advanceWidth),
        shown("sound") && sink && sink.audio && hudGroups.some(b => b.includes("fps") && b.includes("sound"))
            ? soundGlyph.fullWidth : Glass.bar)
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
    // The window the shoulders belong to: the focused one when it is on this output, else the
    // workspace's last (the one-window layout shows one at a time).
    readonly property var target: {
        const list = screenWindows
        if (!list || !list.length) return null
        for (let i = 0; i < list.length; i++) if (list[i].activated) return list[i]
        return list[list.length - 1]
    }
    readonly property string targetAddress: {
        if (!target || !target.address) return ""
        const a = String(target.address)
        const full = a.startsWith("0x") ? a : "0x" + a
        return /^0x[0-9a-fA-F]+$/.test(full) ? full : ""
    }
    readonly property bool shoulders: mobile && target !== null && !(reveal && reveal.fullscreen)
    // The compositor draws the tabs (hyprbars mobile mode) when the projection says it applied them.
    readonly property bool barsTabs: mobile && Mobile.hyprbarsTabs
    // The window's own top-corner rounding on this output: the global rounding unless [desktop.mobile]
    // window_rounding = false keeps mobile windows square. The tabs' corner/fillet rules follow it.
    readonly property real windowRadius: mobile && mobileCfg.window_rounding !== false ? Glass.rounding : 0
    // Mobile: the row is one touch target tall (the tabs' height); desktop: the bar height.
    readonly property real rowHeight: Glass.bar
    // Remote effects profile for this output (Glass.profileFor): "lite" where [desktop.mobile.remote_effects]
    // applies (the layer namespace below then selects the cheaper hyprglass preset), else "full". Published in
    // the "mobile" IPC state.
    readonly property string effects: screen ? Glass.profileFor(screen.name) : "full"
    readonly property bool dotHover: leftTab.dot.hovered || rightTab.dot.hovered
    readonly property bool dotIcons: !Glass.iconOnHover || dotHover
    // The window's left/right inset on a mobile output (workspace gaps_out); the tabs line up with it.
    readonly property int windowInset: mobileCfg.gaps_out_px !== undefined ? mobileCfg.gaps_out_px : Glass.gap
    readonly property var controls: Array.isArray(mobileCfg.window_controls) ? mobileCfg.window_controls : []

    // ---- mobile island geometry (output-local compositor px) -------------------------------------------------------
    readonly property real islandMargin: Glass.gap * ui         // the global edge margin, as everywhere
    // margins.top: one gap above a window's raised controls tab -- and flush with the top edge over a fullscreen window,
    // whose controls tab hangs from the screen's top edge (hyprbars inset tab): the row keeps the tab's centre line.
    // Under a phone's status line the bar moves down to where that ends (it is the gap already).
    readonly property real islandTop: headerOn ? statusInset : Math.round((overFullscreen ? 0 : Glass.gap) * ui)
    readonly property real islandHeight: Math.round(rowHeight * ui)
    readonly property real tabBarHeight: Glass.barHeight
    // ---- the phone's status line over the picture ([desktop.mobile.status_area], Mobile.statusInset) --------------
    // The cutout changes the usable rectangle only. Item visibility belongs to the shared HUD profile.
    readonly property int statusInset: screen ? Mobile.statusInset(screen.name) : 0
    readonly property bool headerOn: mobile && statusInset > 0 && !overFullscreen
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
        if (!mobile || overFullscreen) return []
        let out = []
        for (const t of (screenWindows || [])) out = out.concat(tabsOf(t))
        return out
    }
    // The island's goal: the largest contiguous free horizontal segment between [islandMargin, W - islandMargin]
    // that maintains at least islandMargin clearance from every tab on its row (1D free-span interval algorithm).
    readonly property var islandGoal: {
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
    property bool islandPlaced: false
    property var islandTarget: ({ x: 0, w: 0 })
    readonly property var islandMotion: Mobile.motion(typeof mobileCfg.island_motion === "string" ? mobileCfg.island_motion : "fadeIn")
    readonly property int islandHoldMs: {
        const leaves = Array.isArray(mobileCfg.island_hold) ? mobileCfg.island_hold : ["windowsOut", "fadeOut"]
        let ms = 0
        for (const l of leaves) { const m = Mobile.motion(String(l)); if (m) ms = Math.max(ms, m.duration) }
        return ms
    }
    onIslandGoalChanged: placeIsland()
    function placeIsland() {
        const g = islandGoal
        if (!g) return
        if (!mobile || !islandPlaced || !visible || !islandMotion || islandMotion.duration <= 0) {
            islandAnim.stop(); islandHold.stop()
            islandX = g.x; islandW = g.w; islandTarget = g
            islandPlaced = mobile
            return
        }
        if (Math.abs(g.x - islandTarget.x) < 0.5 && Math.abs(g.w - islandTarget.w) < 0.5) return
        // an edge moving inward = a tab arrived: out of its way now; only outward = tabs left: after they melted
        const inward = g.x > islandX + 0.5 || g.x + g.w < islandX + islandW - 0.5
        if (inward) { islandHold.stop(); animateIsland() }
        else islandHold.restart()
    }
    function animateIsland() {
        const g = islandGoal, m = islandMotion
        if (!g || !m) return
        islandAnim.stop()
        islandTarget = g
        const curve = [m.bezier[0], m.bezier[1], m.bezier[2], m.bezier[3], 1, 1]
        for (const a of [islandAnimX, islandAnimW]) {
            a.duration = Math.round(m.duration)
            a.easing.type = Easing.BezierSpline
            a.easing.bezierCurve = curve
        }
        islandAnimX.from = islandX; islandAnimX.to = g.x
        islandAnimW.from = islandW; islandAnimW.to = g.w
        islandAnim.start()
    }
    ParallelAnimation {
        id: islandAnim
        NumberAnimation { id: islandAnimX; target: pill; property: "islandX" }
        NumberAnimation { id: islandAnimW; target: pill; property: "islandW" }
    }
    Timer { id: islandHold; interval: Math.max(1, pill.islandHoldMs); onTriggered: pill.animateIsland() }
    // The focused window's tabs anchor the window-menu popups (and are drawn here in the fallback).
    readonly property var targetTabs: tabsOf(target)
    // All seats use the same three bands. Plan from intrinsic cell sizes and the
    // *available* span, never the mapped surface's width or an animated readout.
    // Only the geometry between the two controls tabs is specific to a phone.
    readonly property bool paired: shown("clock") && shown("date") && hudGroups[1].length === 2
        && hudGroups[1].includes("clock") && hudGroups[1].includes("date")
    readonly property real datePad: paired ? Math.max(0, Glass.gap - row.spacing) / 2 : 0
    readonly property real hudRoom: {
        const span = mobile ? Math.min(islandW, islandGoal.w) / ui : outputWidth / ui - 2 * Glass.gap
        const padding = mobile ? Glass.inset : Glass.gap - datePad
        return Math.max(0, span - Math.min(2 * padding, Math.max(0, span - Glass.bar)))
    }
    readonly property var hudWidths: ({
        workspaces: shown("workspaces") && workspaceGlyph.text ? workspaceGlyph.width : 0,
        network: shown("network") ? Glass.bar : 0,
        sound: shown("sound") && sink && sink.audio ? Glass.bar : 0,
        brightness: shown("brightness") && displayMode ? brightnessGlyph.width : 0,
        fps: shown("fps") ? fpsSlotWidth : 0,
        sysmon: shown("sysmon") && Sysmon.enabled && !shown("fps") ? Glass.bar : 0,
        clock: shown("clock") ? timeGlyph.width : 0,
        date: shown("date") ? dateGlyph.width : 0,
        batteries: shownDevices.length ? Glass.bar : 0,
        remote: shown("remote") && (remoteSeat || attachedHere) ? Glass.bar : 0,
        settings: Glass.bar,
        power: shown("power") ? Glass.bar : 0,
        notifications: shown("notifications") ? Glass.bar : 0
    })
    // Put More on the shorter flank. Preserve the user's relative order and keep
    // time/date together as long as a full-size action cell fits beside them.
    function fitHud(groups, sizes, room, gap, cell, line, soundWidth, priority) {
        const active = groups.map(band => band.filter(k => sizes[k] > 0))
        const keys = active[0].concat(active[1], active[2])
        const order = (priority || []).concat(keys.slice().reverse())
            .filter(k => k !== "clock" && k !== "date").concat(["date", "clock"])
        const split = 2 * gap + line
        function width(band) {
            let w = Math.max(0, band.length - 1) * gap
            for (const k of band)
                w += k === "more" ? cell : k === "sound" && !band.includes("fps") ? soundWidth : sizes[k]
            return w
        }
        function arrange(bands, more) {
            const out = bands.map(b => b.slice())
            if (more) out[width(out[0]) < width(out[2]) ? 0 : 2].push("more")
            const l = width(out[0]), c = width(out[1]), r = width(out[2])
            const need = c && (l || r) ? c + 2 * (Math.max(l, r) + split)
                : l + c + r + (l && r ? gap : 0)
            return { bands: out, need: need }
        }
        let current = arrange(active, false)
        const hidden = []
        while (current.need > room && hidden.length < keys.length) {
            // Do not remove an item from the smaller side to make space on the larger one.
            let pick = "", best = Infinity
            for (const k of order) {
                if (!keys.includes(k) || hidden.includes(k)) continue
                if (pick && (k === "clock" || k === "date")) break
                const next = arrange(active.map(b => b.filter(v => v !== k)), true)
                if (next.need < best) { best = next.need; pick = k }
                if (next.need <= room || next.need < current.need) break
            }
            if (!pick) break
            hidden.push(pick)
            for (const b of active) if (b.includes(pick)) b.splice(b.indexOf(pick), 1)
            current = arrange(active, true)
        }
        return { groups: current.need <= room ? current.bands : [[], [], []],
                 overflow: keys.filter(k => hidden.includes(k)) }
    }
    readonly property var fittedHud: fitHud(hudGroups, hudWidths, hudRoom, row.spacing, Glass.bar,
        Glass.hairline, soundGlyph.fullWidth, mobileCfg.island_yield)
    function fits(key) { return fittedHud.groups.some(band => band.includes(key)) }
    onFittedHudChanged: {
        // Release the grab if a resize or a disconnected device removed the last extra action.
        if (popup === "more" && !fittedHud.overflow.length) popup = ""
    }
    function activateHudItem(key) {
        if (key === "brightness") { run("display"); return }
        if (key === "remote" && attachedHere && typeof shellState.phoneRequested === "function") {
            popup = ""
            shellState.phoneRequested()
            return
        }
        if (key === "sound" || key === "network") { togglePopup(key, key); return }
        const nextPopup = key === "clock" || key === "date" ? "calendar" : key === "fps" ? "sysmon" : key
        if (nextPopup === "sysmon") {
            sysmonEnter.stop()
            sysmonHoverOpen = false
        }
        popup = popup === nextPopup ? "" : nextPopup
    }
    function hudDetail(key) {
        if (key === "clock") return timeText
        if (key === "date") return dateGlyph.text
        if (key === "remote") return remoteLabel
        if (key === "network") return online ? qsTr("Online") : qsTr("Offline")
        if (key === "workspaces") return workspaceGlyph.text
        if (key === "fps") return fpsLabel
        if (key === "sound") return volumeMuted ? qsTr("Muted") : volumeText
        if (key === "brightness") return displayMode
        if (key === "batteries" && leadingDevice) return deviceSummary(leadingDevice)
        return ""
    }
    // One monitor control for every output. Hover for a preview or tap to pin.
    // The frame meter doubles as this control when both are enabled.
    readonly property bool meterDetails: fpsGlyph.visible && shown("sysmon") && Sysmon.enabled
    readonly property bool sysmonHovering: sysmonItems.hovered || sysmonPanelHover.hovered || (meterDetails && fpsHover.hovered)
    property bool sysmonHoverOpen: false
    onSysmonHoveringChanged: {
        if (sysmonHovering) { sysmonLeave.stop(); if (Sysmon.hoverDetails && !popup) sysmonEnter.restart() }
        else { sysmonEnter.stop(); sysmonLeave.restart() }
    }
    Timer { id: sysmonEnter; interval: Math.max(1, pill.popupMs); onTriggered: pill.sysmonHoverOpen = true }
    Timer { id: sysmonLeave; interval: Math.max(1, pill.popupMs); onTriggered: pill.sysmonHoverOpen = false }
    onShouldersChanged: if (!shoulders && (popup === "controls" || popup === "appmenu")) popup = ""
    onMobileChanged: { popup = ""; islandPlaced = false; placeIsland(); publishIsland() }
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
    readonly property real hudScreenX: mobile ? 0 : (outputWidth - width) / 2
    // "mios-topbar-remote" where [desktop.mobile.remote_effects] applies (Mobile.layerNamespace): the
    // compositor draws this layer's glass with the remote preset.
    WlrLayershell.namespace: Mobile.layerNamespace("mios-topbar", screen ? screen.name : "")
    WlrLayershell.layer: WlrLayer.Overlay
    anchors.top: true
    // Desktop: a centred island as wide as its contents. Mobile: the surface spans the row and the island inside it
    // fills the room between the window tabs (islandGoal); the rest of the surface is transparent and takes no input.
    anchors.left: mobile
    anchors.right: mobile
    margins.top: islandTop
    implicitWidth: mobile ? outputWidth
                          : Math.min(Math.ceil((row.implicitWidth + 2 * (Glass.gap - datePad)) * ui), outputWidth - Math.round(2 * Glass.gap * ui))
    implicitHeight: islandHeight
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
        return z > 0 ? z + islandTop : 0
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
    // Volume feedback must reveal the actual island over fullscreen without reserving desktop space.
    visible: (!overFullscreen || reveal.islandShown || levelOsdKind !== "") && !reserveRebuild
    color: "transparent"
    // Input: desktop, the row; mobile, the pill and the shell-drawn tabs only -- the compositor's tabs under this
    // transparent surface must receive their own taps (hyprbars ignores input under a layer surface).
    mask: QS.Region {
        item: pill.mobile ? island : rowMask
        QS.Region { item: pill.mobile && pill.shoulders && !pill.barsTabs ? leftTab.box : null }
        QS.Region { item: pill.mobile && pill.shoulders && !pill.barsTabs ? rightTab.box : null }
    }
    Item { id: rowMask; width: pill.width; height: pill.islandHeight }
    onPopupChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onSysmonHoverOpenChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onBatteryHoverOpenChanged: if (reveal) reveal.islandPopup = popup !== "" || sysmonHoverOpen || batteryHoverOpen
    onVisibleChanged: if (!visible && reveal && reveal.islandHovered) Qt.callLater(() => { if (!pill.visible && pill.reveal) pill.reveal.islandHovered = false })

    // Publish the island's rectangle so the top-left app menus (AppMenu.qml) never run under it.
    function publishIsland() {
        if (!screen) return
        const h = islandHeight
        const g = islandGoal
        if (mobile && g) ShellGeometry.setIsland(screen.name, Math.round(g.x), islandTop, Math.round(g.w), h)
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
        x: mobile ? islandX : hudScreenX, y: islandTop,
        width: mobile ? Math.max(0, islandW) : width, height: islandHeight,
        radius: island.radius * ui, shown: visible && backingWindowVisible })
    onDrawnIslandChanged: if (drawnIsland) ShellGeometry.setDrawnIsland(screen.name, drawnIsland)

    function run(key) {
        const command = pill.commands[key]
        if (command && key === "logout") NotifModel.cue("logout")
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
    // Prefer charge and power information from UPower. BlueZ fills in connected
    // devices without batteries, and attaches its transport to matching power rows.
    function cleanName(name, fallback) {
        const v = String(name || "").replace(/_/g, " ").replace(/[\x00-\x1f]/g, " ").trim()
        return v && !/^(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}$/i.test(v) ? v : fallback
    }
    function commonName(a, b) {
        const left = String(a || "").toLowerCase().replace(/[^a-z0-9]/g, "")
        const right = String(b || "").toLowerCase().replace(/[^a-z0-9]/g, "")
        return left.length > 0 && left === right
    }
    function companionType(icon) {
        if (/(^|[-_])(smartphone|cellphone|phone)([-_]|$)/i.test(icon)) return UPowerDeviceType.Phone
        if (/input-gaming|gamepad|joystick/.test(icon)) return UPowerDeviceType.GamingInput
        if (/keyboard/.test(icon)) return UPowerDeviceType.Keyboard
        if (/mouse|touchpad/.test(icon)) return UPowerDeviceType.Mouse
        if (/headset/.test(icon)) return UPowerDeviceType.Headset
        if (/headphone/.test(icon)) return UPowerDeviceType.Headphones
        if (/audio|speaker/.test(icon)) return UPowerDeviceType.Speakers
        if (/tablet/.test(icon)) return UPowerDeviceType.Tablet
        if (/computer/.test(icon)) return UPowerDeviceType.Computer
        return UPowerDeviceType.BluetoothGeneric
    }
    function peripheralRows(power, wireless, usb) {
        const rows = []
        for (const d of power) {
            const kind = batteryKind(d)
            const title = cleanName(d.model, kind)
            const level = Number.isFinite(d.percentage) && d.percentage >= 0 && d.percentage <= 1
                && (d.percentage > 0 || d.state === UPowerDeviceState.Empty || d.state === UPowerDeviceState.Discharging)
            const state = d.state === UPowerDeviceState.Unknown ? "" : UPowerDeviceState.toString(d.state)
            rows.push({ title: title, kind: kind, type: d.type, power: d, bluetooth: false, usb: false, phone: d.type === UPowerDeviceType.Phone,
                level: level ? d.percentage : -1, plugged: batteryPlugged(d), primary: !!d.isLaptopBattery,
                glyph: level ? batteryGlyphs(d) : (batteryIsSystem(d) ? "\u{f0091}" : batteryIcon(d)),
                ink: level ? batteryColor(d) : theme.fg, connection: "", state: state })
        }
        for (const device of wireless) {
            if (!device.connected) continue
            const type = companionType(device.icon || "")
            const kind = batteryKind({type: type})
            const title = cleanName(device.name || device.deviceName, kind)
            const addr = String(device.address || "").replace(/:/g, "").toLowerCase()
            const existing = rows.find(r => r.power && !r.bluetooth
                && ((addr.length === 12 && String(r.power.nativePath || "").replace(/[^0-9a-f]/gi, "").toLowerCase().includes(addr))
                    || (r.power.model && commonName(r.power.model, title))))
            if (existing) {
                existing.bluetooth = true
                existing.connection = "Bluetooth"
                if (type === UPowerDeviceType.Phone) existing.phone = true
                continue
            }
            const level = device.batteryAvailable && Number.isFinite(device.battery) && device.battery >= 0 && device.battery <= 1 ? device.battery : -1
            rows.push({ title: title, kind: kind, type: type, bluetooth: true, usb: false, phone: type === UPowerDeviceType.Phone,
                level: level, plugged: false, primary: false,
                glyph: batteryIcon({type: type}) + (level >= 0 ? " " + batteryLevelIcon({percentage: level}) : ""),
                ink: level >= 0 && level <= lowCharge ? theme.warning : theme.fg, connection: "Bluetooth", state: "" })
        }
        for (const u of usb) {
            if (!u) continue
            // Either provider can prefix the controller model with its product family.
            // Pair by a unique model suffix only, never by just the device class.
            const suffix = s => String(s || "").toLowerCase().replace(/[^a-z0-9]/g, "")
            const controller = rows.filter(r => !r.usb && !r.bluetooth && r.type === UPowerDeviceType.GamingInput
                && r.power && r.power.model && Math.min(suffix(r.power.model).length, suffix(u.title).length) >= 8
                && (suffix(u.title).endsWith(suffix(r.power.model)) || suffix(r.power.model).endsWith(suffix(u.title))))
            const exact = rows.find(r => !r.usb && !r.bluetooth && commonName(r.title, u.title))
            const existing = exact || (controller.length === 1 ? controller[0] : null)
            if (existing) {
                existing.usb = true
                existing.phone = existing.phone || u.phone
                existing.files = u.files
                existing.connection = [existing.connection, u.connection === qsTr("Connected") ? "USB" : u.connection].filter(Boolean).join(" · ")
            } else rows.push(u)
        }
        return rows
    }
    // Consume advertised capabilities only. No device nodes, mounted data or
    // transfer contents are opened, and hardware identifiers stay out of the UI.
    function usbRow(text) {
        const fields = {}
        for (const line of String(text || "").split("\n")) {
            const m = /^E:(ID_USB_INTERFACES|ID_MTP_DEVICE|ID_GPHOTO2|ID_USBMUX_SUPPORTED|ID_USB_MODEL|ID_MODEL_FROM_DATABASE)=(.*)$/.exec(line)
            if (m) fields[m[1]] = m[2]
        }
        const intf = fields.ID_USB_INTERFACES || ""
        const mtp = fields.ID_MTP_DEVICE === "1"
        const ptp = !mtp && (fields.ID_GPHOTO2 === "1" || intf.includes(":060101:"))
        const ios = fields.ID_USBMUX_SUPPORTED === "1"
        const ncm = intf.includes(":020d00:"), rndis = intf.includes(":e00103:")
        const hid = /:03[0-9a-f]{4}:/i.test(intf), audio = /:01[0-9a-f]{4}:/i.test(intf)
        const modes = []
        if (mtp) modes.push("MTP")
        if (ptp) modes.push("PTP")
        if (ios) modes.push("USB multiplexing")
        if (ncm) modes.push("NCM")
        if (rndis) modes.push("RNDIS")
        if (!hid && !audio && !modes.length) return null
        // A network interface by itself does not identify a handset.
        const phone = ios
        const kind = phone ? qsTr("Mobile device") : mtp ? qsTr("Media device") : ptp ? qsTr("Camera")
            : ncm || rndis ? qsTr("USB network") : audio ? qsTr("USB audio") : qsTr("USB input")
        const name = cleanName(fields.ID_USB_MODEL || fields.ID_MODEL_FROM_DATABASE, kind)
        return {title: name, kind: kind, bluetooth: false, usb: true, phone: phone, files: mtp || ptp || ios,
            level: -1, plugged: false, primary: false, glyph: phone || mtp ? "\u{f011c}" : ncm || rndis ? "\u{f06f3}" : ptp ? "\u{f0100}" : audio ? "\u{f04c3}" : "\u{f0553}",
            ink: theme.fg, connection: modes.length ? "USB · " + modes.join(" + ") : qsTr("Connected"), state: ""}
    }
    FolderListModel {
        id: usbFiles
        folder: "file:///run/udev/data"
        nameFilters: ["c189:*"]
        showDirs: false
    }
    Instantiator {
        id: usbRecords
        active: !pill.remoteFrames && pill.shown("batteries")
        model: usbFiles
        delegate: FileView {
            required property string filePath
            property var device: null
            path: filePath
            watchChanges: true
            printErrors: false
            preload: true
            onLoaded: device = pill.usbRow(text())
            onFileChanged: reload()
            onLoadFailed: device = null
        }
    }
    readonly property var usbDevices: {
        const items = []
        for (let i = 0; i < usbRecords.count; ++i) {
            const f = usbRecords.objectAt(i)
            if (f && f.device) items.push(f.device)
        }
        return items
    }
    readonly property var devices: peripheralRows(batteryDevices, remoteFrames ? [] : Bluetooth.devices.values, usbDevices)
    readonly property var leadingDevice: devices.find(d => d.primary && d.level >= 0 && d.level <= lowCharge)
        || devices.find(d => d.type === UPowerDeviceType.GamingInput) || devices.find(d => d.primary)
        || devices.find(d => d.phone) || (devices.length ? devices[0] : null)
    readonly property var shownDevices: shown("batteries") && leadingDevice ? [leadingDevice] : []
    readonly property bool mobileDevice: devices.some(d => d.phone || d.files)
    readonly property bool hasWireless: devices.some(d => d.bluetooth)
    readonly property bool fileDevice: devices.some(d => d.files)
    property string tetherType: ""
    property string tetherLink: ""
    readonly property bool connectedTether: !!tetherLink && Networking.devices.values.some(d => d.name === tetherLink && d.connected)
    function refreshTether() {
        if (!remoteFrames && !tetherRead.running) tetherRead.running = true
    }
    Process {
        id: tetherRead
        command: ["/usr/libexec/mios/mios-tether-android", "status"]
        stdout: StdioCollector {
            onStreamFinished: {
                const hit = /^state=(?:ok|degraded) protocol=(ncm|rndis) link=([a-zA-Z0-9_.-]+)/m.exec(text)
                pill.tetherType = hit ? hit[1].toUpperCase() : ""
                pill.tetherLink = hit ? hit[2] : ""
            }
        }
    }
    function deviceSummary(row, omitLevel) {
        const parts = [row.kind, row.connection]
        if (!omitLevel && row.level >= 0) parts.push(Math.round(row.level * 100) + "%")
        if (row.state) parts.push(row.state)
        if (row.plugged) parts.push(qsTr("Plugged in"))
        return parts.filter(x => !!x).join(" · ")
    }
    function runDeviceApp(entry) {
        if (!entry) return
        popup = ""
        batteryHoverOpen = false
        entry.execute()
    }
    readonly property var filesApp: QS.DesktopEntries.byId("org.gnome.Nautilus") || QS.DesktopEntries.byId("org.gnome.Nautilus.Devel")
    readonly property var sendApp: QS.DesktopEntries.byId("bluetooth-sendto")
    readonly property var sharingApp: QS.DesktopEntries.byId("gnome-sharing-panel")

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
        const level = Math.max(0, Math.min(10, Math.round(d.percentage * 10)))
        return level >= 10 ? "\u{f0079}" : level <= 0 ? "\u{f008e}" : String.fromCodePoint(0xf007a + level - 1)
    }
    function batteryIsSystem(d) { return d.type === UPowerDeviceType.Battery || d.type === UPowerDeviceType.Unknown }
    readonly property real lowCharge: batteryPolicy.threshold
    FileView {
        id: batteryPolicy
        property real threshold: 0
        path: "/etc/UPower/UPower.conf"
        preload: true
        printErrors: false
        onLoaded: {
            const match = /^\s*PercentageLow\s*=\s*(\d+(?:\.\d+)?)\s*$/m.exec(text())
            if (match && Number(match[1]) <= 100) threshold = Number(match[1]) / 100
        }
    }
    function batteryPlugged(d) {
        return (d.isLaptopBattery && d.powerSupply && !UPower.onBattery)
            || d.state === UPowerDeviceState.Charging || d.state === UPowerDeviceState.PendingCharge
    }
    function batteryGlyphs(d) {
        return (batteryIsSystem(d) ? "" : batteryIcon(d) + " ") + batteryLevelIcon(d)
            + (batteryPlugged(d) ? " \u{f06a5}" : "")
    }
    function batteryColor(d) {
        if (d.state === UPowerDeviceState.Charging) return theme.success
        if (d.state === UPowerDeviceState.Empty || d.percentage <= lowCharge
                || /-(caution|low)(-|$)/.test(d.iconName || "")) return theme.warning
        return theme.fg
    }
    function batteryLabel(d) {
        return batteryName(d) + ", " + Math.round(d.percentage * 100) + "%, " + UPowerDeviceState.toString(d.state)
            + (batteryPlugged(d) ? qsTr(", plugged in") : "")
    }

    // ---- scroll volume ([desktop.topbar] volume_scroll*, volume_osd_ms) ------------------------------------------------
    // The wheel anywhere on the island steps the default sink's volume (one step per wheel notch; high-resolution
    // wheels and touchpads accumulate to a notch). Every volume or mute change -- the wheel, a media key, another app --
    // shows a distinct percentage chip in the island for volume_osd_ms, whether or not the persistent
    // sound item is shown; the island itself is revealed over a fullscreen window while the chip is active.
    readonly property bool volumeScroll: bar.volume_scroll !== false
    readonly property real volumeStepPct: bar.volume_scroll_step_pct > 0 ? bar.volume_scroll_step_pct : 5
    readonly property real volumeMax: (bar.volume_max_pct > 0 ? bar.volume_max_pct : 100) / 100
    readonly property int volumeOsdMs: bar.volume_osd_ms !== undefined ? bar.volume_osd_ms : 1500
    readonly property int volumePct: sink && sink.audio ? Math.round(sink.audio.volume * 100) : -1
    readonly property bool volumeMuted: !!(sink && sink.audio && sink.audio.muted)
    property string levelOsdKind: ""
    property string levelShadeKind: "" // retain content while the glass melts out
    readonly property bool volumeOsd: levelOsdKind === "volume"
    readonly property bool brightnessOsd: levelOsdKind === "brightness"
    property string brightnessSeenKind: ""
    property real brightnessSeenRaw: NaN
    property real brightnessSeenFraction: NaN
    readonly property real levelFraction: {
        if (levelShadeKind === "volume") return volumeMuted ? 0 : Math.max(0, Math.min(1, volumePct / (volumeMax * 100)))
        if (levelShadeKind === "brightness" && brightness && typeof brightness.fraction === "number")
            return Math.max(0, Math.min(1, brightness.fraction))
        return 0
    }
    property int volumeSeen: -1          // last level seen: the first reading (startup, a sink change) shows nothing
    property string volumeSeenSink: ""
    property real volumeWheelAcc: 0
    Timer { id: volumeOsdHide; interval: Math.max(1, pill.volumeOsdMs); onTriggered: pill.levelOsdKind = "" }
    function showLevelOsd(kind) { if (volumeOsdMs > 0) { levelShadeKind = kind; levelOsdKind = kind; volumeOsdHide.restart() } }
    function showVolumeOsd() { showLevelOsd("volume") }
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
    readonly property var brightness: screen && typeof shellState.brightnessFor === "function" ? shellState.brightnessFor(screen.name) : null
    onBrightnessChanged: {
        const oldKind = brightnessSeenKind, oldRaw = brightnessSeenRaw, oldFraction = brightnessSeenFraction
        brightnessSeenKind = brightness ? brightness.kind : ""
        brightnessSeenRaw = brightness && typeof brightness.raw === "number" ? brightness.raw : NaN
        brightnessSeenFraction = brightness && typeof brightness.fraction === "number" ? brightness.fraction : NaN
        if (brightness && typeof brightness.fraction === "number" && brightness.kind === oldKind
                && isFinite(oldRaw) && isFinite(oldFraction)
                && (oldRaw !== brightnessSeenRaw || oldFraction !== brightnessSeenFraction))
            showLevelOsd("brightness")
    }
    readonly property string displayMode: {
        const output = (shellState.displayOutputs || []).find(o => screen && o.name === screen.name && !o.disabled)
        if (output && (output.color_mode === "SDR" || output.color_mode === "HDR")) return output.color_mode
        return brightness ? brightness.mode : ""
    }
    readonly property string brightnessText: displayMode ? "\u{f00e0} " + displayMode : ""
    property real displayWheelAcc: 0
    property int pendingBrightnessSteps: 0
    function brightnessWheel(deltaY) {
        if (!deltaY || !screen || !brightness || brightness.kind !== "hdr") return
        displayWheelAcc += deltaY
        const notches = Math.trunc(displayWheelAcc / 120)
        if (!notches) return
        displayWheelAcc -= notches * 120
        pendingBrightnessSteps += notches
        flushBrightness()
    }
    function flushBrightness() {
        if (!pendingBrightnessSteps || !screen || measureBrightness.running || adjustBrightness.running) return
        measureBrightness.outputName = screen.name
        measureBrightness.running = true
    }
    // Read the hardware range afresh and leave an unconfirmed Displays change alone.
    // A display wheel event never falls through to the audio sink.
    Process {
        id: measureBrightness
        property string outputName: ""
        property string reply: ""
        command: ["/usr/bin/mios-displays", "list"]
        stdout: StdioCollector { onStreamFinished: measureBrightness.reply = text }
        onExited: (code, status) => {
            const steps = pill.pendingBrightnessSteps
            pill.pendingBrightnessSteps = 0
            const raw = reply
            reply = ""
            if (code || !steps || !pill.screen || pill.screen.name !== outputName) return
            try {
                const state = JSON.parse(raw)
                if (!state.ok || state.pending || !Array.isArray(state.monitors)) return
                const o = state.monitors.find(m => m.name === outputName && !m.disabled)
                if (!o || !o.hdr || o.hdr.bitdepth !== 10 || !["hdr", "hdredid"].includes(o.hdr.cm)) return
                const prior = Brightness.normalizeOutput(o)
                if (!prior || prior.kind !== "hdr") return
                const value = Brightness.percentToRaw(prior.percent + steps, o.hdr_sdr_range)
                if (value === null || value === prior.raw) return
                adjustBrightness.command = ["/usr/bin/mios-displays", "apply", outputName,
                    "--sdr-brightness", String(value), "--confirm", "0"]
                adjustBrightness.running = true
            } catch (e) { return }
        }
    }
    Process {
        id: adjustBrightness
        onExited: (code, status) => Qt.callLater(pill.flushBrightness)
    }
    readonly property string volumeText: volumePct < 0 ? "" : volumeIcon(volumePct, volumeMuted) + (soundGlyph.expanded ? " " + volumePct + "%" : "")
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
        height: Glass.bar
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
        visible: pill.shoulders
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
            height: pill.rowHeight
            x: pill.mobile ? pill.islandX / pill.ui : 0
            width: pill.mobile ? Math.max(0, pill.islandW / pill.ui) : parent.width
            clip: pill.mobile
            // The window-control tab's material and corner rule (Glass.qml); no outline: the tab has none,
            // its rim is the compositor's hyprglass fresnel.
            HoverHandler { onHoveredChanged: if (pill.reveal) pill.reveal.islandHovered = hovered }
            // The wheel anywhere on the island steps the volume (items with their own wheel action keep it).
            WheelHandler {
                enabled: pill.volumeScroll || brightnessGlyph.visible
                acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
                onWheel: event => {
                    if (brightnessGlyph.visible && brightnessGlyph.contains(brightnessGlyph.mapFromItem(island, event.x, event.y))) {
                        event.accepted = true
                        pill.brightnessWheel(event.angleDelta.y)
                    } else event.accepted = pill.volumeScroll && (pill.volumeWheel(event.angleDelta.y) >= 0 || !!pill.sink)
                }
            }

            Item {
                id: row
                anchors.centerIn: parent
                height: Glass.bar
                implicitWidth: plan.width
                readonly property real spacing: Math.max(Glass.hairline, Math.round(Glass.gap / 4))
                readonly property var elements: ({
                    workspaces: workspaceGlyph, network: netGlyph, remote: remoteGlyph, sound: soundGlyph,
                    brightness: brightnessGlyph, batteries: batteryItems, sysmon: sysmonItems, fps: fpsGlyph,
                    clock: timeGlyph, date: dateGlyph, settings: settingsGlyph, power: powerGlyph, notifications: notificationsGlyph, more: moreGlyph
                })
                // Reserve the full volume readout in this calculation, so a hover never resizes
                // a Wayland surface. Only the clipped readout and its neighbours change position.
                readonly property var plan: {
                    const gap = spacing, items = elements
                    function measure(keys) {
                        const active = []
                        let width = 0, space = 0
                        for (const key of keys) {
                            const item = items[key]
                            if (!item || !item.visible || !(item.width > 0)) continue
                            if (active.length) { width += gap; space += gap }
                            active.push(key)
                            width += item.width
                            space += key === "sound" && !pill.sharingMeter ? soundGlyph.fullWidth : item.width
                        }
                        return { keys: active, width: width, space: space, step: gap }
                    }
                    const groups = pill.fittedHud.groups
                    const left = measure(groups[0]), middle = measure(groups[1]), right = measure(groups[2])
                    // A late status glyph can use spare gaps before the two flanks grow.
                    // Keep the row centered and keep every existing hit rectangle intact.
                    function pack(group, other) {
                        if (group.keys.length < 2 || group.space <= other.space) return
                        const slots = group.keys.length - 1
                        const excess = group.space - other.space
                        if (excess > slots * (gap - Glass.hairline / 2)) return
                        group.step -= excess / slots
                        group.space = other.space
                        group.width -= excess
                    }
                    pack(left, right)
                    pack(right, left)
                    const positions = {}
                    function place(group, start) {
                        for (const key of group.keys) {
                            positions[key] = Math.round(start)
                            start += items[key].width + group.step
                        }
                    }
                    const split = 2 * gap + Glass.hairline
                    const flank = Math.max(left.space, right.space)
                    const room = pill.hudRoom
                    const balanced = 2 * (flank + split) + middle.space
                    const hasLeft = left.keys.length > 0, hasRight = right.keys.length > 0, hasMiddle = middle.keys.length > 0
                    const divideLeft = hasMiddle && hasLeft, divideRight = hasMiddle && hasRight
                    const natural = left.space + middle.space + right.space + (divideLeft ? split : 0)
                        + (divideRight ? split : 0) + (!hasMiddle && hasLeft && hasRight ? gap : 0)
                    const width = hasMiddle && (hasLeft || hasRight) && balanced <= room ? balanced : natural
                    const center = Math.max(left.space + (divideLeft ? split : 0),
                        Math.min((width - middle.space) / 2, width - middle.space - right.space - (divideRight ? split : 0)))
                    place(left, 0)
                    place(middle, center + (middle.space - middle.width) / 2)
                    place(right, width - right.space)
                    return { width: width, x: positions, middle: center + middle.space / 2,
                             leftLine: divideLeft ? center - gap - Glass.hairline : -1,
                             rightLine: divideRight ? center + middle.space + gap : -1 }
                }
                function pos(key) { return plan.x[key] || 0 }
                function rectFor(key) {
                    const it = elements[key]
                    if (!it || !it.visible || !(it.width > 0)) return null
                    const p = it.mapToItem(null, 0, 0)
                    return [Math.round(pill.hudScreenX + p.x), Math.round(pill.islandTop + p.y),
                            Math.round(it.width * pill.ui), Math.round(it.height * pill.ui)]
                }

                Glyph {
                    id: workspaceGlyph
                    x: row.pos("workspaces")
                    visible: pill.fits("workspaces")
                    width: Math.max(Glass.bar, implicitWidth)
                    horizontalAlignment: Text.AlignHCenter
                    text: Hyprland.focusedWorkspace ? "\u{f0570} " + Hyprland.focusedWorkspace.id : ""
                    color: pill.theme.subtle
                }
                Glyph {
                    id: netGlyph
                    x: row.pos("network")
                    visible: pill.fits("network")
                    width: Glass.bar
                    horizontalAlignment: Text.AlignHCenter
                    Accessible.name: pill.online ? qsTr("Network online") : qsTr("Network offline")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("network")
                    text: pill.online ? "\u{f06f3}" : "\u{f06f4}"
                    color: pill.online ? pill.theme.fg : pill.theme.muted
                    Hit { onClicked: pill.togglePopup("network", "network") }
                }
                // Keep the peer address out of the HUD. Only an attached client has a control surface.
                Glyph {
                    id: remoteGlyph
                    x: row.pos("remote")
                    visible: pill.fits("remote")
                    width: Glass.bar
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f011c}"
                    color: pill.attachedHere ? pill.theme.success : pill.remoteAwake ? pill.theme.fg : pill.theme.subtle
                    Accessible.name: pill.remoteLabel
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("remote")
                    Hit { onClicked: pill.activateHudItem("remote") }
                }
                Item {
                    id: soundGlyph
                    x: row.pos("sound")
                    visible: pill.fits("sound")
                    height: Glass.bar
                    readonly property real fullWidth: volumeIconText.width + Math.round(readoutSize.advanceWidth)
                    readonly property bool expanded: volumeHover.hovered || activeFocus || pill.volumeOsd
                    property real revealAmount: expanded ? 1 : 0
                    Behavior on revealAmount {
                        NumberAnimation {
                            duration: DockConfig.motionDuration(pill.popupMs)
                            easing.type: Easing.BezierSpline
                            easing.bezierCurve: DockConfig.expandSpline
                        }
                    }
                    implicitWidth: volumeIconText.width + Math.round(readoutSize.advanceWidth * revealAmount)
                    Accessible.name: pill.volumeMuted ? qsTr("Volume muted, %1%").arg(pill.volumePct) : qsTr("Volume %1%").arg(pill.volumePct)
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.togglePopup("sound", "sound")
                    HoverHandler { id: volumeHover }
                    TextMetrics { id: readoutSize; font: volumePctText.font; text: "888%" }
                    Glyph {
                        id: volumeIconText
                        width: Glass.bar
                        horizontalAlignment: Text.AlignHCenter
                        text: pill.volumeIcon(pill.volumePct, pill.volumeMuted)
                        color: pill.volumeMuted ? pill.theme.muted : pill.theme.fg
                    }
                    Item {
                        x: volumeIconText.width
                        width: parent.width - x
                        height: parent.height
                        clip: true
                        opacity: soundGlyph.revealAmount
                        Glyph {
                            id: volumePctText
                            text: pill.volumePct < 0 ? "" : pill.volumePct + "%"
                            color: pill.volumeMuted ? pill.theme.muted : pill.theme.fg
                        }
                    }
                    Hit {
                        onClicked: mouse => {
                            if (mouse.button === Qt.RightButton && pill.sink.audio) pill.sink.audio.muted = !pill.sink.audio.muted
                            else pill.togglePopup("sound", "sound")
                        }
                    }
                }
                Glyph {
                    id: brightnessGlyph
                    width: Math.max(Glass.bar, implicitWidth)
                    horizontalAlignment: Text.AlignHCenter
                    x: row.pos("brightness")
                    visible: pill.fits("brightness")
                    text: pill.displayMode
                    Accessible.name: pill.displayMode + (pill.brightness === null ? qsTr(" display") : qsTr(" display brightness, %1%").arg(pill.brightness.percent))
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.run("display")
                    Hit { onClicked: pill.run("display") }
                }
                Row {
                    id: batteryItems
                    visible: pill.fits("batteries")
                    x: row.pos("batteries")
                    spacing: Glass.gap
                    HoverHandler { id: batteryItemsHover }
                    Repeater {
                        id: deviceGlyphs
                        model: pill.shownDevices
                        delegate: Glyph {
                            id: deviceButton
                            required property var modelData
                            readonly property var symbols: modelData.glyph.trim().split(/\s+/)
                            readonly property real gutter: Math.max(Glass.hairline, Math.floor(Glass.gap / Math.max(2, symbols.length)))
                            readonly property real cellWidth: (width - gutter * (symbols.length - 1)) / Math.max(1, symbols.length)
                            text: ""
                            // Fallback icons may paint beyond their advance. Center each ink box in its own cell.
                            Repeater {
                                model: deviceButton.symbols
                                delegate: Item {
                                    id: iconCell
                                    required property string modelData
                                    required property int index
                                    x: index * (width + deviceButton.gutter)
                                    width: deviceButton.cellWidth
                                    height: deviceButton.height
                                    clip: true
                                    TextMetrics {
                                        id: inkBox
                                        font: symbol.font
                                        text: iconCell.modelData
                                    }
                                    Glyph {
                                        id: symbol
                                        text: iconCell.modelData
                                        textFormat: Text.PlainText
                                        color: deviceButton.color
                                        Accessible.ignored: true
                                        readonly property rect ink: inkBox.tightBoundingRect
                                        transformOrigin: Item.TopLeft
                                        scale: Math.min(1, iconCell.width / Math.max(1, ink.width))
                                        x: (iconCell.width - scale * ink.width) / 2 - scale * ink.x
                                        y: (iconCell.height - scale * ink.height) / 2 - scale * (baselineOffset + ink.y)
                                    }
                                }
                            }
                            width: Glass.bar
                            horizontalAlignment: Text.AlignHCenter
                            textFormat: Text.PlainText
                            Accessible.name: modelData.title + ", " + pill.deviceSummary(modelData)
                                + (pill.devices.length > 1 ? qsTr(", %1 more devices").arg(pill.devices.length - 1) : "")
                            Accessible.role: Accessible.Button
                            Accessible.onPressAction: pill.popup = "batteries"
                            color: modelData.ink
                            Rectangle {
                                visible: pill.devices.length > 1
                                anchors.bottom: parent.bottom
                                anchors.horizontalCenter: parent.horizontalCenter
                                anchors.bottomMargin: Glass.hairline
                                width: Glass.inset
                                height: 2 * Glass.hairline
                                radius: Glass.capsule(width, height) // design-exempt: a thin mark, not a surface
                                color: pill.theme.subtle
                            }
                            Hit { onClicked: pill.popup = pill.popup === "batteries" ? "" : "batteries" }
                        }
                    }
                }
                // The monitor stays reachable when the FPS meter is switched off.
                // Its sensor readings belong in the details popup on every seat.
                Glyph {
                    id: sysmonItems
                    x: row.pos("sysmon")
                    visible: pill.fits("sysmon")
                    width: Glass.bar
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f0430}"
                    readonly property bool hovered: sysmonHover.hovered
                    HoverHandler { id: sysmonHover }
                    Accessible.name: qsTr("System monitor")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("sysmon")
                    Hit { onClicked: pill.activateHudItem("sysmon") }
                }
                TextMetrics {
                    id: fpsMetrics
                    font: fpsGlyph.font
                    text: "888/888"
                }
                Glyph {
                    id: fpsGlyph
                    x: row.pos("fps")
                    width: pill.fpsSlotWidth - pill.meterLoan
                    clip: true
                    HoverHandler { id: fpsHover }
                    Accessible.name: pill.fpsLabel + (pill.meterDetails ? qsTr(", system monitor") : "")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("fps")
                    horizontalAlignment: Text.AlignHCenter
                    visible: pill.fits("fps")
                    text: pill.compactFps
                    Hit { onClicked: pill.activateHudItem("fps") }
                }

                Rectangle {
                    visible: row.plan.leftLine >= 0
                    x: row.plan.leftLine
                    width: Glass.hairline; height: Glass.control; y: (Glass.bar - height) / 2
                    color: pill.theme.outlineColor
                }
                TextMetrics { id: dateSize; font: dateGlyph.font; text: dateGlyph.text.replace(/^\d(?=\s)/, "88") }
                TextMetrics { id: clockSize; font: timeGlyph.font; text: pill.timeText.replace(/^\d(?=:)/, "88") }
                Glyph {
                    id: dateGlyph
                    width: Math.max(Glass.bar, Math.ceil(dateSize.advanceWidth) + pill.datePad)
                    leftPadding: pill.hudGroups[1][0] === "date" ? 0 : pill.datePad
                    rightPadding: pill.hudGroups[1][0] === "date" ? pill.datePad : 0
                    horizontalAlignment: Text.AlignHCenter
                    Accessible.name: Qt.formatDateTime(pill.now, pill.bar.date_format || "ddd d MMM")
                    x: row.pos("date")
                    visible: pill.fits("date")
                    text: Qt.formatDateTime(pill.now, pill.mobileCfg.island_date_format || pill.bar.date_format || "ddd d MMM")
                    color: pill.theme.subtle
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("date")
                    Hit { onClicked: pill.activateHudItem("date") }
                }
                Glyph {
                    id: timeGlyph
                    width: Math.max(Glass.bar, Math.ceil(clockSize.advanceWidth) + pill.datePad)
                    leftPadding: pill.hudGroups[1][0] === "clock" ? 0 : pill.datePad
                    rightPadding: pill.hudGroups[1][0] === "clock" ? pill.datePad : 0
                    horizontalAlignment: Text.AlignHCenter
                    x: row.pos("clock")
                    visible: pill.fits("clock")
                    text: pill.timeText
                    font.bold: true
                    Accessible.name: text
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("clock")
                    Hit { onClicked: pill.activateHudItem("clock") }
                }
                Rectangle {
                    visible: row.plan.rightLine >= 0
                    x: row.plan.rightLine
                    width: Glass.hairline; height: Glass.control; y: (Glass.bar - height) / 2
                    color: pill.theme.outlineColor
                }
                Glyph {
                    id: notificationsGlyph
                    x: row.pos("notifications")
                    visible: pill.fits("notifications")
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: NotifModel.dnd ? "\u{f009b}" : NotifModel.historyList.length > 0 ? "\u{f009a}" : "\u{f009c}"
                    Accessible.name: NotifModel.historyList.length + " notifications" + (NotifModel.dnd ? ", do not disturb" : "")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("notifications")
                    Hit { onClicked: pill.activateHudItem("notifications") }
                }
                Glyph {
                    id: settingsGlyph
                    visible: pill.fits("settings")
                    x: row.pos("settings")
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f0493}"
                    Accessible.name: qsTr("Settings, HUD and dock layout")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.popup = "settings"
                    Hit { onClicked: pill.popup = pill.popup === "settings" ? "" : "settings" }
                }
                Glyph {
                    id: powerGlyph
                    x: row.pos("power")
                    visible: pill.fits("power")
                    width: height
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f0425}"
                    Accessible.name: "This computer: power and session"
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("power")
                    Hit { onClicked: pill.activateHudItem("power") }
                }
                Glyph {
                    id: moreGlyph
                    visible: pill.fits("more")
                    x: row.pos("more")
                    width: Glass.bar
                    horizontalAlignment: Text.AlignHCenter
                    text: "\u{f01d8}"
                    Accessible.name: qsTr("More HUD controls")
                    Accessible.role: Accessible.Button
                    Accessible.onPressAction: pill.activateHudItem("more")
                    activeFocusOnTab: visible
                    Keys.onReturnPressed: pill.activateHudItem("more")
                    Keys.onEnterPressed: pill.activateHudItem("more")
                    Keys.onSpacePressed: pill.activateHudItem("more")
                    Hit { onClicked: pill.activateHudItem("more") }
                }
            }
            // The glass shade originates at the lower edge, never covering the top island.
            Item {
                id: shadeAnchor
                x: (island.width - width) / 2
                y: island.height + Glass.gap
                width: Glass.control
                height: Glass.hairline
            }
        }
        Tab {
            id: leftTab
            button: Glass.menuButton
            x: (pill.targetTabs.length ? pill.targetTabs[0].x / pill.ui : pill.windowLeft + pill.tabInset) - rf
            y: (pill.targetTabs.length && pill.barsTabs ? pill.targetTabs[0].y - pill.islandTop : 0) / pill.ui
            // Left tab: the window's menu (window controls + the app's exported menu).
            onTapped: pill.toggleControls()
        }
        Tab {
            id: rightTab
            button: Glass.closeButton
            x: (pill.targetTabs.length ? pill.targetTabs[1].x / pill.ui : pill.windowRight - pill.tabInset - tabWidth) - rf
            y: (pill.targetTabs.length && pill.barsTabs ? pill.targetTabs[1].y - pill.islandTop : 0) / pill.ui
            // Right tab: close the tabs' window (always visible, focused or not).
            onTapped: { pill.popup = ""; pill.closeTarget() }
        }
    }

    // One passive notification-style shade for both measured levels. No numeric text or input grab.
    MeltPopup {
        id: levelShade
        anchor.window: pill
        theme: pill.theme
        trigger: shadeAnchor
        passive: true
        open: pill.levelOsdKind !== ""
        duration: pill.popupMs
        gap: Glass.gap * pill.ui
        panelWidth: Math.max(1, Math.min(NotifModel.width * pill.ui, pill.outputWidth - 2 * gap))
        panelHeight: (Glass.bar + 2 * Glass.panelPad) * pill.ui
        Item {
            anchors.fill: parent
            Item {
                width: parent.width / pill.ui
                height: parent.height / pill.ui
                scale: pill.ui
                transformOrigin: Item.TopLeft
                Glyph {
                    id: levelIcon
                    x: Glass.panelPad
                    anchors.verticalCenter: parent.verticalCenter
                    text: pill.levelShadeKind === "volume" ? pill.volumeIcon(pill.volumePct, pill.volumeMuted) : "\u{f00e0}"
                    color: pill.levelShadeKind === "volume" && pill.volumeMuted ? pill.theme.muted : pill.theme.fg
                    Accessible.name: pill.levelShadeKind === "volume" ? "Output volume" : "Display brightness"
                }
                GlassSurface {
                    anchors.left: levelIcon.right
                    anchors.right: parent.right
                    anchors.leftMargin: Glass.gap
                    anchors.rightMargin: Glass.panelPad
                    anchors.verticalCenter: parent.verticalCenter
                    height: Glass.control
                    color: pill.theme.outlineColor
                    GlassSurface {
                        height: parent.height
                        width: parent.width * pill.levelFraction
                        color: pill.levelShadeKind === "volume" && pill.volumeMuted ? pill.theme.muted : pill.theme.accent
                    }
                }
            }
        }
    }

    // Window controls ([desktop.mobile].window_controls), grown out of the left dot.
    MeltPopup {
        id: controlsPanel
        anchor.window: pill
        theme: pill.theme
        trigger: leftTab.box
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
        trigger: leftTab.box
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
                                    yielded: pill.fittedHud.overflow, header: { on: pill.headerOn, status_inset: pill.statusInset, zone: pill.exclusiveZone },
                                    tab_rects: pill.tabRects, surface: { width: pill.width, height: pill.height },
                                    windows: (pill.screenWindows || []).map(t => { const o = t.lastIpcObject || {}; return { address: o.address || "", at: o.at || null, size: o.size || null, hidden: o.hidden === true } }),
                                    sysmon: { keys: [], width: sysmonItems.visible ? sysmonItems.width : 0, max_width: Glass.bar },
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
                                    sysmon_items: [], island_width: pill.width, fps: pill.outputFps,
                                    fps_slot: fpsGlyph.visible ? fpsGlyph.width : 0,
                                    device_panel: { glyph_cells: deviceGlyphs.count ? deviceGlyphs.itemAt(0)?.symbols.length : 0,
                                        cell_width: deviceGlyphs.count ? deviceGlyphs.itemAt(0)?.cellWidth : 0,
                                        gutter: deviceGlyphs.count ? deviceGlyphs.itemAt(0)?.gutter : 0, linked: pill.devices.filter(d => d.usb && d.power).length, attached: pill.usbDevices.length, count: pill.devices.length, meters: pill.devices.filter(d => d.level >= 0).length,
                                        phones: pill.devices.filter(d => d.phone).length, visible: batteriesPanel.visible,
                                        open: batteriesPanel.open, rect: batteriesPanel.toScreenRect, progress: batteriesPanel.progress },
                                    compact_hud: pill.compactHud, hud_overflow: pill.fittedHud.overflow,
                                    overflow_rect: morePanel.toScreenRect, overflow_open: morePanel.open,
                                    hud_groups: pill.fittedHud.groups, hud_room: pill.hudRoom,
                                    remote_seat: pill.remoteSeat, remote_attached: pill.attachedHere, remote_awake: pill.remoteAwake,
                                    hud_items: { fps: row.rectFor("fps"), brightness: row.rectFor("brightness"), sound: row.rectFor("sound"),
                                        batteries: row.rectFor("batteries"), clock: row.rectFor("clock"), date: row.rectFor("date"),
                                        settings: row.rectFor("settings"), power: row.rectFor("power"), notifications: row.rectFor("notifications"),
                                        remote: row.rectFor("remote"), network: row.rectFor("network"), more: row.rectFor("more"),
                                        workspaces: row.rectFor("workspaces"), sysmon: row.rectFor("sysmon"),
                                        sound_reveal: soundGlyph.revealAmount, sound_expanded: soundGlyph.expanded },
                                    popup_geometry: { origin: calendarPanel.sourceRect, destination: calendarPanel.toScreenRect, surface: calendarPanel.activeBox, glass: Qt.rect(calendarPanel.activeBox.x + calendarPanel.glassRect.x,
                                        calendarPanel.activeBox.y + calendarPanel.glassRect.y, calendarPanel.glassRect.width, calendarPanel.glassRect.height) },
                                    window_fps: pill.windowFps, fps_text: fpsGlyph.visible ? fpsGlyph.text : "",
                                    fps_source: pill.remoteFrames ? "rdp-delivered" : pill.remoteSeat ? "remote-rendered" : "compositor",
                                    visibility: (pill.shellState.topbarConfig ? pill.shellState.topbarConfig.visibility : ({})),
                                    batteries: pill.batteryDevices.map(d => ({name: pill.batteryName(d), kind: pill.batteryKind(d), icon: pill.batteryIcon(d),
                                                                               level_icon: pill.batteryLevelIcon(d), glyphs: pill.batteryGlyphs(d),
                                                                               percentage: Math.round(d.percentage * 100)})),
                                    volume: { percent: pill.volumePct, muted: pill.volumeMuted, osd: pill.volumeOsd, text: pill.volumeText,
                                              chip: levelShade.open, sound_item: soundGlyph.visible, scroll: pill.volumeScroll,
                                              step_pct: pill.volumeStepPct, osd_ms: pill.volumeOsdMs, sink: pill.sink ? String(pill.sink.name) : "" },
                                    brightness: { value: pill.brightness, raw: pill.brightness ? pill.brightness.raw : null, text: pill.brightnessText, item: brightnessGlyph.visible, osd: pill.brightnessOsd },
                                    level_shade: {kind: pill.levelOsdKind, fraction: pill.levelFraction, open: levelShade.open,
                                                  progress: levelShade.progress, rect: levelShade.toScreenRect },
                                    batteries_rect: batteriesPanel.toScreenRect,
                                    hud: { x: pill.hudScreenX, width: pill.width, alignment: pill.hudAlignment, shown: pill.visible,
                                           autohide: !!pill.reveal && pill.reveal.topActive, layer: pill.WlrLayershell.layer,
                                           settings: settingsPanel.fromScreenRect, power: powerPanel.fromScreenRect },
                                    settings_rect: settingsPanel.fromScreenRect,
                                    layout_editor: { active: editor.editing, rect: settingsPanel.toScreenRect, page: editor.page,
                                        progress: settingsPanel.progress, groups: editor.bands.map(b => b.length), edits: editor.history.length,
                                        dragging: editor.dragging, height: region.height, contents: region.contentHeight,
                                        dock_preview: DockLamp.layoutOwner === editor, conflict: editor.editorError !== "" || editor.stalePins,
                                        dirty: editor.dirty, apply_enabled: editor.canApply, saving: editor.saving } })
        }
    }
    // A click anywhere outside the island and its open popup dismisses the popup.
    HyprlandFocusGrab {
        windows: [pill, morePanel, calendarPanel, powerPanel, soundPanel, networkPanel, controlsPanel, appMenuPanel, sysmonPanel, settingsPanel, batteriesPanel, notificationsPanel]
        active: pill.popup !== ""
        onCleared: pill.popup = ""
    }

    component SettingsAction: GlassSurface {
        id: tile
        property string label: ""
        property string caption: label
        signal triggered()
        onTapped: if (label) triggered()
        property string description: caption
        property int band: -1
        property int pos: -1
        property bool quiet: false
        property bool chosen: movable && editor.selectedRow === band && editor.selectedIndex === pos
        readonly property bool movable: band >= 0
        signal tapped()
        implicitWidth: tileLabel.implicitWidth + 3 * Glass.inset
        implicitHeight: label ? Glass.bar : editor.rowSize
        width: label ? parent.width : implicitWidth
        activeFocusOnTab: enabled && visible
        Accessible.role: Accessible.Button
        Accessible.name: description
        Accessible.description: movable ? qsTr("Select, then move with the arrow keys") : ""
        Accessible.onPressAction: activate()
        Keys.onReturnPressed: activate()
        Keys.onEnterPressed: activate()
        Keys.onSpacePressed: activate()
        function activate() {
            if (!enabled) return
            forceActiveFocus()
            if (movable) editor.choose(band, pos)
            else tapped()
        }
        radius: Glass.cornerFor(height)
        hairline: !label || activeFocus
        borderColor: activeFocus ? pill.theme.fg : chosen ? pill.theme.subtle : pill.theme.outlineColor
        color: chosen ? pill.theme.withAlpha(pill.theme.accent, pill.theme.selectionOpacity)
            : tileHit.containsMouse && enabled ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity)
            : label ? "transparent" : pill.theme.withAlpha(pill.theme.subtle, pill.theme.outlineOpacity)
        opacity: !enabled ? 0.5 : editor.dragging && movable && chosen ? 0.45 : 1
        Text {
            id: tileLabel
            anchors.fill: parent
            anchors.leftMargin: Glass.inset; anchors.rightMargin: Glass.inset
            text: tile.caption
            textFormat: Text.PlainText
            font.family: pill.theme.fontFamily
            font.pixelSize: pill.theme.fontSize
            font.bold: tile.chosen
            color: tile.quiet && !tile.chosen ? pill.theme.subtle : pill.theme.fg
            verticalAlignment: Text.AlignVCenter
            horizontalAlignment: tile.label ? Text.AlignLeft : Text.AlignHCenter
            elide: Text.ElideRight
        }
        MouseArea {
            id: tileHit
            anchors.fill: parent
            hoverEnabled: true
            preventStealing: tile.movable && (!pill.mobile || editor.dragging)
            onPressAndHold: mouse => {
                if (tile.movable && pill.mobile) editor.dragTo(mapToItem(editor, mouse.x, mouse.y))
            }
            cursorShape: tile.movable ? (pressed ? Qt.ClosedHandCursor : Qt.OpenHandCursor) : Qt.PointingHandCursor
            property point pressPoint
            onPressed: mouse => {
                pressPoint = Qt.point(mouse.x, mouse.y)
                if (tile.movable) tile.activate()
            }
            onPositionChanged: mouse => {
                if (pressed && tile.movable && (editor.dragging || Math.hypot(mouse.x - pressPoint.x, mouse.y - pressPoint.y) >= Glass.inset))
                    editor.dragTo(mapToItem(editor, mouse.x, mouse.y))
            }
            onReleased: mouse => {
                if (tile.movable && editor.dragging) {
                    editor.dragTo(mapToItem(editor, mouse.x, mouse.y))
                    editor.drop()
                } else if (!tile.movable && containsMouse) tile.activate()
            }
            onCanceled: if (tile.movable) editor.cancelDrag()
        }

    }

    // A full-size cell opens the controls that did not fit. It uses the same
    // centered, clipped popup and navigation as Settings, without editing the layout.
    MeltPopup {
        id: morePanel
        anchor.window: pill
        theme: pill.theme
        trigger: showingRemote ? remoteGlyph : moreGlyph
        readonly property bool showingRemote: pill.popup === "remote"
        readonly property var entries: showingRemote ? ["remote"] : pill.fittedHud.overflow
        readonly property int itemHeight: Math.max(Glass.bar, Glass.touchTarget)
        open: (pill.popup === "more" || showingRemote) && entries.length > 0
        duration: pill.popupMs
        panelWidth: Math.min(Glass.bar * 11, pill.outputWidth - 2 * Glass.gap)
        panelHeight: Math.min(entries.length * itemHeight + 2 * Glass.panelPad,
            Math.max(Glass.bar, (pill.screen ? pill.screen.height : 0) - pill.islandTop - pill.islandHeight - 2 * Glass.gap))
        WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
        ListView {
            id: extraItems
            anchors.fill: parent
            anchors.margins: Glass.panelPad
            clip: true
            focus: true
            model: morePanel.entries
            boundsBehavior: Flickable.StopAtBounds
            Keys.onEscapePressed: pill.popup = ""
            Keys.onReturnPressed: if (currentItem) currentItem.activate()
            Keys.onEnterPressed: if (currentItem) currentItem.activate()
            Keys.onSpacePressed: if (currentItem) currentItem.activate()
            delegate: SettingsAction {
                required property string modelData
                width: extraItems.width
                height: morePanel.itemHeight
                chosen: ListView.isCurrentItem && extraItems.activeFocus
                label: editor.titles[modelData] || modelData
                readonly property string detail: morePanel.showingRemote
                    ? pill.remoteLabel + (pill.shown("fps") ? " · " + pill.fpsLabel : "") : pill.hudDetail(modelData)
                caption: morePanel.showingRemote ? detail : label + (detail ? "   " + detail : "")
                description: caption
                onTriggered: {
                    if (morePanel.showingRemote || modelData === "workspaces") pill.popup = ""
                    else pill.activateHudItem(modelData)
                }
            }
        }
    }
    MeltPopup {
        id: settingsPanel
        anchor.window: pill
        theme: pill.theme
        trigger: settingsGlyph
        open: pill.popup === "settings"
        duration: pill.popupMs
        panelWidth: Math.min(Glass.bar * 20, pill.outputWidth - 2 * Glass.gap)
        panelHeight: Math.min(editor.rowSize * editor.shownRows + 2 * (Glass.panelPad + 2 * Glass.gap),
            Math.max(Glass.bar, (pill.screen ? pill.screen.height : 0) - pill.islandTop - pill.islandHeight - 2 * Glass.gap))
        WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
        onOpenChanged: {
            if (open) editor.begin()
            else editor.finish()
        }
        FocusScope {
            id: editor
            enabled: !saving
            anchors.fill: parent
            anchors.margins: Glass.panelPad
            focus: true
            property int page: 0
            property var draft: null
            property string editorError: ""
            onDraftChanged: {
                if (!draft) { DockLamp.endLayout(editor); return }
                const ok = DockLamp.previewLayout(editor, {version:1,hud:draft[0],dock:draft[1]}, draft[2][0], seedPins, moveHint)
                editorError = ok ? "" : qsTr("Another editor is active. Close it before rearranging.")
            }
            Component.onDestruction: DockLamp.endLayout(editor)
            property var history: []
            property var seedPins: []
            property var hidden: ({})
            property var seedVisible: ({})
            property var moveHint: null
            property var saveFlags: null
            property var initialDraft: null
            readonly property bool stalePins: editing && !DockLamp.samePins(seedPins, DockLamp.effectivePinned(pill.theme.dockPinned))
            readonly property bool dirty: editing && (!DockLamp.samePins(draft, initialDraft) || Object.keys(hidden).length > 0)
            readonly property bool saving: saveFlags !== null
            readonly property bool canApply: dirty && !dragging && !saving && !stalePins && !DockLamp.layoutBusy
                && DockLamp.layoutOwner === editor
            function apply() {
                if (!canApply) return
                const flags = Object.assign({}, hidden)
                const options = pill.shellState.topbarOptions || []
                const saved = pill.shellState.topbarConfig?.visibility || {}
                for (const key of Object.keys(flags)) {
                    if (typeof flags[key] !== "boolean" || !options.some(o => o.key === key)
                            || typeof pill.shellState.setTopbarShown !== "function"
                            || (saved[key] !== false) !== seedVisible[key]) {
                        editorError = qsTr("Visibility changed. Reopen Settings to refresh.")
                        return
                    }
                }
                editorError = ""
                saveFlags = flags
                if (!DockLamp.applyLayout(editor, pill.theme.dockPinned)) {
                    saveFlags = null
                    editorError = qsTr("The layout changed. Reopen Settings to refresh.")
                }
            }
            Connections {
                target: DockLamp
                function onLayoutSaved(owner, success) {
                    if (owner !== editor || !editor.saving) return
                    const flags = editor.saveFlags
                    editor.saveFlags = null
                    if (!success) {
                        editor.editorError = qsTr("Could not save your layout. Try Apply again.")
                        return
                    }
                    for (const key of Object.keys(flags)) pill.shellState.setTopbarShown(key, flags[key])
                    if (pill.popup === "settings") pill.popup = ""
                }
            }
            property int selectedRow: -1
            property int selectedIndex: -1
            property bool dragging: false
            property point pointer: Qt.point(0, 0)
            property var hoverSlot: null
            readonly property bool editing: settingsPanel.open && !!draft
            readonly property bool visibilityPage: page === 3
            readonly property var bands: !draft || visibilityPage ? [] : draft[page]
            readonly property var captions: page === 0 ? [qsTr("Left"), qsTr("Center"), qsTr("Right")]
                : page === 1 ? [qsTr("Start"), qsTr("Middle"), qsTr("End")] : [qsTr("Pinned")]
            readonly property var titles: ({
                fps: qsTr("FPS"), brightness: qsTr("Display"), sound: qsTr("Volume"), network: qsTr("Network"),
                workspaces: qsTr("Workspace"), sysmon: qsTr("Monitor"), clock: qsTr("Time"), date: qsTr("Date"),
                batteries: qsTr("Devices"), remote: qsTr("Remote"), settings: qsTr("Settings"), power: qsTr("Power"),
                notifications: qsTr("Notifications"), drawer: qsTr("Apps"), keyboard: qsTr("Keyboard"),
                provision: qsTr("Downloads"), pins: qsTr("Pins"), running: qsTr("Running"), minimized: qsTr("Minimized")
            })
            readonly property string selection: selectedRow < 0 || !bands[selectedRow] ? "" : selectedIndex < 0
                ? captions[selectedRow] : label(bands[selectedRow][selectedIndex])
            readonly property int shownRows: 10
            readonly property int rowSize: Math.max(Glass.bar, pill.mobile ? Glass.touchTarget : Glass.bar + Glass.inset)
            readonly property int pad: Glass.gap
            function label(key) {
                if (!key) return ""
                if (page !== 2) return titles[key] || key
                const app = QS.DesktopEntries.heuristicLookup(key)
                return app && app.name ? app.name : DockLamp.stripDesktop(key)
            }
            function copy(groups) { return groups.map(band => band.slice()) }
            function begin() {
                moveHint = null
                editorError = ""
                const saved = pill.shellState.topbarConfig?.visibility || {}
                const flags = {}
                for (const item of pill.shellState.topbarOptions || []) flags[item.key] = saved[item.key] !== false
                seedVisible = flags
                seedPins = DockLamp.effectivePinned(pill.theme.dockPinned).slice()
                history = []
                hidden = ({})
                initialDraft = [copy(DockLamp.savedLayout.hud), copy(DockLamp.savedLayout.dock), [seedPins.slice()]]
                draft = initialDraft
                show(0)
            }
            function finish() {
                cancelDrag()
                history = []
                hidden = ({})
                draft = null
                initialDraft = null
                seedVisible = ({})
                moveHint = null
                seedPins = []
                selectedRow = -1
                selectedIndex = -1
            }
            function show(which) {
                cancelDrag()
                selectedRow = -1
                selectedIndex = -1
                page = which
                region.contentY = 0
            }
            function choose(g, i) {
                if (!bands[g] || (i < 0 && page === 2) || i >= bands[g].length) return
                selectedRow = g
                selectedIndex = i
            }
            function snapshot(move) {
                moveHint = move || null
                history = history.concat([{data:draft, hidden:hidden, page:page, row:selectedRow, index:selectedIndex, move:moveHint}])
            }
            function undo() {
                if (!history.length) return
                const prior = history[history.length - 1]
                history = history.slice(0, -1)
                show(prior.page)
                moveHint = prior.move
                draft = prior.data
                hidden = prior.hidden
                choose(prior.row, prior.index)
            }
            function resetPage() {
                snapshot()
                if (visibilityPage) hidden = ({})
                else {
                    const layout = draft.slice()
                    layout[page] = page === 0 ? copy(pill.baseHud) : page === 1 ? copy(pill.baseDock) : [seedPins.slice()]
                    draft = layout
                }
                show(page)
            }
            function toggle(key) {
                if (typeof seedVisible[key] !== "boolean") return
                const value = !pill.shown(key)
                snapshot()
                const changed = Object.assign({}, hidden)
                if (value === seedVisible[key]) delete changed[key]
                else changed[key] = value
                hidden = changed
            }
            function move(g, i, to, slot) {
                if (!Number.isInteger(g) || !Number.isInteger(i) || !Number.isInteger(to) || !Number.isInteger(slot)
                        || !bands[g] || !bands[to] || i < -1 || i >= bands[g].length) return false
                const parts = copy(bands)
                let dest = -1
                if (i === -1) {
                    if (g === to || page === 2) return false
                    parts.splice(to, 0, parts.splice(g, 1)[0])
                } else {
                    if (slot < 0 || slot > parts[to].length) return false
                    dest = slot - (g === to && slot > i ? 1 : 0)
                    if (to === g && dest === i) return false
                    const key = parts[g].splice(i, 1)[0]
                    parts[to].splice(dest, 0, key)
                }
                const next = draft.slice()
                next[page] = parts
                snapshot(page === 2 ? {pin:bands[g][i]}
                    : page === 1 ? {sections:i < 0 ? bands[g].slice() : [bands[g][i]]} : null)
                draft = next
                choose(to, dest)
                Qt.callLater(editor.focusSelection)
                return true
            }
            function step(dx, dy) {
                const g = selectedRow, i = selectedIndex
                if (g < 0 || !bands[g]) return
                if (i === -1) move(g, i, g + (dy || dx), 0)
                else if (dy && bands[g + dy]) move(g, i, g + dy, Math.min(i, bands[g + dy].length))
                else if (dx) move(g, i, g, i + (dx > 0 ? 2 : -1))
            }
            function revealCell(item) {
                if (!editing || !item || !item.visible || dragging) return
                const p = item.mapToItem(region.contentItem, 0, 0)
                const edge = p.y + item.height
                if (p.y < region.contentY) region.contentY = Math.max(0, p.y)
                else if (edge > region.contentY + region.height) region.contentY = Math.max(0, edge - region.height)
            }
            function focusSelection() {
                if (!editing || selectedRow < 0 || !bands[selectedRow]) return
                const group = groupList.itemAt(selectedRow)
                if (!group) return
                const item = selectedIndex < 0 ? group.handle : group.cells.itemAt(selectedIndex)
                if (item) { item.forceActiveFocus(); revealCell(item) }
            }
            function dragTo(point) {
                dragging = true
                pointer = point
                hoverSlot = null
                const inView = region.mapFromItem(editor, point.x, point.y)
                if (!region.contains(inView)) return
                for (let g = 0; g < groupList.count; ++g) {
                    const target = groupList.itemAt(g)
                    if (!target || !target.contains(target.mapFromItem(editor, point.x, point.y))) continue
                    let slot = target.cells.count
                    if (selectedIndex >= 0) {
                        for (let i = 0; i < target.cells.count; ++i) {
                            const tile = target.cells.itemAt(i)
                            if (!tile) continue
                            const p = tile.mapFromItem(editor, point.x, point.y)
                            if (p.y < 0 || (p.y < tile.height && p.x < tile.width / 2)) { slot = i; break }
                        }
                    }
                    hoverSlot = { row:g, index:slot }
                    return
                }
            }
            function drop() {
                const slot = hoverSlot
                cancelDrag()
                if (slot) move(selectedRow, selectedIndex, slot.row, slot.index)
            }
            function cancelDrag() { dragging = false; hoverSlot = null }
            Keys.onPressed: event => {
                if (event.key === Qt.Key_Escape || event.key === Qt.Key_Back) {
                    if (dragging) cancelDrag()
                    else pill.popup = ""
                } else if (selectedRow >= 0 && event.key === Qt.Key_Left) step(-1, 0)
                else if (selectedRow >= 0 && event.key === Qt.Key_Right) step(1, 0)
                else if (selectedRow >= 0 && event.key === Qt.Key_Up) step(0, -1)
                else if (selectedRow >= 0 && event.key === Qt.Key_Down) step(0, 1)
                else return
                event.accepted = true
            }
            Item {
                id: titlebar
                width: parent.width
                height: editor.rowSize
                Glyph {
                    anchors.left: parent.left
                    anchors.right: cancelLayout.left
                    anchors.rightMargin: Glass.gap
                    anchors.verticalCenter: parent.verticalCenter
                    text: qsTr("HUD & dock")
                    elide: Text.ElideRight
                    font.bold: true
                    font.pixelSize: pill.theme.titleFontSize
                }
                SettingsAction {
                    id: cancelLayout
                    anchors.right: applyLayout.left
                    anchors.rightMargin: Glass.gap
                    width: Math.min(parent.width / 3, Math.max(implicitWidth, editor.rowSize * 2))
                    caption: qsTr("Cancel")
                    description: qsTr("Discard changes and close")
                    onTapped: pill.popup = ""
                }
                SettingsAction {
                    id: applyLayout
                    anchors.right: parent.right
                    width: Math.min(parent.width / 3, Math.max(implicitWidth, editor.rowSize * 2))
                    caption: editor.saving ? qsTr("Saving…") : qsTr("Apply")
                    description: qsTr("Save HUD, dock and pin changes")
                    enabled: editor.canApply
                    chosen: enabled
                    onTapped: editor.apply()
                }
            }
            Row {
                id: layoutTabs
                y: titlebar.height + editor.pad
                width: parent.width
                height: editor.rowSize
                spacing: Glass.inset
                Repeater {
                    model: [qsTr("HUD"), qsTr("Dock"), qsTr("Pins"), pill.mobile ? qsTr("Show") : qsTr("Visibility")]
                    delegate: SettingsAction {
                        required property string modelData
                        required property int index
                        caption: modelData
                        width: (layoutTabs.width - 3 * layoutTabs.spacing) / 4
                        chosen: editor.page === index
                        onTapped: editor.show(index)
                    }
                }
            }
            Flickable {
                id: region
                anchors.top: layoutTabs.bottom
                anchors.topMargin: editor.pad
                anchors.bottom: hint.top
                anchors.bottomMargin: editor.pad
                width: parent.width
                contentWidth: width
                contentHeight: Math.max(sections.implicitHeight, switches.visible ? switches.implicitHeight : 0)
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
                Column {
                    id: sections
                    width: region.width - (region.contentHeight > region.height ? editor.pad : 0)
                    spacing: editor.pad
                    Repeater {
                        id: groupList
                        model: editor.bands
                        delegate: GlassSurface {
                            id: bandRow
                            required property int index
                            required property var modelData
                            property alias cells: chips
                            property alias handle: grip
                            readonly property bool target: !!editor.hoverSlot && editor.hoverSlot.row === index
                            width: sections.width
                            height: Math.max(editor.rowSize, groupFlow.implicitHeight) + 2 * editor.pad
                            radius: Glass.cornerFor(editor.rowSize + editor.pad)
                            color: pill.theme.withAlpha(pill.theme.bg, pill.theme.panelOpacity)
                            hairline: true
                            borderColor: target ? pill.theme.fg : pill.theme.outlineColor
                            SettingsAction {
                                id: grip
                                onActiveFocusChanged: if (activeFocus) editor.revealCell(this)
                                x: editor.pad; y: editor.pad
                                width: Math.min(bandRow.width / 3, editor.rowSize * 2 + 2 * editor.pad)
                                caption: (editor.page === 2 ? "" : "⠿ ") + editor.captions[bandRow.index]
                                description: qsTr("%1 group").arg(editor.captions[bandRow.index])
                                band: editor.page === 2 ? -1 : bandRow.index
                                enabled: editor.page !== 2
                                quiet: true
                            }
                            Flow {
                                id: groupFlow
                                x: grip.x + grip.width + editor.pad
                                y: editor.pad
                                width: Math.max(1, parent.width - x - editor.pad)
                                spacing: Glass.inset
                                Repeater {
                                    id: chips
                                    model: bandRow.modelData
                                    delegate: SettingsAction {
                                        id: chip
                                        onActiveFocusChanged: if (activeFocus) editor.revealCell(this)
                                        required property string modelData
                                        required property int index
                                        caption: editor.label(modelData)
                                        width: Math.min(groupFlow.width, Math.max(implicitWidth, pill.mobile ? Glass.touchTarget : 0))
                                        band: bandRow.index
                                        pos: index
                                        quiet: editor.page === 0 && !pill.shown(modelData)
                                        description: qsTr("%1, %2 group, %3 of %4").arg(caption).arg(editor.captions[band]).arg(index + 1).arg(bandRow.modelData.length)
                                        Rectangle {
                                            visible: bandRow.target && editor.selectedIndex >= 0 && !!editor.hoverSlot
                                                && (editor.hoverSlot.index === chip.index || (editor.hoverSlot.index === chips.count && chip.index === chips.count - 1))
                                            x: editor.hoverSlot && editor.hoverSlot.index === chips.count ? chip.width + Glass.hairline : -width - Glass.hairline
                                            height: parent.height - 2 * Glass.inset
                                            anchors.verticalCenter: parent.verticalCenter
                                            width: 2 * Glass.hairline
                                            color: pill.theme.fg
                                        }
                                    }
                                }
                                Glyph {
                                    visible: chips.count === 0
                                    text: editor.page === 2 ? qsTr("No pinned apps") : qsTr("Drop here")
                                    color: pill.theme.subtle
                                }
                            }
                        }
                    }
                }
                Flow {
                    id: switches
                    visible: editor.visibilityPage
                    width: region.width - editor.pad
                    spacing: Glass.inset
                    Repeater {
                        model: switches.visible ? pill.shellState.topbarOptions || [] : []
                        delegate: SettingsAction {
                            required property var modelData
                            width: (switches.width - switches.spacing) / 2
                            onActiveFocusChanged: if (activeFocus) editor.revealCell(this)
                            chosen: pill.shown(modelData.key)
                            caption: (chosen ? "✓  " : "○  ") + (editor.titles[modelData.key] || modelData.label)
                            onTapped: editor.toggle(modelData.key)
                        }
                    }
                }
            }
            Glyph {
                id: hint
                anchors.bottom: layoutTools.top
                anchors.bottomMargin: editor.pad
                width: parent.width
                elide: Text.ElideRight
                textFormat: Text.PlainText
                color: pill.theme.subtle
                text: editor.editorError ? editor.editorError
                    : editor.stalePins
                        ? qsTr("Your pins changed. Reopen Settings to refresh them.")
                    : editor.saving ? qsTr("Saving your layout…")
                    : editor.dirty && DockLamp.layoutBusy ? qsTr("Finishing a pin update…")
                    : editor.visibilityPage ? qsTr("Choose which controls appear on your HUD.")
                    : editor.selection ? qsTr("%1  ·  Use the arrows to move it.").arg(editor.selection)
                    : editor.page === 2 ? qsTr("Drag your pinned apps to reorder them.")
                    : pill.mobile ? qsTr("Hold to drag, or use the arrows.")
                    : qsTr("Drag an item or a whole group. Select one to use the arrows.")
            }
            Row {
                id: layoutTools
                anchors.bottom: parent.bottom
                width: parent.width
                height: editor.rowSize
                readonly property int tools: 6
                spacing: pill.mobile ? Math.max(0, Math.min(Glass.inset, (width - tools * Glass.touchTarget) / (tools - 1))) : Glass.inset
                readonly property real freeWidth: width - (tools - 1) * spacing
                readonly property real arrowWidth: pill.mobile ? Math.min(Glass.touchTarget, freeWidth / tools) : freeWidth / 8
                readonly property real actionWidth: (freeWidth - 4 * arrowWidth) / 2
                SettingsAction {
                    caption: qsTr("Reset")
                    width: layoutTools.actionWidth
                    onTapped: editor.resetPage()
                }
                SettingsAction {
                    caption: qsTr("Undo")
                    width: layoutTools.actionWidth
                    enabled: editor.history.length > 0
                    onTapped: editor.undo()
                }
                Repeater {
                    model: ["←", "→", "↑", "↓"]
                    delegate: SettingsAction {
                        required property string modelData
                        required property int index
                        caption: modelData
                        description: [qsTr("Move left"), qsTr("Move right"), qsTr("Previous group"), qsTr("Next group")][index]
                        width: layoutTools.arrowWidth
                        enabled: editor.selectedRow >= 0 && (index < 2 || editor.page !== 2)
                        onTapped: editor.step(index === 0 ? -1 : index === 1 ? 1 : 0, index === 2 ? -1 : index === 3 ? 1 : 0)
                    }
                }
            }
            GlassSurface {
                visible: editor.dragging
                x: Math.max(0, Math.min(editor.width - width, editor.pointer.x - width / 2))
                y: Math.max(0, Math.min(editor.height - height, editor.pointer.y - height - Glass.gap))
                width: Math.min(editor.width, dragName.implicitWidth + 2 * Glass.gap)
                height: editor.rowSize
                radius: Glass.cornerFor(height)
                color: pill.theme.accent
                hairline: true
                borderColor: pill.theme.fg
                Glyph { id: dragName; anchors.centerIn: parent; textFormat: Text.PlainText; text: editor.selection }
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
        open: pill.popup === "batteries" || (pill.popup === "" && pill.batteryHoverOpen)
        onOpenChanged: if (open) pill.refreshTether()
        duration: pill.popupMs
        panelWidth: Math.min(Glass.bar * 14, pill.outputWidth - 2 * Glass.gap)
        panelHeight: Math.min(batteryRows.implicitHeight + 2 * Glass.panelPad,
            Math.max(Glass.bar, (pill.screen ? pill.screen.height : 0) - pill.islandTop - pill.islandHeight - 2 * Glass.gap))
        WlrLayershell.keyboardFocus: pill.popup === "batteries" ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
        Item {
            anchors.fill: parent
            HoverHandler { onHoveredChanged: pill.batteryPanelHovered = hovered }
            Flickable {
                id: devicesViewport
                anchors.fill: parent
                anchors.margins: Glass.panelPad
                clip: true
                contentWidth: width
                contentHeight: batteryRows.implicitHeight
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
                Column {
                    id: batteryRows
                    width: devicesViewport.width
                    spacing: Glass.hairline
                    Item {
                        width: parent.width
                        height: Glass.bar
                        Glyph { x: Glass.gap; text: qsTr("Devices"); font.bold: true }
                        Glyph {
                            anchors.right: parent.right; anchors.rightMargin: Glass.gap
                            text: qsTr("%1 connected").arg(pill.devices.length)
                            color: pill.theme.subtle
                            font.pixelSize: pill.theme.smallFontSize
                        }
                    }
                    Repeater {
                        model: pill.devices
                        delegate: GlassSurface {
                            id: deviceCard
                            required property var modelData
                            width: batteryRows.width
                            height: Math.max(Glass.bar, deviceDetails.implicitHeight + 2 * Glass.inset)
                            readonly property bool actionable: !!modelData.power || modelData.bluetooth || (modelData.files && !!pill.filesApp)
                            color: activeFocus || (actionable && deviceHit.containsMouse)
                                ? pill.theme.withAlpha(pill.theme.accent, pill.theme.hoverOpacity) : "transparent"
                            activeFocusOnTab: actionable
                            Accessible.role: actionable ? Accessible.Button : Accessible.StaticText
                            Accessible.name: modelData.title + ", " + pill.deviceSummary(modelData)
                            Accessible.onPressAction: activate()
                            function activate() {
                                if (modelData.files && pill.filesApp) pill.runDeviceApp(pill.filesApp)
                                else if (modelData.bluetooth) pill.run("bluetooth")
                                else if (modelData.power) pill.run("power_settings")
                            }
                            Keys.onReturnPressed: activate()
                            Keys.onSpacePressed: activate()
                            Glyph {
                                id: deviceIcon
                                x: Glass.gap
                                anchors.verticalCenter: parent.verticalCenter
                                width: Math.max(Glass.bar, implicitWidth)
                                horizontalAlignment: Text.AlignHCenter
                                text: deviceCard.modelData.glyph
                                color: deviceCard.modelData.ink
                            }
                            Column {
                                id: deviceDetails
                                anchors.left: deviceIcon.right; anchors.leftMargin: Glass.gap
                                anchors.right: levelMeter.left; anchors.rightMargin: Glass.gap
                                anchors.verticalCenter: parent.verticalCenter
                                spacing: Glass.hairline
                                Text {
                                    width: parent.width
                                    text: deviceCard.modelData.title
                                    textFormat: Text.PlainText
                                    elide: Text.ElideRight
                                    color: pill.theme.fg
                                    font.family: pill.theme.fontFamily
                                    font.pixelSize: pill.theme.fontSize
                                }
                                Text {
                                    width: parent.width
                                    text: pill.deviceSummary(deviceCard.modelData, true)
                                    textFormat: Text.PlainText
                                    wrapMode: Text.Wrap
                                    color: pill.theme.subtle
                                    font.family: pill.theme.fontFamily
                                    font.pixelSize: pill.theme.smallFontSize
                                }
                            }
                            Column {
                                id: levelMeter
                                visible: deviceCard.modelData.level >= 0
                                width: visible ? Glass.bar * 2 : 0
                                anchors.right: parent.right; anchors.rightMargin: Glass.gap
                                anchors.verticalCenter: parent.verticalCenter
                                spacing: Glass.hairline
                                Glyph {
                                    width: parent.width
                                    height: implicitHeight
                                    text: levelMeter.visible ? Math.round(deviceCard.modelData.level * 100) + "%" : ""
                                    horizontalAlignment: Text.AlignRight
                                    font.pixelSize: pill.theme.smallFontSize
                                    color: deviceCard.modelData.ink
                                }
                                Rectangle {
                                    width: parent.width
                                    height: Math.max(Glass.hairline, Glass.inset / 2)
                                    radius: Glass.capsule(width, height) // design-exempt: a level meter, not a surface
                                    color: pill.theme.outlineColor
                                    Rectangle {
                                        height: parent.height
                                        radius: parent.radius // design-exempt: the filled part of the meter
                                        width: parent.width * Math.max(0, deviceCard.modelData.level)
                                        color: deviceCard.modelData.ink
                                    }
                                }
                            }
                            MouseArea {
                                id: deviceHit
                                anchors.fill: parent
                                enabled: deviceCard.actionable
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: deviceCard.activate()
                            }
                        }
                    }
                    Rectangle { width: parent.width; height: Glass.hairline; color: pill.theme.outlineColor }
                    Text {
                        visible: pill.mobileDevice || !!pill.tetherType
                        width: parent.width - 2 * Glass.gap
                        x: Glass.gap
                        textFormat: Text.PlainText
                        wrapMode: Text.Wrap
                        color: pill.theme.subtle
                        font.family: pill.theme.fontFamily
                        font.pixelSize: pill.theme.smallFontSize
                        text: (pill.tetherType ? pill.tetherType + (pill.connectedTether ? qsTr(" tether connected. ") : qsTr(" interface detected. ")) : "")
                            + qsTr("Choose the USB mode on the connected device. Unlock it and allow file access for transfers.")
                    }
                    Row {
                        width: parent.width
                        SettingsAction { width: parent.width / 2; label: qsTr("Bluetooth"); onTriggered: pill.run("bluetooth") }
                        SettingsAction { width: parent.width / 2; label: qsTr("Power settings"); onTriggered: pill.run("power_settings") }
                    }
                    SettingsAction { visible: pill.fileDevice && !!pill.filesApp; label: qsTr("Browse files"); onTriggered: pill.runDeviceApp(pill.filesApp) }
                    SettingsAction { visible: pill.hasWireless && !!pill.sendApp; label: qsTr("Send files via Bluetooth…"); onTriggered: pill.runDeviceApp(pill.sendApp) }
                    SettingsAction { visible: pill.mobileDevice && !!pill.sharingApp; label: qsTr("Sharing settings"); onTriggered: pill.runDeviceApp(pill.sharingApp) }
                    SettingsAction { visible: pill.mobileDevice || !!pill.tetherType; label: qsTr("Network and tethering"); onTriggered: pill.run("network") }
                }
            }
        }
    }

    // System monitor details (SysmonDetails.qml), grown out of the monitor items.
    MeltPopup {
        id: sysmonPanel
        anchor.window: pill
        theme: pill.theme
        trigger: sysmonItems.visible ? sysmonItems : fpsGlyph
        open: pill.popup === "sysmon" || (pill.popup === "" && pill.sysmonHoverOpen && !pill.batteryHoverOpen && (sysmonItems.visible || pill.meterDetails))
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
        trigger: (pill.mobile && timeGlyph.visible) || !dateGlyph.visible ? timeGlyph : dateGlyph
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
            { key: "bluetooth", icon: "\u{f00af}", label: "Bluetooth" },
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
