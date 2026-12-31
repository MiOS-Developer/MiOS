// AI-hint: Drives the real sign-in popup and the Services and Swarm views through one whole session, printing one SAW line per step; hud.rs runs it against a stand-in Portal.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs, usr/share/mios/quickshell/PortalLoginPopup.qml, usr/share/mios/quickshell/PortalData.qml
import QtQuick
import Quickshell as QS

QS.ShellRoot {
    id: root
    readonly property var pd: PortalSession.portal
    PortalLoginPopup { id: popup; portalData: root.pd; primaryOutput: true }
    PortalLoginPopup { id: second; portalData: root.pd; primaryOutput: false }
    QS.FloatingWindow {
        implicitWidth: 600; implicitHeight: 600; visible: true
        ServicesView { id: services; portal: root.pd; theme: Theme {} width: 600; }
        SwarmView { id: swarm; portal: root.pd; theme: Theme {} width: 600 }
    }
    function saw(step, more) {
        console.warn("SAW " + step + ": " + (popup.open ? "open" : "shut") + (pd.token ? " token " : " ") + (pd.authed ? "in" : "out")
            + " [" + pd.lastError + "] " + (more ? JSON.stringify(more) : ""))
    }
    function enter(password) { popup.input.text = password; popup.submitLogin() }
    // The cards a page draws, and a click on one of them.
    function cards(item) {
        return item.modelData ? [item] : [].concat(...Array.from(item.children).map(cards))
    }
    function forge() { return cards(services).find(c => c.modelData.id === "7") }
    function click(card) { Array.from(card.children).find(c => c instanceof MouseArea).clicked(null) }
    readonly property bool loaded: pd.authed && pd.services.length > 0 && pd.swarmNodes.length > 0

    // Each step runs once its condition holds.
    property int step: 0
    readonly property var steps: !pd.exportedPort ? [
        [() => !pd.portReader.running, () => { popup.submitLogin(); saw("no port", { sent: pd.login("right-pass"), url: pd.baseUrl })
            const urls = ["8123\n", "70000", "80@evil", "0"].map(p => { pd.resolvedPort = p; return pd.baseUrl })
            saw("ports", { urls: urls }) }],
    ] : [
        [() => true, () => { saw("start", { window: PortalLogin.promptWindow === null, rows: services.serviceRows.length + swarm.swarmRows.length }); PortalLogin.request() }],
        [() => popup.open, () => { saw("asked", { window: PortalLogin.promptWindow === popup, second: second.open, hidden: popup.input.echoMode === TextInput.Password }); enter("") }],
        [() => true, () => { saw("empty"); enter("   ") }],
        [() => true, () => { saw("blank"); enter("wrong-pass"); saw("sending", { left: popup.input.text }) }],
        [() => !pd.loading && pd.lastError, () => { saw("refused"); enter("right-pass") }],
        [() => loaded, () => { saw("signed in", { window: PortalLogin.promptWindow === null, cpu: pd.stats.cpu,
            services: services.serviceRows, swarm: swarm.swarmRows, shown: [cards(services).length, cards(swarm).length] })
            click(forge()) }],
        [() => pd.serviceDetail, () => { const unfolded = [forge().height > Glass.bar, services.describe(forge().detail)]
            click(forge()); saw("a service", { unfolded: unfolded, folded: forge().height === Glass.bar && !pd.serviceDetail }); click(forge()) }],
        // The next look at the status finds the session expired.
        [() => pd.serviceDetail, () => pd.refresh()],
        [() => !pd.authed && !pd.loading, () => { saw("expired", { ask: pd.expired, detail: pd.serviceDetail }); PortalLogin.request(); enter("right-pass") }],
        [() => loaded && !pd.loading, () => { const asked = pd.expired; PortalLogin.logout(); saw("signed out", { ask: asked, left: pd.services.length + pd.swarmNodes.length, stats: pd.stats }); PortalLogin.request() }],
        [() => popup.open, () => { PortalLogin.close(); saw("closed", { window: PortalLogin.promptWindow === null }) }],
    ]
    Timer {
        running: true; repeat: true; interval: 30
        onTriggered: {
            if (root.step >= root.steps.length) { Qt.quit(); return }
            const next = root.steps[root.step]
            if (!next[0]()) return
            root.step++
            next[1]()
        }
    }
}
