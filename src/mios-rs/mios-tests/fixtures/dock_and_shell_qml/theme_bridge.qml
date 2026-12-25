// AI-hint: Prints what Theme.qml takes from the bridge file, each time it changes.
// AI-related: usr/share/mios/quickshell/Theme.qml, src/mios-rs/mios-tests/src/dock_and_shell_qml/greeter_and_install.rs
import QtQuick
import Quickshell
import "quickshell"

ShellRoot {
    Theme { id: theme }
    readonly property string seen: ["seen", theme.fontSize, typeof theme.bg, typeof theme.accent, typeof theme.cursor, typeof theme.fontFamily].join(" ")
    onSeenChanged: console.info(seen)
    Component.onCompleted: console.info(seen)
}
