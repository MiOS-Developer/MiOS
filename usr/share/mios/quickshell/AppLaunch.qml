// AI-hint: Shared desktop entry launcher. Rust preflight recovers missing portal mounts and bounds sandbox probes; desktop launcher decouples stdio and handles desktop activation, while configured terminal opens TUIs. Checks time out with visible failure.
// AI-related: tools/native/mios-gen/src/app_preflight.rs, Sidebar.qml, Search.qml, usr/share/mios/mios.toml [desktop.launch], usr/libexec/mios/mios-desktop-launch
pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

Singleton {
    id: launches
    property var cfg: ({})
    property var jobs: ({})
    readonly property int timeoutMs: Math.max(1000, Number(cfg.overall_timeout_ms) || 15000) + 1000
    property Process policyReader: Process {
        command: [Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get", "--section", "desktop.launch"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                try { launches.cfg = JSON.parse(text) } catch (e) { console.warn("Application launch policy could not be read") }
            }
        }
    }
    // The installed desktop entry starts the native app without the catalog's
    // Wayland flags. GIO field codes and launch receipts still belong to the
    // desktop dispatcher. Never add flags to a user override or a nested app.
    property string nativeChatDesktop: ""
    property Process nativeChatReader: Process {
        command: [Quickshell.env("MIOS_TOML_GET") || "/usr/bin/mios-toml-get", "--section", "agent_cli.desktop_apps.apps.chatgpt"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const app = JSON.parse(text)
                    if (app.launch_flags?.includes("--ozone-platform=wayland"))
                        launches.nativeChatDesktop = app.vendor_icon_metadata || ""
                } catch (e) { launches.nativeChatDesktop = "" }
            }
        }
    }
    function inputMethodArgs(desktopFile) {
        if (!nativeChatDesktop || nativeChatDesktop !== desktopFile || !DockConfig.oskEnabled
                || !Quickshell.env("WAYLAND_DISPLAY") || !cfg.desktop_launcher_program) return []
        return ["--ozone-platform=wayland", "--enable-wayland-ime", "--wayland-text-input-version=3",
                "--force-renderer-accessibility"]
    }
    function failed(entry, message) {
        console.warn("Application launch failed:", entry ? entry.id : "", message)
        Quickshell.execDetached([cfg.notification_program || "notify-send", "Could not open " + (entry ? entry.name : "application"), message])
    }
    function finished(key) {
        const next = Object.assign({}, jobs)
        delete next[key]
        jobs = next
    }
    // The apps to choose from: one entry per desktop id, none another desktop's own (OnlyShowIn/NotShowIn). Of several
    // with one name, MiOS's own comes first, then the one pinned to the dock.
    function choices(entries, pinned) {
        const rank = e => e.id.startsWith("mios-") ? 2 : DockLamp.isPinned(e, pinned) ? 1 : 0
        const apps = [], seen = new Set(), best = new Map()
        for (const e of entries) {
            const id = DockLamp.canonAppId(e).toLowerCase()
            if (!id || seen.has(id) || e.noDisplay || !DockLamp.desktopVisible(e)) continue
            seen.add(id); apps.push(e)
            best.set(e.name, Math.max(best.get(e.name) || 0, rank(e)))
        }
        return apps.filter(e => rank(e) === best.get(e.name))
    }
    function launch(entry, output, rect) {
        if (!entry || !entry.id || entry.folder || entry.folderBack || (entry.agentApp && !entry.agentNative) || jobs[entry.id]) return
        if (entry.meshService) { DockLamp.openService(entry); return }
        const job = checkFactory.createObject(launches, {entry: entry, outputName: output || "", iconRect: rect || []})
        const next = Object.assign({}, jobs)
        next[entry.id] = job
        jobs = next
        job.running = true
    }
    // Terminals pane: the REAL terminal emulator from [desktop.launch].terminal_command (no embedded
    // terminal, no browser). The configured argv ends in the "-e"-style flag, so the login shell follows it.
    function openTerminal(title) {
        const terminal = cfg.terminal_command || []
        if (!terminal.length) { failed({id: "terminal", name: "terminal"}, "The application terminal is not configured."); return false }
        const shell = cfg.terminal_shell || Quickshell.env("SHELL") || "sh"
        Quickshell.execDetached({command: terminal.map(a => String(a).split("{name}").join(title || "MiOS")).concat([shell])})
        return true
    }
    property Component dispatchFactory: Component {
        Process {
            id: dispatcher
            property var entry
            // Decoupled from preflight pipe collectors: no stdout/stderr pipes created.
            onExited: (code, status) => {
                if (code !== 0) launches.failed(entry, "The application launch command failed. Please try again.")
                launches.finished(entry.id)
                Qt.callLater(() => dispatcher.destroy())
            }
        }
    }
    property Component checkFactory: Component {
        Process {
            id: check
            property var entry
            property string outputName: ""
            property var iconRect: []
            property string result: ""
            property bool expired: false
            command: [Quickshell.env("MIOS_APP_PREFLIGHT") || "/usr/bin/mios-gen", "app-preflight", "--desktop", entry.id]
            stdout: StdioCollector { onStreamFinished: check.result = text }
            stderr: SplitParser { onRead: data => console.warn("Application preflight:", data) }
            property Timer limit: Timer {
                interval: launches.timeoutMs
                running: check.running
                onTriggered: {
                    check.expired = true
                    check.signal(9)
                    launches.failed(check.entry, "Application startup timed out. Please try again.")
                    launches.finished(check.entry.id)
                }
            }
            onExited: (code, status) => {
                if (!expired) {
                    let response = ({})
                    try { response = JSON.parse(result) } catch (e) {}
                    if (code === 0 && response.ok && response.desktop_file) {
                        const targetOutput = outputName || (Quickshell.screens.length ? Quickshell.screens[0].name : "")
                        const r = (Array.isArray(iconRect) && iconRect.length === 4 && iconRect.some(x => x > 0))
                            ? iconRect
                            : [936, 1016, 48, 48]
                        if (targetOutput)
                            DockLamp.recordLaunch(entry, targetOutput, r)
                        if (entry.runInTerminal) {
                            const terminal = launches.cfg.terminal_command || []
                            if (!terminal.length) launches.failed(entry, "The application terminal is not configured.")
                            else Quickshell.execDetached({command: terminal.map(a => String(a).split("{name}").join(entry.name)).concat(Array.from(entry.command)), workingDirectory: entry.workingDirectory})
                            launches.finished(entry.id)
                        } else {
                            // GIO handles D-Bus activation and desktop field
                            // codes; execute() omits some of these.
                            let argv = [launches.cfg.desktop_launcher_program || "gio", "launch", response.desktop_file]
                            argv = argv.concat(launches.inputMethodArgs(response.desktop_file))
                            let envArgs = ["XDG_CURRENT_DESKTOP=Hyprland:GNOME:Phosh"]
                            if (response.unset_environment && response.unset_environment.length) {
                                let prefix = [launches.cfg.environment_program || "env"]
                                response.unset_environment.forEach(name => { prefix.push("-u"); prefix.push(name) })
                                argv = prefix.concat(envArgs).concat(argv)
                            } else {
                                argv = [launches.cfg.environment_program || "env"].concat(envArgs).concat(argv)
                            }
                            // Decouple dispatch from the pipe-collecting preflight Process
                            const dispatchJob = dispatchFactory.createObject(launches, {entry: entry, command: argv})
                            const next = Object.assign({}, launches.jobs)
                            next[entry.id] = dispatchJob
                            launches.jobs = next
                            dispatchJob.running = true
                        }
                    } else {
                        launches.failed(entry, response.error || "Application services are unavailable. Please try again.")
                        launches.finished(entry.id)
                    }
                }
                Qt.callLater(() => check.destroy())
            }
        }
    }
}
