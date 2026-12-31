// AI-hint: Dock "model provisioning" tile (FBM-04). Reads the first-boot provisioner's state files -- progress
// /var/lib/mios/.models-firstboot-progress ("Parsing config..." | "<i>/<n>\n<model>" | "Complete" | "Incomplete: a, b") and the
// completion sentinel /var/lib/mios/.models-firstboot-done-v2 -- and renders progress / complete / failed. Hidden when neither
// file exists (nothing was ever provisioned), and after a run this tile watched finishes it shows "ready" for linger_ms and then
// hides; a stale "Complete" found at startup never shows. A later run (progress or failed again) shows the tile again. Colors come
// only from Theme.qml and every label/glyph/timing from SSOT [desktop.dock.model_provision] (mios-toml-get --section, the way
// DockConfig.qml reads [desktop.dock]; MIOS_TOML_GET overrides the resolver for tests); no literal label or color lives here.
// parse() is pure so it is testable.
// AI-related: usr/libexec/mios/mios-models-firstboot, usr/libexec/mios/mios-models, usr/share/mios/quickshell/Theme.qml, usr/share/mios/quickshell/Sidebar.qml
import QtQuick
import Quickshell
import Quickshell.Io

Item {
    id: tile
    required property QtObject theme
    property string progressPath: "/var/lib/mios/.models-firstboot-progress"
    property string sentinelPath: "/var/lib/mios/.models-firstboot-done-v2"
    property string raw: ""
    property bool sentinel: false
    property var cfg: ({})
    property bool cfgLoaded: false
    property bool seenRun: false      // a progress/failed state was observed since the last complete/idle
    property bool lingerDone: false   // the "ready" display has run its course
    function cs(k) { const v = cfg[k]; return typeof v === "string" ? v : "" }
    readonly property int lingerMs: typeof cfg.linger_ms === "number" ? cfg.linger_ms : 0

    // state: "idle" (hidden) | "progress" | "complete" | "failed"
    function parse(text, done) {
        const t = (text || "").trim()
        if (t.indexOf("Incomplete:") === 0)
            return { state: "failed", fraction: 0, label: t.substring(11).trim() }
        if (t === "Complete" || (done && t === ""))
            return { state: "complete", fraction: 1, label: "" }
        const m = /^(\d+)\/(\d+)\s*\n?(.*)$/.exec(t)
        if (m) {
            const n = Math.max(1, parseInt(m[2]))
            return { state: "progress", fraction: Math.min(1, parseInt(m[1]) / n), label: m[3].trim() }
        }
        if (t !== "") return { state: "progress", fraction: 0, label: t }
        return { state: "idle", fraction: 0, label: "" }
    }
    readonly property var info: parse(raw, sentinel)
    readonly property color tone: info.state === "failed" ? theme.error
                                : info.state === "complete" ? theme.success : theme.warning
    onInfoChanged: {
        if (info.state === "complete") {
            if (seenRun && lingerMs > 0) lingerTimer.restart()
            else lingerDone = true
        } else {
            lingerTimer.stop()
            lingerDone = false
            seenRun = info.state !== "idle"
        }
    }
    readonly property string labelText: info.state === "failed" ? cs("label_failed")
                                      : info.state === "complete" ? cs("label_complete")
                                      : cs("label_progress").replace("{pct}", Math.round(info.fraction * 100))
    visible: cfgLoaded && info.state !== "idle" && !(info.state === "complete" && lingerDone)
    Timer { id: lingerTimer; interval: Math.max(1, tile.lingerMs); onTriggered: { tile.lingerDone = true; tile.seenRun = false } }
    Process {
        command: [Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get", "--section", "desktop.dock.model_provision"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                try { const t = JSON.parse(text); if (t && typeof t === "object") { tile.cfg = t; tile.cfgLoaded = true } }
                catch (e) { /* unreadable: tile stays hidden */ }
            }
        }
    }
    implicitHeight: theme.dockHeight
    implicitWidth: row.implicitWidth + 16

    FileView {
        id: progressView
        path: tile.progressPath
        watchChanges: true
        printErrors: false
        preload: true
        onLoaded: tile.raw = text()
        onFileChanged: reload()
        onLoadFailed: tile.raw = ""
    }
    FileView {
        id: sentinelView
        path: tile.sentinelPath
        watchChanges: true
        printErrors: false
        preload: true
        onLoaded: tile.sentinel = true
        onFileChanged: reload()
        onLoadFailed: tile.sentinel = false
    }
    // Atomic replaces and a file appearing after the shell started are not always inotify-visible: poll as a backstop.
    Timer {
        interval: 3000
        running: tile.visible || tile.info.state === "idle"
        repeat: true
        onTriggered: { progressView.reload(); sentinelView.reload() }
    }
    Row {
        id: row
        anchors.centerIn: parent
        spacing: Glass.inset
        Text {
            text: tile.info.state === "failed" ? tile.cs("icon_failed") : tile.info.state === "complete" ? tile.cs("icon_complete") : tile.cs("icon_progress")
            color: tile.tone
            font.family: tile.theme.fontFamily
            font.pixelSize: tile.theme.appIcon * 0.6
            anchors.verticalCenter: parent.verticalCenter
        }
        Column {
            anchors.verticalCenter: parent.verticalCenter
            spacing: 2 * Glass.hairline
            Text {
                text: tile.labelText
                color: tile.theme.fg
                font.family: tile.theme.fontFamily
                font.pixelSize: 11
            }
            Rectangle {
                width: 64; height: 3; radius: 1.5
                color: tile.theme.muted
                Rectangle { width: parent.width * tile.info.fraction; height: parent.height; radius: parent.radius; color: tile.tone }
            }
        }
    }
}
