// AI-hint: Fixture: shell that loads the polkit prompt and prints what it shows.
import QtQuick
import Quickshell as QS
QS.ShellRoot {
    QS.LazyLoader { id: agent; LOADER }
    Timer { running: true; repeat: true; interval: 300; onTriggered: {
        const dialog = agent.item ? agent.item.dialog.item : null
        if (!dialog) return
        const show = () => console.warn("SHOWN [" + dialog.promptMessage.replace(/\n/g, " ") + "] [" + dialog.problem + "]")
        const answer = secret => { dialog.input.text = secret; dialog.submitSecret() }
        show()
        answer("wrong")
        show()
        answer("pw")
        show()
        dialog.cancelPrompt()
        Qt.quit()
    } }
}
