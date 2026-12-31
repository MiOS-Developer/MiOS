import QtQuick
import Quickshell as QS
QS.ShellRoot {
    SecretPrompt { id: dialog }
    Timer { running: true; interval: 500; onTriggered: { dialog.input.text = "pw"; dialog.submitSecret() } }
}
