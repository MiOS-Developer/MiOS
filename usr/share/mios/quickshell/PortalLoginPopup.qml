// AI-hint: Operator-facing Quickshell Portal login and authenticated data popup; credentials go directly to PortalData.login() and are never persisted.
// AI-related: usr/share/mios/quickshell/PortalData.qml, usr/share/mios/quickshell/Theme.qml, usr/share/mios/quickshell/GlassSurface.qml
import QtQuick
import Quickshell as QS
import Quickshell.Wayland

QS.PanelWindow {
    id: popup
    required property var portalData
    required property bool primaryOutput
    readonly property bool open: primaryOutput && PortalLogin.open
    onOpenChanged: {
        if (open) {
            PortalLogin.promptWindow = popup
            if (portalData.authed) Qt.callLater(() => scrim.forceActiveFocus())
        } else {
            if (PortalLogin.promptWindow === popup) PortalLogin.promptWindow = null
            passwordInput.text = ""
        }
    }
    // A successful sign-in closes the prompt: the Dock and Portal show the live data,
    // never this popup (it once printed raw JSON taller than the screen and hid Close).
    Connections {
        target: popup.portalData
        function onAuthedChanged() { if (popup.open && popup.portalData.authed) PortalLogin.close() }
    }
    Connections {
        target: PortalLogin
        function onLogoutRequested() { if (popup.primaryOutput) popup.portalData.logout() }
    }
    readonly property QtObject theme: Glass.theme

    anchors.top: true
    anchors.bottom: true
    anchors.left: true
    anchors.right: true
    visible: open
    color: "transparent"
    exclusiveZone: 0
    exclusionMode: QS.ExclusionMode.Ignore
    WlrLayershell.namespace: "mios-portal-login"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None

    function submitLogin() {
        if (portalData.loading) return
        const password = passwordInput.text
        if (!password) {
            portalData.lastError = "Enter your Portal password."
            passwordInput.forceActiveFocus()
            return
        }
        passwordInput.text = ""
        portalData.lastError = ""
        portalData.login(password)
    }

    function loginCardHeight() {
        return Math.min(cardBody.implicitHeight + 2 * Glass.panelPad, Math.max(1, popup.height - 2 * Glass.gap))
    }

    function countOf(v) {
        if (Array.isArray(v)) return v.length
        return v && typeof v === "object" ? Object.keys(v).length : 0
    }

    QS.Region {
        id: modalMask
        item: popup.open ? scrim : null
    }
    QS.Region {
        id: closedMask
        item: popup.open ? null : reopenButton
    }
    mask: popup.open ? modalMask : closedMask

    Rectangle {
        id: scrim
        anchors.fill: parent
        visible: popup.open
        color: popup.theme.withAlpha(popup.theme.scrimColor, popup.theme.scrimOpacity)
        Keys.onEscapePressed: PortalLogin.close() // Esc always closes, with or without the password box.

        MouseArea {
            anchors.fill: parent
            // Outside clicks never dismiss a credential prompt accidentally; once signed in they close it.
            onClicked: if (popup.portalData.authed) PortalLogin.close()
        }

        GlassSurface {
            id: card
            width: Math.max(1, Math.min(popup.width - 2 * Glass.gap, 520))
            height: popup.loginCardHeight()
            anchors.centerIn: parent
            clip: true
            color: Glass.fill
            borderColor: popup.theme.muted
            hairline: true

            Column {
                id: cardBody
                anchors.fill: parent
                anchors.margins: Glass.panelPad
                spacing: Glass.gap

                Text {
                    width: parent.width
                    text: popup.portalData.authed ? "Portal connected" : "Sign in to MiOS Portal"
                    color: popup.theme.fg
                    font.family: popup.theme.fontFamily
                    font.pixelSize: popup.theme.titleFontSize
                    font.bold: true
                }

                Text {
                    visible: !popup.portalData.authed
                    width: parent.width
                    text: "Use your MiOS Portal password to load the live status and swarm data."
                    color: popup.theme.subtle
                    font.family: popup.theme.fontFamily
                    font.pixelSize: popup.theme.fontSize
                    wrapMode: Text.WordWrap
                }

                GlassSurface {
                    visible: !popup.portalData.authed
                    width: parent.width
                    height: Glass.bar
                    color: popup.theme.withAlpha(popup.theme.bg, popup.theme.notificationOpacity)
                    borderColor: passwordInput.activeFocus ? popup.theme.cursor : popup.theme.muted
                    hairline: true

                    TextInput {
                        id: passwordInput
                        anchors.fill: parent
                        anchors.leftMargin: Glass.bar / 2
                        anchors.rightMargin: Glass.bar / 2
                        verticalAlignment: TextInput.AlignVCenter
                        echoMode: TextInput.Password
                        color: popup.theme.fg
                        font.family: popup.theme.fontFamily
                        font.pixelSize: popup.theme.fontSize
                        focus: popup.open && !popup.portalData.authed
                        onAccepted: popup.submitLogin()
                        Keys.onEscapePressed: PortalLogin.close()
                    }
                }

                Text {
                    visible: popup.portalData.lastError !== ""
                    width: parent.width
                    text: popup.portalData.lastError
                    color: popup.theme.error
                    font.family: popup.theme.fontFamily
                    font.pixelSize: popup.theme.fontSize
                    wrapMode: Text.WordWrap
                }

                Text {
                    visible: popup.portalData.loading
                    text: "Connecting to Portal…"
                    color: popup.theme.subtle
                    font.family: popup.theme.fontFamily
                    font.pixelSize: popup.theme.fontSize
                }

                Text {
                    visible: popup.portalData.authed
                    width: parent.width
                    // A one-line summary only: the raw stats and swarm JSON belong in the Portal, not here.
                    text: (popup.portalData.stats ? "Live status loaded" : "Loading live status…")
                          + " · " + popup.countOf(popup.portalData.swarmNodes) + " swarm nodes"
                    color: popup.theme.subtle
                    font.family: popup.theme.fontFamily
                    font.pixelSize: popup.theme.fontSize
                    elide: Text.ElideRight
                }

                Row {
                    width: parent.width
                    spacing: Glass.gap

                    GlassSurface {
                        visible: !popup.portalData.authed
                        width: 126
                        height: Glass.bar
                        color: popup.portalData.loading ? popup.theme.muted : popup.theme.accent
                        Text {
                            anchors.centerIn: parent
                            text: popup.portalData.loading ? "Signing in…" : "Sign in"
                            color: popup.theme.fg
                            font.family: popup.theme.fontFamily
                            font.pixelSize: popup.theme.fontSize
                            font.bold: true
                        }
                        TapHandler { onTapped: popup.submitLogin() }
                    }

                    GlassSurface {
                        visible: popup.portalData.authed
                        width: 126
                        height: Glass.bar
                        color: popup.theme.accent
                        Text {
                            anchors.centerIn: parent
                            text: "Sign out"
                            color: popup.theme.fg
                            font.family: popup.theme.fontFamily
                            font.pixelSize: popup.theme.fontSize
                            font.bold: true
                        }
                        TapHandler { onTapped: popup.portalData.logout() }
                    }

                    GlassSurface {
                        width: 126
                        height: Glass.bar
                        color: dismissHover.hovered ? popup.theme.outlineColor : "transparent"
                        borderColor: popup.theme.muted
                        hairline: true
                        Text {
                            anchors.centerIn: parent
                            text: "Close"
                            color: popup.theme.muted
                            font.family: popup.theme.fontFamily
                            font.pixelSize: popup.theme.fontSize
                        }
                        HoverHandler { id: dismissHover }
                        TapHandler { onTapped: PortalLogin.close() }
                    }
                }
            }
        }
    }

    GlassSurface {
        id: reopenButton
        visible: !popup.open
        width: 156
        height: Glass.bar
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        anchors.margins: Glass.gap
        color: popup.portalData.authed ? popup.theme.success : popup.theme.accent
        Text {
            anchors.centerIn: parent
            text: popup.portalData.authed ? "Portal connected" : "Portal sign in"
            color: popup.theme.fg
            font.family: popup.theme.fontFamily
            font.pixelSize: popup.theme.fontSize
        }
        TapHandler { onTapped: PortalLogin.request() }
    }
}
