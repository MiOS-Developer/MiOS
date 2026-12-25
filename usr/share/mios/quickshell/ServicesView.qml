// AI-hint: Native QML Services view for the MiOS shell (UISHELL-01 / task_211),
// replacing the web-Portal Services iframe/WebView fallback. Binds directly to
// PortalData (portal.services / portal.stats.services) and renders service
// health and unit state, and unfolds a clicked service, using the ONE shared GlassSurface
// and SSOT Theme color/typography tokens -- zero hardcoded URLs, ports, hex
// colors, or embedded web views.
// AI-related: usr/share/mios/quickshell/PortalData.qml,
// usr/share/mios/quickshell/SwarmView.qml, usr/share/mios/quickshell/Theme.qml,
// usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/GlassSurface.qml,
// src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs
import QtQuick

GlassSurface {
    id: servicesView

    required property QtObject portal
    required property QtObject theme
    property bool live: true
    property string filterState: ""

    color: Glass.fill
    implicitHeight: contentColumn.implicitHeight + 2 * Glass.panelPad

    function normalizeService(entry, idx) {
        const src = entry && typeof entry === "object" ? entry : ({})
        const id = String(src.id !== undefined ? src.id : (src.unit || src.name || idx))
        const name = String(src.name || src.label || src.unit || id)
        const unit = String(src.unit || src.systemd_unit || name)
        const state = String(src.state || src.active || (src.running === true || src.ok === true ? "active" : "inactive")).toLowerCase()
        const health = String(src.health || (src.ok === true || state === "active" || state === "running" ? "healthy" : (state === "failed" ? "unhealthy" : "degraded"))).toLowerCase()
        const summary = String(src.summary || src.description || src.substate || state)
        return ({ id: id, name: name, unit: unit, state: state, health: health, summary: summary, port: Number(src.port) || 0 })
    }

    function buildRows() {
        if (!servicesView.live || !servicesView.portal) return []
        const raw = Array.isArray(servicesView.portal.services) && servicesView.portal.services.length > 0
            ? servicesView.portal.services
            : (servicesView.portal.stats && Array.isArray(servicesView.portal.stats.services)
                ? servicesView.portal.stats.services : [])
        const wanted = String(servicesView.filterState || "").toLowerCase()
        const out = []
        const mesh = DockLamp.serviceCatalog
        for (const svc of mesh) {
            const state = svc.state
            if (!wanted || wanted === state) out.push({
                id: svc.id, name: svc.name, unit: "Cluster", state: state,
                health: state === "online" ? "reachable" : state === "offline" ? "unhealthy" : "unknown",
                summary: state, meshService: true, entry: DockLamp.serviceEntry(svc)
            })
        }
        for (let i = 0; i < raw.length; i++) {
            if (mesh.some(s => s.local_port > 0 && s.local_port === Number(raw[i].port))) continue
            const row = normalizeService(raw[i], i)
            if (!wanted || row.state === wanted || row.health === wanted) out.push(row)
        }
        return out
    }

    // What an unfolded service shows: whether it answers, its container, and the end of its log.
    function describe(detail) {
        const log = String(detail.logs || "").trim().split("\n").slice(-5).join("\n")
        return [(detail.ok ? "Answers" : "Does not answer") + " on port " + detail.port,
            detail.container ? detail.container + " · " + (detail.state || "unknown") + " · " + (detail.image || "") : "",
            log].filter(line => line).join("\n")
    }

    function statusColor(state, health) {
        if (health === "unhealthy" || state === "failed" || state === "error") return servicesView.theme.error
        if (health === "degraded" || state === "activating" || state === "reloading") return servicesView.theme.warning
        if (health === "healthy" || health === "reachable" || state === "active" || state === "running") return servicesView.theme.success
        return servicesView.theme.muted
    }

    readonly property var serviceRows: buildRows()

    Column {
        id: contentColumn
        anchors.fill: parent
        anchors.margins: Glass.panelPad
        spacing: Glass.inset

        Row {
            width: parent.width
            height: Glass.bar
            spacing: Glass.inset

            Text {
                text: "Services"
                textFormat: Text.PlainText
                color: servicesView.theme.fg
                font.family: servicesView.theme.fontFamily
                font.pixelSize: servicesView.theme.titleFontSize
                font.bold: true
                height: parent.height
                verticalAlignment: Text.AlignVCenter
            }

            Text {
                text: DockLamp.catalogReady ? (DockLamp.serviceCatalog.filter(s => s.state === "online").length + " cluster reachable")
                    : servicesView.portal && servicesView.portal.authed ? (servicesView.serviceRows.length + " native") : "Sign in"
                textFormat: Text.PlainText
                color: servicesView.portal && servicesView.portal.lastError
                    ? servicesView.theme.error
                    : servicesView.theme.subtle
                font.family: servicesView.theme.fontFamily
                font.pixelSize: servicesView.theme.smallFontSize
                height: parent.height
                verticalAlignment: Text.AlignVCenter
                MouseArea {
                    anchors.fill: parent
                    enabled: !(servicesView.portal && servicesView.portal.authed)
                    cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                    onClicked: PortalLogin.request()
                }
            }
        }

        Repeater {
            id: servicesRepeater
            model: servicesView.serviceRows.length
            delegate: GlassSurface {
                id: rowCard
                required property int index
                readonly property var modelData: servicesView.serviceRows[index]
                    || ({ id: "", name: "", unit: "", state: "inactive", health: "degraded", summary: "" })

                readonly property var detail: {
                    const shown = servicesView.portal ? servicesView.portal.serviceDetail : null
                    return shown && !modelData.meshService && shown.port === modelData.port ? shown : null
                }

                width: contentColumn.width
                height: Glass.bar + (detail ? detailText.implicitHeight + Glass.inset : 0)
                radius: Glass.inner(servicesView.radius, Glass.inset)
                color: rowHover.containsMouse
                    ? servicesView.theme.withAlpha(servicesView.theme.accent, servicesView.theme.hoverOpacity)
                    : servicesView.theme.withAlpha(servicesView.theme.subtle, servicesView.theme.outlineOpacity)

                Row {
                    anchors.top: parent.top
                    anchors.left: parent.left
                    anchors.right: parent.right
                    height: Glass.bar
                    anchors.leftMargin: Glass.inset
                    anchors.rightMargin: Glass.inset
                    spacing: Glass.inset

                    GlassSurface {
                        width: Glass.inset
                        height: Glass.inset
                        anchors.verticalCenter: parent.verticalCenter
                        radius: Glass.corner(height)
                        color: servicesView.statusColor(rowCard.modelData.state, rowCard.modelData.health)
                    }

                    Image {
                        visible: !!rowCard.modelData.meshService
                        source: visible ? DockLamp.iconSource(rowCard.modelData.entry) : ""
                        width: visible ? Math.min(Glass.bar / 2, servicesView.theme.appIcon) : 0
                        height: width
                        anchors.verticalCenter: parent.verticalCenter
                        fillMode: Image.PreserveAspectFit
                    }

                    Text {
                        text: rowCard.modelData.name
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        color: servicesView.theme.fg
                        font.family: servicesView.theme.fontFamily
                        font.pixelSize: servicesView.theme.fontSize
                        font.bold: true
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }

                    Text {
                        text: rowCard.modelData.unit
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        color: servicesView.theme.muted
                        font.family: servicesView.theme.fontFamily
                        font.pixelSize: servicesView.theme.smallFontSize
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }

                    Text {
                        text: rowCard.modelData.state + " · " + rowCard.modelData.health
                        textFormat: Text.PlainText
                        color: servicesView.statusColor(rowCard.modelData.state, rowCard.modelData.health)
                        font.family: servicesView.theme.fontFamily
                        font.pixelSize: servicesView.theme.smallFontSize
                        height: parent.height
                        verticalAlignment: Text.AlignVCenter
                    }
                }

                Text {
                    id: detailText
                    visible: !!rowCard.detail
                    x: Glass.inset
                    y: Glass.bar
                    width: parent.width - 2 * Glass.inset
                    text: rowCard.detail ? servicesView.describe(rowCard.detail) : ""
                    textFormat: Text.PlainText
                    wrapMode: Text.WrapAnywhere
                    color: servicesView.theme.subtle
                    font.family: servicesView.theme.fontFamily
                    font.pixelSize: servicesView.theme.smallFontSize
                }

                MouseArea {
                    id: rowHover
                    anchors.fill: parent
                    hoverEnabled: true
                    onClicked: {
                        if (rowCard.modelData.meshService) { DockLamp.openService(rowCard.modelData.entry); return }
                        if (servicesView.portal) servicesView.portal.toggleService(rowCard.modelData.port)
                    }
                }
            }
        }

        Text {
            visible: servicesView.serviceRows.length === 0
            text: servicesView.portal && servicesView.portal.lastError
                ? servicesView.portal.lastError
                : "No services reported by PortalData"
            textFormat: Text.PlainText
            color: servicesView.portal && servicesView.portal.lastError
                ? servicesView.theme.error
                : servicesView.theme.muted
            font.family: servicesView.theme.fontFamily
            font.pixelSize: servicesView.theme.smallFontSize
        }
    }
}
