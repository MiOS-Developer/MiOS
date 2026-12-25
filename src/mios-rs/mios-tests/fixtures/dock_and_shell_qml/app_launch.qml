// AI-hint: Starts apps through the real shared launcher, prints when no launch is pending, or which still are well before the built-in time limit, and quits.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs, usr/share/mios/quickshell/AppLaunch.qml
import QtQuick
import Quickshell

ShellRoot {
    id: root
    property real begun: 0
    Timer {
        interval: 50; repeat: true; running: true
        onTriggered: {
            if (!root.begun) {
                if (!AppLaunch.cfg.desktop_launcher_program) return
                root.begun = Date.now()
                const app = (id, name, more) => AppLaunch.launch(Object.assign({ id: id, name: name, runInTerminal: false, command: ["true"], workingDirectory: "" }, more))
                app("success", "Success"); app("success", "Success")
                app("failed", "Failure")
                app("dispatch-failed", "Dispatch failure")
                app("timeout", "Timeout")
                app("terminal", "Terminal test", { runInTerminal: true, command: ["synthetic-tui", "--flag"] })
            } else if (!Object.keys(AppLaunch.jobs).length) {
                console.warn("NOTHING PENDING")
                Qt.quit()
            } else if (Date.now() - root.begun > 8000) {
                console.warn("STILL PENDING", Object.keys(AppLaunch.jobs))
                Qt.exit(1)
            }
        }
    }
}
