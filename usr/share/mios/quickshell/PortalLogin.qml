// AI-hint: Shared sign-in request state for the native Portal client (UISHELL-02 / task_212). One process-wide switch:
// the sign-in hint in ServicesView/SwarmView, the `quickshell ipc call portal login|toggle|close|logout` entry points
// (Config.qml) and the popup (PortalLoginPopup.qml, hosted by DockExpanded.qml on the dock's shared PortalData) all
// read and write it. It holds NO credential: the password goes straight from SecretPrompt to PortalData.login() and
// only PortalData keeps the bearer token, in memory.
// AI-related: usr/share/mios/quickshell/PortalLoginPopup.qml, usr/share/mios/quickshell/PortalData.qml,
// usr/share/mios/quickshell/DockExpanded.qml, usr/share/mios/quickshell/Config.qml
pragma Singleton
import QtQuick
import Quickshell

Singleton {
    property bool open: false
    property var promptWindow: null
    signal logoutRequested()
    function request() { open = true }
    function close() { open = false }
    function toggle() { open = !open }
    function logout() { open = false; logoutRequested() }
}
