// AI-hint: The dock's real singletons and views without a desktop; dock.rs drives them through the "docklamp" and "fixture" IPC targets.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs, usr/share/mios/quickshell/DockLamp.qml
import QtQuick
import Quickshell
import Quickshell.Io

ShellRoot {
    id: root
    property var apps: [
        { id: "mios-portal.desktop", name: "Portal", genericName: "Browser", icon: "web-browser", keywords: [] },
        { id: "mios-terminal.desktop", name: "Terminal", genericName: "Shell", icon: "utilities-terminal", keywords: ["console"] },
        { id: "mios-configurator.desktop", name: "Settings", genericName: "System", icon: "preferences-system", keywords: [] },
        { id: "mios-svc-code-server.desktop", name: "MiOS Code", icon: "text-editor", meshService: true, meshState: "online" },
        { id: "mios-svc-code-server", name: "Duplicate Code", icon: "text-editor", meshService: true, meshState: "online" },
        { id: "org.gnome.Nautilus.desktop", name: "Files", genericName: "File Manager", icon: "system-file-manager", keywords: [] },
        { id: "mios-agent-apps-helper.desktop", name: "Helper", genericName: "AI", icon: "applications-internet", keywords: [] }
    ]
    property var stars: [apps[1]]
    property QtObject fakeDock: QtObject {
        property var applications: root.apps
        property var starredApplications: root.stars
        property string launched: ""
        function launch(entry, rect) { launched = entry.id }
    }
    property DockExpanded grid: DockExpanded { width: 640; height: 600; theme: Theme {} dockRoot: root.fakeDock; open: true }
    property ServicesView services: ServicesView { portal: PortalData {} theme: Theme {} }
    property var log: []
    property Connections watch: Connections {
        target: DockLamp
        function onMinimizedWindowsChanged() { root.log.push({ ms: Date.now(), windows: DockLamp.minimizedWindows.map(m => m.address) }) }
    }
    property Timer churn: Timer {
        property int n: 0
        interval: 1; repeat: true
        onTriggered: root.publish(++n)
    }
    function publish(x) {
        DockLamp.setOutput("HDMI-A-1", DockLamp.computeOutputGeometry({ monX: x, monY: 0, screenLogicalW: 1920, screenLogicalH: 1080, ui: 1,
            edgeMargin: 8, dockHeight: 56, dockRevealPx: 2, visible: true, edge: "bottom",
            tiles: [{ kind: "drawer", scale: 1 }, { kind: "icon", app_id: "test-app", desktop_id: "test-app.desktop", classes: ["test-app"], scale: 1 }] }))
    }
    function row(id) { return grid.appRows.find(r => r.id === id) }
    Component.onCompleted: { publish(0); DockLamp.flushDockWrite() }

    IpcHandler {
        target: "fixture"
        function many(calls: string): string { return JSON.stringify(JSON.parse(calls).all.map(([name, ...args]) => DockLamp.ipc[name](...args))) }
        function agePending(ms: int): void { DockLamp.pendingLaunches = DockLamp.pendingLaunches.map(p => Object.assign({}, p, { time_ms: Date.now() - ms })) }
        function setChurn(on: bool): string { root.churn.running = on; return JSON.stringify({ ms: Date.now(), n: root.churn.n, writes: DockLamp.writeCount }) }
        // The window leaves the minimized workspace while its restore still runs.
        function restore(address: string, spellings: string): string {
            root.log.push({ ms: Date.now(), restored: address })
            const said = spellings.split(",").map(spelling => DockLamp.ipc.restore(spelling, "icon"))
            DockLamp.fixtureClients = DockLamp.fixtureClients.filter(c => c.address !== address)
            return JSON.stringify(said)
        }
        function timeline(): string { return JSON.stringify(root.log) }

        function catalog(): string {
            DockLamp.refreshCatalog()
            const local = [{ id: "mios-svc-code-server.desktop", name: "old local IDE" }, { id: "local.desktop", name: "local app" }]
            return JSON.stringify({ rows: root.services.serviceRows, entries: DockLamp.meshApplications(local, ["mios-svc-code-server"]),
                ipc: JSON.parse(DockLamp.ipc.state()).mesh_catalog, valid: DockLamp.serviceHrefValid("https://code-server.tail-test.ts.net/", "code-server"),
                spoof: DockLamp.serviceHrefValid("https://evil.tail-test.ts.net/", "code-server") })
        }

        function inventory(): void {
            DockLamp.desktopInventory = { "mios-portal": { bundled: true, categories: ["Network"], visible: true },
                "mios-terminal": { bundled: true, categories: ["TerminalEmulator"], visible: true },
                "mios-configurator": { bundled: true, categories: ["Settings"], visible: true },
                "org.gnome.nautilus": { bundled: false, categories: ["FileManager"], visible: true },
                "mios-agent-apps-helper": { bundled: false, categories: ["Development"], visible: true } }
        }
        function folders(): string {
            return JSON.stringify({ loaded: DockConfig.loaded, ids: root.grid.appRows.map(r => r.id), folder: root.grid.openFolder, launched: root.fakeDock.launched,
                search: DockLamp.appGridRows(root.apps, root.stars, "console", "").map(r => r.id), all: DockLamp.appGridRows(root.apps, root.stars, "code", "web-ai").map(r => r.id) })
        }
        function activate(id: string): void { root.grid.activateApp(root.row(id), null) }
        function back(): void { root.grid.closeOrBack() }
        function remove(id: string): void { root.apps = root.apps.filter(a => a.id !== id) }
        function sidecar(receipt: string): void { DockLamp.parseAgentApps(receipt) }
    }
}
