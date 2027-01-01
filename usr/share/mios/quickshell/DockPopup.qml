// AI-hint: Glass overlay popups for the MiOS Dock & App Drawer (Sidebar.qml):
//   1. Live Window Preview Popup (previewWindow): triggered on long-highlight (~400ms hover) over any dock icon
//      that has open or minimized windows. Renders each window flat and edge to edge through DockPreview.qml (capture-safe:
//      only mapped windows on a live output; minimized windows on special:minimized included), with window title, Open/Minimized status pill,
//      click-to-activate/restore, minimize/restore button, and close button.
//   2. Right-Click Context Menu Popup (menuWindow): triggered on right-click on any dock icon, minimized tile,
//      starred/favourite app, or app drawer entry. Provides options to Pin/Remove Pin from Dock, Star/Favourite or
//      Remove Star/Favourite, Move Left/Right, Re-organize/Manage Pins & Favourites (long-click/touch+hold mode),
//      launch, pin, favourite, minimize, restore into the current workspace, and close. OS and shader controls live in the topbar.
// AI-related: usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/DockLamp.qml,
// usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/Emerge.qml, usr/share/mios/quickshell/NotifModel.qml
pragma ComponentBehavior: Bound
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io
import Quickshell.Wayland

QS.Scope {
    id: popups
    required property var screen
    required property Theme theme
    required property var dockRoot
    readonly property var shellState: dockRoot.shellState || ({})
    readonly property var remoteStats: shellState.rdpStats || ({})
    readonly property bool remoteAttached: shellState.remoteAttached === true
    readonly property var remoteScreen: QS.Quickshell.screens.find(s => s.name === remoteStats.output) || null
    property string previewSettingsAddress: ""
    property bool pipEnabled: false
    property string pipError: ""
    property var pipTarget: null
    function refreshPip() {
        pipEnabled = false
        pipError = ""
        pipTarget = DockLamp.windowInfo(previewSettingsAddress)
        if (!pipTarget || phonePreview) return
        const tags = pipTarget.tags || []
        pipEnabled = tags.some(t => String(t).replace(/\*$/, "") === "mios-pip-managed")
    }
    onPreviewSettingsAddressChanged: refreshPip()
    function togglePip() {
        if (!previewOpen || !previewSettingsAddress || pipControl.running || !pipTarget) return
        const address = String(pipTarget.address || "")
        const pid = Number(pipTarget.pid || 0)
        const stable = String(pipTarget.stableId || "")
        if (!/^0x[0-9a-f]+$/i.test(address) || pid <= 0 || !/^[0-9a-f]+$/i.test(stable)) {
            pipError = "Native window identity unavailable"
            return
        }
        pipError = ""
        pipControl.command = ["/usr/bin/mios-pip-gravity", "toggle", "--window", address, "--pid", String(pid), "--stable-id", stable]
        pipControl.running = true
    }
    Process {
        id: pipControl
        stdout: StdioCollector {
            onStreamFinished: {
                try { const result = JSON.parse(text); if (result.address === popups.previewSettingsAddress) popups.pipEnabled = result.pip === true }
                catch (e) { popups.pipError = "Could not read native PiP state" }
            }
        }
        stderr: StdioCollector { onStreamFinished: if (text.trim()) popups.pipError = text.trim() }

    }
    property bool previewPinned: false
    readonly property bool phonePreview: previewSourceKind === "phone"
    readonly property var selectedShaderPane: typeof shellState.shaderPane === "function" ? shellState.shaderPane(previewSettingsAddress) : null
    function phoneWindows() {
        return [{title: remoteAttached ? String((remoteStats.client || {}).peer || "Remote device") : "No device connected",
                 address: "", minimized: false, activated: remoteAttached, toplevel: remoteScreen}]
    }
    onRemoteScreenChanged: if (phonePreview) previewWindows = phoneWindows()
    onRemoteAttachedChanged: if (phonePreview) previewWindows = phoneWindows()
    function showPhone(rect, pinned) {
        showPreview({title: "Phone", icon: "phone-symbolic", windows: phoneWindows(), rect: rect,
                     sourceKind: "phone", pinned: pinned})
    }

    // A touch-sized square button on the dock glass: a glyph, a hover fill (error tint when destructive).
    component CardButton: GlassSurface {
        id: cb
        property string glyph: ""
        property bool destructive: false
        property bool selected: false
        signal triggered()
        width: popups.touch
        height: popups.touch
        color: cbHit.containsMouse || cb.selected
            ? popups.theme.withAlpha(cb.destructive ? popups.theme.error : popups.theme.accent, popups.theme.hoverOpacity)
            : "transparent"
        Text {
            anchors.centerIn: parent
            text: cb.glyph
            color: cb.destructive && cbHit.containsMouse ? popups.theme.error : popups.theme.fg
            font.family: popups.theme.fontFamily
            font.pixelSize: popups.theme.fontSize
        }
        MouseArea { id: cbHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: cb.triggered() }
    }

    // The quiet heading over one group of controls (popups group their controls by what they act on).
    component SectionLabel: Text {
        width: parent.width
        height: implicitHeight + Glass.inset
        verticalAlignment: Text.AlignBottom
        leftPadding: Glass.gap
        textFormat: Text.PlainText
        color: popups.theme.muted
        font.family: popups.theme.fontFamily
        font.pixelSize: popups.theme.smallFontSize
        font.capitalization: Font.AllUppercase
        font.letterSpacing: 1
    }

    component PreviewAction: GlassSurface {
        id: action
        property string label: ""
        signal triggered()
        width: parent.width
        height: popups.touch
        color: actionHit.containsMouse ? popups.theme.withAlpha(popups.theme.accent, popups.theme.hoverOpacity) : "transparent"
        Text {
            anchors.fill: parent; anchors.leftMargin: Glass.gap; anchors.rightMargin: Glass.gap
            text: action.label; textFormat: Text.PlainText; elide: Text.ElideRight
            verticalAlignment: Text.AlignVCenter
            font.family: popups.theme.fontFamily; font.pixelSize: popups.theme.smallFontSize
            color: action.enabled ? popups.theme.fg : popups.theme.muted
        }
        MouseArea { id: actionHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: action.triggered() }
    }

    readonly property real ui: screen ? Mobile.uiScale(screen.name) : 1
    // A nested phone or web output can change enclosure before Qt refreshes the screen.
    readonly property real screenW: dockRoot.viewportWidth > 0 ? dockRoot.viewportWidth : (screen ? screen.width : 0)
    readonly property real screenH: dockRoot.viewportHeight > 0 ? dockRoot.viewportHeight : (screen ? screen.height : 0)
    readonly property int edge: Math.round(Math.max(Glass.gap, theme.edgeMargin) * ui)
    readonly property int topLimit: Math.round((theme.topHeight + 2 * theme.edgeMargin) * ui)
    readonly property int dockTotalH: Math.round(((dockRoot.dockWindow ? dockRoot.dockWindow.compactHeight : theme.dockHeight) + 2 * Glass.gap) * ui)
    readonly property int bottomLimit: Math.max(topLimit + 1, screenH - dockTotalH)
    readonly property int availableWidth: Math.max(1, Math.floor((screenW - 2 * edge) / ui))
    // Start and finish at rest on both paths. One curve owns the return, even on reversal.
    readonly property var tileSpline: DockConfig.spline(DockConfig.table, "popup_curve", [0.37, 0, 0.63, 1, 1, 1])
    readonly property real popupStepMs: Math.max(0, DockConfig.num(DockConfig.table, "popup_max_step_ms", 18))
    readonly property int popupMs: DockConfig.motionDuration(theme.topbar.popup_ms !== undefined ? theme.topbar.popup_ms : 200)

    function originFor(rect) {
        if (Array.isArray(rect) && rect.length === 4 && rect.every(v => typeof v === "number" && isFinite(v))
                && !(rect[0] === 0 && rect[1] === 0 && rect[2] <= 48 && rect[3] <= 48)) {
            const x = rect[0] - dockRoot.monX, y = rect[1] - dockRoot.monY
            const left = Math.max(0, Math.floor(x)), top = Math.max(0, Math.floor(y))
            const right = Math.min(screenW, Math.ceil(x + rect[2])), bottom = Math.min(screenH, Math.ceil(y + rect[3]))
            if (right > left && bottom > top) return Qt.rect(left, top, right - left, bottom - top)
        }
        // A stale slot after a monitor handoff must never send the glass to the remote origin.
        const size = Math.max(1, Math.min(screenW, screenH - edge, Math.round(theme.dockHeight * ui)))
        return Qt.rect(Math.round((screenW - size) / 2), Math.max(0, screenH - edge - size), size, size)
    }

    function place(origin, mw, mh, drawer) {
        // Prefer above the trigger. A drawer tile close to the HUD opens downwards.
        // Constrain the viewport instead of shrinking a touch target or obscuring its source.
        const above = Math.min(bottomLimit, origin.y - edge)
        const below = origin.y + origin.height + edge
        const down = drawer && above - topLimit < mh && bottomLimit - below > above - topLimit
        const height = Math.max(1, Math.min(mh, down ? bottomLimit - below : above - topLimit))
        const menuX = Math.max(Math.round(theme.edgeMargin * ui), Math.min(screenW - mw - edge, Math.round(origin.x + (origin.width - mw) / 2)))
        const menuY = Math.max(Math.round((theme.topHeight + 2 * theme.edgeMargin) * ui), down ? below : above - height)
        return Qt.rect(Math.max(edge, menuX), menuY, mw, height)
    }

    // HUD and dock use the same bounded glass envelope, input mask and timing.
    // ---- Live Window Preview state (long-highlight on dock icon with open/minimized windows) -----------------------
    property bool previewOpen: false
    property bool previewHovered: false
    property var previewEntry: null
    property string previewTitle: ""
    property string previewIcon: ""
    property var previewWindows: []
    property var previewTargetRect: [0, 0, 48, 48]
    property string previewSourceKind: "icon"

    // Preview settings grow upward from the same bottom edge after the main reveal.
    // Reserve the full height once, then move only the clip while the rows stay laid out.
    readonly property int cardWidth: Math.max(3 * touch + 4 * Glass.inset, Math.min(DockConfig.previewCardWidth, availableWidth - 2 * Glass.panelPad))
    readonly property real touch: Glass.touchTarget
    readonly property int cardHeight: Math.round(cardWidth * 10 / 16) + touch
    readonly property int previewW: Math.min(availableWidth, Math.max(1, previewWindows.length) * (cardWidth + Glass.gap) - Glass.gap + 2 * Glass.panelPad)
    readonly property int previewBaseH: cardHeight + Glass.bar + Glass.inset + 2 * Glass.panelPad
    readonly property int detailsH: previewSettingsColumn.implicitHeight + Glass.inset
    readonly property bool detailsWanted: phonePreview || previewSettingsAddress !== ""
    property real detailsProgress: 0
    readonly property real previewH: previewBaseH + detailsH * detailsProgress
    readonly property real envelopeH: previewBaseH + ((detailsWanted || detailsProgress > 0) ? detailsH : 0)
    property var nextPreview: null

    function syncDetails() {
        const goal = detailsWanted ? 1 : 0
        detailsMotion.stop()
        if (!previewWin || !previewWin.open || previewWin.progress < 1 || popupMs === 0) {
            detailsProgress = goal
            return
        }
        if (detailsProgress === goal) return
        detailsMotion.to = goal
        detailsMotion.duration = Math.max(1, Math.round(popupMs * Math.abs(goal - detailsProgress)))
        detailsMotion.start()
    }
    onDetailsWantedChanged: syncDetails()
    onPopupMsChanged: if (popupMs === 0 && detailsMotion) syncDetails()
    NumberAnimation {
        id: detailsMotion
        target: popups
        property: "detailsProgress"
        easing.type: Easing.BezierSpline
        easing.bezierCurve: popups.tileSpline
    }

    function showPreview(opts) {
        if (!opts || !Array.isArray(opts.windows) || !opts.windows.length || opts.windows.some(w => !w)) {
            hidePreviewImmediate()
            return
        }
        // A hover timer must not take focus back from a context menu.
        if (menuOpen && !opts.pinned) return
        menuOpen = false
        previewDismissTimer.stop()
        nextPreview = null
        const kind = opts.sourceKind || "icon"
        const same = kind === previewSourceKind && ((opts.entry && previewEntry === opts.entry)
            || kind === "phone" || (!opts.entry && !previewEntry && opts.windows[0].address
                && previewWindows.length && opts.windows[0].address === previewWindows[0].address))
        if ((previewOpen || previewWin.shown) && same) {
            // Re-entering the same tile should not rebuild healthy capture views.
            if (previewWindows.length !== opts.windows.length || opts.windows.some((w, i) => {
                    const old = previewWindows[i]
                    return old.address !== w.address || old.title !== w.title || old.minimized !== w.minimized
                        || old.activated !== w.activated || old.toplevel !== w.toplevel
                })) previewWindows = opts.windows
            if (opts.pinned) previewPinned = true
            if (opts.settingsAddress) previewSettingsAddress = opts.settingsAddress
            previewOpen = true
            return
        }
        if (previewWin.shown) {
            // Do not teleport a visible preview to the next tile. Keep only the latest intent.
            nextPreview = opts
            previewOpen = false
            previewHovered = false
            previewPinned = false
            return
        }
        previewSourceKind = kind
        previewSettingsAddress = opts.settingsAddress || ""
        previewPinned = opts.pinned === true
        previewEntry = opts.entry || null
        previewTitle = String(opts.title || (opts.entry ? opts.entry.name : "") || "Window")
        previewIcon = String(opts.icon || (opts.entry ? opts.entry.icon : "") || "")
        previewWindows = opts.windows
        previewTargetRect = opts.rect || [0, 0, 48, 48]
        previewSettingsColumn.forceLayout()
        previewGlass.contentY = 0
        cardsViewport.contentX = 0
        previewOpen = true
    }

    function finishPreview() {
        if (previewOpen || previewWin.shown) return
        previewSettingsAddress = ""
        const next = nextPreview
        nextPreview = null
        if (next && (next.pinned || dockRoot.tilePreviewHold)) showPreview(next)
    }

    function scheduleHidePreview() {
        previewDismissTimer.restart()
    }

    function hidePreviewImmediate() {
        previewDismissTimer.stop()
        nextPreview = null
        previewOpen = false
        previewHovered = false
        previewPinned = false
        if (!previewWin.shown) finishPreview()
    }

    Timer {
        id: previewDismissTimer
        interval: DockConfig.previewDismissMs
        repeat: false
        onTriggered: {
            if (!popups.previewPinned && !popups.previewHovered && !popups.dockRoot.tilePreviewHold) {
                popups.hidePreviewImmediate()
            }
        }
    }

    // ---- Right-Click Context Menu state ----------------------------------------------------------------------------
    property bool menuOpen: false
    property var menuEntry: null
    property string menuAppId: ""
    property string menuTitle: ""
    property string menuIcon: ""
    property bool menuFromDrawer: false
    property var menuWindows: []
    property var menuRect: [0, 0, 48, 48]
    property string menuSourceKind: "icon"

    readonly property bool menuIsPinned: menuAppId !== "" && DockLamp.isPinned(menuAppId, theme.dockPinned)
    readonly property bool menuIsStarred: menuAppId !== "" && DockLamp.isStarred(menuAppId)
    readonly property var menuFirstRunning: {
        for (let i = 0; i < menuWindows.length; i++) {
            if (menuWindows[i] && !menuWindows[i].minimized) return menuWindows[i]
        }
        return null
    }
    readonly property var menuFirstMinimized: {
        for (let i = 0; i < menuWindows.length; i++) {
            if (menuWindows[i] && menuWindows[i].minimized) return menuWindows[i]
        }
        return null
    }
    readonly property string menuTargetAddress: {
        if (menuFirstRunning && menuFirstRunning.address) return menuFirstRunning.address
        if (menuFirstMinimized && menuFirstMinimized.address) return menuFirstMinimized.address
        return ""
    }

    function openContextMenu(opts) {
        if (!opts) return
        hidePreviewImmediate()
        menuEntry = opts.entry || null
        const rawId = String(opts.appId || (opts.entry ? (opts.entry.id || opts.entry.appId) : "") || "")
        menuAppId = menuEntry && menuEntry.runtimeOnly ? "" : DockLamp.canonAppId(rawId)
        menuTitle = String(opts.title || (opts.entry ? opts.entry.name : "") || menuAppId || "Application")
        menuIcon = String(opts.icon || (opts.entry ? opts.entry.icon : "") || menuAppId)
        menuWindows = Array.isArray(opts.windows) ? opts.windows : []
        menuRect = Array.isArray(opts.rect) && opts.rect.length === 4 ? opts.rect : [0, 0, 48, 48]
        menuFromDrawer = opts.sourceKind === "drawer"
        menuSourceKind = opts.sourceKind === "minimized" ? "minimized" : "icon"
        menuContentCol.forceLayout()
        menuViewport.contentY = 0
        menuOpen = true
    }

    function closeContextMenu() {
        menuOpen = false
    }

    // ---- 1. Live Window Preview PanelWindow ------------------------------------------------------------------------
    MeltPopup {
        id: previewWin
        screen: popups.screen
        theme: popups.theme
        trigger: null
        duration: popups.popupMs
        motionSpline: popups.tileSpline
        maxStepMs: popups.popupStepMs
        panelWidth: toScreenRect.width
        panelHeight: bodyHeight
        triggerRadius: Glass.corner(Math.min(sourceRect.width, sourceRect.height))
        open: popups.previewOpen && popups.previewWindows.length > 0 && !menuWin.shown
        WlrLayershell.keyboardFocus: open && popups.previewPinned ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
        readonly property int winW: Math.round(popups.previewW * popups.ui)
        readonly property int winH: Math.round(bodyHeight)
        sourceRect: popups.originFor(popups.previewTargetRect)
        toScreenRect: popups.place(sourceRect, winW, Math.round(popups.envelopeH * popups.ui), false)
        bodyHeight: Math.min(toScreenRect.height, Math.round(popups.previewH * popups.ui))
        onOpenChanged: if (!open) detailsMotion.stop()
        onProgressChanged: if (progress >= 1 && open && !detailsMotion.running) popups.syncDetails()
        onShownChanged: if (!shown) Qt.callLater(popups.finishPreview)
        HyprlandFocusGrab {
            windows: [previewWin, popups.dockRoot.dockWindow]
            active: previewWin.open && popups.previewPinned
            onCleared: if (previewWin.open) popups.hidePreviewImmediate()
        }
        Item {
            width: popups.previewW
            height: previewWin.bodyHeight / popups.ui
            scale: popups.ui
            transformOrigin: Item.TopLeft
            enabled: previewWin.open
            focus: previewWin.open && popups.previewPinned
            Keys.onEscapePressed: popups.hidePreviewImmediate()

            Flickable {
                id: previewGlass
                anchors.fill: parent
                contentWidth: width
                contentHeight: popups.previewH
                interactive: contentHeight > height
                boundsBehavior: Flickable.StopAtBounds
                clip: true

                HoverHandler {
                    onHoveredChanged: {
                        popups.previewHovered = hovered
                        if (hovered) previewDismissTimer.stop()
                        else popups.scheduleHidePreview()
                    }
                }

                Column {
                    x: Glass.panelPad
                    y: Glass.panelPad
                    width: Math.max(1, previewGlass.width - 2 * Glass.panelPad)
                    enabled: previewWin.progress >= 1
                    spacing: Glass.inset

                    // Header row: App icon + App title + window count badge
                    Row {
                        width: parent.width
                        height: Glass.bar
                        spacing: Glass.gap

                        Image {
                            width: Glass.control
                            height: Glass.control
                            anchors.verticalCenter: parent.verticalCenter
                            visible: popups.previewIcon !== ""
                            source: popups.previewIcon ? QS.Quickshell.iconPath(popups.previewIcon, true) : ""
                            fillMode: Image.PreserveAspectFit
                        }
                        Text {
                            width: Math.max(1, parent.width - (popups.previewIcon !== "" ? Glass.control + Glass.gap : 0))
                            textFormat: Text.PlainText
                            anchors.verticalCenter: parent.verticalCenter
                            text: popups.phonePreview ? "Phone" : popups.previewTitle + " (" + popups.previewWindows.length + ")"
                            color: popups.theme.fg
                            font.family: popups.theme.fontFamily
                            font.pixelSize: popups.theme.fontSize
                            font.bold: true
                            elide: Text.ElideRight
                        }
                    }

                    // Row of live window preview cards
                    Flickable {
                        id: cardsViewport
                        width: parent.width
                        height: popups.cardHeight
                        contentWidth: previewCardsRow.implicitWidth
                        contentHeight: height
                        interactive: contentWidth > width
                        boundsBehavior: Flickable.StopAtBounds
                        clip: true
                        Row {
                            id: previewCardsRow
                            height: popups.cardHeight
                            spacing: Glass.gap

                            Repeater {
                                model: popups.previewWindows
                                delegate: GlassSurface {
                                    id: winCard
                                    required property var modelData
                                    required property int index
                                    readonly property bool inView: x < cardsViewport.contentX + cardsViewport.width
                                        && x + width > cardsViewport.contentX
                                    width: popups.cardWidth
                                    height: popups.cardHeight
                                    // Flat (dock-hud): no frame, border or inset -- the window fills its card; hover is a fill.
                                    radius: Glass.inner(Glass.panelRadius(popups.previewW, popups.previewH), Glass.panelPad)
                                    color: cardMouse.containsMouse
                                        ? popups.theme.withAlpha(popups.theme.accent, popups.theme.hoverOpacity)
                                        : "transparent"
                                    clip: true

                                    Column {
                                        anchors.fill: parent
                                        spacing: 0

                                        // Card title bar: state dot, title, then three touch-sized buttons (options, minimize or
                                        // restore, close). Minimal: no text badge -- the dot's colour is the state.
                                        Item {
                                            width: parent.width
                                            height: popups.touch

                                            Rectangle {
                                                id: stateDot
                                                anchors.left: parent.left
                                                anchors.leftMargin: Glass.inset
                                                anchors.verticalCenter: parent.verticalCenter
                                                width: Glass.inset; height: width; radius: width / 2
                                                color: popups.phonePreview ? (popups.remoteAttached ? popups.theme.success : popups.theme.muted)
                                                     : winCard.modelData.minimized ? popups.theme.warning
                                                     : winCard.modelData.activated ? popups.theme.cursor : popups.theme.success
                                            }

                                            Text {
                                                anchors.left: stateDot.right
                                                anchors.leftMargin: Glass.inset
                                                anchors.right: cardActions.left
                                                anchors.rightMargin: Glass.inset
                                                anchors.verticalCenter: parent.verticalCenter
                                                textFormat: Text.PlainText
                                                text: winCard.modelData.title || popups.previewTitle
                                                color: popups.theme.fg
                                                font.family: popups.theme.fontFamily
                                                font.pixelSize: popups.theme.smallFontSize
                                                elide: Text.ElideRight
                                            }

                                            Row {
                                                id: cardActions
                                                anchors.right: parent.right
                                                anchors.verticalCenter: parent.verticalCenter
                                                z: 3
                                                CardButton {
                                                    visible: !popups.phonePreview
                                                    glyph: "⋯"
                                                    selected: popups.previewSettingsAddress === winCard.modelData.address
                                                    onTriggered: {
                                                        popups.previewSettingsAddress = popups.previewSettingsAddress === winCard.modelData.address ? "" : winCard.modelData.address
                                                        popups.previewPinned = true
                                                    }
                                                }
                                                CardButton {
                                                    visible: !popups.phonePreview
                                                    glyph: winCard.modelData.minimized ? "▴" : "▾"
                                                    onTriggered: {
                                                        if (winCard.modelData.minimized && winCard.modelData.address) {
                                                            DockLamp.restore(winCard.modelData.address, popups.previewSourceKind, popups.previewTargetRect)
                                                        } else if (winCard.modelData.address) {
                                                            DockLamp.minimize(winCard.modelData.address)
                                                        }
                                                        popups.hidePreviewImmediate()
                                                    }
                                                }
                                                CardButton {
                                                    visible: !popups.phonePreview
                                                    glyph: "×"
                                                    destructive: true
                                                    onTriggered: {
                                                        if (winCard.modelData.address) {
                                                            DockLamp.closeWindow(winCard.modelData.address)
                                                        } else if (winCard.modelData.toplevel && typeof winCard.modelData.toplevel.close === "function") {
                                                            winCard.modelData.toplevel.close()
                                                        }
                                                        popups.hidePreviewImmediate()
                                                    }
                                                }
                                            }
                                        }

                                        // The window's rendered output, capture-safe and edge to edge (DockPreview.qml).
                                        // The phone card shows the remote display output (an output capture, not a window).
                                        ScreencopyView {
                                            visible: popups.phonePreview
                                            width: parent.width
                                            height: visible ? parent.height - popups.touch : 0
                                            captureSource: popups.phonePreview && previewWin.open && winCard.inView && winCard.modelData.toplevel ? winCard.modelData.toplevel : null
                                            live: captureSource !== null
                                            paintCursor: false
                                            constraintSize: Qt.size(width, height)
                                        }
                                        DockPreview {
                                            visible: !popups.phonePreview
                                            width: parent.width
                                            height: visible ? parent.height - popups.touch : 0
                                            win: winCard.modelData
                                            theme: popups.theme
                                            icon: popups.previewIcon
                                            active: previewWin.open && !popups.phonePreview && winCard.inView
                                            focused: winCard.modelData.activated === true
                                            showTitle: false
                                        }
                                    }

                                    MouseArea {
                                        id: cardMouse
                                        anchors.fill: parent
                                        anchors.topMargin: popups.touch
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: {
                                            if (popups.phonePreview) return
                                            if (winCard.modelData.minimized && winCard.modelData.address) {
                                                DockLamp.restore(winCard.modelData.address, popups.previewSourceKind, popups.previewTargetRect)
                                            } else if (winCard.modelData.toplevel && typeof winCard.modelData.toplevel.activate === "function") {
                                                winCard.modelData.toplevel.activate()
                                            } else if (winCard.modelData.address) {
                                                DockLamp.restore(winCard.modelData.address, popups.previewSourceKind, popups.previewTargetRect)
                                            }
                                            popups.hidePreviewImmediate()
                                        }
                                    }
                                }
                            }
                        }
                    }

                    Column {
                        id: previewSettingsColumn
                        width: parent.width
                        spacing: Glass.gap / 2
                        opacity: popups.detailsProgress
                        enabled: popups.detailsWanted && popups.detailsProgress >= 1
                        Text {
                            visible: popups.phonePreview
                            width: parent.width; wrapMode: Text.Wrap; textFormat: Text.PlainText
                            font.family: popups.theme.fontFamily; font.pixelSize: popups.theme.smallFontSize; color: popups.theme.fg
                            text: popups.remoteAttached ? String(popups.remoteStats.output) + " · " + String(popups.remoteStats.codec || "negotiating") + "\n" + Number(popups.remoteStats.fps || 0).toFixed(1) + " RDP FPS · " + Math.round(popups.remoteStats.capture_to_ack_ms_p50 || 0) + " ms" : "No remote device connected"
                        }
                        SectionLabel { visible: !popups.phonePreview; text: "Window" }
                        PreviewAction {
                            visible: !popups.phonePreview
                            label: popups.pipEnabled ? "Picture-in-picture  ·  on" : "Picture-in-picture  ·  off"
                            enabled: popups.pipTarget !== null && !pipControl.running
                            onTriggered: popups.togglePip()
                        }
                        Text {
                            width: parent.width; wrapMode: Text.Wrap; textFormat: Text.PlainText
                            text: popups.pipError; visible: text !== ""
                            color: popups.theme.error; font.pixelSize: popups.theme.smallFontSize
                        }
                        SectionLabel { visible: !popups.phonePreview; text: "Effects" }
                        PreviewAction {
                            visible: !popups.phonePreview && (popups.shellState.shaderStatus || ({})).native_enabled === true
                            label: "ShaderGlass · Toggle window"
                            onTriggered: popups.shellState.shaderAction("native", popups.previewSettingsAddress)
                        }
                        PreviewAction {
                            visible: !popups.phonePreview && (popups.shellState.shaderStatus || ({})).native_enabled === true
                            label: "ShaderGlass · Toggle entire canvas"
                            onTriggered: popups.shellState.shaderAction("canvas", "")
                        }
                        PreviewAction {
                            visible: !popups.phonePreview && !((popups.shellState.shaderStatus || ({})).native_enabled === true)
                            label: popups.selectedShaderPane ? "ShaderGlass  ·  on" : "ShaderGlass  ·  off"
                            onTriggered: popups.shellState.shaderAction(popups.selectedShaderPane ? "detach" : "attach", popups.previewSettingsAddress)
                        }
                        PreviewAction {
                            visible: !popups.phonePreview && !((popups.shellState.shaderStatus || ({})).native_enabled === true)
                            label: "Shader and parameters…"
                            onTriggered: {
                                popups.shellState.shaderAction("browse", popups.previewSettingsAddress)
                                popups.hidePreviewImmediate()
                            }
                        }
                        SectionLabel { visible: popups.phonePreview; text: "Device" }
                        PreviewAction {
                            visible: popups.phonePreview
                            label: popups.remoteStats.paused ? "Resume display and input" : "Pause display and input"
                            enabled: popups.remoteAttached && popups.remoteStats.control_supported === true
                            onTriggered: popups.shellState.remoteAction(popups.remoteStats.paused ? "resume" : "pause")
                        }
                        PreviewAction {
                            visible: popups.phonePreview
                            label: "Disconnect device"
                            enabled: popups.remoteAttached && popups.remoteStats.control_supported === true
                            onTriggered: popups.shellState.remoteAction("disconnect")
                        }
                        Text {
                            width: parent.width; wrapMode: Text.Wrap; textFormat: Text.PlainText
                            text: popups.phonePreview ? (popups.shellState.remoteError || "") : (popups.shellState.shaderError || "")
                            visible: text !== ""; color: popups.theme.error; font.pixelSize: popups.theme.smallFontSize
                        }
                    }
                }
            }
        }
    }

    // ---- 2. Right-Click Context Menu PanelWindow -------------------------------------------------------------------
    MeltPopup {
        id: menuWin
        screen: popups.screen
        theme: popups.theme
        trigger: null
        duration: popups.popupMs
        motionSpline: popups.tileSpline
        maxStepMs: popups.popupStepMs
        panelWidth: toScreenRect.width
        panelHeight: bodyHeight
        triggerRadius: Glass.corner(Math.min(sourceRect.width, sourceRect.height))
        open: popups.menuOpen && !previewWin.shown
        WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
        readonly property int boxW: Math.min(popups.availableWidth, 268)
        readonly property real naturalH: menuContentCol.implicitHeight + 2 * Glass.panelPad
        sourceRect: popups.originFor(popups.menuRect)
        toScreenRect: popups.place(sourceRect, Math.round(boxW * popups.ui), Math.ceil(naturalH * popups.ui), popups.menuFromDrawer)
        HyprlandFocusGrab {
            windows: [menuWin]
            active: menuWin.open
            onCleared: if (menuWin.open) popups.closeContextMenu()
        }

        Item {
            width: menuWin.boxW
            height: menuWin.bodyHeight / popups.ui
            scale: popups.ui
            transformOrigin: Item.TopLeft
            enabled: menuWin.open
            focus: menuWin.open
            Keys.onEscapePressed: popups.closeContextMenu()

            Flickable {
                id: menuViewport
                anchors.fill: parent
                contentWidth: width
                contentHeight: menuWin.naturalH
                interactive: contentHeight > height
                boundsBehavior: Flickable.StopAtBounds
                clip: true

                Column {
                    id: menuContentCol
                    x: Glass.panelPad
                    y: Glass.panelPad
                    width: Math.max(1, menuViewport.width - 2 * Glass.panelPad)
                    enabled: menuWin.progress >= 1
                    spacing: 0

                    // Header row: App icon + App name + Star/Pin badges
                    Row {
                        width: parent.width
                        height: Glass.bar
                        spacing: Glass.gap

                        Image {
                            width: Glass.control
                            height: Glass.control
                            anchors.verticalCenter: parent.verticalCenter
                            visible: popups.menuIcon !== ""
                            source: popups.menuIcon ? QS.Quickshell.iconPath(popups.menuIcon, true) : ""
                            fillMode: Image.PreserveAspectFit
                        }
                        Text {
                            width: parent.width - Glass.control - 2 * Glass.bar
                            anchors.verticalCenter: parent.verticalCenter
                            textFormat: Text.PlainText
                            text: popups.menuTitle
                            color: popups.theme.fg
                            font.family: popups.theme.fontFamily
                            font.pixelSize: popups.theme.fontSize
                            font.bold: true
                            elide: Text.ElideRight
                        }
                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            text: popups.menuIsStarred ? "★" : ""
                            color: popups.theme.cursor
                            font.family: popups.theme.fontFamily
                            font.pixelSize: popups.theme.smallFontSize
                        }
                    }

                    Rectangle {
                        width: parent.width
                        height: Glass.hairline
                        color: popups.theme.outlineColor
                    }

                    // Menu Item helper component
                    component MenuRow: GlassSurface {
                        id: mrow
                        property string iconText: ""
                        property string label: ""
                        property bool visibleItem: true
                        property bool destructive: false
                        signal triggered()

                        visible: visibleItem
                        width: menuContentCol.width
                        height: visibleItem ? popups.touch : 0
                        color: rowMouse.containsMouse
                            ? popups.theme.withAlpha(destructive ? popups.theme.error : popups.theme.accent, popups.theme.hoverOpacity)
                            : "transparent"

                        Row {
                            anchors.fill: parent
                            anchors.leftMargin: Glass.gap
                            anchors.rightMargin: Glass.gap
                            spacing: Glass.gap

                            Text {
                                width: Glass.control
                                anchors.verticalCenter: parent.verticalCenter
                                text: mrow.iconText
                                color: mrow.destructive ? popups.theme.error : popups.theme.cursor
                                font.family: popups.theme.fontFamily
                                font.pixelSize: popups.theme.fontSize
                                horizontalAlignment: Text.AlignHCenter
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: Math.max(1, parent.width - Glass.control - Glass.gap)
                                text: mrow.label
                                color: mrow.destructive ? popups.theme.error : popups.theme.fg
                                font.family: popups.theme.fontFamily
                                font.pixelSize: popups.theme.fontSize
                                elide: Text.ElideRight
                            }
                        }

                        MouseArea {
                            id: rowMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: {
                                mrow.triggered()
                                popups.closeContextMenu()
                            }
                        }
                    }

                    // Grouped by what each row acts on: the dock's own list, this app's windows, then closing.
                    SectionLabel { visible: popups.menuAppId !== ""; text: "Dock" }
                    MenuRow {
                        visibleItem: popups.menuAppId !== ""
                        iconText: popups.menuIsPinned ? "−" : "+"
                        label: popups.menuIsPinned ? "Unpin from dock" : "Pin to dock"
                        onTriggered: DockLamp.togglePin(popups.menuAppId, popups.theme.dockPinned)
                    }

                    // 2. Star / Favourite toggle
                    MenuRow {
                        visibleItem: popups.menuAppId !== ""
                        iconText: popups.menuIsStarred ? "☆" : "★"
                        label: popups.menuIsStarred ? "Remove from favourites" : "Add to favourites"
                        onTriggered: DockLamp.toggleStar(popups.menuAppId)
                    }

                    SectionLabel { text: "Windows" }

                    // Launch New Window
                    MenuRow {
                        visibleItem: popups.menuEntry !== null && typeof popups.menuEntry.execute === "function"
                        iconText: "＋"
                        label: "New window"
                        onTriggered: popups.dockRoot.launch(popups.menuEntry, popups.menuRect)
                    }

                    // 6. Focus / Restore / Minimize Window when running or minimized
                    MenuRow {
                        visibleItem: popups.menuFirstMinimized !== null
                        iconText: "▴"
                        label: "Restore here"
                        onTriggered: {
                            if (popups.menuFirstMinimized && popups.menuFirstMinimized.address) {
                                DockLamp.bringHere(popups.menuFirstMinimized.address, popups.menuSourceKind, popups.menuRect)
                            }
                        }
                    }
                    MenuRow {
                        visibleItem: popups.menuFirstRunning !== null
                        iconText: "▾"
                        label: "Minimize"
                        onTriggered: {
                            if (popups.menuFirstRunning && popups.menuFirstRunning.address) {
                                DockLamp.minimize(popups.menuFirstRunning.address)
                            }
                        }
                    }
                    MenuRow {
                        visibleItem: popups.menuFirstRunning !== null && popups.menuFirstRunning.toplevel !== null
                        iconText: "◉"
                        label: "Bring to this workspace"
                        onTriggered: {
                            if (popups.menuFirstRunning && popups.menuFirstRunning.toplevel) {
                                DockLamp.bringHere(popups.menuFirstRunning.address, popups.menuSourceKind, popups.menuRect)
                            }
                        }
                    }

                    Item { width: parent.width; height: Glass.inset; visible: popups.menuTargetAddress !== "" }
                    MenuRow {
                        visibleItem: popups.menuTargetAddress !== ""
                        iconText: "×"
                        label: "Close window"
                        destructive: true
                        onTriggered: DockLamp.closeWindow(popups.menuTargetAddress)
                    }
                }
            }
        }
    }

    IpcHandler {
        target: "dock-preview"
        enabled: !!popups.screen && (!Hyprland.focusedMonitor || Hyprland.focusedMonitor.name === popups.screen.name)
        function phone(): void { popups.showPhone(popups.dockRoot.phoneRect, true) }
        function close(): void { popups.hidePreviewImmediate(); popups.closeContextMenu() }
        function window(address: string): void {
            const t = Hyprland.toplevels.values.find(t => DockLamp.addressOf(t) === address)
            if (!t || !t.wayland) return
            const o = t.lastIpcObject || ({})
            const rect = DockLamp.rectForAddress(address, popups.screen.name)
            popups.showPreview({title: o.class || "Application", icon: o.class || "", windows: [{address: address, title: o.title || o.class || "", toplevel: t.wayland, minimized: false}], rect: rect, settingsAddress: address, pinned: true})
        }
        function pip(): void { popups.togglePip() }
        function state(): string { return JSON.stringify({open: popups.previewOpen, menu: popups.menuOpen, visible: previewWin.shown || menuWin.shown, phone: popups.phonePreview, settings: popups.previewSettingsAddress, pip: popups.pipEnabled, pipAvailable: popups.pipTarget !== null, pipError: popups.pipError, pinned: popups.previewPinned, width: previewWin.winW, height: previewWin.winH, icon: popups.previewTargetRect}) }
    }
}
