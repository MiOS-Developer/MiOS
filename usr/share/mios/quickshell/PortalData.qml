// AI-hint: Native Quickshell client for the REAL MiOS Portal API (served by
// mios-agent-pipe -- usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py).
// This is the first concrete step of the native-unification roadmap (design
// spec §"Native unification roadmap"): instead of embedding the Portal's
// HTML/iframe in a WebView, this talks to the SAME JSON endpoints
// (/login, /portal/stats, /portal/swarm) the web Portal already polls, and
// exposes the result as plain QML properties any panel (Sidebar.qml today;
// a future native Terminals/Services/Swarm view later) can bind to.
//
// Auth: portal.py gates /portal/* behind a signed session (design spec's
// native-unification addendum added Bearer-token support to
// _portal_authed()/portal_login_logic() alongside the existing browser
// cookie flow, specifically so a non-browser client doesn't need cookie-jar
// + redirect handling). Call login(password) once; the resulting token is
// held in memory only (never written to disk) and sent as
// 'Authorization: Bearer <token>' on every subsequent request. On a 401
// (session expired) `authed` flips back to false and `expired` is set: the dock asks for the password
// again once a Portal page is in view (DockExpanded.qml).
//
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py
// usr/share/mios/quickshell/PortalLoginPopup.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/Theme.qml,
// usr/share/mios/quickshell/ServicesView.qml, usr/share/mios/quickshell/SwarmView.qml
//
// Uses QML's built-in XMLHttpRequest (core Qt Quick JS environment, not a
// Quickshell-specific API) -- deliberately avoided relying on an unverified
// Quickshell HTTP helper here so this component's networking behavior is
// exactly what any Qt/QML app's XHR would do.

import QtQuick
import Quickshell
import Quickshell.Io

QtObject {
    id: portal

    // Session exports and the layered resolver both project [ports].agent_pipe.
    // Validate the port before constructing a URL that may carry a login or token.
    readonly property string exportedPort: Quickshell.env("MIOS_PORTS_AGENT_PIPE") || ""
    property string resolvedPort: ""
    readonly property string baseUrl: {
        const port = (exportedPort || resolvedPort).trim()
        return /^[1-9][0-9]{0,4}$/.test(port) && Number(port) <= 65535
            ? "http://127.0.0.1:" + port : ""
    }
    property Process portReader: Process {
        command: [Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get", "ports", "agent_pipe"]
        stdout: StdioCollector { id: portOutput }
        onExited: (code, status) => {
            if (code === 0 && status === 0) portal.resolvedPort = portOutput.text
        }
    }
    Component.onCompleted: if (!exportedPort) portReader.running = true

    // The sign-in route agent-pipe serves for POST (routing/portal.py portal_login: JSON token when Accept is JSON).
    // GET /login is only the HTML page; a POST there is refused, which left the dock popup unable to sign in.
    readonly property string loginPath: "/portal/login"
    property string token: ""
    property bool authed: false
    property bool expired: false   // the session ended by itself; cleared once somebody was asked, signed in or signed out
    onAuthedChanged: if (authed) expired = false
    property bool loading: false
    property string lastError: ""

    // Native mirrors of the web Portal's data -- shapes match portal.py's
    // portal_stats_logic / portal_swarm_logic JSON verbatim.
    property var stats: ({})
    property var services: []
    property var swarmNodes: []
    property var serviceDetail: null   // what the server says about the one service that is unfolded
    readonly property var nativeViews: ["ServicesView", "SwarmView"]

    property int refreshIntervalMs: 15000

    signal loginSucceeded()
    signal loginFailed(string reason)

    property Timer _poll: Timer {
        interval: portal.refreshIntervalMs
        running: portal.authed
        repeat: true
        onTriggered: portal.refresh()
    }

    function _parseError(responseText, fallback) {
        try {
            const parsed = JSON.parse(responseText)
            if (parsed && typeof parsed.error === "string" && parsed.error.length > 0) return parsed.error
        } catch (e) {
            // not JSON: keep the status-based message
        }
        return fallback
    }

    // Returns true when the request was sent; onErr(reason) runs on any failure.
    function _request(method, path, body, onOk, onErr) {
        if (!portal.baseUrl) {
            portal.lastError = "Portal port unavailable. Check [ports].agent_pipe."
            if (onErr) onErr(portal.lastError)
            return false
        }
        const xhr = new XMLHttpRequest()
        xhr.open(method, portal.baseUrl + path)
        if (body !== undefined) {
            xhr.setRequestHeader("Content-Type", "application/x-www-form-urlencoded")
        }
        xhr.setRequestHeader("Accept", "application/json")
        if (portal.token.length > 0) {
            xhr.setRequestHeader("Authorization", "Bearer " + portal.token)
        }
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE) return
            portal.loading = false
            if (xhr.status === 401) {
                const wasAuthed = portal.authed
                portal.authed = false
                portal.token = ""
                if (path === portal.loginPath) {
                    portal.lastError = portal._parseError(xhr.responseText, "Invalid password")
                } else {
                    portal.lastError = portal._parseError(xhr.responseText, "session expired -- sign in again")
                    if (wasAuthed) { portal.expired = true; portal.serviceDetail = null }
                }
                if (onErr) onErr(portal.lastError)
                return
            }
            if (xhr.status === 0) {
                portal.lastError = "Unable to reach Portal"
                if (onErr) onErr(portal.lastError)
                return
            }
            if (xhr.status < 200 || xhr.status >= 300) {
                portal.lastError = portal._parseError(xhr.responseText, "HTTP " + xhr.status + " on " + path)
                if (onErr) onErr(portal.lastError)
                return
            }
            try {
                onOk(JSON.parse(xhr.responseText))
                if (path !== portal.loginPath && portal.authed) portal.lastError = ""
            } catch (e) {
                portal.lastError = "bad JSON from " + path + ": " + e
                if (onErr) onErr(portal.lastError)
            }
        }
        portal.loading = true
        xhr.send(body)
        return true
    }

    // Called by PortalLoginPopup.qml (or any caller) with the operator's MiOS Portal password. The password is
    // only encoded into the one login request; only the resulting signed token is kept, in memory.
    function login(password) {
        const value = (password === undefined || password === null) ? "" : String(password)
        if (value.trim().length === 0) {
            portal.lastError = "Password is required"
            portal.loginFailed(portal.lastError)
            return false
        }
        return _request("POST", portal.loginPath, "password=" + encodeURIComponent(value),
            function (json) {
                if (json && typeof json.token === "string" && json.token.length > 0) {
                    portal.token = json.token
                    portal.authed = true
                    portal.lastError = ""
                    portal.loginSucceeded()
                    portal.refresh()
                } else {
                    portal.lastError = (json && json.error) ? String(json.error) : "login failed"
                    portal.loginFailed(portal.lastError)
                }
            },
            function (reason) { portal.loginFailed(reason) })
    }

    function refresh() {
        if (!portal.authed) return
        _request("GET", "/portal/stats", undefined,
            function (json) {
                if (!portal.authed) return
                portal.stats = json
                portal.services = Array.isArray(json.services) ? json.services : []
            })
        _request("GET", "/portal/swarm", undefined,
            function (json) {
                if (!portal.authed) return
                portal.swarmNodes = json.nodes || json.agents || json
            })
    }

    // Unfolds the service on this port (state, container, last log lines), or folds it when it is the one shown.
    function toggleService(port) {
        const wasShown = portal.serviceDetail && portal.serviceDetail.port === port
        portal.serviceDetail = null
        if (!portal.authed || !(port > 0) || wasShown) return
        _request("GET", "/portal/service/" + port, undefined,
            function (json) { if (portal.authed && json.port === port) portal.serviceDetail = json })
    }

    function logout() {
        token = ""
        authed = false
        expired = false
        serviceDetail = null
        loading = false
        lastError = ""
        stats = ({})
        services = []
        swarmNodes = []
    }
}
