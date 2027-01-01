// AI-hint: The expanded dock: what grows UPWARD out of the dock bar, at the bar's own width (Sidebar.qml sizes it from
// [desktop.dock]; it never takes the whole display). The dock is the localhost/sessions half of the HUD (the topbar is
// inbound/external/notifications/systems): top to bottom
//   search      filters the apps and the windows
//   targets     where windows can go: this compositor's outputs (local and the RDP remote display), nested sessions,
//               the host session, VMs, the other MiOS machines on the tailnet -- each chip says how a move really happens ("moves live", "relaunches",
//               "streams only"), from `mios-gen dock targets` (tools/native/mios-gen/src/dock.rs); never a fake move
//   windows     previews of every window, minimized ones included (DockPreview.qml: flat, edge to edge, capture-safe);
//               select one, then pick a target (or drag the preview onto a chip) to move it
//   panes       the Apps | Services | Swarm | Terminals chips: in the Tab cycle, Left/Right move, Return or Space activates,
//               Down goes to the app grid; Escape closes here as everywhere in the dock (the controller's Guide tap is
//               Escape while the dock has the keyboard, and it left the dock open from the chips: PS5, Dec 22)
//   apps        the installed apps, labels on up to label_lines lines shrunk to fit, the full name in a tooltip on
//               hover and on keyboard/controller focus
//   keyboard    the MiOS glass keyboard (VirtualKeyboard, the layout the Portal Android app ports), shown by the
//               keyboard toggle; the choice is remembered per output in the user state file
// Keyboard and controller (mios-inputd delivers pads as keys / `quickshell ipc call dock ...`): Tab / Shift+Tab move
// between sections, arrows inside one, Return activates, Menu or "m" opens the move picker for the selected window,
// Escape closes. Flat by design: no cards, frames or borders -- selection is a fill, everything sits on the dock glass.
// AI-related: usr/share/mios/quickshell/Sidebar.qml, DockConfig.qml, DockPreview.qml, DockLamp.qml, DockPopup.qml,
// tools/native/mios-gen/src/dock.rs, usr/share/mios/mios.toml [desktop.dock], usr/share/doc/mios/guides/hud.md
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland

FocusScope {
    id: ex
    required property QtObject theme
    required property var dockRoot          // Sidebar.qml scope: launch(), applications, screen, shellState
    property bool open: false
    readonly property var keyboardTarget: search.activeFocus ? search : null
    property bool oskShown: false
    property bool dockKeyboardVisible: false
    signal oskToggled()
    signal closeRequested()

    readonly property real gap: Glass.gap          // the design language gap (Glass.qml)
    readonly property string query: search.text.trim().toLowerCase()
    property int section: 0                 // 0 search, 1 targets, 2 windows, 3 apps, 4 pane chips
    readonly property var sectionOrder: [0, 1, 2, 4, 3]   // Tab order = visual order: search, targets, windows, pane chips, apps
    function stepSection(d) { return sectionOrder[(sectionOrder.indexOf(section) + d + sectionOrder.length) % sectionOrder.length] }
    readonly property var paneItem: portalPaneLoader.item        // the live Services/Swarm view, if one is showing
    readonly property int paneFocusIndex: paneRow.activeFocus ? paneRow.currentIndex : -1
    readonly property QtObject portalData: PortalSession.portal   // the shell's single Portal client, shared by every output
    readonly property var loginWindow: PortalLogin.promptWindow    // the Portal sign-in prompt while it shows, else null
    // A session that ended by itself asks for the password once, when a Portal page is in view: never over other work.
    readonly property bool askAgain: open && portalPane && portalData.expired
    onAskAgainChanged: if (askAgain) Qt.callLater(ex.signInAgain)
    function signInAgain() {
        if (!askAgain) return
        portalData.expired = false
        PortalLogin.request()
    }
    property string openFolder: ""
    property string folderReturnId: ""
    property string selectedAppId: ""
    property bool modelRefreshing: false
    readonly property var appRows: open ? DockLamp.appGridRows(dockRoot.applications, dockRoot.starredApplications, query, openFolder) : []
    function selectStable(id) {
        modelRefreshing = true
        selectedAppId = id || ""
        Qt.callLater(() => {
            const index = appRows.findIndex(entry => entry.id === selectedAppId)
            appGrid.currentIndex = index
            if (index >= 0) appGrid.positionViewAtIndex(index, GridView.Contain)
            else selectedAppId = ""
            modelRefreshing = false
        })
    }
    onAppRowsChanged: {
        if (openFolder && !query && !appRows.some(r => r.folderBack)) {
            openFolder = ""; selectStable(folderReturnId); return
        }
        selectStable(selectedAppId)
    }
    function leaveFolder() {
        openFolder = ""
        selectStable(folderReturnId)
    }
    // The grid is inside scaled, bottom-aligned glass. Its local width and height
    // are not the layer size. Map the visible tile once, before launch dismisses it.
    // The lamp consumes compositor coordinates, including a nonzero monitor origin.
    function tileRect(tile) {
        const layer = dockRoot.dockWindow
        if (!tile || !tile.visible || !appGrid.visible || !layer || !dockRoot.screen) return null
        const bounds = tile.mapToItem(appGrid, Qt.rect(0, 0, tile.width, tile.height))
        const x = Math.max(0, bounds.x), y = Math.max(0, bounds.y)
        const w = Math.min(appGrid.width, bounds.x + bounds.width) - x
        const h = Math.min(appGrid.height, bounds.y + bounds.height) - y
        if (w <= 0 || h <= 0) return null
        const mapped = appGrid.mapToItem(null, Qt.rect(x, y, w, h))
        const sw = dockRoot.viewportWidth > 0 ? dockRoot.viewportWidth : dockRoot.screen.width
        const sh = dockRoot.viewportHeight > 0 ? dockRoot.viewportHeight : dockRoot.screen.height
        const left = Math.round((sw - layer.width) / 2)
        const top = sh - layer.margins.bottom - layer.height
        return [Math.round(dockRoot.monX + left + mapped.x), Math.round(dockRoot.monY + top + mapped.y),
                Math.max(1, Math.round(mapped.width)), Math.max(1, Math.round(mapped.height))]
    }
    function activateSelected() {
        if (modelRefreshing || appGrid.currentIndex < 0) return
        const row = appRows[appGrid.currentIndex]
        if (row && row.id === selectedAppId) activateApp(row, tileRect(appGrid.currentItem))
    }
    function activateApp(row, rect) {
        if (!row || !appRows.some(entry => entry.id === row.id)) return
        if (row.folderBack) { leaveFolder(); return }
        if (row.folder) {
            folderReturnId = row.id
            openFolder = row.folderId
            selectStable(row.apps.length ? row.apps[0].id : "mios-folder-back")
            return
        }
        if (row.agentApp && !row.agentNative) {
            ex.status = row.agentReason || "Container launch not admitted"
            return
        }
        ex.dockRoot.launch(row.agentNative || row, rect)
    }
    function closeOrBack() {
        if (openFolder && !query) leaveFolder()
        else closeRequested()
    }
    property var selectedWindow: null
    property string status: ""
    property string pane: "apps"             // apps | services | swarm (Terminals launches the real emulator, no pane)
    readonly property bool portalPane: pane === "services" || pane === "swarm"
    property bool dragging: false            // a preview is being dragged onto a target chip
    // Height left for the window previews once search, targets, status, the tabs and one row of apps have theirs. On a
    // short output with the keyboard open the preview strip shrinks first (and hides below half its height), so the tabs
    // never end up under the keyboard.
    readonly property real previewRoom: col.height - searchRow.height - paneRow.height - theme.appTile - 3 * gap
        - (targetRow.visible ? targetRow.height + gap : 0) - (statusLine.visible ? statusLine.height + gap : 0)

    // ---- windows: every Hyprland window of this session, minimized (special workspaces) included ---------------------
    readonly property var windows: {
        if (!open || !DockConfig.previewsEnabled) return []
        const out = []
        for (const h of Hyprland.toplevels.values) {
            const o = h ? h.lastIpcObject : null
            if (!o || !o.address) continue
            const ws = o.workspace && o.workspace.name ? String(o.workspace.name) : ""
            const minimized = ws.startsWith("special:")
            if (DockConfig.previewsInclude === "minimized" && !minimized) continue
            const w = { address: DockLamp.normAddress(o.address), title: String(o.title || o.class || ""), appId: String(o.class || ""),
                        minimized: minimized, activated: !!h.activated, toplevel: h.wayland || null }
            if (ex.query && (w.title + " " + w.appId).toLowerCase().indexOf(ex.query) < 0) continue
            out.push(w)
        }
        return out.slice(0, DockConfig.previewMax)
    }
    function iconFor(appId) {
        const e = appId ? QS.DesktopEntries.heuristicLookup(appId) : null
        return e && e.icon ? e.icon : appId
    }
    function focusSection() {
        if (open && visible) (section === 4 ? paneRow : [search, targetRow, windowRow, appGrid][section]).forceActiveFocus()
    }
    onOpenChanged: if (open) {
        Hyprland.refreshToplevels(); targetsProc.refresh(); search.text = ""; openFolder = ""; selectedAppId = ""; section = 0; Qt.callLater(() => appGrid.positionViewAtBeginning())
        Qt.callLater(ex.focusSection)
    }
    onVisibleChanged: if (visible && open) Qt.callLater(ex.focusSection)

    // ---- targets ------------------------------------------------------------------------------------------------------
    property var targets: []
    property var methods: ({})
    Process {
        id: targetsProc
        command: [DockConfig.backend, "dock", "targets"]
        function refresh() { if (DockConfig.targetsEnabled && !running) running = true }
        stdout: StdioCollector {
            onStreamFinished: {
                try { const v = JSON.parse(text); ex.targets = v.targets || []; ex.methods = v.methods || ({}) }
                catch (e) { ex.targets = []; }
            }
        }
    }
    Timer { interval: DockConfig.targetsPollMs; running: ex.open && DockConfig.targetsEnabled; repeat: true; onTriggered: targetsProc.refresh() }
    function methodLabel(t) {
        const m = t && t.move ? t.move.method : "none"
        return m === "monitor-move" ? "moves live" : m === "relaunch" ? "relaunches" : m === "mesh-relaunch" ? "opens there" : m === "waypipe-relaunch" ? "relaunches remotely"
             : (t && t.kind === "mesh") ? "Portal only" : (t && t.stream) ? "streams only" : "unavailable"
    }
    Process {
        id: moveProc
        property string label: ""
        stdout: StdioCollector { id: moveOut }
        stderr: StdioCollector { id: moveErr }
        onExited: (code) => {
            ex.status = code === 0 ? ("Moved to " + moveProc.label) : (moveErr.text.trim() || ("Move to " + moveProc.label + " failed"))
            Hyprland.refreshToplevels()
            targetsProc.refresh()
        }
    }
    function moveTo(t) {
        if (!t || moveProc.running) return
        const machine = String(t.id).startsWith("mesh:") ? String(t.id).slice(5) : ""
        if (!ex.selectedWindow && machine) {
            ex.status = "Opening the desktops of " + t.label
            QS.Quickshell.execDetached(["mios-portal", "--desktops", machine])
            ex.closeRequested()
            return
        }
        if (!ex.selectedWindow) { ex.status = "Select a window first"; return }
        if (!t.move || t.move.method === "none" || t.available === false) { ex.status = t.label + ": " + ((t.move && t.move.note) || "cannot receive windows"); return }
        moveProc.label = t.label
        ex.status = "Moving to " + t.label + "…"
        moveProc.command = [DockConfig.backend, "dock", "move", "--target", String(t.id), "--address", String(ex.selectedWindow.address)]
        moveProc.running = true
    }

    Keys.onEscapePressed: ex.closeOrBack()
    Keys.onTabPressed: ex.section = ex.stepSection(1)
    Keys.onBacktabPressed: ex.section = ex.stepSection(-1)
    onSectionChanged: Qt.callLater(ex.focusSection)

    Column {
        id: col
        anchors.fill: parent
        anchors.bottomMargin: ex.oskShown ? DockConfig.oskHeight : 0
        spacing: ex.gap

        // search + keyboard toggle
        Item {
            id: searchRow
            width: parent.width
            height: ex.theme.appIcon
            TextInput {
                id: search
                anchors.left: parent.left
                anchors.right: oskToggle.left
                anchors.rightMargin: ex.gap
                anchors.verticalCenter: parent.verticalCenter
                color: ex.theme.fg
                selectionColor: ex.theme.accent
                selectedTextColor: ex.theme.fg
                font.family: ex.theme.fontFamily
                font.pixelSize: ex.theme.fontSize
                clip: true
                Text {
                    anchors.fill: parent
                    visible: !search.text
                    text: "Search apps and windows"
                    color: ex.theme.muted
                    font: search.font
                }
                Keys.onDownPressed: ex.section = 1
                onAccepted: if (appGrid.count > 0) ex.activateApp(appGrid.model[0], ex.tileRect(appGrid.itemAtIndex(0)))
            }
            Item {
                id: oskToggle
                visible: DockConfig.oskEnabled
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                width: visible ? height : 0
                height: parent.height
                GlassSurface {
                    anchors.fill: parent
                    radius: Glass.cornerFor(height)
                    color: (ex.oskShown || ex.dockKeyboardVisible) ? ex.theme.withAlpha(ex.theme.accent, ex.theme.selectionOpacity)
                         : oskHit.containsMouse ? ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity) : "transparent"
                }
                Text {
                    anchors.centerIn: parent
                    text: "\u{f030c}"            // keyboard glyph (Nerd Font)
                    color: ex.theme.fg
                    font.family: ex.theme.fontFamily
                    font.pixelSize: ex.theme.appIcon * 0.6
                }
                MouseArea { id: oskHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: ex.oskToggled() }
            }
        }

        // targets: a flat row of chips; each says how a move really happens
        ListView {
            id: targetRow
            visible: DockConfig.targetsEnabled && ex.targets.length > 0
            width: parent.width
            height: visible ? ex.theme.searchRowHeight : 0
            orientation: ListView.Horizontal
            spacing: ex.gap
            clip: true
            model: ex.targets
            keyNavigationEnabled: true
            Keys.onReturnPressed: ex.moveTo(ex.targets[currentIndex])
            Keys.onEnterPressed: ex.moveTo(ex.targets[currentIndex])
            Keys.onDownPressed: ex.section = 2
            Keys.onUpPressed: ex.section = 0
            delegate: Item {
                id: chip
                required property var modelData
                required property int index
                width: chipCol.implicitWidth + 2 * ex.gap
                height: targetRow.height
                readonly property bool usable: modelData.available !== false && modelData.move && modelData.move.method !== "none"
                GlassSurface {
                    anchors.fill: parent
                    radius: Glass.cornerFor(height)
                    color: (targetRow.activeFocus && targetRow.currentIndex === chip.index) || chipDrop.containsDrag
                           ? ex.theme.withAlpha(ex.theme.accent, ex.theme.selectionOpacity)
                           : chipHit.containsMouse ? ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity) : "transparent"
                }
                Column {
                    id: chipCol
                    anchors.centerIn: parent
                    Text {
                        text: chip.modelData.label
                        color: chip.usable ? ex.theme.fg : ex.theme.muted
                        font.family: ex.theme.fontFamily
                        font.pixelSize: ex.theme.smallFontSize
                    }
                    Text {
                        text: ex.methodLabel(chip.modelData)
                        color: ex.theme.muted
                        font.family: ex.theme.fontFamily
                        font.pixelSize: Math.max(DockConfig.labelMinFont, ex.theme.smallFontSize - 2)
                    }
                }
                MouseArea { id: chipHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: { targetRow.currentIndex = chip.index; ex.moveTo(chip.modelData) } }
                DropArea { id: chipDrop; anchors.fill: parent; keys: ["mios-dock-window"]; onDropped: drop => ex.moveTo(chip.modelData) }
            }
        }

        // windows: previews, minimized ones included; edge to edge, no frames
        ListView {
            id: windowRow
            visible: ex.windows.length > 0 && ex.previewRoom >= DockConfig.previewHeight / 2
            width: parent.width
            height: visible ? Math.min(DockConfig.previewHeight, ex.previewRoom) : 0
            orientation: ListView.Horizontal
            spacing: ex.gap
            clip: !ex.dragging
            model: ex.windows
            keyNavigationEnabled: true
            interactive: !ex.dragging
            onCurrentIndexChanged: if (activeFocus) ex.selectedWindow = ex.windows[currentIndex] || null
            onActiveFocusChanged: if (activeFocus) ex.selectedWindow = ex.windows[currentIndex] || null
            Keys.onReturnPressed: activateWindow(ex.windows[currentIndex])
            Keys.onEnterPressed: activateWindow(ex.windows[currentIndex])
            Keys.onMenuPressed: ex.section = 1
            Keys.onPressed: event => { if (event.key === Qt.Key_M) { ex.section = 1; event.accepted = true } }
            Keys.onDownPressed: ex.section = 4
            Keys.onUpPressed: ex.section = 1
            function activateWindow(w) {
                if (!w) return
                if (w.minimized) DockLamp.restore(w.address, "minimized", ex.dockRoot.dockWindow.rectForAddress(w.address))
                else if (w.toplevel) w.toplevel.activate()
                ex.closeRequested()
            }
            delegate: Item {
                id: wtile
                required property var modelData
                required property int index
                height: windowRow.height
                width: Math.round(height * 16 / 10)
                readonly property bool selected: ex.selectedWindow && ex.selectedWindow.address === modelData.address
                DockPreview {
                    id: pv
                    width: wtile.width          // not anchored: the drag moves it onto a target chip
                    height: wtile.height
                    z: drag.active ? 5 : 0
                    win: wtile.modelData
                    theme: ex.theme
                    icon: ex.iconFor(wtile.modelData.appId)
                    active: ex.open
                    focused: wtile.selected || (windowRow.activeFocus && windowRow.currentIndex === wtile.index)
                    Drag.active: drag.active
                    Drag.keys: ["mios-dock-window"]
                    Drag.hotSpot.x: width / 2
                    Drag.hotSpot.y: height / 2
                }
                DragHandler {
                    id: drag
                    target: pv
                    onActiveChanged: {
                        ex.dragging = active
                        if (active) ex.selectedWindow = wtile.modelData
                        else { pv.Drag.drop(); pv.x = 0; pv.y = 0 }
                    }
                }
                TapHandler {
                    acceptedButtons: Qt.LeftButton
                    onTapped: { if (wtile.selected) windowRow.activateWindow(wtile.modelData); else { ex.selectedWindow = wtile.modelData; windowRow.currentIndex = wtile.index } }
                }
                TapHandler {
                    acceptedButtons: Qt.RightButton
                    onTapped: { ex.selectedWindow = wtile.modelData; windowRow.currentIndex = wtile.index; ex.section = 1 }
                }
            }
        }

        Text {
            id: statusLine
            visible: ex.status !== ""
            width: parent.width
            text: ex.status
            textFormat: Text.PlainText
            elide: Text.ElideRight
            color: ex.theme.muted
            font.family: ex.theme.fontFamily
            font.pixelSize: ex.theme.smallFontSize
        }

        // panes: Services and Swarm render natively from PortalData; Terminals opens the configured terminal emulator
        FocusScope {
            id: paneRow
            readonly property var panes: [{id: "apps", label: "Apps"}, {id: "services", label: "Services"}, {id: "swarm", label: "Swarm"}, {id: "terminals", label: "Terminals"}]
            property int currentIndex: Math.max(0, panes.findIndex(p => p.id === ex.pane))
            width: parent.width
            height: ex.theme.smallFontSize * 2
            function activate(id) {
                if (id === "terminals") { if (AppLaunch.openTerminal("MiOS")) ex.closeRequested() }
                else ex.pane = id
            }
            Keys.onLeftPressed: currentIndex = Math.max(0, currentIndex - 1)
            Keys.onRightPressed: currentIndex = Math.min(panes.length - 1, currentIndex + 1)
            Keys.onReturnPressed: activate(panes[currentIndex].id)
            Keys.onEnterPressed: activate(panes[currentIndex].id)
            Keys.onSpacePressed: activate(panes[currentIndex].id)
            Keys.onUpPressed: ex.section = 2
            Keys.onDownPressed: ex.section = 3
            Row {
                spacing: ex.gap
                Repeater {
                    model: paneRow.panes
                    delegate: Item {
                        id: paneChip
                        required property var modelData
                        required property int index
                        readonly property bool focused: paneRow.activeFocus && paneRow.currentIndex === index
                        width: paneText.implicitWidth + 2 * ex.gap
                        height: paneRow.height
                        GlassSurface {
                            anchors.fill: parent
                            radius: Glass.cornerFor(height)
                            color: paneChip.focused ? ex.theme.withAlpha(ex.theme.accent, ex.theme.selectionOpacity)
                                 : ex.pane === paneChip.modelData.id ? ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity)
                                 : paneHit.containsMouse ? ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity) : "transparent"
                        }
                        Text {
                            id: paneText
                            anchors.centerIn: parent
                            text: paneChip.modelData.label
                            color: ex.theme.fg
                            font.family: ex.theme.fontFamily
                            font.pixelSize: ex.theme.smallFontSize
                        }
                        MouseArea {
                            id: paneHit
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: { paneRow.currentIndex = paneChip.index; paneRow.activate(paneChip.modelData.id) }
                        }
                    }
                }
            }
        }
        Loader {
            id: portalPaneLoader
            width: parent.width
            height: Math.max(0, col.height - y)
            active: ex.open && ex.portalPane
            visible: active
            sourceComponent: ex.pane === "swarm" ? swarmPane : servicesPane
        }
        Component { id: servicesPane; ServicesView { portal: portalData; theme: ex.theme } }
        Component { id: swarmPane; SwarmView { portal: portalData; theme: ex.theme } }

        // apps
        GridView {
            id: appGrid
            visible: !ex.portalPane
            width: Math.max(ex.theme.appTile, Math.floor(parent.width / ex.theme.appTile) * ex.theme.appTile)
            anchors.horizontalCenter: parent.horizontalCenter
            // Whole rows only: a row cut at the bottom edge showed labels sliced through above the keyboard (PS5, Dec 22).
            // Scrolling, by keys or by a flick, stops on a row.
            height: ex.portalPane ? 0 : Math.floor(Math.max(0, col.height - y) / cellHeight) * cellHeight
            cellWidth: ex.theme.appTile
            cellHeight: ex.theme.appTile
            snapMode: GridView.SnapToRow
            clip: true
            keyNavigationEnabled: true
            model: ex.appRows
            onCurrentIndexChanged: {
                if (!ex.modelRefreshing) ex.selectedAppId = currentIndex >= 0 && currentIndex < ex.appRows.length ? ex.appRows[currentIndex].id : ""
            }
            Keys.onReturnPressed: ex.activateSelected()
            Keys.onEnterPressed: ex.activateSelected()
            Keys.onSpacePressed: ex.activateSelected()
            Keys.onPressed: event => { if (event.key === Qt.Key_Backspace && ex.openFolder && !ex.query) { ex.closeOrBack(); event.accepted = true } }
            Keys.onUpPressed: event => { if (currentIndex < Math.floor(width / cellWidth)) ex.section = 4; else moveCurrentIndexUp() }
            delegate: Item {
                id: tile
                required property var modelData
                required property int index
                width: appGrid.cellWidth
                height: appGrid.cellHeight
                readonly property bool focused: appGrid.activeFocus && appGrid.currentIndex === index
                readonly property bool starred: !modelData.folder && !modelData.folderBack && DockLamp.isStarred(modelData)
                readonly property bool labelTruncated: label.truncated
                readonly property real labelPixelSize: label.fontInfo.pixelSize
                readonly property int labelLines: label.lineCount
                GlassSurface {
                    anchors.fill: parent
                    radius: Glass.cornerFor(Math.min(width, height))
                    color: tile.focused ? ex.theme.withAlpha(ex.theme.accent, ex.theme.selectionOpacity)
                         : tileHit.containsMouse ? ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity) : "transparent"
                }
                Image {
                    id: tileIcon
                    anchors.top: parent.top
                    anchors.topMargin: ex.gap / 2
                    anchors.horizontalCenter: parent.horizontalCenter
                    width: ex.theme.appIcon
                    height: width
                    source: tile.modelData.folder ? "" : DockLamp.iconSource(tile.modelData)
                    opacity: (tile.modelData.meshService && tile.modelData.meshState !== "online") ? 0.45 : (tile.modelData.agentApp && !tile.modelData.agentNative ? 0.85 : 1)
                    fillMode: Image.PreserveAspectFit
                }
                GlassSurface {
                    id: folderPreview
                    visible: !!tile.modelData.folder
                    anchors.fill: tileIcon
                    radius: Glass.cornerFor(Math.min(width,height))
                    color: ex.theme.withAlpha(ex.theme.accent, ex.theme.hoverOpacity)
                    Grid {
                        anchors.fill: parent
                        anchors.margins: Glass.hairline
                        columns: DockConfig.folderPreviewColumns
                        rowSpacing: Glass.hairline
                        columnSpacing: Glass.hairline
                        readonly property real miniSize: Math.max(1, (width - (columns - 1) * columnSpacing) / columns)
                        Repeater {
                            model: tile.modelData.folder ? tile.modelData.apps.slice(0, DockConfig.folderPreviewColumns * DockConfig.folderPreviewColumns) : []
                            delegate: Image {
                                required property var modelData
                                width: parent.miniSize
                                height: width
                                source: DockLamp.iconSource(modelData)
                                fillMode: Image.PreserveAspectFit
                            }
                        }
                    }
                }
                Text {
                    visible: tile.starred
                    anchors.top: parent.top
                    anchors.right: parent.right
                    anchors.margins: ex.gap / 2
                    text: "★"
                    color: ex.theme.cursor
                    font.pixelSize: ex.theme.smallFontSize
                }
                // The full name on up to label_lines lines, shrunk (not cut) to fit; the tooltip carries it whole.
                Text {
                    id: label
                    anchors.top: tileIcon.bottom
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.bottom: parent.bottom
                    anchors.leftMargin: Glass.hairline * 2
                    anchors.rightMargin: Glass.hairline * 2
                    text: tile.modelData.folder ? tile.modelData.name + " (" + tile.modelData.apps.length + ")" : tile.modelData.agentApp ? tile.modelData.name + (tile.modelData.agentNative ? " · Native" : " · Preview") : tile.modelData.name
                    textFormat: Text.PlainText
                    horizontalAlignment: Text.AlignHCenter
                    verticalAlignment: Text.AlignTop
                    wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                    maximumLineCount: DockConfig.labelLines
                    fontSizeMode: Text.Fit
                    minimumPixelSize: DockConfig.labelMinFont
                    font.pixelSize: ex.theme.smallFontSize
                    font.family: ex.theme.fontFamily
                    elide: Text.ElideRight
                    color: ex.theme.fg
                }
                MouseArea {
                    id: tileHit
                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton | Qt.RightButton
                    onClicked: mouse => {
                        const rect = ex.tileRect(tile)
                        if (mouse.button === Qt.RightButton) {
                            if (!tile.modelData.folder && !tile.modelData.folderBack && (!tile.modelData.agentApp || tile.modelData.agentNative))
                                ex.dockRoot.openAppMenu(tile.modelData.agentNative || tile.modelData, tile, rect)
                            return
                        }
                        ex.activateApp(tile.modelData, rect)
                    }
                }
                Timer { id: tipDelay; interval: DockConfig.tooltipDelay; running: tileHit.containsMouse || tile.focused; onTriggered: tip.show(tile) }
                Connections { target: tileHit; function onContainsMouseChanged() { if (!tileHit.containsMouse && !tile.focused) tip.hideFor(tile) } }
                onFocusedChanged: if (!focused && !tileHit.containsMouse) tip.hideFor(tile)
            }
        }
    }

    // One tooltip for the grid: the full app name above the hovered or focused tile, kept inside the panel.
    GlassSurface {
        id: tip
        property var owner: null
        visible: owner !== null
        z: 10
        width: Math.min(ex.width, tipText.implicitWidth + 2 * ex.gap)
        height: tipText.implicitHeight + ex.gap
        radius: Glass.cornerFor(height)
        color: ex.theme.withAlpha(ex.theme.bg, ex.theme.notificationOpacity)
        function show(t) {
            owner = t
            const p = t.mapToItem(ex, t.width / 2, 0)
            x = Math.max(0, Math.min(ex.width - width, p.x - width / 2))
            y = Math.max(0, p.y - height)
        }
        function hideFor(t) { if (owner === t) owner = null }
        Text {
            id: tipText
            anchors.centerIn: parent
            width: Math.min(implicitWidth, ex.width - 2 * ex.gap)
            text: tip.owner ? tip.owner.modelData.name + (tip.owner.modelData.agentApp ? "\n" + (tip.owner.modelData.agentNative ? "Native launch available; " : "") + tip.owner.modelData.agentReason : "") : ""
            textFormat: Text.PlainText
            wrapMode: Text.WordWrap
            color: ex.theme.fg
            font.family: ex.theme.fontFamily
            font.pixelSize: ex.theme.fontSize
        }
    }

    VirtualKeyboard {
        id: oskKeyboard
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        height: DockConfig.oskHeight
        visible: ex.oskShown
        theme: ex.theme
        targetInput: search.activeFocus ? search : null
    }

    // Controller / scripted navigation (mios-inputd quickshell: actions): `quickshell ipc call dock <fn>`.
    IpcHandler {
        target: "dock"
        enabled: ex.open
        function next(): void { ex.section = ex.stepSection(1) }
        function previous(): void { ex.section = ex.stepSection(-1) }
        function osk(): void { ex.oskToggled() }
        function state(): string {
            return JSON.stringify({ open: ex.open, section: ex.section, windows: ex.windows.length, targets: ex.targets.map(t => t.id),
                                    selected: ex.selectedWindow ? ex.selectedWindow.address : "", pane: ex.pane, paneFocus: paneRow.activeFocus ? paneRow.currentIndex : -1, osk: ex.oskShown, status: ex.status,
                                    width: ex.width, height: ex.height })
        }
        function select(address: string): void {
            const i = ex.windows.findIndex(w => w.address === DockLamp.normAddress(address))
            if (i >= 0) { ex.selectedWindow = ex.windows[i]; windowRow.currentIndex = i }
        }
        function move(target: string): void { ex.moveTo(ex.targets.find(t => t.id === target)) }
        // Every visible app label: its name, lines used, the font it was fitted to and whether it is still cut.
        function labels(): string {
            const out = []
            for (let i = 0; i < appGrid.count; i++) {
                const it = appGrid.itemAtIndex(i)
                if (it) out.push({ name: it.modelData.name, lines: it.labelLines, px: it.labelPixelSize, truncated: it.labelTruncated })
            }
            return JSON.stringify(out)
        }
        function focusApp(index: int): void { ex.section = 3; appGrid.currentIndex = index }
        function tooltip(): string { return tip.owner ? tip.owner.modelData.name : "" }
    }
}
