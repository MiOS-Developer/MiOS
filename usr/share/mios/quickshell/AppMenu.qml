// AI-hint: Focused-app pills in the top bar row, at the screen's top-left, left of the centred status
// island: the app's name and, when the app exports one, its real menubar (File, View, Help ...).
// Menus follow the appmenu-exporter contract ($XDG_RUNTIME_DIR/mios/appmenu.json, activation via
// `miosd appmenu activate <app_id> <item_id>`): pills only when the snapshot is for the focused app,
// otherwise just the name. Nothing is invented. Each dropdown grows out of its pill (MeltPopup.qml).
// The row starts at the screen's left margin, or right of any window control tab (the hyprbars
// glass tab that protrudes above a window's top-left, [desktop.hyprland.hyprbars]) that reaches into
// the bar row: the focused window's under reveal_on "focus*", every visible window's otherwise.
// Geometry comes from the theme bridge (hyprbars), Hyprland's client list and the live reveal_on.
// Reserves no space; the status island owns the top exclusive zone. IPC target "appmenu".
// Items carry the app's own state: toggle ("check"/"radio") + checked, enabled and shortcut (display form); nothing is
// drawn the app did not export. While a dropdown is open the bar takes the keyboard: Up/Down move, Right/Enter/Space
// open a submenu, Left closes it (or moves to the previous pill), Left/Right at the top level switch pills,
// Enter/Space activate, Home/End jump, Escape closes. A controller's navigation profile (mios-inputd, key: namespace)
// drives the same keys; the pointer works as before.
// AI-related: usr/share/mios/quickshell/MeltPopup.qml, usr/share/mios/quickshell/PanelWindow.qml,
// usr/share/mios/quickshell/ShellGeometry.qml, mios.toml [desktop.topbar]
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland

QS.PanelWindow {
    id: menus
    required property QtObject shellState
    property QtObject theme: Theme {}
    readonly property var bar: theme.topbar || ({})
    // The reveal scope owns the output even while this layer window is unmapped.
    readonly property var outputScreen: reveal && reveal.screen ? reveal.screen : screen
    readonly property var top: ToplevelManager.activeToplevel
    readonly property string appId: top ? top.appId : ""
    readonly property string appAddress: {
        const list = Hyprland.toplevels ? Hyprland.toplevels.values : []
        const current = list.find(t => t && t.wayland === menus.top)
        return current ? DockLamp.addressOf(current) : ""
    }
    readonly property var entry: appId ? QS.DesktopEntries.heuristicLookup(appId) : null
    readonly property string appName: !appId ? "" : (entry ? entry.name : appId)
    property int openMenu: -1
    // The exporter's activation verb (MIOS_MIOSD: a nested test session's candidate build).
    readonly property string miosd: QS.Quickshell.env("MIOS_MIOSD") || "/usr/bin/miosd"

    // ---- exported menus (appmenu-exporter contract) ----------------------------------------------
    property var snap: ({})
    FileView {
        path: QS.Quickshell.env("MIOS_APPMENU_JSON") || ((QS.Quickshell.env("XDG_RUNTIME_DIR") || "/run/user/1000") + "/mios/appmenu.json")
        watchChanges: true
        preload: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: menus.parse(text())
        onTextChanged: menus.parse(text())
        onLoadFailed: menus.snap = ({})
    }
    function parse(t) { try { snap = JSON.parse(t) || ({}) } catch (e) { snap = ({}) } }
    readonly property var menuItems: {
        const s = snap
        if (!appId || !appAddress || !s || s.app_id !== appId || s.address !== appAddress || !Array.isArray(s.menus)) return []
        return s.menus.filter(m => m && m.label &&
                             ((Array.isArray(m.items) && m.items.length) || (typeof m.action === "string" && m.action.length)))
    }
    // A refreshed export of the same app (a toggle flipped, the window lost focus to the open dropdown) keeps the open
    // dropdown when its menu is still there under the same label; anything else closes it.
    property string openLabel: ""
    onMenuItemsChanged: {
        const keep = openMenu >= 0 && openMenu < menuItems.length && menuItems[openMenu].label === openLabel
        if (!keep) { openMenu = -1; pillViewport.contentX = 0 }
    }
    onAppIdChanged: { openMenu = -1; pillViewport.contentX = 0 }

    // ---- window control tabs in the bar row -----------------------------------------------------
    // hyprbars announces every tab's live state on Hyprland's event socket (hyprbarstab>>ADDRESS,RAISED,
    // X,Y,W,H,INSET: RAISED flips to 1 as the tab starts to rise and to 0 as it starts to melt, the extent
    // is global layout px with its fillets). The pills step right only while a tab is actually up in the
    // bar row and slide back as it melts, over the tab's own fadeIn timing; focus alone moves nothing.
    // The tab has priority over the pills, also when it hangs inside a fullscreen window (INSET 1) under the
    // overlaid row; the status island and dock have priority over the tab.
    readonly property var tab: theme.hyprbars || ({})
    readonly property var hyprMonitor: outputScreen ? Hyprland.monitorFor(outputScreen) : null
    property var tabs: ({})   // address -> {x, y, w, h}, raised protruding tabs only
    function onTabEvent(data) {
        const f = String(data).split(",")
        if (f.length < 7) return
        const next = Object.assign({}, tabs)
        // Every raised tab counts, inset ones too: a fullscreen window's tab drops down INSIDE the window
        // (INSET 1) at the very top of the screen, right where the pills sit over it, so it must push them
        // exactly like a maximized window's protruding tab. An inset tab of an ordinary window hangs below
        // the bar row and is dropped by the row-band check in tabRects, so it still never moves the pills.
        if (f[1] === "1") next[f[0]] = { x: +f[2], y: +f[3], w: +f[4], h: +f[5] }
        else delete next[f[0]]
        tabs = next
    }
    readonly property var tabRects: {
        const m = hyprMonitor
        if (!m) return []
        const out = []
        for (const k in tabs) {
            const t = tabs[k]
            const r = { left: t.x - m.x, right: t.x + t.w - m.x, top: t.y - m.y }
            if (r.top >= Glass.gap + Glass.bar || r.top + t.h <= 0 || r.right <= 0 || r.left >= m.width) continue
            // the tab's body (its fillets flare out at the window edge below the row): the pill keeps one gap from it
            r.body = r.right - Glass.tabFillet(Glass.bar, Glass.rounding)
            out.push(r)
        }
        return out.sort((a, b) => a.left - b.left)
    }
    // The row starts at the left margin and steps right past every raised tab that would sit under it;
    // tabs further right leave the row alone.
    readonly property real rowLeft: {
        let left = Glass.gap
        for (const r of tabRects) {
            if (r.left > left + pills.implicitWidth) break
            if (r.body + Glass.gap > left) left = Math.ceil(r.body + Glass.gap)   // design language: one gap between groups
        }
        return left
    }
    // rowLeft animated with the tab (hyprbars rises/melts on Hyprland's fadeIn: speed x 100 ms)
    property bool menuHovered: false
    property real shownLeft: Glass.gap
    function updateRowPosition() {
        // Keep the target beneath the pointer while a tab appears/melts,
        // and keep an open dropdown attached to the pill that opened it.
        if (!menuHovered && openMenu < 0) shownLeft = rowLeft
    }
    onRowLeftChanged: updateRowPosition()
    onMenuHoveredChanged: updateRowPosition()
    Component.onCompleted: {
        updateRowPosition()
        if (visible) { keysBackLooks = 0; giveKeysBack.restart() }
    }
    Behavior on shownLeft { NumberAnimation { duration: menus.tab.reveal_ms !== undefined ? menus.tab.reveal_ms : 450; easing.type: Easing.OutCubic } }
    Connections {
        target: Hyprland
        function onRawEvent(event) {
            if (event.name === "hyprbarstab") menus.onTabEvent(event.data)
            else if (event.name === "closewindow") menus.onTabEvent(String(event.data) + ",0,0,0,0,0,0")
        }
    }

    // Fullscreen edge reveal (EdgeReveal.qml): hidden under a fullscreen window, back on the overlay
    // layer above it with the status island while the pointer is at the top edge.
    property QtObject reveal: null
    readonly property bool overFullscreen: !!reveal && reveal.topActive
    onOpenMenuChanged: {
        updateRowPosition()
        if (reveal) reveal.menuPopup = openMenu >= 0
        cursor = -1
        openLabel = openMenu >= 0 && openMenu < menuItems.length ? menuItems[openMenu].label : ""
        if (openMenu >= 0) Qt.callLater(() => keyNav.forceActiveFocus())
    }
    onVisibleChanged: {
        if (!visible && reveal && reveal.menuHovered) Qt.callLater(() => { if (!menus.visible && menus.reveal) menus.reveal.menuHovered = false })
        if (visible) { keysBackLooks = 0; giveKeysBack.restart() }
    }
    // Hyprland focuses a layer surface with any keyboard interactivity when it maps, so each time the bar came back (a new
    // app, leaving fullscreen) it took the keyboard from the app, and controller keys reached nothing until a click (PS5,
    // 2026-12-21). With no dropdown open, the keyboard goes straight back to the active window once the bar has mapped --
    // only when that window is on the focused monitor's active workspace: on an empty workspace the bar can still name
    // the last app, and focusing it switched back to its workspace (PS5 retest, 3 of 3).
    // The window is the one the bar names (the foreign-toplevel active window), not Hyprland.activeToplevel: Quickshell
    // sets that only on Hyprland's next activewindowv2 event, so after a shell (re)start over a focused window it stays
    // null, the hand-back gave up, and the app kept no keyboard: the on-screen keyboard did not come back over its text
    // field until the window was focused again (PS5, Dec 22: Alacritty and a GTK field). It vetoes only when known. The
    // startup refresh fills the monitor and workspaces a moment later, so the hand-back looks again until they arrive.
    property int keysBackLooks: 0
    Timer {
        id: giveKeysBack
        interval: 150
        onTriggered: {
            const a = DockLamp.normAddress(menus.appAddress)
            if (!menus.visible || menus.openMenu >= 0) return
            const list = Hyprland.toplevels ? Hyprland.toplevels.values : []
            const t = list.find(x => x && x.wayland === menus.top) || null
            const mon = Hyprland.focusedMonitor
            // By name: a workspace Quickshell creates from a client or monitor reply has its name at once, its id only
            // after the workspace refresh, and two such workspaces must not compare equal meanwhile.
            const ws = mon && mon.activeWorkspace && mon.activeWorkspace.name ? String(mon.activeWorkspace.name) : null
            const o = t && t.lastIpcObject ? t.lastIpcObject : null
            const tws = t && t.workspace && t.workspace.name ? String(t.workspace.name)
                      : (o && o.workspace && o.workspace.name ? String(o.workspace.name) : undefined)
            if (!a || !t || ws === null || tws === undefined) {
                if (++menus.keysBackLooks < 20) restart()   // Hyprland's state has not arrived yet (3 s at most)
                return
            }
            const h = Hyprland.activeToplevel
            if (h && DockLamp.normAddress(DockLamp.addressOf(h)) !== a) return
            if (DockLamp.normAddress(DockLamp.addressOf(t)) !== a || tws !== ws) return
            Hyprland.dispatch("hl.dsp.focus({window = \"address:" + a + "\"})")
        }
    }
    WlrLayershell.namespace: "mios-appmenu"
    WlrLayershell.layer: WlrLayer.Overlay
    // OnDemand (constant: a changed layer focus mode remaps the surface): the open dropdown's focus grab hands the bar
    // the keyboard, so the keys below reach it; with no dropdown the bar never takes focus from the app.
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.OnDemand
    anchors.top: true
    anchors.left: true
    margins.top: overFullscreen ? 0 : Glass.gap   // the island's row: flush over a fullscreen window (its inset tab)
    margins.left: shownLeft
    exclusiveZone: 0
    exclusionMode: QS.ExclusionMode.Ignore   // the true top edge, same row as the status island
    // Mobile outputs ([desktop.mobile]) carry the app menu on the window shoulder dot, not here.
    visible: appName !== "" && bar.app_menu !== false && (typeof shellState.topbarShown !== "function" || shellState.topbarShown("app_menu")) && !(outputScreen && Mobile.isMobile(outputScreen.name)) && (!overFullscreen || reveal.topShown)
    // Never runs under the island: what does not fit before it is clipped.
    readonly property var island: ShellGeometry.islands[outputScreen ? outputScreen.name : ""] || null
    readonly property real maxWidth: Math.max(1, island ? island.x - rowLeft - Glass.gap : (outputScreen ? outputScreen.width / 2 : 0) - rowLeft)
    implicitWidth: Math.max(1, Math.min(Math.ceil(pills.implicitWidth), Math.floor(maxWidth)))
    implicitHeight: Glass.bar
    color: "transparent"

    component Pill: GlassSurface {
        id: pillBox
        property alias text: label.text
        property bool strong: false
        property bool active: false
        signal activated()
        signal hovered()
        implicitWidth: label.implicitWidth + Glass.bar   // half a bar each side: the capsule ends (as the island)
        implicitHeight: Glass.bar
        color: active ? menus.theme.withAlpha(menus.theme.accent, menus.theme.selectionOpacity)
             : hit.containsMouse && !strong ? menus.theme.withAlpha(menus.theme.accent, menus.theme.hoverOpacity)
             : Glass.fill
        Text {
            id: label
            anchors.centerIn: parent
            // App-supplied strings (app name, menu labels) are never markup: AutoText would
            // render "<b>", "<img src=...>" or "<a href>" from any registered client.
            textFormat: Text.PlainText
            color: menus.theme.fg
            font.family: menus.theme.fontFamily
            font.pixelSize: menus.theme.fontSize
            font.bold: pillBox.strong
        }
        MouseArea {
            id: hit
            anchors.fill: parent
            enabled: !pillBox.strong
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: pillBox.activated()
            onContainsMouseChanged: if (containsMouse) pillBox.hovered()
        }
    }

    Flickable {
        id: pillViewport
        anchors.fill: parent
        contentWidth: pills.implicitWidth
        contentHeight: height
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        interactive: contentWidth > width + 1
        WheelHandler {
            target: null
            onWheel: event => {
                const delta = event.angleDelta.x !== 0 ? event.angleDelta.x : event.angleDelta.y
                pillViewport.contentX = Math.max(0, Math.min(pillViewport.contentWidth - pillViewport.width,
                                                             pillViewport.contentX - delta))
                event.accepted = true
            }
        }
        Row {
            id: pills
            spacing: Glass.gap
            HoverHandler {
                onHoveredChanged: {
                    const h = hovered
                    menus.menuHovered = h
                    Qt.callLater(() => { if (menus.reveal) menus.reveal.menuHovered = menus.visible && h })
                }
            }
            Pill { text: menus.appName; strong: true }
            Repeater {
                id: pillRepeater
                model: menus.menuItems
                delegate: Pill {
                    required property var modelData
                    required property int index
                    text: modelData.label
                    enabled: modelData.enabled !== false
                    opacity: enabled ? 1 : 0.45
                    active: menus.openMenu === index
                    onActivated: {
                        if (modelData.action) {
                            menus.openMenu = -1
                            QS.Quickshell.execDetached([menus.miosd, "appmenu", "activate", menus.snap.app_id, String(modelData.action), "--window", menus.snap.address])
                        } else menus.openMenu = (menus.openMenu === index ? -1 : index)
                    }
                    // Sliding across the row while a menu is open switches menus, like a menubar.
                    onHovered: if (!modelData.action && menus.openMenu >= 0 && menus.openMenu !== index) menus.openMenu = index
                }
            }
        }
    }

    // ---- keyboard / controller navigation -------------------------------------------------------------
    property int cursor: -1                  // highlighted row of the open dropdown (index into rows)
    readonly property var openable: {        // pills with a dropdown (menu-button pills only press)
        const out = []
        for (let i = 0; i < menuItems.length; i++) if (!menuItems[i].action && menuItems[i].enabled !== false) out.push(i)
        return out
    }
    function selectable(i) { const r = rows[i]; return !!r && r.item.enabled !== false }
    function step(from, dir) {
        for (let i = from + dir; i >= 0 && i < rows.length; i += dir) if (selectable(i)) return i
        return from
    }
    function switchPill(dir) {
        if (!openable.length) return
        const at = openable.indexOf(openMenu)
        openMenu = openable[(at < 0 ? 0 : at + dir + openable.length) % openable.length]
        cursor = step(-1, 1)
    }
    function setExpanded(id, on) { const next = Object.assign({}, expanded); next[id] = on; expanded = next }
    function activateItem(it) {
        if (!it || it.enabled === false) return
        if (it.submenu && it.submenu.length) { setExpanded(it.id, !expanded[it.id]); return }
        QS.Quickshell.execDetached([menus.miosd, "appmenu", "activate", snap.app_id, String(it.id), "--window", snap.address])
        openMenu = -1
    }
    // One entry for keys and IPC (tests, controller bindings): returns whether the key was handled.
    function navigate(key: string): bool {
        if (openMenu < 0) return false
        const row = cursor >= 0 ? rows[cursor] : null
        const it = row ? row.item : null
        const hasSub = !!(it && it.submenu && it.submenu.length)
        switch (key) {
        case "down": cursor = cursor < 0 ? step(-1, 1) : step(cursor, 1); return true
        case "up": cursor = cursor < 0 ? step(rows.length, -1) : step(cursor, -1); return true
        case "home": cursor = step(-1, 1); return true
        case "end": cursor = step(rows.length, -1); return true
        case "right":
            if (hasSub) {
                if (!expanded[it.id]) setExpanded(it.id, true)
                Qt.callLater(() => { cursor = step(cursor, 1) })
            } else switchPill(1)
            return true
        case "left":
            if (row && row.depth > 0) {
                for (let i = cursor - 1; i >= 0; i--) if (rows[i].depth === row.depth - 1) { setExpanded(rows[i].item.id, false); cursor = i; break }
            } else if (hasSub && expanded[it.id]) setExpanded(it.id, false)
            else switchPill(-1)
            return true
        case "enter":
            if (hasSub) { navigate("right"); return true }
            activateItem(it)
            return true
        case "escape": openMenu = -1; return true
        }
        return false
    }
    Item {
        id: keyNav
        focus: menus.openMenu >= 0
        Keys.onPressed: event => {
            const k = { [Qt.Key_Down]: "down", [Qt.Key_Up]: "up", [Qt.Key_Left]: "left", [Qt.Key_Right]: "right",
                        [Qt.Key_Return]: "enter", [Qt.Key_Enter]: "enter", [Qt.Key_Space]: "enter",
                        [Qt.Key_Escape]: "escape", [Qt.Key_Home]: "home", [Qt.Key_End]: "end",
                        [Qt.Key_Tab]: "right", [Qt.Key_Backtab]: "left" }[event.key]
            if (k && menus.navigate(k)) event.accepted = true
        }
    }

    // ---- dropdown, grown out of its pill ---------------------------------------------------------
    readonly property var openMenuData: openMenu >= 0 && openMenu < menuItems.length ? menuItems[openMenu] : null
    property Item lastPill: null
    property var expanded: ({})
    onOpenMenuDataChanged: {
        expanded = ({})
        if (openMenuData) lastPill = pillRepeater.itemAt(openMenu)
    }
    function flatten(items, depth, out) {
        for (const it of items) {
            if (!it || !it.label) continue
            out.push({ item: it, depth: depth })
            if (it.submenu && it.submenu.length && expanded[it.id]) flatten(it.submenu, depth + 1, out)
        }
        return out
    }
    readonly property var rows: openMenuData ? flatten(openMenuData.items, 0, []) : []

    MeltPopup {
        id: dropdown
        anchor.window: menus
        theme: menus.theme
        trigger: menus.lastPill
        align: "left"
        open: menus.openMenuData !== null
        duration: menus.bar.popup_ms !== undefined ? menus.bar.popup_ms : 200
        hostScreenX: menus.margins.left
        panelWidth: Math.max(180, menuColumn.widest + 2 * Glass.panelPad)
        panelHeight: Math.max(menuColumn.implicitHeight,
                              menus.rows.reduce((h, r) => h + (r.item.separator_before ? Glass.gap : 0) + Glass.bar, 0)) + 2 * Glass.panelPad
        Column {
            id: menuColumn
            x: Glass.panelPad
            y: Glass.panelPad
            width: dropdown.panelWidth - 2 * Glass.panelPad
            readonly property real widest: {
                let w = 0
                for (let i = 0; i < children.length; i++) if (children[i].labelWidth) w = Math.max(w, children[i].labelWidth)
                return w
            }
            Repeater {
                model: menus.rows
                delegate: Column {
                    id: rowBox
                    required property var modelData
                    readonly property var it: modelData.item
                    readonly property bool hasSub: !!(it.submenu && it.submenu.length)
                    readonly property bool cursorOn: menus.cursor === index
                    required property int index
                    readonly property real labelWidth: itemLabel.implicitWidth + modelData.depth * Glass.panelPad + 2 * Glass.gap + (hasSub ? Glass.bar : 0)
                                                       + (rowBox.it.toggle ? toggleMark.implicitWidth + Glass.gap / 2 : 0)
                                                       + (rowBox.it.shortcut ? shortcutLabel.implicitWidth + 2 * Glass.gap : 0)
                    width: menuColumn.width
                    Item {
                        visible: !!rowBox.it.separator_before
                        width: parent.width
                        height: visible ? Glass.gap : 0
                        Rectangle { anchors.centerIn: parent; width: parent.width - 2 * Glass.gap; height: Glass.hairline; color: menus.theme.outlineColor }
                    }
                    GlassSurface {
                        width: parent.width
                        height: Glass.bar
                        color: (itemHit.containsMouse || rowBox.cursorOn) && rowBox.it.enabled !== false
                               ? menus.theme.withAlpha(menus.theme.accent, menus.theme.hoverOpacity) : "transparent"
                        // The app's toggle state (check / radio), only for items the app marks as toggles.
                        Text {
                            id: toggleMark
                            visible: !!rowBox.it.toggle
                            x: Glass.gap + rowBox.modelData.depth * Glass.panelPad
                            anchors.verticalCenter: parent.verticalCenter
                            text: rowBox.it.toggle === "radio" ? (rowBox.it.checked ? "\u{f043e}" : "\u{f043d}")
                                                               : (rowBox.it.checked ? "\u{f0132}" : "\u{f0131}")
                            textFormat: Text.PlainText
                            color: rowBox.it.enabled === false ? menus.theme.muted : menus.theme.fg
                            font.family: menus.theme.fontFamily
                            font.pixelSize: menus.theme.fontSize
                        }
                        Text {
                            id: itemLabel
                            x: Glass.gap + rowBox.modelData.depth * Glass.panelPad + (rowBox.it.toggle ? toggleMark.implicitWidth + Glass.gap / 2 : 0)
                            anchors.verticalCenter: parent.verticalCenter
                            text: rowBox.it.label
                            textFormat: Text.PlainText // app-supplied label: no rich-text injection
                            color: rowBox.it.enabled === false ? menus.theme.muted : menus.theme.fg
                            font.family: menus.theme.fontFamily
                            font.pixelSize: menus.theme.fontSize
                        }
                        // The app's own shortcut for the item, as it exported it.
                        Text {
                            id: shortcutLabel
                            visible: !!rowBox.it.shortcut && !rowBox.hasSub
                            anchors.right: parent.right
                            anchors.rightMargin: Glass.gap
                            anchors.verticalCenter: parent.verticalCenter
                            text: rowBox.it.shortcut || ""
                            textFormat: Text.PlainText
                            color: menus.theme.subtle
                            font.family: menus.theme.fontFamily
                            font.pixelSize: menus.theme.fontSize
                        }
                        Text {
                            visible: rowBox.hasSub
                            anchors.right: parent.right
                            anchors.rightMargin: Glass.gap
                            anchors.verticalCenter: parent.verticalCenter
                            text: menus.expanded[rowBox.it.id] ? "\u{f0140}" : "\u{f0142}"
                            textFormat: Text.PlainText
                            color: menus.theme.subtle
                            font.family: menus.theme.fontFamily
                            font.pixelSize: menus.theme.fontSize
                        }
                        MouseArea {
                            id: itemHit
                            anchors.fill: parent
                            hoverEnabled: true
                            enabled: rowBox.it.enabled !== false
                            cursorShape: Qt.PointingHandCursor
                            onClicked: menus.activateItem(rowBox.it)
                            onContainsMouseChanged: if (containsMouse) menus.cursor = rowBox.index
                        }
                    }
                }
            }
        }
    }
    HyprlandFocusGrab {
        windows: [menus, dropdown]
        active: dropdown.open
        onCleared: menus.openMenu = -1
    }

    IpcHandler {
        target: "appmenu"
        enabled: !Hyprland.focusedMonitor || !menus.outputScreen || Hyprland.focusedMonitor.name === menus.outputScreen.name
        function openMenu(index: int): void { menus.openMenu = index }
        function close(): void { menus.openMenu = -1 }
        function key(name: string): bool { return menus.navigate(name) }
        function rows(): string {
            return JSON.stringify(menus.rows.map((r, i) => ({ label: r.item.label, depth: r.depth, enabled: r.item.enabled !== false,
                toggle: r.item.toggle || "", checked: !!r.item.checked, shortcut: r.item.shortcut || "", cursor: i === menus.cursor })))
        }
        function state(): string {
            return JSON.stringify({ app_id: menus.appId, app_name: menus.appName, visible: menus.visible,
                                    menus: menus.menuItems.map(m => m.label), open_menu: menus.openMenu, cursor: menus.cursor,
                                    dropdown: dropdown.progress, width: menus.width, row_left: menus.rowLeft,
                                    tabs: menus.tabRects, shown_left: menus.shownLeft, menu_hovered: menus.menuHovered })
        }
    }
}
