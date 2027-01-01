// AI-hint: ADR-0033 D3: the MiOS dialog that asks the person at this unlocked desktop whether a sign-in somewhere else may go
// on: someone typed their password correctly, on which service, machine and device, and when. They pick the two digits that
// sign-in shows (one of three), or "no number" for RDP/VNC clients that cannot show one, or say no. A locked screen shows
// only how many wait. It also shows connection notices (SSH, RDP, VNC, Guacamole, Portal) when [security.sign_in]
// notify_connections is on. With mode "off" it stays hidden and looks once a minute. Everything comes from the Portal (mios_pipe/approvals.py), which decides who may see what.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, usr/share/mios/quickshell/PolkitPrompt.qml, usr/share/mios/quickshell/SecretPrompt.qml, usr/share/mios/quickshell/Config.qml, usr/share/mios/mios.toml [security.sign_in]
import QtQuick
import QtQuick.Layouts
import Quickshell as QS
import Quickshell.Io
import Quickshell.Wayland

QS.Scope {
    id: root
    readonly property string portal: "http://127.0.0.1:" + (QS.Quickshell.env("MIOS_PORTS_AGENT_PIPE") || "8700")
    property var requests: []
    property bool locked: false
    property int waiting: 0
    property bool withoutNumber: true
    // [security.sign_in].mode = "off" (the vendor default): nothing can be asked here, so look only once a minute.
    property bool off: false
    property real since: Date.now() / 1000
    property string said: ""
    readonly property var current: requests.length ? requests[0] : null

    function ask(method, path, body, done) {
        const xhr = new XMLHttpRequest()
        xhr.open(method, portal + path)
        xhr.setRequestHeader("Accept", "application/json")
        if (body) xhr.setRequestHeader("Content-Type", "application/x-www-form-urlencoded")
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE) return
            let answer = null
            try { answer = JSON.parse(xhr.responseText) } catch (e) { answer = null }
            done(xhr.status, answer)
        }
        xhr.send(body || null)
    }

    function look() {
        ask("GET", "/portal/approvals?since=" + since, "", (status, answer) => {
            if (status !== 200 || !answer) { requests = []; return }
            off = answer.off === true
            locked = answer.locked
            waiting = answer.count
            requests = answer.requests || []
            withoutNumber = answer.without_number !== false
            for (const c of answer.connections || []) {
                since = Math.max(since, c.at)
                notice.command = ["notify-send", "--app-name=MiOS", "--icon=network-wired",
                                  "Connection: " + c.service + " on " + c.machine,
                                  c.user + " from " + c.device + " at " + new Date(c.at * 1000).toLocaleTimeString()]
                notice.running = true
            }
        })
    }

    function answer(id, verdict, number) {
        const body = "id=" + encodeURIComponent(id) + "&answer=" + verdict + "&number=" + encodeURIComponent(number)
        ask("POST", "/portal/approvals/answer", body, (status, result) => {
            said = status !== 200 ? "MiOS could not save your answer: the login database does not answer. Nothing was allowed."
                 : result.result === "allowed" ? "Allowed." : result.result === "denied" ? "Not allowed." : ""
            look()
        })
    }

    Process { id: notice }
    Timer { interval: root.off ? 60000 : 2000; running: true; repeat: true; triggeredOnStart: true; onTriggered: root.look() }

    function when(at) { return new Date(at * 1000).toLocaleTimeString() }

    QS.LazyLoader {
        active: root.current !== null && !root.locked
        QS.PanelWindow {
            id: dialog
            anchors { top: true; bottom: true; left: true; right: true }
            color: "transparent"
            WlrLayershell.layer: WlrLayer.Overlay
            WlrLayershell.keyboardFocus: WlrKeyboardFocus.OnDemand
            exclusionMode: QS.ExclusionMode.Ignore
            property QtObject theme: Theme {}
            readonly property var r: root.current

            Rectangle {
                anchors.fill: parent
                color: dialog.theme.withAlpha(dialog.theme.scrimColor, dialog.theme.scrimOpacity)
                GlassSurface {
                    width: 480
                    height: body.implicitHeight + 2 * Glass.panelPad
                    anchors.centerIn: parent
                    color: dialog.theme.withAlpha(Glass.fillHex, dialog.theme.notificationOpacity)
                    ColumnLayout {
                        id: body
                        anchors.fill: parent
                        anchors.margins: Glass.panelPad
                        spacing: Glass.gap
                        Text {
                            text: "Someone typed your password correctly"
                            color: dialog.theme.fg
                            font.family: dialog.theme.fontFamily
                            font.pixelSize: dialog.theme.titleFontSize
                            font.bold: true
                            Layout.fillWidth: true
                            wrapMode: Text.WordWrap
                        }
                        Text {
                            text: dialog.r ? ("Account: " + dialog.r.who + "\nService: " + dialog.r.service + "\nMachine: "
                                             + dialog.r.machine + "\nDevice: " + dialog.r.device + "\nAt: " + root.when(dialog.r.at)
                                             + "\nAnswer within " + dialog.r.left_s + " seconds.") : ""
                            color: dialog.theme.subtle
                            font.family: dialog.theme.fontFamily
                            font.pixelSize: dialog.theme.fontSize
                            Layout.fillWidth: true
                            wrapMode: Text.WordWrap
                        }
                        Text {
                            text: dialog.r && dialog.r.numbers
                                  ? "If this is you, choose the number that sign-in shows. If it is not you, choose Not me: your password is known."
                                  : "This client cannot show a number (RDP or VNC). Allow it only if you are signing in there right now."
                            color: dialog.theme.fg
                            font.family: dialog.theme.fontFamily
                            font.pixelSize: dialog.theme.fontSize
                            Layout.fillWidth: true
                            wrapMode: Text.WordWrap
                        }
                        Text {
                            visible: root.said !== ""
                            text: root.said
                            color: dialog.theme.error
                            font.family: dialog.theme.fontFamily
                            font.pixelSize: dialog.theme.fontSize
                            Layout.fillWidth: true
                            wrapMode: Text.WordWrap
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: Glass.gap
                            Repeater {
                                model: dialog.r ? dialog.r.choices : []
                                GlassSurface {
                                    required property string modelData
                                    Layout.preferredWidth: 90
                                    Layout.preferredHeight: Glass.bar + Glass.panelPad
                                    color: pick.hovered ? dialog.theme.outlineColor : "transparent"
                                    borderColor: dialog.theme.cursor
                                    hairline: true
                                    Text {
                                        anchors.centerIn: parent
                                        text: modelData
                                        color: dialog.theme.fg
                                        font.family: dialog.theme.fontFamily
                                        font.pixelSize: dialog.theme.titleFontSize
                                    }
                                    HoverHandler { id: pick }
                                    TapHandler { onTapped: root.answer(dialog.r.id, "allow", modelData) }
                                }
                            }
                            GlassSurface {
                                visible: dialog.r !== null && !dialog.r.numbers && root.withoutNumber
                                Layout.preferredWidth: 220
                                Layout.preferredHeight: Glass.bar + Glass.panelPad
                                color: none.hovered ? dialog.theme.outlineColor : "transparent"
                                borderColor: dialog.theme.muted
                                hairline: true
                                Text {
                                    anchors.centerIn: parent
                                    width: parent.width - Glass.gap
                                    text: "No number: this client cannot show one"
                                    color: dialog.theme.fg
                                    font.family: dialog.theme.fontFamily
                                    font.pixelSize: dialog.theme.fontSize
                                    wrapMode: Text.WordWrap
                                    horizontalAlignment: Text.AlignHCenter
                                }
                                HoverHandler { id: none }
                                TapHandler { onTapped: root.answer(dialog.r.id, "allow", "none") }
                            }
                        }
                        GlassSurface {
                            Layout.alignment: Qt.AlignRight
                            Layout.preferredWidth: 120
                            Layout.preferredHeight: Glass.bar
                            color: deny.hovered ? dialog.theme.outlineColor : "transparent"
                            borderColor: dialog.theme.error
                            hairline: true
                            Text {
                                anchors.centerIn: parent
                                text: "Not me"
                                color: dialog.theme.error
                                font.family: dialog.theme.fontFamily
                                font.pixelSize: dialog.theme.fontSize
                            }
                            HoverHandler { id: deny }
                            TapHandler { onTapped: root.answer(dialog.r.id, "deny", "") }
                        }
                    }
                }
            }
        }
    }

    // A locked screen: only how many wait, nothing about them.
    QS.LazyLoader {
        active: root.locked && root.waiting > 0
        QS.PanelWindow {
            anchors { top: true; right: true }
            implicitWidth: 260
            implicitHeight: Glass.bar + Glass.panelPad
            color: "transparent"
            WlrLayershell.layer: WlrLayer.Overlay
            exclusionMode: QS.ExclusionMode.Ignore
            property QtObject theme: Theme {}
            Text {
                anchors.centerIn: parent
                text: root.waiting === 1 ? "1 sign-in is waiting" : root.waiting + " sign-ins are waiting"
                color: parent.theme.fg
                font.family: parent.theme.fontFamily
                font.pixelSize: parent.theme.fontSize
            }
        }
    }
}
