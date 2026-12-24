// AI-hint: Trusted-key countdown under the top bar (ADR-0033 D5-D7): removal power-off with Cancel, the 48-hour rule with
// Postpone, and "key watch is not running". Owner only; reads /run/mios-keys/status.json, buttons run mios-keys cancel.
// AI-related: usr/libexec/mios/mios-keys, usr/lib/systemd/system/mios-keys.service, usr/share/mios/quickshell/Config.qml,
// usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/Theme.qml, usr/share/mios/mios.toml [security.keys]
import QtQuick
import Quickshell as QS
import Quickshell.Io
import Quickshell.Wayland

QS.Scope {
    id: keys
    property QtObject theme: Theme {}
    property var st: ({})
    property real loadedAt: Date.now()
    property real now: Date.now()
    property string answer: ""

    readonly property string uid: String(QS.Quickshell.env("XDG_RUNTIME_DIR") || "").split("/").pop()
    readonly property bool known: st.owner_uid !== undefined && st.owner_uid !== null
    readonly property bool owner: known && String(st.owner_uid) === uid
    readonly property bool present: Object.keys(st).length > 0
    // A watch that has stopped writing is not running either (crash, kill): its status is two minutes old.
    readonly property bool stale: present && st.running === true && st.mode !== "off" && st.updated_wall !== undefined
                                  && now / 1000 - st.updated_wall > 120
    readonly property bool down: present && (st.running === false || stale)
    readonly property real elapsed: Math.max(0, (now - loadedAt) / 1000)
    readonly property real removalLeft: typeof st.removal_left_s === "number" ? Math.max(0, st.removal_left_s - elapsed) : -1
    readonly property real meshLeft: typeof st.mesh_left_s === "number" ? Math.max(0, st.mesh_left_s - elapsed) : -1
    readonly property bool meshWarning: !down && st.mode !== "off" && meshLeft >= 0 && typeof st.warn_from_s === "number"
                                        && st.warn_from_s > 0 && st.mesh_left_s <= st.warn_from_s
    readonly property bool shown: (owner || (!known && down)) && (down || removalLeft >= 0 || meshWarning)
    readonly property string verb: st.dry_run ? "Dry run: would power off" : "Powers off"

    function span(seconds) {
        const s = Math.max(0, Math.floor(seconds))
        const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60
        return h > 0 ? h + " h " + (m < 10 ? "0" : "") + m + " min" : m + ":" + (r < 10 ? "0" : "") + r
    }
    readonly property string line: down ? (st.message || "Key watch is not running.")
        : removalLeft >= 0 ? "Trusted key removed. " + verb + " in " + span(removalLeft) + " unless a key comes back."
        : meshWarning ? "No trusted key seen" + (st.seen_on ? " since it was on " + st.seen_on : "") + ". " + verb
                        + " in " + span(meshLeft) + "."
        : ""

    FileView {
        path: "/run/mios-keys/status.json"
        watchChanges: true
        preload: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: {
            try { keys.st = JSON.parse(text()) || ({}) } catch (e) { keys.st = ({}) }
            keys.loadedAt = Date.now()
            keys.answer = ""
        }
        onLoadFailed: keys.st = ({})
    }
    Timer {
        interval: 1000
        repeat: true
        running: keys.shown
        onTriggered: keys.now = Date.now()
    }
    Process {
        id: cancel
        stdout: StdioCollector { onStreamFinished: keys.answer = text.trim() }
        stderr: StdioCollector { onStreamFinished: if (text.trim()) keys.answer = text.trim() }
    }
    function run(args) {
        if (cancel.running) return
        cancel.command = ["/usr/libexec/mios/mios-keys", "cancel"].concat(args)
        cancel.running = true
    }

    QS.Variants {
        model: keys.shown ? QS.Quickshell.screens : []
        QS.PanelWindow {
            required property var modelData
            screen: modelData
            WlrLayershell.namespace: "mios-key-warning"
            WlrLayershell.layer: WlrLayer.Overlay
            exclusionMode: QS.ExclusionMode.Ignore
            anchors.top: true
            // under the status island: one bar and two gaps down, centred
            margins.top: Glass.gap * 2 + Glass.bar
            implicitWidth: Math.min(card.implicitWidth, (screen ? screen.width : 1280) - 2 * Glass.gap)
            implicitHeight: card.implicitHeight
            color: "transparent"

            GlassSurface {
                id: card
                anchors.fill: parent
                implicitWidth: row.implicitWidth + 2 * Glass.panelPad
                implicitHeight: Math.max(Glass.bar, row.implicitHeight + 2 * Glass.inset)
                color: keys.theme.withAlpha(keys.down ? keys.theme.error : Glass.fillHex, keys.theme.notificationOpacity)

                Row {
                    id: row
                    anchors.centerIn: parent
                    spacing: Glass.gap
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        text: keys.answer || keys.line
                        color: keys.theme.fg
                        font.family: keys.theme.fontFamily
                        font.pixelSize: keys.theme.fontSize
                        font.bold: keys.removalLeft >= 0 && !keys.st.dry_run
                    }
                    Repeater {
                        model: keys.down ? [] : (keys.removalLeft >= 0 ? [["Cancel", []]] : [])
                               .concat(keys.meshWarning ? [["Postpone", ["--postpone"]]] : [])
                        delegate: GlassSurface {
                            required property var modelData
                            anchors.verticalCenter: parent ? parent.verticalCenter : undefined
                            implicitWidth: label.implicitWidth + 2 * Glass.buttonPadding
                            implicitHeight: Glass.control + Glass.inset
                            color: keys.theme.withAlpha(area.containsMouse ? keys.theme.accent : Glass.fillHex,
                                                        area.containsMouse ? keys.theme.selectionOpacity : keys.theme.hoverOpacity)
                            Text {
                                id: label
                                anchors.centerIn: parent
                                text: String(modelData[0]).trim()
                                color: keys.theme.fg
                                font.family: keys.theme.fontFamily
                                font.pixelSize: keys.theme.fontSize
                            }
                            MouseArea {
                                id: area
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: keys.run(modelData[1])
                            }
                        }
                    }
                }
            }
        }
    }
}
