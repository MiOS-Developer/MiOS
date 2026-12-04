// AI-hint: The session's polkit authentication agent: when an application needs an administrator (mounting or unlocking
// an internal disk, user accounts, pkexec), it asks for the password in the MiOS dialog. Without an agent polkit
// refuses such a request at once and the application only reports that it is not authorized.
// AI-related: usr/share/mios/quickshell/SecretPrompt.qml, usr/share/mios/quickshell/Config.qml
import QtQuick
import Quickshell as QS
import Quickshell.Services.Polkit

QS.Scope {
    PolkitAgent { id: agent }
    readonly property var flow: agent.flow
    // Choosing another administrator than the first one also ends a polkit session, which then counts as failed. Only a
    // failure that follows an answer is a refused password.
    property bool answered: false
    property bool refused: false
    Connections {
        target: flow
        function onAuthenticationFailed() { refused = answered; answered = false }
    }
    // polkit lists every administrator: start with the person at the screen. By number: USER keeps the old name after
    // an account is renamed. The session's runtime directory is /run/user/<uid>.
    function ownIdentity(identities, runtimeDir) {
        const uid = String(runtimeDir).split("/").pop()
        return Array.from(identities || []).find(i => !i.isGroup && String(i.id) === uid) || null
    }
    onFlowChanged: {
        answered = refused = false
        const own = flow ? ownIdentity(flow.identities, QS.Quickshell.env("XDG_RUNTIME_DIR")) : null
        if (own) flow.selectedIdentity = own
    }
    QS.LazyLoader {
        active: agent.isActive
        SecretPrompt {
            standalone: false
            promptTitle: "Administrator password"
            promptMessage: flow ? flow.message + (flow.selectedIdentity ? "\n\nPassword of " + flow.selectedIdentity.string + ":" : "") : ""
            showTyping: flow ? flow.responseVisible : false
            problem: flow && flow.supplementaryMessage ? flow.supplementaryMessage
                   : refused ? "That password was not accepted. Try again." : ""
            onSubmitted: secret => {
                if (!flow) return
                refused = false
                answered = true
                flow.submit(secret)
            }
            onCancelled: if (flow) flow.cancelAuthenticationRequest()
        }
    }
}
