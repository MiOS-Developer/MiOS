// AI-hint: The glass keyboard's link to the focused text field: runs `mios-inputd osk serve`, which holds the seat's
// input method (zwp_input_method_v2). It reports when a text field takes or loses focus (active, purpose, sensitive),
// whether a typing keyboard is attached and whether this session is the active local one; it commits the keyboard's
// text into the field and relays the controller's keyboard presses (control) that mios-inputd routed to it. The bridge
// never reads the field's text; this object never logs what is typed.
// AI-related: tools/native/mios-inputd/src/osk.rs, usr/share/mios/quickshell/Sidebar.qml, VirtualKeyboard.qml, Config.qml,
// usr/share/mios/mios.toml [desktop.dock.osk] [keybindings.global.controller.osk]
import QtQuick
import Quickshell as QS
import Quickshell.Io

QS.Scope {
    id: bridge
    property bool serving: true
    // MIOS_OSK_BRIDGE points a test session at a candidate build.
    property string program: QS.Quickshell.env("MIOS_OSK_BRIDGE") || "/usr/libexec/mios/mios-inputd"
    // From the bridge (state lines).
    property bool running: proc.running
    property bool available: false
    property bool active: false
    property string purpose: "none"
    property bool sensitive: false
    property var physicalKeyboard: null   // true / false / null (unknown: never taken as "no keyboard")
    property bool local: false
    property bool routed: false
    // To the bridge: whether the keyboard that takes the controller is shown.
    property bool keyboardVisible: false
    signal control(string name, bool pressed)

    function send(obj) {
        if (proc.running) proc.write(JSON.stringify(obj) + "\n")
    }
    function commit(text) {
        if (active && typeof text === "string" && text.length > 0) send({ commit: text })
    }
    function handle(line) {
        let msg
        try { msg = JSON.parse(line) } catch (e) { return }
        if (!msg || typeof msg !== "object") return
        if (msg.type === "state") {
            available = msg.available === true
            active = msg.active === true
            purpose = typeof msg.purpose === "string" ? msg.purpose : "none"
            sensitive = msg.sensitive === true
            physicalKeyboard = typeof msg.physical_keyboard === "boolean" ? msg.physical_keyboard : null
            local = msg.local === true
            routed = msg.routed === true
        } else if (msg.type === "control" && typeof msg.control === "string") {
            bridge.control(msg.control, msg.pressed === true)
        }
    }
    function reset() {
        available = false; active = false; purpose = "none"; sensitive = false
        physicalKeyboard = null; local = false; routed = false
    }
    onKeyboardVisibleChanged: send({ visible: keyboardVisible })

    Process {
        id: proc
        command: [bridge.program, "osk", "serve"]
        running: bridge.serving
        stdinEnabled: true
        stdout: SplitParser { onRead: data => bridge.handle(data) }
        // The bridge's own lines (state transitions and errors: flags and purpose, never field text) reach the journal.
        stderr: SplitParser { onRead: data => console.info(data) }   // console.log is debug: Quickshell hides it
        onStarted: bridge.send({ visible: bridge.keyboardVisible })
        onExited: (code, status) => {
            if (code !== 0) console.warn("mios-inputd osk serve exited " + code)
            bridge.reset()
            if (bridge.serving) restart.restart()
        }
    }
    // A bridge that exits (compositor restart, a seat change) comes back; never in a tight loop.
    Timer {
        id: restart
        interval: 3000
        onTriggered: if (bridge.serving && !proc.running) proc.running = true
    }
}
