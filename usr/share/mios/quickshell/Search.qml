// AI-hint: SSOT-styled global search over native desktop entries, MiOS actions and the local plocate index.
import QtQuick
import QtQuick.Effects
import Quickshell as QS
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Hyprland

QS.PanelWindow {
    id: searchWindow
    required property QtObject shellState
    required property string outputName
    property QtObject theme: Theme {}
    property var files: []
    property string fileQuery: ""
    property string fileError: ""
    property string query: shellState.searchQuery.trim()
    property var results: {
        const q = query.toLowerCase()
        if (!q) return []
        let rows = []
        AppLaunch.choices(QS.DesktopEntries.applications.values, theme.dockPinned).forEach(e => {
            const terms = e.name + " " + e.genericName + " " + (e.keywords || []).join(" ")
            if (!q || terms.toLowerCase().includes(q))
                rows.push({kind: "Application", label: e.name, detail: e.genericName || e.id, icon: e.icon, entry: e})
        })
        theme.searchActions.forEach(a => {
            if (!q || (a.label + " " + a.id).toLowerCase().includes(q))
                rows.push({kind: "MiOS action", label: a.label, detail: a.id, command: a.desktop_command})
        })
        if (fileQuery === query) files.forEach(path => rows.push({
            kind: "File", label: path.split("/").pop(), detail: path, path: path, icon: "text-x-generic"
        }))
        return rows.slice(0, theme.searchLimit)
    }
    property bool requestedOpen: shellState.searchOpen && (!shellState.searchScreen || shellState.searchScreen === outputName)
    visible: requestedOpen
    implicitWidth: Math.min(theme.searchWidth, screen.width - 2 * Glass.gap)
    property int shownRows: Math.max(0, Math.min(results.length, theme.searchVisibleRows,
        Math.floor((screen.height - margins.top - 4 * Glass.gap) / theme.searchRowHeight) - 2))
    implicitHeight: theme.searchRowHeight * (query ? shownRows + 2 : 1) + 2 * Glass.panelPad
    anchors.top: true
    margins.top: Math.round(screen.height * theme.searchTopFraction)
    exclusiveZone: 0
    WlrLayershell.namespace: "mios-search"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: (requestedOpen && (searchWindow.activeFocus || input.activeFocus)) ? WlrKeyboardFocus.Exclusive : (requestedOpen ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None)
    color: "transparent"

    HyprlandFocusGrab {
        windows: [searchWindow]
        active: searchWindow.requestedOpen
        onCleared: searchWindow.shellState.searchOpen = false
    }

    function activate(row) {
        if (!row) return
        if (row.entry) AppLaunch.launch(row.entry, searchWindow.outputName, [])
        else if (row.path) Qt.openUrlExternally("file://" + row.path.split("/").map(encodeURIComponent).join("/"))
        else if (row.command) QS.Quickshell.execDetached(["sh", "-lc", row.command])
        shellState.searchOpen = false
    }
    onRequestedOpenChanged: if (requestedOpen) {
        Qt.callLater(() => { if (searchWindow.requestedOpen) { input.forceActiveFocus(); list.currentIndex = 0 } })
        debounce.restart()
    }
    onQueryChanged: {
        files = []
        fileError = ""
        Qt.callLater(() => { list.currentIndex = 0 })
        if (visible) debounce.restart()
    }
    Timer {
        id: debounce
        interval: searchWindow.theme.searchDebounce
        onTriggered: {
            if (!searchWindow.visible || searchWindow.query.length < searchWindow.theme.searchMinChars) return
            searchWindow.fileQuery = searchWindow.query
            locate.requested = searchWindow.query
            locate.exec(["plocate", "-e", "-i", "-0", "-l", String(searchWindow.theme.searchLimit), searchWindow.query.includes("/") ? "-w" : "-b", "--", searchWindow.query])
        }
    }
    Process {
        id: locate
        property string requested: ""
        stdout: StdioCollector {
            onStreamFinished: {
                if (locate.requested === searchWindow.query) {
                    searchWindow.fileQuery = locate.requested
                    searchWindow.files = text.split("\u0000").filter(p => p.startsWith("/"))
                }
            }
        }
        stderr: StdioCollector {
            onStreamFinished: if (text.trim() && locate.requested === searchWindow.query) searchWindow.fileError = "The local file index is unavailable."
        }
    }
    GlassSurface {
        id: box
        anchors.fill: parent
        // One-row capsule shares the glass language; results extend that body while retaining the
        // collapsed pill's true semicircular ends, not the capped generic panel radius.
        radius: Glass.capsule(width, Math.min(height, searchWindow.theme.searchRowHeight + 2 * Glass.panelPad))
        color: Glass.fill
        clip: true
        Column {
            anchors.fill: parent
            anchors.margins: Glass.panelPad
            spacing: 0
            TextInput {
                id: input
                width: parent.width
                height: searchWindow.theme.searchRowHeight
                verticalAlignment: TextInput.AlignVCenter
                leftPadding: searchGlyph.status === Image.Ready ? searchGlyph.width + Glass.gap : 0
                Accessible.name: placeholder.text
                color: searchWindow.theme.fg
                selectionColor: searchWindow.theme.accent
                selectedTextColor: searchWindow.theme.fg
                font.family: searchWindow.theme.fontFamily
                font.pixelSize: searchWindow.theme.titleFontSize
                text: searchWindow.shellState.searchQuery
                onTextEdited: searchWindow.shellState.searchQuery = text
                clip: true
                // Decorative only: keep the original text affordance and layout if the theme
                // projection has not installed the namespaced SVG yet.
                Image {
                    id: searchGlyph
                    source: "file:///usr/share/icons/hicolor/scalable/actions/mios-app-search-symbolic.svg"
                    visible: status === Image.Ready
                    width: Math.round(searchWindow.theme.titleFontSize)
                    height: width
                    anchors.left: parent.left
                    anchors.verticalCenter: parent.verticalCenter
                    fillMode: Image.PreserveAspectFit
                    sourceSize.width: width
                    sourceSize.height: height
                    Accessible.ignored: true
                    layer.enabled: visible
                    layer.effect: MultiEffect {   // design-exempt: tints the icon, draws no shadow
                        colorization: 1.0
                        colorizationColor: searchWindow.theme.subtle
                    }
                }
                Text {
                    id: placeholder
                    anchors.fill: parent
                    anchors.leftMargin: input.leftPadding
                    verticalAlignment: Text.AlignVCenter
                    visible: !input.text
                    text: "Search apps, files and MiOS actions"
                    color: searchWindow.theme.subtle
                    font: input.font
                }
                Keys.onEscapePressed: searchWindow.shellState.searchOpen = false
                Keys.onDownPressed: list.currentIndex = Math.max(0, Math.min(list.currentIndex + 1, list.count - 1))
                Keys.onUpPressed: list.currentIndex = Math.max(list.currentIndex - 1, 0)
                Keys.onReturnPressed: searchWindow.activate(searchWindow.results[list.currentIndex])
                Keys.onEnterPressed: searchWindow.activate(searchWindow.results[list.currentIndex])
            }
            ListView {
                id: list
                width: parent.width
                visible: searchWindow.query.length > 0
                height: searchWindow.shownRows * searchWindow.theme.searchRowHeight
                clip: true
                model: searchWindow.results
                currentIndex: 0
                delegate: GlassSurface {
                    required property var modelData
                    required property int index
                    width: list.width
                    height: searchWindow.theme.searchRowHeight
                    radius: Math.min(Glass.inner(box.radius, Glass.panelPad), Glass.capsule(width,height))   // concentric with the box
                    color: index === list.currentIndex ? searchWindow.theme.withAlpha(searchWindow.theme.accent, searchWindow.theme.selectionOpacity) : "transparent"
                    Image {
                        id: icon
                        anchors.left: parent.left
                        anchors.leftMargin: Glass.gap
                        anchors.verticalCenter: parent.verticalCenter
                        width: searchWindow.theme.appIcon
                        height: width
                        source: modelData.entry ? DockLamp.iconSource(modelData.entry) : QS.Quickshell.iconPath(modelData.icon || "system-run", true)
                    }
                    Column {
                        anchors.left: icon.right
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.margins: Glass.gap
                        Text {
                            width: parent.width
                            text: modelData.label
                            color: searchWindow.theme.fg
                            font.family: searchWindow.theme.fontFamily
                            elide: Text.ElideRight
                        }
                        Text {
                            width: parent.width
                            text: modelData.kind + " · " + modelData.detail
                            color: searchWindow.theme.subtle
                            font.family: searchWindow.theme.fontFamily
                            font.pixelSize: searchWindow.theme.fontSize
                            elide: Text.ElideMiddle
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: { list.currentIndex = index; searchWindow.activate(modelData) }
                    }
                }
            }
            Text {
                width: parent.width
                height: searchWindow.theme.searchRowHeight
                verticalAlignment: Text.AlignVCenter
                visible: searchWindow.query.length > 0
                text: searchWindow.fileError || (searchWindow.results.length ? "↑ ↓ Select    Enter Open    Esc Close" : "No matching apps, actions or indexed files")
                color: searchWindow.theme.subtle
                font.family: searchWindow.theme.fontFamily
                elide: Text.ElideRight
            }
        }
    }
    IpcHandler {
        target: "search-results-" + searchWindow.outputName
        function snapshot(): string {
            return JSON.stringify({query: searchWindow.query, visible: searchWindow.visible,
                                   width: searchWindow.width, height: searchWindow.height, top: searchWindow.margins.top,
                                   radius: box.r, capsule_height: searchWindow.theme.searchRowHeight + 2 * Glass.panelPad,
                                   selected: list.currentIndex, results: searchWindow.results.map(r => ({kind:r.kind,label:r.label,detail:r.detail})),
                                   fileError: searchWindow.fileError})
        }
    }
}
