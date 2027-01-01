// AI-hint: MiOS dock scope: the app dock (always shown; auto-hidden under a fullscreen window, revealed
// over it on the overlay layer from the bottom edge when [theme.shell].dock_fullscreen_reveal; optional
// auto-hide via DockHotZone when [theme.shell].dock_autohide = true), and the expanded dock (DockExpanded.qml): the
// dock surface growing UPWARD out of its bar at the bar's own width to [desktop.dock] expand_* (never the whole
// display), with targets, window previews, apps and the nested on-screen keyboard toggle. Tiles come only from real desktop
// entries, running toplevels, and minimized windows on special:minimized (DockLamp.qml). Every size/behaviour knob is SSOT [theme.shell] via Theme.qml.
// On a mobile output ([desktop.mobile], Mobile.qml) the dock never auto-hides: it always reserves its
// row, so the full-size window ends above it and the dock never overlaps it. Mobile.uiScale(screen.name)
// scales the dock/drawer surface (window, margins, exclusive zone, contents) where the compositor left
// the output below the [desktop.scaling] policy scale.
// The dock's material and corner are the window controls' glass (Glass.qml, [desktop.hyprland.hyprbars]).
// Magic lamp contract (/home/mios/mios-desktop-work-1/lamp-contract.md, DockLamp.qml): publishes per-output
// icon rects and minimized window rects in global layout coordinates to $XDG_RUNTIME_DIR/mios-dock-icons.json,
// records pending dock launches to $XDG_RUNTIME_DIR/mios-lamp-launch.json before spawning, and routes dock
// minimize/restore clicks through the feature-detected hl.plugin.mios_lamp dispatchers.
// AI-related: usr/share/mios/mios.toml [theme.shell] [desktop.mobile] [desktop.hyprland.lamp], usr/share/mios/quickshell/Theme.qml,
// usr/share/mios/quickshell/Mobile.qml, usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/DockLamp.qml,
// usr/share/mios/quickshell/DockHotZone.qml, usr/share/mios/quickshell/DockExpanded.qml, usr/share/mios/quickshell/DockConfig.qml,
// usr/share/mios/mios.toml [desktop.dock], tools/native/mios-gen/src/dock.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/lamp.rs, src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs
// Touchscreen: a swipe up from the bottom edge (registry gesture touch:edge:bottom:up) is sensed by DockHotZone and
// handed to the compositor's input policy; the sensor exists only while a registry row binds that gesture.
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland

QS.Scope {
    id: root
    required property var screen
    required property QtObject shellState
    property real viewportHeight: 0
    property real viewportWidth: 0 // optional native nested output width
    property QtObject theme: Theme {}
    property QtObject reveal: null
    // The keyboard over a focused text field lives in the dock ([desktop.dock.osk]; Config.qml decides when): it slides
    // out of the bar, sits in the dock's glass, and the dock's reserved zone grows so tiled windows make room.
    property QtObject oskBridge: null
    property bool fieldKeyboard: false
    signal fieldKeyboardClosed()
    readonly property bool keyboardShown: dock.keyboardOpen
    readonly property bool independentKeyboardShown: dock.keyboardOpen && root.mobile && root.oskWanted
    readonly property var dockWindow: dock
    // The phone preview opens from the dock's next free slot (no phone tile is drawn).
    readonly property var phoneRect: dock.lampGeometry.phone_rect || dock.lampGeometry.minimized_slot || [root.monX, root.monY, 48, 48]

    property bool showDrawer: shellState.drawerOpen && (!shellState.drawerScreen || shellState.drawerScreen === screen.name)
    property bool paneDrawer: theme.drawerFullPane   // drawer target size: full pane vs fraction
    // Fullscreen on this output's visible workspaces (EdgeReveal.qml); the foreign-toplevel flag is the
    // fallback when the shell runs without it.
    property bool fullscreen: {
        if (reveal) return reveal.fullscreen
        const m = root.screen ? Hyprland.monitorFor(root.screen) : null
        if (!m) return false
        const ws = m.activeWorkspace ? m.activeWorkspace.id : null
        return Hyprland.toplevels.values.some(tl => {
            const o = tl.lastIpcObject
            return !!o && !!o.workspace && o.fullscreen >= 2 && o.monitor === m.id && !o.hidden && o.workspace.id === ws
        })
    }
    // Under a fullscreen window the dock auto-hides: the bottom-edge hot zone reveals it on the overlay
    // layer above the window, reserving nothing ([theme.shell] dock_fullscreen_reveal).
    readonly property bool fullscreenReveal: fullscreen && theme.dockFullscreenReveal
    // Mobile output: auto-hide is off so the dock keeps its reserved row below the window.
    readonly property bool mobile: !!screen && Mobile.isMobile(screen.name)
    readonly property bool autohide: theme.dockAutohide && !mobile
    // Touchscreen swipe up from the bottom edge. The binding registry decides whether it exists: the sensor
    // (DockHotZone) is armed only while a keymap line (Theme.keymap, `mios-gen keymap-overlay`) states this gesture
    // in its `touch` column, so `touch = "none"` on every row leaves no touch strip. Under a fullscreen window
    // it follows the dock's own reveal ([theme.shell] dock_fullscreen_reveal).
    readonly property string touchEdgeGesture: "touch:edge:bottom:up"
    readonly property bool touchEdgeBound: (theme.keymap || []).some(e => {
        const v = !e ? undefined : (e.touch !== undefined ? e.touch : (e.devices ? e.devices.touch : undefined))
        return typeof v === "string" && v.split(" / ").some(t => t.trim() === touchEdgeGesture)
    })
    property var applications: DockLamp.catalogApplications(QS.DesktopEntries.applications.values, theme.dockPinned)
    readonly property var hyprMonitor: screen ? Hyprland.monitorFor(screen) : null
    readonly property real monX: (hyprMonitor && typeof hyprMonitor.x === "number") ? hyprMonitor.x : (screen ? screen.x : 0)
    readonly property real monY: (hyprMonitor && typeof hyprMonitor.y === "number") ? hyprMonitor.y : (screen ? screen.y : 0)

    // Auto-hide: either hover surface holds the dock open; the hide delay covers the gap between them.
    property bool hotHovered: false
    property bool dockHovered: false
    property bool tilePreviewHold: false
    property bool held: false
    property bool revealed: !(autohide || fullscreenReveal) || held || showDrawer || dockPopups.previewOpen || dockPopups.menuOpen
    function updateHold() {
        if (hotHovered || dockHovered || dockPopups.previewHovered || dockPopups.menuOpen) { hideTimer.stop(); held = true }
        else if (held) hideTimer.restart()
    }
    onHotHoveredChanged: updateHold()
    onDockHoveredChanged: updateHold()
    Timer {
        id: hideTimer
        interval: root.theme.dockHideDelay
        onTriggered: root.held = root.hotHovered || root.dockHovered || dockPopups.previewHovered || dockPopups.menuOpen
    }

    // A window belongs to an entry by desktop id, or when a wrapper entry (mios-zen launching a
    // Flatpak) names the window's app id as its StartupWMClass or icon.
    function owns(entry, t) {
        if (!entry || entry.meshService || !t) return false
        const appId = t.appId || ""
        if (!appId) return false
        const app = QS.DesktopEntries.heuristicLookup(appId)
        return (app && app.id === entry.id) || entry.id === appId || entry.id === (appId + ".desktop")
            || entry.startupClass === appId || entry.icon === appId || entry.appId === appId
            || root.ownsClass(entry, appId)
    }
    function ownsClass(entry, cls) {
        if (entry && entry.meshService) return false
        if (!entry || !cls) return false
        const s = String(cls).trim()
        if (!s) return false
        const app = QS.DesktopEntries.heuristicLookup(s)
        if (app && app.id === entry.id) return true
        const classes = DockLamp.classesForEntry(entry, [])
        const lo = s.toLowerCase()
        return classes.some(c => String(c).toLowerCase() === lo)
    }
    // Match a foreign toplevel to its Hyprland client address (0x...) when available.
    function addressForToplevel(t) {
        if (!t) return ""
        const tls = Hyprland.toplevels ? Hyprland.toplevels.values : []
        for (let i = 0; i < tls.length; i++) {
            const h = tls[i]
            if (h && h.wayland === t) return DockLamp.addressOf(h)
        }
        for (let i = 0; i < tls.length; i++) {
            const h = tls[i]
            const o = h ? h.lastIpcObject : null
            if (o && o.class === t.appId && (!t.title || o.title === t.title)) return DockLamp.addressOf(h)
            if (h && h.wayland && h.wayland.appId === t.appId && (!t.title || h.title === t.title)) return DockLamp.addressOf(h)
        }
        return ""
    }
    function isToplevelMinimized(t) {
        const addr = addressForToplevel(t)
        if (addr) return DockLamp.isSpecialAddress(addr)
        if (!t || !t.appId) return false
        return DockLamp.minimizedWindows.some(m => (m.appId === t.appId || m.initialClass === t.appId)
            && (!t.title || !m.title || m.title === t.title))
    }
    function runningWindow(entry) {
        return ToplevelManager.toplevels.values.find(t => root.owns(entry, t) && !root.isToplevelMinimized(t))
    }
    function minimizedWindowFor(entry) {
        return dock.allMinimizedTiles.find(m => root.ownsClass(entry, m.appId) || root.ownsClass(entry, m.initialClass))
    }
    function waylandToplevelForAddress(addr) {
        const a = DockLamp.normAddress(addr)
        if (!a) return null
        const tls = Hyprland.toplevels ? Hyprland.toplevels.values : []
        for (let i = 0; i < tls.length; i++) {
            const h = tls[i]
            if (h && DockLamp.addressOf(h) === a && h.wayland) return h.wayland
        }
        return null
    }
    function windowsForEntry(entry) {
        if (!entry) return []
        const list = []
        const seenAddr = {}
        const wls = ToplevelManager.toplevels ? ToplevelManager.toplevels.values : []
        for (let i = 0; i < wls.length; i++) {
            const t = wls[i]
            if (!t || !root.owns(entry, t)) continue
            const addr = root.addressForToplevel(t)
            const min = root.isToplevelMinimized(t)
            if (addr) seenAddr[addr] = true
            list.push({
                address: addr,
                title: t.title || entry.name || t.appId || "Window",
                appId: t.appId || entry.id || "",
                minimized: min,
                activated: !!t.activated && !min,
                toplevel: t
            })
        }
        const mins = dock.allMinimizedTiles || []
        for (let j = 0; j < mins.length; j++) {
            const m = mins[j]
            if (!m || !m.address || seenAddr[m.address]) continue
            if (root.ownsClass(entry, m.appId) || root.ownsClass(entry, m.initialClass)) {
                seenAddr[m.address] = true
                list.push({
                    address: m.address,
                    title: m.title || entry.name || m.appId || m.address,
                    appId: m.appId || m.initialClass || "",
                    minimized: true,
                    activated: false,
                    toplevel: root.waylandToplevelForAddress(m.address)
                })
            }
        }
        return list
    }
    function windowsForMinTile(m) {
        if (!m || !m.address) return []
        return [{
            address: m.address,
            title: m.title || m.appId || m.address,
            appId: m.appId || m.initialClass || "",
            minimized: true,
            activated: false,
            toplevel: root.waylandToplevelForAddress(m.address)
        }]
    }
    property var starredApplications: DockLamp.starredApplicationsFor(root.applications)
    function launch(entry, iconRect) {
        if (!entry || entry.runtimeOnly) return
        if (entry.meshService) {
            if (DockLamp.openService(entry)) shellState.drawerOpen = false
            return
        }
        const outName = screen ? screen.name : ""
        const isBad = !Array.isArray(iconRect) || iconRect.length !== 4 || (iconRect[0] === 0 && iconRect[1] === 0 && iconRect[2] <= 48 && iconRect[3] <= 48)
        const rect = isBad ? dock.rectForEntry(entry) : iconRect
        // AppLaunch records once, after preflight and immediately before spawning.
        AppLaunch.launch(entry, outName, rect)
        shellState.drawerOpen = false
    }

    // ---- the on-screen keyboard nested in the expanded dock ([desktop.dock.osk]) ------------------------------------
    // A toggle in the expanded dock; the choice is remembered per device (output name) in the user state file
    // ($XDG_STATE_HOME/mios/dock-state.json -- user tier, never the vendor SSOT). Default per output: the SSOT `show`
    // policy (expanded, and touch/mobile outputs).
    readonly property string outputName: screen ? screen.name : ""
    property var dockState: ({})
    readonly property bool oskWanted: {
        const per = (dockState.osk || {})[outputName]
        if (typeof per === "boolean") return per
        return DockConfig.oskOnExpand || (DockConfig.oskOnTouch && root.mobile)
    }
    function setOskWanted(on) {
        const next = JSON.parse(JSON.stringify(dockState || {}))
        next.osk = next.osk || {}
        next.osk[outputName] = !!on
        dockState = next
        stateFile.setText(JSON.stringify(next, null, 1) + "\n")
    }
    // The text-field keyboard closes through Config (it holds the dismissal); the dock's own toggle is per output.
    function closeOrToggleKeyboard() {
        if (root.fieldKeyboard) root.fieldKeyboardClosed()
        else root.setOskWanted(!root.oskWanted)
    }
    // Controller presses mios-inputd routed to the keyboard (OskBridge.control): only the dock whose keyboard is open
    // takes them. Held directions and Backspace repeat with [desktop.dock.osk].nav_repeat_ms; a release or closing
    // stops them. Nothing here sends arrow keys to the window behind the keyboard.
    property string oskHeld: ""
    function oskStep(name) {
        if (name === "backspace") mobileKeys.backspace()
        else mobileKeys.navigate(name)
    }
    Timer {
        id: oskRepeater
        repeat: true
        onTriggered: {
            if (!dock.keyboardOpen || !root.oskHeld) { stop(); root.oskHeld = ""; return }
            root.oskStep(root.oskHeld)
            interval = DockConfig.oskRepeat[1]
        }
    }
    onKeyboardShownChanged: {
        if (!keyboardShown) { oskRepeater.stop(); oskHeld = "" }
        if (keyboardShown && root.fieldKeyboard) oskLiftLater.restart()
        else if (!keyboardShown && root.oskLifts.length) root.oskQuery("restore")
    }
    // ---- a floating window under the open keyboard -------------------------------------------------------------------
    // Tiled windows reflow with the dock's zone; a floating one does not (PS5 canary 2026-12-21: the bottom of a floating
    // password box sat behind the keyboard). When the text-field keyboard opens, or another field takes it, the focused
    // floating window on this output is lifted so its bottom clears the keyboard (and shortened only if it cannot fit
    // under the top bar). When the keyboard closes, each lifted window goes back, unless it was moved or resized since.
    property var oskLifts: []          // [{address, from: [x, y, w, h], to: [x, y, w, h]}]
    Timer { id: oskLiftLater; interval: 200; onTriggered: if (dock.keyboardOpen && root.fieldKeyboard) root.oskQuery("lift") }
    Connections {
        target: root.oskBridge
        function onFieldActiveChanged() { if (root.oskBridge.fieldActive && dock.keyboardOpen && root.fieldKeyboard) oskLiftLater.restart() }
    }
    Process {
        id: oskWindows
        property string purpose: ""
        stdout: StdioCollector { onStreamFinished: root.oskOnWindows(text, oskWindows.purpose) }
    }
    function oskQuery(purpose) {
        if (oskWindows.running || root.viewportHeight > 0) return
        oskWindows.purpose = purpose
        // The lift reads the monitors too: HyprlandMonitor.lastIpcObject carried no `reserved` on the PS5, so the window
        // went up behind the top bar (y 0 instead of 44).
        oskWindows.command = purpose === "lift"
            ? ["sh", "-c", "printf '{\"window\":'; hyprctl -j activewindow; printf ',\"monitors\":'; hyprctl -j monitors; printf '}'"]
            : ["hyprctl", "-j", "clients"]
        oskWindows.running = true
    }
    function oskPlace(address, r) {
        const w = "window = \"address:" + address + "\""
        Hyprland.dispatch("hl.dsp.window.resize({x = " + r[2] + ", y = " + r[3] + ", exact = true, " + w + "})")
        Hyprland.dispatch("hl.dsp.window.move({x = " + r[0] + ", y = " + r[1] + ", " + w + "})")
    }
    function oskOnWindows(text, purpose) {
        let data = null
        try { data = JSON.parse(text) } catch (e) { return }
        if (purpose === "lift") {
            const w = data && data.window
            const mon = root.hyprMonitor
            if (!w || !w.address || !w.floating || w.fullscreen || !mon || w.monitor !== mon.id) return
            if (!Array.isArray(w.at) || !Array.isArray(w.size)) return
            const m = (Array.isArray(data.monitors) ? data.monitors : []).find(x => x.id === mon.id)
            if (!m || !Array.isArray(m.reserved)) return   // never guess the top bar's rows
            const top = root.monY + (m.reserved[1] || 0)
            const bottom = root.monY + root.screen.height - dock.reserveExpectedNow()
            if (w.at[1] + w.size[1] <= bottom || bottom <= top) return
            const h = Math.min(w.size[1], bottom - top)
            const to = [w.at[0], Math.max(top, bottom - h), w.size[0], h]
            root.oskLifts = root.oskLifts.filter(l => l.address !== w.address)
                .concat([{ address: w.address, from: [w.at[0], w.at[1], w.size[0], w.size[1]], to: to }])
            root.oskPlace(w.address, to)
        } else if (purpose === "restore") {
            const clients = Array.isArray(data) ? data : []
            for (const l of root.oskLifts) {
                const c = clients.find(x => x.address === l.address)
                if (!c || !c.floating || !Array.isArray(c.at) || !Array.isArray(c.size)) continue
                const near = (a, b) => Math.abs(a - b) <= 2
                if (near(c.at[0], l.to[0]) && near(c.at[1], l.to[1]) && near(c.size[0], l.to[2]) && near(c.size[1], l.to[3]))
                    root.oskPlace(l.address, l.from)
            }
            root.oskLifts = []
        }
    }
    Connections {
        target: root.oskBridge
        function onControl(name, pressed) {
            if (!dock.keyboardOpen) return
            if (!pressed) {
                if (name === root.oskHeld) { oskRepeater.stop(); root.oskHeld = "" }
                return
            }
            if (["up", "down", "left", "right", "backspace"].indexOf(name) >= 0) {
                root.oskStep(name)
                root.oskHeld = name
                oskRepeater.interval = DockConfig.oskRepeat[0]
                oskRepeater.restart()
            } else if (name === "activate") mobileKeys.activateFocused()
            else if (name === "space") mobileKeys.character(" ", "space")
            else if (name === "close") root.closeOrToggleKeyboard()
        }
    }
    FileView {
        id: stateFile
        path: (QS.Quickshell.env("XDG_STATE_HOME") || (QS.Quickshell.env("HOME") + "/.local/state")) + "/mios/dock-state.json"
        atomicWrites: true
        printErrors: false
        preload: true
        onLoaded: { try { root.dockState = JSON.parse(text()) || ({}) } catch (e) { root.dockState = ({}) } }
    }
    // The dock's keyboard is the MiOS glass keyboard (VirtualKeyboard, KeyboardLayout.qml): one keyboard for the dock
    // toggle, mobile outputs and a focused text field, with the same layout and glass as the Portal Android app's.
    function openAppMenu(entry, item, drawerRect) {
        const fromDrawer = Array.isArray(drawerRect) && drawerRect.length === 4
            && drawerRect.every(v => Number.isFinite(v)) && drawerRect[2] > 0 && drawerRect[3] > 0
        const pt = item.mapToItem(null, item.width / 2, 0)
        const winLeft = Math.round((dock.screen.width - dock.width) / 2)
        const winTop = Math.round(dock.screen.height - dock.margins.bottom - dock.height)
        dockPopups.openContextMenu({ entry: entry, appId: entry.id, title: entry.name, icon: entry.icon,
                                     windows: root.windowsForEntry(entry), rect: fromDrawer ? drawerRect : dock.rectForEntry(entry),
                                     sourceKind: fromDrawer ? "drawer" : "icon",
                                     screenX: winLeft + pt.x, screenY: winTop + pt.y })
    }

    DockHotZone {
        screen: root.screen
        theme: root.theme
        active: (root.autohide && !root.fullscreen) || root.fullscreenReveal
        overlay: root.fullscreenReveal
        onHoveredChanged: root.hotHovered = hovered
        // The strip is the gap under the dock, so it never covers the dock itself.
        touchEdge: root.touchEdgeBound && (!root.fullscreen || root.fullscreenReveal)
        touchHeight: dock.margins.bottom
        // The shell only senses the swipe. The compositor's input policy owns what it runs and where: the row
        // of this gesture, its contexts and passthrough (generated hyprland.lua, MIOS_INPUT_POLICY.gesture).
        onEdgeSwipe: QS.Quickshell.execDetached(["/usr/bin/hyprctl", "eval",
            "local p = rawget(_G, 'MIOS_INPUT_POLICY') if p and p.gesture then p.gesture('" + root.touchEdgeGesture + "') end"])
    }

    QS.PanelWindow {
        id: dock
        screen: root.screen
        property QtObject theme: root.theme
        property bool expanded: root.showDrawer
        // Extra shell scale for this output (Mobile.uiScale: policy scale / scale the compositor applied).
        // Sizes below are shell units; the window is `ui` times larger in compositor px and the
        // contents are scaled to match (`content`), so the dock keeps the policy size on an output the
        // compositor left unscaled.
        readonly property real ui: screen ? Mobile.uiScale(screen.name) : 1
        readonly property real screenW: (root.viewportWidth > 0 ? root.viewportWidth : screen.width) / ui
        readonly property real screenH: (root.viewportHeight > 0 ? root.viewportHeight : screen.height) / ui
        // Android replaces the output on each fullscreen change. Its workspace and
        // toplevel records can lag the output. The dock owns the keyboard irrespective
        // of client focus, and on multi-output seats only the active output gets keys.
        // The text-field keyboard also comes out over a fullscreen window (Kabu, PS5 trial 2026-12-21): the dock shows on
        // its overlay layer, reserves nothing there (the fullscreen window keeps its size) and hides again on close.
        // The mobile toggle keyboard still yields to fullscreen.
        readonly property bool keyboardSeat: ((root.mobile && !root.fullscreen) || root.fieldKeyboard) && DockConfig.oskEnabled
                && (QS.Quickshell.screens.length === 1
                    || (Hyprland.focusedMonitor && Hyprland.focusedMonitor.name === root.outputName))
        readonly property bool keyboardOpen: keyboardSeat && ((root.mobile && root.oskWanted) || root.fieldKeyboard)
        readonly property int keyboardHeight: keyboardOpen
                ? Math.max(0, Math.min(DockConfig.oskHeight + theme.dockHeight,
                    Math.floor((screenH - theme.topHeight - theme.dockHeight - 4 * Glass.gap) * (screenW > screenH ? 0.6 : 0.5)))) : 0
        readonly property real compactHeight: theme.dockHeight + keyboardHeight
        // The keyboard and drawer own only their visual progress. Keep the zone at the target height so windows
        // reflow once, not at animation cadence. Qt Behavior retargets from the current drawn value.
        property real keyboardReveal: keyboardHeight
        Behavior on keyboardReveal {
            NumberAnimation {
                duration: DockConfig.motionDuration(dock.keyboardHeight > 0 ? DockConfig.expandMs : DockConfig.collapseMs)
                easing.type: Easing.BezierSpline
                easing.bezierCurve: dock.keyboardHeight > 0 ? DockConfig.expandSpline : DockConfig.collapseSpline
            }
        }
        property int keyboardHeldHeight: 0
        onKeyboardHeightChanged: if (keyboardHeight > 0) keyboardHeldHeight = keyboardHeight
        readonly property bool reserveNone: (root.autohide && !keyboardOpen) || !visible || root.fullscreen
        readonly property var rowPlan: {
            const ids = DockLamp.displayedPins(theme.dockPinned).map(id => DockLamp.canonAppId(id).toLowerCase())
            const ranks = {}
            const pinned = dockApps.map((entry, index) => {
                const rank = entry.runtimeOnly ? -1 : ids.indexOf(DockLamp.canonAppId(entry).toLowerCase())
                ranks["app" + index] = rank
                return rank >= 0
            })
            return DockLamp.arrangeTiles(DockLamp.activeLayout.dock, pinned, minimizedTiles.length,
                keyboardSeat, provision.visible ? provision.implicitWidth : 0, theme.dockHeight - Glass.gap,
                Glass.gap, screenW - 4 * Glass.gap, ranks)
        }
        // Reorder only the painted row. A single clock interpolates the same delegates between
        // two permutations. A second drag takes its starting points from the visible positions.
        property var drawnRow: null
        property var rowStarts: ({})
        property real rowProgress: 1
        property bool longSlide: false
        property var passingTiles: ({})
        readonly property bool reordering: rowProgress < 1
        function tileX(key) {
            const target = (drawnRow || rowPlan).x[key] || 0
            if (rowProgress >= 1 || rowStarts[key] === undefined) return target
            return rowStarts[key] + (target - rowStarts[key]) * rowProgress
        }
        // Duck under the row before the first crossing. The same position clock
        // governs depth, scale and baseline, including a reversal in mid-slide.
        property var rowDepths: ({})
        property real entryFraction: 0.5
        function blendDepth(t) {
            const v = Math.max(0, Math.min(1, t))
            return v * v * (3 - 2 * v)
        }
        function tileDepth(key) {
            if (!reordering) return 0
            const start = rowDepths[key] || 0
            if (!passingTiles[key]) return start * (1 - blendDepth(rowProgress / entryFraction))
            const into = start + (1 - start) * blendDepth(rowProgress / entryFraction)
            return into * blendDepth((1 - rowProgress) / entryFraction)
        }
        function tileScale(depth) {
            return 1 - depth * Math.min(0.5, 2 * Glass.inset / Math.max(1, theme.appIcon))
        }
        // A one-slot swap moves both icons equally far. Follow the selected
        // pin or section explicitly, independent of direction and model order.
        function crossingTiles(next, starts, fallback) {
            const move = DockLamp.activeLayout.move
            const below = {}
            function mark(key) {
                if (starts[key] !== undefined && Math.abs(starts[key] - next.x[key]) > 0)
                    below[key] = true
            }
            if (move && move.pin) {
                const pin = DockLamp.canonAppId(move.pin).toLowerCase()
                for (const key of next.parts.pins) {
                    const entry = dockApps[Number(key.slice(3))]
                    if (DockLamp.canonAppId(entry).toLowerCase() === pin) mark(key)
                }
            } else if (move && move.sections) {
                for (const section of move.sections) for (const key of next.parts[section] || []) mark(key)
            }
            if (fallback && !Object.keys(below).length) mark(fallback)
            return below
        }
        function slideToPlan() {
            const next = rowPlan, old = drawnRow
            if (old && old.row === next.row && old.width === next.width && old.widget === next.widget
                    && old.order.length === next.order.length && next.order.every(k => old.x[k] === next.x[k])) return
            const compatible = old && old.row === next.row && old.width === next.width && old.widget === next.widget
                && old.order.length === next.order.length && next.order.every(k => old.x[k] !== undefined)
            const span = DockConfig.motionDuration(DockConfig.expandMs)
            const starts = {}, depths = {}
            let leader = "", farthest = 0
            if (compatible && visible && span > 0 && !expanded && !keyboardOpen) {
                for (const key of next.order) {
                    const start = tileX(key), distance = Math.abs(start - next.x[key])
                    starts[key] = start
                    depths[key] = tileDepth(key)
                    if (distance > farthest) { leader = key; farthest = distance }
                }
            }
            rowMotion.stop()
            rowStarts = starts
            rowDepths = depths
            entryFraction = Math.min(0.5, (next.width + next.gap) / Math.max(1, farthest))
            passingTiles = crossingTiles(next, starts, leader)
            drawnRow = next
            if (farthest < Glass.hairline) { rowProgress = 1; return }
            // A long crossing needs room to accelerate. A single step retains the normal dock response.
            longSlide = farthest > next.width + next.gap
            rowProgress = 0
            rowMotion.duration = Math.max(1, Math.round(span * Math.min(1, Math.sqrt(farthest / (next.width + next.gap)))))
            rowMotion.start()
        }
        onRowPlanChanged: Qt.callLater(dock.slideToPlan)
        NumberAnimation {
            id: rowMotion
            target: dock
            property: "rowProgress"
            from: 0; to: 1
            easing.type: dock.longSlide ? Easing.InOutSine : Easing.BezierSpline
            easing.bezierCurve: DockConfig.expandSpline
        }
        readonly property real tileWidth: rowPlan.width
        property int hoveredAppIndex: -1
        property int hoveredMinIndex: -1
        // Hover grows the ICON only ([desktop.dock].hover_scale). The tile, its hit area and the rect published to
        // DockLamp stay put: scaling the whole tile moved every icon rect on each hover, which re-published the lamp
        // geometry and moved the preview's origin under the pointer.
        readonly property real hoverMagScale: DockConfig.hoverScale

        readonly property var allMinimizedTiles: {
            const outName = root.screen ? root.screen.name : ""
            const monId = root.hyprMonitor ? root.hyprMonitor.id : -1
            const primary = !Hyprland.focusedMonitor || (root.screen && Hyprland.focusedMonitor.name === root.screen.name)
            return DockLamp.minimizedForOutput(outName, monId, primary)
        }
        property var dockApps: {
            let result = [], ids = new Set()
            function add(e) {
                if (e && !e.noDisplay && !ids.has(e.id)) { ids.add(e.id); result.push(e) }
            }
            const pinnedList = DockLamp.effectivePinned(theme.dockPinned)
            pinnedList.forEach(id => add(root.applications.find(e => DockLamp.canonAppId(e).toLowerCase() === String(id).toLowerCase()) || QS.DesktopEntries.heuristicLookup(id)))
            ToplevelManager.toplevels.values.forEach(t => {
                if (!result.some(e => root.owns(e, t))) {
                    const looked = QS.DesktopEntries.heuristicLookup(t.appId)
                    if (looked) add(looked)
                    // Only the existing foreign-toplevel model here: native
                    // Hyprland lastIpcObject is updated in a Qt property batch.
                    else if (t.appId && !root.isToplevelMinimized(t)) add({
                        id: t.appId + ".desktop",
                        appId: t.appId,
                        name: t.title || t.appId,
                        genericName: "",
                        keywords: [],
                        icon: "application-x-executable",
                        startupClass: t.appId,
                        noDisplay: false,
                        runtimeOnly: true
                    })
                }
            })
            dock.allMinimizedTiles.forEach(m => {
                const cls = m.appId || m.initialClass || ""
                if (cls && !result.some(e => root.ownsClass(e, m.appId) || root.ownsClass(e, m.initialClass))) {
                    const looked = QS.DesktopEntries.heuristicLookup(cls) || (m.initialClass ? QS.DesktopEntries.heuristicLookup(m.initialClass) : null)
                    if (looked) add(looked)
                }
            })
            return result
        }
        readonly property var minimizedTiles: {
            return dock.allMinimizedTiles.filter(m => !dock.dockApps.some(e => root.ownsClass(e, m.appId) || root.ownsClass(e, m.initialClass)))
        }

        property real drawerProgress: expanded ? 1 : 0
        // Glass parity (Glass.qml): the dock is the window-control tab's material -- [desktop.hyprland.hyprbars]
        // pill_palette at pill_alpha over the compositor's hyprglass layer glass -- morphing to the drawer's
        // [theme.shell] drawer_fill_opacity_pct as it opens.
        property real fillOpacity: Glass.fillAlpha + ((root.paneDrawer ? theme.drawerOpacity : Glass.fillAlpha) - Glass.fillAlpha) * drawerProgress
        Behavior on drawerProgress {
            NumberAnimation {
                duration: DockConfig.motionDuration(dock.expanded ? DockConfig.expandMs : DockConfig.collapseMs)
                easing.type: Easing.BezierSpline
                easing.bezierCurve: dock.expanded ? DockConfig.expandSpline : DockConfig.collapseSpline
            }
        }
        // "mios-dock-remote" where [desktop.mobile.remote_effects] applies (cheaper hyprglass preset, same look).
        WlrLayershell.namespace: Mobile.layerNamespace("mios-dock", root.screen ? root.screen.name : "")
        WlrLayershell.layer: WlrLayer.Overlay
        // While the Portal sign-in prompt shows, the prompt holds the keyboard: two exclusive overlay surfaces left the
        // password field without keys.
        WlrLayershell.keyboardFocus: expanded && !expandedPanel.loginWindow ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
        anchors.bottom: true
        margins.bottom: Math.round(Glass.gap * ui)
        visible: !reserveRebuild && ((root.revealed && (!root.fullscreen || root.fullscreenReveal)) || expanded || drawerProgress > 0
                                     || keyboardReveal > 0)
        // The layer geometry has one semantic target for each axis; animated drawer/keyboard values only draw content.
        // In particular, keyboardReveal > 0 switched the bar to fullscreen on the first animation tick, then changed
        // the drawer's own width and height targets again on every tick. Keep the two transitions independent.
        readonly property real barWidth: keyboardOpen ? screenW - 2 * Glass.gap : Math.min(screenW - 2 * Glass.gap, tiles.implicitWidth + 2 * Glass.gap)
        readonly property real expandedWidth: Math.min(screenW - 2 * Glass.gap, Math.max(barWidth, DockConfig.expandMinWidth))
        readonly property real expandedReserved: theme.topHeight + 4 * Glass.gap
        readonly property real expandedHeight: DockConfig.expandedHeight(screenH, expandedReserved)
        // An open keyboard adds its height to the expanded dock, still never past the top bar, so the panel's rows (search,
        // targets, windows, the Apps / Services / Swarm / Terminals tabs) stay above the keyboard instead of under it.
        readonly property bool toggleKeyboardShown: root.oskWanted && !keyboardHeight
        readonly property real expandedTarget: Math.min(expandedHeight + keyboardHeight + (toggleKeyboardShown ? DockConfig.oskHeight : 0),
                                                        Math.max(expandedHeight, screenH - expandedReserved))
        readonly property real targetWidth: expanded ? expandedWidth : barWidth
        readonly property real targetHeight: expanded ? Math.max(compactHeight, expandedTarget) : compactHeight
        property real visualWidth: targetWidth
        property real visualHeight: targetHeight
        // Qt retargets from the current value on an interruption. No target reads either animated progress; the
        // compositor receives one width/height trajectory even while focus opens or dismisses the dock's keyboard.
        Behavior on visualWidth {
            id: widthMotion
            readonly property bool entering: widthMotion.targetValue > dock.visualWidth
            NumberAnimation {
                duration: DockConfig.motionDuration(widthMotion.entering ? DockConfig.expandMs : DockConfig.collapseMs)
                easing.type: Easing.BezierSpline
                easing.bezierCurve: widthMotion.entering ? DockConfig.expandSpline : DockConfig.collapseSpline
            }
        }
        Behavior on visualHeight {
            id: heightMotion
            readonly property bool entering: heightMotion.targetValue > dock.visualHeight
            NumberAnimation {
                duration: DockConfig.motionDuration(heightMotion.entering ? DockConfig.expandMs : DockConfig.collapseMs)
                easing.type: Easing.BezierSpline
                easing.bezierCurve: heightMotion.entering ? DockConfig.expandSpline : DockConfig.collapseSpline
            }
        }
        // Hold the largest requested extent through a reversal. Never configure a
        // Wayland buffer for each interpolated size. Release after both axes settle.
        property real heldWidth: 0
        property real heldHeight: 0
        readonly property bool atTarget: visualWidth === targetWidth && visualHeight === targetHeight
        function holdExtent() {
            heldWidth = Math.max(heldWidth, visualWidth, targetWidth)
            heldHeight = Math.max(heldHeight, visualHeight, targetHeight)
            Qt.callLater(settleExtent)
        }
        function settleExtent() {
            if (!atTarget) return
            heldWidth = targetWidth
            heldHeight = targetHeight
        }
        onTargetWidthChanged: holdExtent()
        onTargetHeightChanged: holdExtent()
        onAtTargetChanged: if (atTarget) Qt.callLater(settleExtent)
        implicitWidth: Math.round(ui * Math.max(heldWidth, targetWidth))
        implicitHeight: Math.round(ui * Math.max(heldHeight, targetHeight))
        mask: QS.Region { item: visualRect }
        // Windows sit above the dock; the drawer morph overlays them (the drawer never grows the zone). The keyboard
        // does: while it is open the zone covers it, auto-hide included, so tiled windows shrink above it.
        // Auto-hide otherwise reserves nothing here: DockHotZone holds one edge margin so windows stop where the top gap does.
        // EdgeReveal's reserved-rows guard re-asserts the zone (reserveNudge, reserveRebuild) when the compositor lost it.
        exclusiveZone: zoneFor(reserveNone, compactHeight, Glass.gap, ui) + (reserveNudge > 0 && !reserveNone ? reserveNudge : 0)
        function zoneFor(none, h, margin, scale) { return none ? 0 : Math.round((h + margin) * scale) }
        property int reserveNudge: 0
        property bool reserveRebuild: false
        // What the compositor then reserves on the bottom edge (the zone plus margins.bottom), from the current inputs.
        function reserveExpectedNow() {
            const z = zoneFor(reserveNone, compactHeight, Glass.gap, ui)
            return z > 0 ? z + Math.round(Glass.gap * ui) : 0
        }
        function reserveDiag() {
            return { visual: [visualRect.width, visualRect.height], target: [Math.round(ui * targetWidth), Math.round(ui * targetHeight)],
                     row: { width: rowPlan.row, drawer: rowPlan.x.drawer, count: rowPlan.order.length,
                         moving: reordering, drawn: drawerSlot.x,
                         underneath: drawerSlot.z < 0, depth: drawerSlot.depth,
                         gentle: longSlide && rowMotion.easing.type === Easing.InOutSine,
                         preview: !!DockLamp.layoutOwner, positions: rowPlan.order.map(k => rowPlan.x[k]) },
                     surface: [dock.width, dock.height], settled: atTarget, zone: exclusiveZone, mode: exclusionMode, layer: WlrLayershell.layer, visible: visible, nudge: reserveNudge,
                     fullscreen: root.fullscreen, autohide: root.autohide, ui: ui, height: compactHeight, margin: Glass.gap }
        }
        function nudgeReserve() { reserveNudge = 1; reserveNudgeBack.restart() }
        function recreateReserve() { reserveRebuild = true; Qt.callLater(() => { dock.reserveRebuild = false }) }
        Timer { id: reserveNudgeBack; interval: 250; onTriggered: dock.reserveNudge = 0 }
        color: "transparent"
        onVisibleChanged: {
            if (!visible) { root.dockHovered = false; dock.hoveredAppIndex = -1; dock.hoveredMinIndex = -1 }
            dock.publishLampGeometry()
        }

        // ---- Magic-lamp geometry publication (contract (a): global layout coordinates) ------------------------------
        function buildTileDescriptors() {
            // Reorder the descriptors with the very same map that positions their live delegates.
            const descriptors = { drawer:{kind:"drawer",scale:1}, keyboard:{kind:"keyboard",scale:1},
                                  provision:{kind:"provision",scale:1} }
            const apps = dock.dockApps || []
            for (let i = 0; i < apps.length; i++) {
                const e = apps[i]
                if (!e) continue
                const rawId = String(e.id || e.appId || "")
                const appId = DockLamp.stripDesktop(rawId)
                const desktopId = rawId.endsWith(".desktop") ? rawId : rawId + ".desktop"
                const extra = []
                ToplevelManager.toplevels.values.forEach(t => {
                    if (root.owns(e, t) && t.appId) extra.push(t.appId)
                })
                dock.allMinimizedTiles.forEach(m => {
                    if (root.ownsClass(e, m.appId) || root.ownsClass(e, m.initialClass)) {
                        if (m.appId) extra.push(m.appId)
                        if (m.initialClass) extra.push(m.initialClass)
                    }
                })
                descriptors["app" + i] = {
                    kind: "icon",
                    app_id: appId,
                    desktop_id: desktopId,
                    classes: DockLamp.classesForEntry(e, extra),
                    scale: 1
                }
            }
            const mins = dock.minimizedTiles || []
            for (let j = 0; j < mins.length; j++) {
                const m = mins[j]
                if (!m || !m.address) continue
                descriptors["min" + j] = {kind:"minimized", address:m.address, scale:1}
            }
            return dock.rowPlan.order.map(key => descriptors[key])
        }

        property var lampGeometry: DockLamp.computeOutputGeometry({
            monX: root.monX,
            monY: root.monY,
            screenLogicalW: root.screen ? root.screen.width : 0,
            screenLogicalH: root.screen ? root.screen.height : 1080,
            ui: dock.ui,
            edgeMargin: Glass.gap,
            dockHeight: dock.theme.dockHeight,
            dockRevealPx: dock.theme.dockRevealPx,
            visible: dock.visible,
            edge: "bottom",
            rowPlan: dock.rowPlan,
            tiles: dock.buildTileDescriptors()
        })

        function publishLampGeometry() {
            if (!root.screen || !root.screen.name) return
            DockLamp.setOutput(root.screen.name, dock.lampGeometry)
        }

        function rectForEntry(entry) {
            const g = dock.lampGeometry
            const targetId = entry ? DockLamp.stripDesktop(entry.id || entry.appId || "") : ""
            const entryId = entry ? String(entry.id || "") : ""
            const outName = root.screen ? root.screen.name : ""

            // Tier 1: Local dock.lampGeometry icons
            if (g && Array.isArray(g.icons)) {
                for (const ic of g.icons) {
                    if (ic.app_id === targetId || (entryId && ic.desktop_id === entryId)) return ic.rect
                }
            }

            // Tier 2: Authoritative singleton DockLamp.outputs for this screen
            const pub = (DockLamp.outputs && outName) ? DockLamp.outputs[outName] : null
            if (pub && Array.isArray(pub.icons)) {
                for (const ic of pub.icons) {
                    if (ic.app_id === targetId || (entryId && ic.desktop_id === entryId)) return ic.rect
                }
            }

            // Tier 3: Dock container rect or minimized slot from local or singleton
            if (g && Array.isArray(g.dock_rect) && g.dock_rect.length === 4) return g.dock_rect
            if (pub && Array.isArray(pub.dock_rect) && pub.dock_rect.length === 4) return pub.dock_rect
            if (g && Array.isArray(g.minimized_slot) && g.minimized_slot.length === 4) return g.minimized_slot
            if (pub && Array.isArray(pub.minimized_slot) && pub.minimized_slot.length === 4) return pub.minimized_slot

            // Tier 4: Screen bottom-center fallback (NEVER top-left [0, 0, 48, 48])
            const sw = root.screen ? root.screen.width : 1920
            const sh = root.screen ? root.screen.height : 1080
            const dw = Math.min(sw, 512), dh = dock.theme ? dock.theme.dockHeight : 56
            return [root.monX + Math.round((sw - dw) / 2), root.monY + sh - dh - 8, dw, dh]
        }

        function rectForAddress(address) {
            const a = DockLamp.normAddress(address)
            const g = dock.lampGeometry
            if (g && Array.isArray(g.minimized)) {
                for (let i = 0; i < g.minimized.length; i++) {
                    const m = g.minimized[i]
                    if (m && m.address === a) return m.rect
                }
            }
            const outName = root.screen ? root.screen.name : ""
            const pub = (DockLamp.outputs && outName) ? DockLamp.outputs[outName] : null
            if (pub && Array.isArray(pub.minimized)) {
                for (let i = 0; i < pub.minimized.length; i++) {
                    const m = pub.minimized[i]
                    if (m && m.address === a) return m.rect
                }
            }
            if (g && Array.isArray(g.minimized_slot) && g.minimized_slot.length === 4) return g.minimized_slot
            if (pub && Array.isArray(pub.minimized_slot) && pub.minimized_slot.length === 4) return pub.minimized_slot
            if (g && Array.isArray(g.dock_rect) && g.dock_rect.length === 4) return g.dock_rect
            if (pub && Array.isArray(pub.dock_rect) && pub.dock_rect.length === 4) return pub.dock_rect
            const sw = root.screen ? root.screen.width : 1920
            const sh = root.screen ? root.screen.height : 1080
            const dw = Math.min(sw, 512), dh = dock.theme ? dock.theme.dockHeight : 56
            return [root.monX + Math.round((sw - dw) / 2), root.monY + sh - dh - 8, dw, dh]
        }

        onLampGeometryChanged: publishLampGeometry()
        Component.onCompleted: { holdExtent(); publishLampGeometry(); if (root.reveal) root.reveal.bottomSurface = dock }
        Component.onDestruction: {
            if (root.reveal && root.reveal.bottomSurface === dock) root.reveal.bottomSurface = null
            if (root.screen && root.screen.name) DockLamp.removeOutput(root.screen.name)
        }

        // Clicking any other surface closes the drawer (the morph then runs in reverse). The grab arms
        // once the morph finishes: armed mid-resize it cleared at once and the drawer never opened.
        HyprlandFocusGrab {
            // The Portal sign-in prompt is its own surface: inside the grab, so focusing it keeps the drawer (its host) open.
            windows: expandedPanel.loginWindow ? [dock, expandedPanel.loginWindow] : [dock]
            active: dock.expanded && dock.drawerProgress >= 1
            onCleared: root.shellState.drawerOpen = false
        }

        Item {
            id: visualRect
            anchors.horizontalCenter: parent.horizontalCenter
            anchors.bottom: parent.bottom
            width: Math.round(dock.visualWidth * dock.ui)
            height: Math.round(dock.visualHeight * dock.ui)
        }
        Item {
            id: content
            x: visualRect.x
            y: visualRect.y
            width: visualRect.width / dock.ui
            height: visualRect.height / dock.ui
            scale: dock.ui
            transformOrigin: Item.TopLeft
            GlassSurface {
                anchors.fill: parent
                // One clamped global radius for the dock and drawer (GlassSurface: Glass.corner of its height).
                // Expanding the drawer changes its size, not the glass material or the radius of its corners.
                color: dock.theme.withAlpha(Glass.fillHex, dock.fillOpacity)
                clip: true
                focus: dock.expanded
                Keys.onEscapePressed: root.shellState.drawerOpen = false
                HoverHandler { onHoveredChanged: root.dockHovered = hovered }

                // Expanded: the panel grows upward out of the bar at the bar's width (DockExpanded.qml).
                DockExpanded {
                    id: expandedPanel
                    // Lay out the grid and live previews at target dimensions, not every intermediate layer configure.
                    // The expanding glass clips that stable layout. The keyboard may move it, but never reflows it at
                    // animation cadence. Keep the settled geometry and bottom attachment identical to the old layout.
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.bottom: tiles.top
                    anchors.bottomMargin: dock.keyboardReveal
                    width: Math.max(0, dock.expandedWidth - 2 * Glass.gap)
                    height: Math.max(0, Math.max(dock.compactHeight, dock.expandedTarget) - dock.compactHeight - Glass.gap)
                    visible: dock.drawerProgress > 0
                    opacity: dock.drawerProgress
                    theme: dock.theme
                    dockRoot: root
                    open: dock.expanded && dock.drawerProgress >= 1
                    focus: dock.expanded
                    oskShown: dock.toggleKeyboardShown
                    dockKeyboardVisible: dock.keyboardHeight > 0
                    onOskToggled: root.setOskWanted(!root.oskWanted)
                    onCloseRequested: root.shellState.drawerOpen = false
                }

                VirtualKeyboard {
                    id: mobileKeys
                    // Keep key geometry stable while the dock reveals it; the visual glass clips the keyboard.
                    anchors.horizontalCenter: parent.horizontalCenter
                    width: Math.max(0, dock.screenW - 2 * Glass.gap)
                    anchors.bottom: tiles.top
                    height: dock.keyboardHeldHeight
                    visible: dock.keyboardReveal > 0
                    theme: dock.theme
                    targetInput: dock.expanded ? expandedPanel.keyboardTarget : null
                    imBridge: root.oskBridge
                    // The controller moves this highlight only through presses mios-inputd routed to the keyboard.
                    navActive: dock.keyboardOpen && !!root.oskBridge && root.oskBridge.routed
                }

                Item {
                    id: tiles
                    anchors.bottom: parent.bottom
                    anchors.horizontalCenter: parent.horizontalCenter
                    height: dock.theme.dockHeight
                    implicitWidth: dock.rowPlan.row
                    enabled: !dock.reordering

                    Item {
                        id: drawerSlot
                        readonly property string slotKey: "drawer"
                        x: dock.tileX(slotKey)
                        readonly property real depth: dock.tileDepth(slotKey)
                        z: depth > 0 ? -1 : 0
                        y: Glass.gap * depth
                        transform: Scale {
                            origin.x: drawerSlot.width / 2
                            origin.y: drawerSlot.height / 2
                            xScale: dock.tileScale(drawerSlot.depth)
                            yScale: xScale
                        }
                        width: dock.tileWidth
                        height: dock.theme.dockHeight
                        GlassSurface {
                            anchors.fill: parent
                            anchors.topMargin: Glass.inset
                            anchors.bottomMargin: Glass.inset
                            radius: Glass.cornerFor(height)
                            color: drawerHit.containsMouse ? dock.theme.withAlpha(dock.theme.accent, dock.theme.hoverOpacity) : "transparent"
                        }
                        Text {
                            anchors.centerIn: parent
                            text: "▦"
                            color: dock.theme.fg
                            font.family: dock.theme.fontFamily
                            font.pixelSize: dock.theme.appIcon
                        }
                        MouseArea {
                            id: drawerHit
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.shellState.toggleDrawer()
                        }
                    }
                    Item {
                        id: keyboardSlot
                        readonly property string slotKey: "keyboard"
                        x: dock.tileX(slotKey)
                        readonly property real depth: dock.tileDepth(slotKey)
                        z: depth > 0 ? -1 : 0
                        y: Glass.gap * depth
                        transform: Scale {
                            origin.x: keyboardSlot.width / 2
                            origin.y: keyboardSlot.height / 2
                            xScale: dock.tileScale(keyboardSlot.depth)
                            yScale: xScale
                        }
                        visible: dock.keyboardSeat
                        width: dock.tileWidth
                        height: dock.theme.dockHeight
                        Text {
                            anchors.centerIn: parent
                            text: "\u{f030c}"
                            font.family: dock.theme.fontFamily
                            font.pixelSize: Math.min(parent.width, dock.theme.appIcon)
                            color: dock.keyboardOpen ? dock.theme.cursor : dock.theme.fg
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: root.closeOrToggleKeyboard()
                        }
                    }
                    ModelProvision {
                        id: provision
                        readonly property string slotKey: "provision"
                        x: dock.tileX(slotKey)
                        readonly property real depth: dock.tileDepth(slotKey)
                        z: depth > 0 ? -1 : 0
                        y: Glass.gap * depth
                        transform: Scale {
                            origin.x: provision.width / 2
                            origin.y: provision.height / 2
                            xScale: dock.tileScale(provision.depth)
                            yScale: xScale
                        }
                        transformOrigin: Item.Left
                        scale: implicitWidth > 0 && visible ? dock.rowPlan.widget / implicitWidth : 1
                        theme: dock.theme
                    }
                    Repeater {
                        id: appRepeater
                        model: dock.dockApps
                        delegate: Item {
                            id: appTile
                            readonly property string slotKey: "app" + index
                            x: dock.tileX(slotKey)
                            readonly property real depth: dock.tileDepth(slotKey)
                            z: depth > 0 ? -1 : 0
                            y: Glass.gap * depth
                            transform: Scale {
                                origin.x: appTile.width / 2
                                origin.y: appTile.height / 2
                                xScale: dock.tileScale(appTile.depth)
                                yScale: xScale
                            }
                            required property var modelData
                            required property int index
                            property var running: root.runningWindow(modelData)
                            property var minimizedWin: root.minimizedWindowFor(modelData)
                            readonly property var allWindows: root.windowsForEntry(modelData)
                            readonly property bool isPinnedTile: !modelData.runtimeOnly && DockLamp.isPinned(modelData, dock.theme.dockPinned)
                            readonly property bool isStarredTile: !modelData.runtimeOnly && DockLamp.isStarred(modelData)
                            Accessible.name: modelData.name
                            width: dock.tileWidth
                            height: dock.theme.dockHeight
                            GlassSurface {
                                anchors.fill: parent
                                anchors.topMargin: Glass.inset
                                anchors.bottomMargin: Glass.inset
                                radius: Glass.cornerFor(height)
                                color: tileMouse.containsMouse ? dock.theme.withAlpha(dock.theme.accent, dock.theme.hoverOpacity) : "transparent"
                                hairline: DockLamp.reorderMode && appTile.isPinnedTile
                                borderColor: dock.theme.cursor
                            }
                            Image {
                                anchors.centerIn: parent
                                width: Math.min(dock.tileWidth, dock.theme.appIcon)
                                height: width
                                source: DockLamp.iconSource(modelData)
                                opacity: modelData.meshService && modelData.meshState !== "online" ? 0.45 : 1
                                fillMode: Image.PreserveAspectFit
                                scale: tileMouse.containsMouse ? dock.hoverMagScale : 1.0
                                Behavior on scale {
                                    NumberAnimation {
                                        duration: DockConfig.motionDuration(tileMouse.containsMouse ? DockConfig.hoverMs : DockConfig.hoverOutMs)
                                        easing.type: Easing.BezierSpline
                                        easing.bezierCurve: tileMouse.containsMouse ? DockConfig.expandSpline : DockConfig.collapseSpline
                                    }
                                }
                            }
                            // Star badge on dock icon when starred/favourited
                            Text {
                                visible: appTile.isStarredTile && !DockLamp.reorderMode
                                anchors.top: parent.top
                                anchors.right: parent.right
                                anchors.topMargin: Glass.inset / 2
                                anchors.rightMargin: Glass.inset / 2
                                text: "★"
                                color: dock.theme.cursor
                                font.family: dock.theme.fontFamily
                                font.pixelSize: Math.max(8, dock.theme.smallFontSize - 2)
                            }
                            GlassSurface {
                                visible: appTile.running !== undefined || appTile.minimizedWin !== undefined
                                anchors.bottom: parent.bottom
                                anchors.bottomMargin: Glass.inset
                                anchors.horizontalCenter: parent.horizontalCenter
                                // One quiet mark per state: focused = a long accent pill, open = a short pill (longer for
                                // several windows), only minimized = a warning dot.
                                width: appTile.running && appTile.running.activated ? 2 * Glass.gap
                                     : appTile.running ? Glass.gap + (appTile.allWindows.length > 1 ? Glass.inset : 0)
                                     : Glass.inset / 2
                                height: Glass.inset / 2
                                color: appTile.running && appTile.running.activated ? dock.theme.cursor
                                     : (appTile.running ? dock.theme.subtle : dock.theme.warning)
                                Behavior on width {
                                    NumberAnimation {
                                        duration: DockConfig.motionDuration(DockConfig.hoverMs)
                                        easing.type: Easing.InOutCubic
                                    }
                                }
                            }
                            // Long-highlight (hover >= 400ms) live window preview timer
                            Timer {
                                id: hoverPreviewTimer
                                interval: 400
                                repeat: false
                                onTriggered: {
                                    if (tileMouse.containsMouse && !DockLamp.reorderMode && !dock.expanded && appTile.allWindows.length > 0) {
                                        const r = dock.rectForEntry(appTile.modelData)
                                        const localCx = (r[0] - root.monX) + r[2] / 2
                                        dockPopups.showPreview({
                                            entry: appTile.modelData,
                                            title: appTile.modelData.name,
                                            icon: appTile.modelData.icon,
                                            centerX: localCx,
                                            windows: appTile.allWindows,
                                            rect: r,
                                            sourceKind: "icon"
                                        })
                                    }
                                }
                            }
                            MouseArea {
                                id: tileMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                acceptedButtons: Qt.LeftButton | Qt.RightButton
                                pressAndHoldInterval: 450
                                cursorShape: DockLamp.reorderMode ? Qt.SizeAllCursor : Qt.PointingHandCursor
                                property real pressStartX: 0
                                property bool draggedPin: false
                                onPressed: mouse => {
                                    pressStartX = mouse.x
                                    draggedPin = false
                                }
                                onPressAndHold: mouse => {
                                    if (mouse.button === Qt.LeftButton) {
                                        hoverPreviewTimer.stop()
                                        dockPopups.hidePreviewImmediate()
                                        DockLamp.reorderMode = !DockLamp.reorderMode
                                    }
                                }
                                onPositionChanged: mouse => {
                                    if (pressed && DockLamp.reorderMode && appTile.isPinnedTile) {
                                        const dx = mouse.x - pressStartX
                                        const step = Math.max(24, appTile.width)
                                        if (dx >= step) {
                                            if (DockLamp.movePin(appTile.modelData, 1, dock.theme.dockPinned)) {
                                                pressStartX = mouse.x
                                                draggedPin = true
                                            }
                                        } else if (dx <= -step) {
                                            if (DockLamp.movePin(appTile.modelData, -1, dock.theme.dockPinned)) {
                                                pressStartX = mouse.x
                                                draggedPin = true
                                            }
                                        }
                                    }
                                }
                                onContainsMouseChanged: {
                                    if (containsMouse) {
                                        dock.hoveredAppIndex = appTile.index
                                        // Only a tile that can show a preview holds one open: sliding onto an app with no
                                        // window lets the previous app's preview close.
                                        root.tilePreviewHold = appTile.allWindows.length > 0
                                        if (appTile.allWindows.length > 0 && !DockLamp.reorderMode && !dock.expanded) {
                                            hoverPreviewTimer.restart()
                                        } else {
                                            dockPopups.scheduleHidePreview()
                                        }
                                    } else {
                                        if (dock.hoveredAppIndex === appTile.index) dock.hoveredAppIndex = -1
                                        root.tilePreviewHold = false
                                        hoverPreviewTimer.stop()
                                        dockPopups.scheduleHidePreview()
                                    }
                                }
                                onClicked: mouse => {
                                    if (draggedPin) {
                                        draggedPin = false
                                        return
                                    }
                                    if (mouse.button === Qt.RightButton) {
                                        hoverPreviewTimer.stop()
                                        root.openAppMenu(modelData, appTile)
                                        return
                                    }
                                    if (DockLamp.reorderMode) return
                                    dockPopups.hidePreviewImmediate()
                                    if (appTile.minimizedWin && (!appTile.running || appTile.running.activated)) {
                                        DockLamp.restore(appTile.minimizedWin.address, "icon", dock.rectForEntry(modelData))
                                    } else if (appTile.running) {
                                        appTile.running.activate()
                                    } else {
                                        root.launch(modelData, dock.rectForEntry(modelData))
                                    }
                                }
                            }
                            // Inline reorganize badges (◀ × ▶) when DockLamp.reorderMode is active
                            Row {
                                visible: DockLamp.reorderMode && appTile.isPinnedTile
                                anchors.top: parent.top
                                anchors.horizontalCenter: parent.horizontalCenter
                                anchors.topMargin: Glass.inset / 2
                                spacing: Glass.inset / 2
                                z: 5

                                GlassSurface {
                                    width: Glass.control
                                    height: Glass.control
                                    color: dock.theme.withAlpha(dock.theme.bg, dock.theme.notificationOpacity)
                                    Text { anchors.centerIn: parent; text: "◀"; color: dock.theme.fg; font.pixelSize: 8 }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: DockLamp.movePin(appTile.modelData, -1, dock.theme.dockPinned)
                                    }
                                }
                                GlassSurface {
                                    width: Glass.control
                                    height: Glass.control
                                    color: dock.theme.withAlpha(dock.theme.error, dock.theme.notificationOpacity)
                                    Text { anchors.centerIn: parent; text: "×"; color: dock.theme.fg; font.pixelSize: 9 }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: DockLamp.unpinApp(appTile.modelData, dock.theme.dockPinned)
                                    }
                                }
                                GlassSurface {
                                    width: Glass.control
                                    height: Glass.control
                                    color: dock.theme.withAlpha(dock.theme.bg, dock.theme.notificationOpacity)
                                    Text { anchors.centerIn: parent; text: "▶"; color: dock.theme.fg; font.pixelSize: 8 }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: DockLamp.movePin(appTile.modelData, 1, dock.theme.dockPinned)
                                    }
                                }
                            }
                        }
                    }
                    Repeater {
                        id: minimizedRepeater
                        model: dock.minimizedTiles
                        delegate: Item {
                            id: minTile
                            readonly property string slotKey: "min" + index
                            x: dock.tileX(slotKey)
                            readonly property real depth: dock.tileDepth(slotKey)
                            z: depth > 0 ? -1 : 0
                            y: Glass.gap * depth
                            transform: Scale {
                                origin.x: minTile.width / 2
                                origin.y: minTile.height / 2
                                xScale: dock.tileScale(minTile.depth)
                                yScale: xScale
                            }
                            required property var modelData
                            required property int index
                            readonly property var entry: modelData.appId ? QS.DesktopEntries.heuristicLookup(modelData.appId) : null
                            readonly property string iconName: entry && entry.icon ? entry.icon : (modelData.appId || "")
                            readonly property string iconSource: iconName ? QS.Quickshell.iconPath(iconName, true) : ""
                            readonly property var tileWindows: root.windowsForMinTile(modelData)
                            width: dock.tileWidth
                            height: dock.theme.dockHeight
                            GlassSurface {
                                anchors.fill: parent
                                anchors.topMargin: Glass.inset
                                anchors.bottomMargin: Glass.inset
                                radius: Glass.cornerFor(height)
                                color: minMouse.containsMouse
                                    ? dock.theme.withAlpha(dock.theme.accent, dock.theme.hoverOpacity)
                                    : dock.theme.withAlpha(dock.theme.subtle, dock.theme.outlineOpacity)
                            }
                            Image {
                                id: minIcon
                                visible: minTile.iconSource !== "" && status === Image.Ready
                                anchors.centerIn: parent
                                width: Math.min(dock.tileWidth, dock.theme.appIcon)
                                height: width
                                opacity: 0.85
                                scale: minMouse.containsMouse ? dock.hoverMagScale : 1.0
                                Behavior on scale {
                                    NumberAnimation {
                                        duration: DockConfig.motionDuration(minMouse.containsMouse ? DockConfig.hoverMs : DockConfig.hoverOutMs)
                                        easing.type: Easing.BezierSpline
                                        easing.bezierCurve: minMouse.containsMouse ? DockConfig.expandSpline : DockConfig.collapseSpline
                                    }
                                }
                                source: minTile.iconSource
                                fillMode: Image.PreserveAspectFit
                            }
                            Text {
                                visible: !minIcon.visible
                                anchors.centerIn: parent
                                text: (minTile.modelData.title || minTile.modelData.appId || "▫").slice(0, 2)
                                color: dock.theme.fg
                                font.family: dock.theme.fontFamily
                                font.pixelSize: dock.theme.fontSize
                            }
                            GlassSurface {
                                anchors.bottom: parent.bottom
                                anchors.bottomMargin: Glass.inset
                                anchors.horizontalCenter: parent.horizontalCenter
                                width: Glass.gap + 4
                                height: Glass.inset / 2
                                color: dock.theme.warning
                            }
                            Timer {
                                id: minPreviewTimer
                                interval: 400
                                repeat: false
                                onTriggered: {
                                    if (minMouse.containsMouse && !DockLamp.reorderMode && !dock.expanded) {
                                        const addr = minTile.modelData.address
                                        const r = dock.rectForAddress(addr)
                                        const localCx = (r[0] - root.monX) + r[2] / 2
                                        dockPopups.showPreview({
                                            entry: minTile.entry,
                                            title: minTile.modelData.title || minTile.modelData.appId || addr,
                                            icon: minTile.iconName,
                                            centerX: localCx,
                                            windows: minTile.tileWindows,
                                            rect: r,
                                            sourceKind: "minimized"
                                        })
                                    }
                                }
                            }
                            MouseArea {
                                id: minMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                acceptedButtons: Qt.LeftButton | Qt.RightButton
                                pressAndHoldInterval: 450
                                cursorShape: Qt.PointingHandCursor
                                onPressAndHold: DockLamp.reorderMode = !DockLamp.reorderMode
                                onContainsMouseChanged: {
                                    if (containsMouse) {
                                        dock.hoveredMinIndex = minTile.index
                                        root.tilePreviewHold = true
                                        if (!DockLamp.reorderMode && !dock.expanded) minPreviewTimer.restart()
                                    } else {
                                        if (dock.hoveredMinIndex === minTile.index) dock.hoveredMinIndex = -1
                                        root.tilePreviewHold = false
                                        minPreviewTimer.stop()
                                        dockPopups.scheduleHidePreview()
                                    }
                                }
                                onClicked: mouse => {
                                    const addr = minTile.modelData.address
                                    const rect = dock.rectForAddress(addr)
                                    if (mouse.button === Qt.RightButton) {
                                        minPreviewTimer.stop()
                                        const localCx = (rect[0] - root.monX) + rect[2] / 2
                                        dockPopups.openContextMenu({
                                            entry: minTile.entry,
                                            appId: minTile.entry ? minTile.entry.id : minTile.modelData.appId,
                                            title: minTile.modelData.title || minTile.modelData.appId || addr,
                                            icon: minTile.iconName,
                                            windows: minTile.tileWindows,
                                            rect: rect,
                                            sourceKind: "minimized",
                                            screenX: localCx,
                                            screenY: (rect[1] - root.monY) - 12
                                        })
                                        return
                                    }
                                    dockPopups.hidePreviewImmediate()
                                    DockLamp.restore(addr, "minimized", rect)
                                }
                            }
                        }
                    }
                }
            }
        }
        Connections {
            target: dock
            function onExpandedChanged() {
                if (dock.expanded) {
                    dockPopups.hidePreviewImmediate()
                    dockPopups.closeContextMenu()
                    expandedPanel.forceActiveFocus()
                }
            }
        }
    }

    // The remote device's controls open from the topbar's inbound item (PanelWindow.qml "remote").
    Connections {
        target: root.shellState
        ignoreUnknownSignals: true
        function onPhoneRequested() {
            if (!Hyprland.focusedMonitor || !root.screen || Hyprland.focusedMonitor.name === root.screen.name) dockPopups.showPhone(root.phoneRect, true)
        }
    }

    DockPopup {
        id: dockPopups
        screen: root.screen
        theme: root.theme
        dockRoot: root
    }
}
