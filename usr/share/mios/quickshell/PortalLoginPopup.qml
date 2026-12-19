// AI-hint: Native Quickshell login popup for PortalData.login() (UISHELL-02 / task_212): an operator signs in to the
// Portal from the shell, with no QML edit. DockExpanded.qml hosts it and binds `portal` to the dock's ONE shared
// PortalData, so a login here authenticates the Services and Swarm views directly. It wraps SecretPrompt.qml
// (standalone = false), shows while PortalLogin.open is set and the host dock is open, and hands the typed password
// straight to portal.login(): the password is never stored in a property, setting, file, log or keyring -- only
// PortalData keeps the bearer token, in memory.
// AI-related: usr/share/mios/quickshell/PortalData.qml, usr/share/mios/quickshell/PortalLogin.qml,
// usr/share/mios/quickshell/SecretPrompt.qml, usr/share/mios/quickshell/DockExpanded.qml,
// usr/share/mios/quickshell/Config.qml

import QtQuick
import Quickshell as QS

QS.Scope {
    id: root

    // The shared in-memory Portal client; the host binds it (no private instance here).
    required property QtObject portal
    // False while the host dock is closed, so only the visible dock shows the prompt.
    property bool hostActive: true
    property bool repromptOnExpiry: true
    property string validationError: ""
    readonly property bool shown: PortalLogin.open && hostActive
    readonly property string activeError: validationError.length > 0
        ? validationError
        : (portal ? portal.lastError : "")

    property alias dialogLoader: promptLoader
    // The prompt's own layer surface: the host dock adds it to its focus grab, so typing in it does not close the dock
    // (and with it the prompt) the moment the prompt takes the keyboard.
    readonly property var promptWindow: shown ? promptLoader.item : null
    // The output of the host dock; the prompt opens there, not on whichever output is the default.
    property var screen: null

    signal authenticated()
    signal loginRejected(string reason)

    function openPopup() { validationError = ""; PortalLogin.request() }
    function closePopup() { validationError = ""; PortalLogin.close() }

    // Validate and forward the password straight to PortalData.login().
    function submitPassword(password) {
        const value = (password === undefined || password === null) ? "" : String(password)
        if (value.trim().length === 0) {
            validationError = "Password cannot be empty."
            loginRejected(validationError)
            return false
        }
        if (!portal) {
            validationError = "Portal client is unavailable."
            loginRejected(validationError)
            return false
        }
        if (portal.loading) return false
        validationError = ""
        return portal.login(value)
    }

    Connections {
        target: PortalLogin
        function onLogoutRequested() { root.validationError = ""; if (root.portal) root.portal.logout() }
    }

    Connections {
        target: root.portal
        function onLoginSucceeded() {
            root.validationError = ""
            PortalLogin.close()
            root.authenticated()
        }
        function onLoginFailed(reason) {
            root.loginRejected(reason || "Login failed.")
        }
        function onSessionExpired() {
            if (root.repromptOnExpiry && root.hostActive) {
                root.validationError = ""
                PortalLogin.request()
            }
        }
    }

    QS.LazyLoader {
        id: promptLoader
        active: root.shown
        SecretPrompt {
            standalone: false
            Component.onCompleted: if (root.screen) screen = root.screen
            promptTitle: "MiOS Portal Sign In"
            promptMessage: root.portal && root.portal.loading
                ? "Signing in to MiOS Portal..."
                : "Enter your MiOS Portal password:"
            showTyping: false
            problem: root.activeError
            onSubmitted: secret => root.submitPassword(secret)
            onCancelled: root.closePopup()
        }
    }
}
