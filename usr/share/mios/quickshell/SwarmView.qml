// AI-hint: Native QML Swarm view for the MiOS shell (UISHELL-01 / task_211),
// replacing the web-Portal Swarm iframe/WebView fallback. Binds directly to
// PortalData (portal.swarmNodes) and renders swarm agent/node role, lane,
// status, and load using the ONE shared GlassSurface and SSOT Theme color
// and typography tokens -- zero hardcoded URLs, ports, hex colors, or
// embedded web views.
// AI-related: usr/share/mios/quickshell/PortalData.qml,
// usr/share/mios/quickshell/ServicesView.qml, usr/share/mios/quickshell/Theme.qml,
// usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/GlassSurface.qml,
// src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs
import QtQuick

GlassSurface {
    id: swarmView

    required property QtObject portal
    required property QtObject theme
    property bool live: true
    property string filterRole: ""

    signal refreshRequested()

    color: Glass.fill
    implicitHeight: swarmColumn.implicitHeight + 2 * Glass.panelPad

    function normalizeNode(entry, idx) {
        const src = entry && typeof entry === "object" ? entry : ({})
        const id = String(src.id || src.agent_id || src.node || idx)
        const name = String(src.name || src.label || src.agent_id || id)
        const role = String(src.role || src.kind || "worker").toLowerCase()
        const lane = String(src.lane || src.slot || src.session_name || "default")
        const status = String(src.status || src.state || (src.reachable === true ? "online" : src.reachable === false ? "offline" : "idle")).toLowerCase()
        const load = src.load !== undefined ? String(src.load) : ""
        return ({ id: id, name: name, role: role, lane: lane, status: status, load: load })
    }

    function buildRows() {
        if (!swarmView.live || !swarmView.portal) return []
        const raw = Array.isArray(swarmView.portal.swarmNodes) ? swarmView.portal.swarmNodes : []
        const wanted = String(swarmView.filterRole || "").toLowerCase()
        const out = []
        for (let i = 0; i < raw.length; i++) {
            const row = normalizeNode(raw[i], i)
            if (!wanted || row.role === wanted) out.push(row)
        }
        return out
    }

    function nodeStatusColor(status) {
        if (status === "error" || status === "failed" || status === "offline") return swarmView.theme.error
        if (status === "degraded" || status === "blocked" || status === "waiting") return swarmView.theme.warning
        if (status === "online" || status === "working" || status === "active" || status === "ready") return swarmView.theme.success
        return swarmView.theme.muted
    }

    readonly property var swarmRows: buildRows()

    Column {
        id: swarmColumn
        anchors.fill: parent
        anchors.margins: Glass.panelPad
        spacing: Glass.inset

        Row {
            width: parent.width
            height: Glass.bar
            spacing: Glass.inset

            Text {
                text: "Swarm"
                textFormat: Text.PlainText
                color: swarmView.theme.fg
                font.family: swarmView.theme.fontFamily
                font.pixelSize: swarmView.theme.titleFontSize
                font.bold: true
                height: parent.height
                verticalAlignment: Text.AlignVCenter
            }

            Text {
                text: swarmView.portal && swarmView.portal.authed
                    ? (swarmView.swarmRows.length + " nodes")
                    : "Sign in"
                textFormat: Text.PlainText
                color: swarmView.portal && swarmView.portal.lastError
                    ? swarmView.theme.error
                    : swarmView.theme.subtle
                font.family: swarmView.theme.fontFamily
                font.pixelSize: swarmView.theme.smallFontSize
                height: parent.height
                verticalAlignment: Text.AlignVCenter
                MouseArea {
                    anchors.fill: parent
                    enabled: !(swarmView.portal && swarmView.portal.authed)
                    cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                    onClicked: PortalLogin.request()
                }
            }

            GlassSurface {
                id: refreshChip
                width: refreshLabel.implicitWidth + 2 * Glass.inset
                height: Glass.control
                anchors.verticalCenter: parent.verticalCenter
                radius: Glass.pillRadius
                color: refreshArea.containsMouse
                    ? swarmView.theme.withAlpha(swarmView.theme.accent, swarmView.theme.hoverOpacity)
                    : swarmView.theme.withAlpha(swarmView.theme.subtle, swarmView.theme.outlineOpacity)

                Text {
                    id: refreshLabel
                    anchors.centerIn: parent
                    text: swarmView.portal && swarmView.portal.loading ? "Syncing" : "Refresh"
                    textFormat: Text.PlainText
                    color: swarmView.theme.fg
                    font.family: swarmView.theme.fontFamily
                    font.pixelSize: swarmView.theme.smallFontSize
                }

                MouseArea {
                    id: refreshArea
                    anchors.fill: parent
                    hoverEnabled: true
                    onClicked: {
                        swarmView.refreshRequested()
                        if (swarmView.portal && swarmView.portal.refresh) {
                            swarmView.portal.refresh()
                        }
                    }
                }
            }
        }

        Repeater {
            id: swarmRepeater
            model: swarmView.swarmRows.length
            delegate: GlassSurface {
                id: nodeCard
                required property int index
                readonly property var modelData: swarmView.swarmRows[index]
                    || ({ id: "", name: "", role: "worker", lane: "default", status: "idle", load: "" })

                width: swarmColumn.width
                height: Glass.bar
                radius: Glass.inner(swarmView.radius, Glass.inset)
                color: nodeHover.containsMouse
                    ? swarmView.theme.withAlpha(swarmView.theme.accent, swarmView.theme.hoverOpacity)
                    : swarmView.theme.withAlpha(swarmView.theme.subtle, swarmView.theme.outlineOpacity)

                Row {
                    anchors.fill: parent
                    anchors.leftMargin: Glass.inset
                    anchors.rightMargin: Glass.inset
                    spacing: Glass.inset

                    GlassSurface {
                        width: Glass.inset
                        height: Glass.inset
                        anchors.verticalCenter: parent.verticalCenter
                        radius: Glass.corner(height)
                        color: swarmView.nodeStatusColor(nodeCard.modelData.status)
                    }

                    Text {
                        text: nodeCard.modelData.name
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        color: swarmView.theme.fg
                        font.family: swarmView.theme.fontFamily
                        font.pixelSize: swarmView.theme.fontSize
                        font.bold: true
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }

                    Text {
                        text: nodeCard.modelData.role + " · " + nodeCard.modelData.lane
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        color: swarmView.theme.subtle
                        font.family: swarmView.theme.fontFamily
                        font.pixelSize: swarmView.theme.smallFontSize
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }

                    Text {
                        text: nodeCard.modelData.load
                            ? (nodeCard.modelData.status + " · " + nodeCard.modelData.load)
                            : nodeCard.modelData.status
                        textFormat: Text.PlainText
                        color: swarmView.nodeStatusColor(nodeCard.modelData.status)
                        font.family: swarmView.theme.fontFamily
                        font.pixelSize: swarmView.theme.smallFontSize
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }
                }

                MouseArea {
                    id: nodeHover
                    anchors.fill: parent
                    hoverEnabled: true
                }
            }
        }

        Text {
            visible: swarmView.swarmRows.length === 0
            text: swarmView.portal && swarmView.portal.lastError
                ? swarmView.portal.lastError
                : "No swarm nodes reported by PortalData"
            textFormat: Text.PlainText
            color: swarmView.portal && swarmView.portal.lastError
                ? swarmView.theme.error
                : swarmView.theme.muted
            font.family: swarmView.theme.fontFamily
            font.pixelSize: swarmView.theme.smallFontSize
        }
    }
}
