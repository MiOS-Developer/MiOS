// AI-hint: The ONE Portal client of the whole shell (task_213, follow-up to tasks 211/212). Every dock host (one per output,
// DockExpanded.qml, also the nested session's) and the login popup bind to this single PortalData, so signing in on one
// output authenticates all of them. It holds no credential: the password goes SecretPrompt -> PortalData.login() and only
// PortalData keeps the bearer token, in memory.
// AI-related: usr/share/mios/quickshell/PortalData.qml, PortalLogin.qml, PortalLoginPopup.qml, DockExpanded.qml
pragma Singleton
import QtQuick
import Quickshell

Singleton {
    readonly property QtObject portal: PortalData {}
}
