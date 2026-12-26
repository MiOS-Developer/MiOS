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
import Quickshell.Hyprland

QS.Scope {
    id: bridge
    property bool serving: true
    // MIOS_OSK_BRIDGE points a test session at a candidate build.
    property string program: QS.Quickshell.env("MIOS_OSK_BRIDGE") || "/usr/libexec/mios/mios-inputd"
    // From the bridge (state lines).
    property bool running: proc.running
    property bool available: false
    property bool active: false
    property int activationGeneration: 0
    property string purpose: "none"
    property bool sensitive: false
    // The desktop is being used from a phone (Mobile.onPhone): the keyboards and the seat of this machine are not that
    // person's, so neither keeps the glass keyboard from opening over their text field.
    property bool onPhone: false
    property var hostKeyboard: null       // true / false / null (unknown: never taken as "no keyboard")
    property bool hostLocal: false
    readonly property var physicalKeyboard: onPhone ? false : hostKeyboard
    readonly property bool local: hostLocal || (onPhone && available)
    property bool routed: false
    // To the bridge: whether the keyboard that takes the controller is shown.
    property bool keyboardVisible: false
    // Native compositor address only; accessibility metadata cannot select a window.
    readonly property string targetAddress: DockLamp.addressOf(Hyprland.activeToplevel)
    property string fallbackAddress: ""
    property bool fallbackSensitive: false
    property int fallbackGeneration: 0
    readonly property bool fallbackActive: fallbackEligible && !!targetAddress && fallbackAddress === targetAddress
    readonly property bool fieldActive: active || fallbackActive
    property bool navigationRequested: false
    property string fallbackProgram: QS.Quickshell.env("MIOS_OSK_FOCUS") || "/usr/libexec/mios/mios-osk-focus.py"
    readonly property bool fallbackEligible: bridge.serving && bridge.local && bridge.physicalKeyboard === false
    property int fallbackRetryDelay: 3000
    property string fallbackLastError: ""
    function handleFallback(line) {
        if (!fallbackEligible) return
        let msg
        try { msg = JSON.parse(line) } catch (e) { return }
        if (!msg || typeof msg.address !== "string") return
        // Even the initial empty state means subscription succeeded.
        fallbackRetryDelay = 3000
        fallbackLastError = ""
        fallbackAddress = /^0x[0-9a-f]+$/.test(msg.address) ? msg.address : ""
        fallbackSensitive = msg.sensitive === true
        if (typeof msg.generation === "number") fallbackGeneration = msg.generation
        if (fallbackAddress) fallbackLease.restart()
        else fallbackLease.stop()
    }
    function resetFallback() {
        fallbackLease.stop()
        fallbackAddress = ""
        fallbackSensitive = false
    }
    function syncFallback() {
        // Keep all running writes imperative. Setting a bound Process.running
        // during a retry would otherwise break the hardware-keyboard binding.
        if (!fallbackEligible) {
            fallbackRetry.stop()
            fallbackRetryDelay = 3000
            fallbackLastError = ""
            resetFallback()
            fallbackProc.running = false
        } else if (!fallbackProc.running && !fallbackRetry.running) {
            fallbackProc.running = true
        }
    }
    function fallbackExited() {
        resetFallback()
        if (!fallbackEligible) return
        fallbackRetry.interval = fallbackRetryDelay
        fallbackRetryDelay = Math.min(30000, fallbackRetryDelay * 2)
        fallbackRetry.restart()
    }
    onFallbackEligibleChanged: syncFallback()
    Component.onCompleted: syncFallback()
    Timer { id: fallbackLease; interval: 900; onTriggered: bridge.resetFallback() }
    Process {
        id: fallbackProc
        command: [bridge.fallbackProgram]
        running: false
        stdout: SplitParser { onRead: data => bridge.handleFallback(data) }
        stderr: SplitParser {
            onRead: data => {
                // Only fixed reason codes are public diagnostics; never forward
                // arbitrary exception data or an application-provided payload.
                if (/^mios-osk-focus: (invalid-user|session-bus-unavailable|accessibility-bus-unavailable|registration-failed|bus-closed|internal-error)$/.test(data)
                        && data !== bridge.fallbackLastError) {
                    bridge.fallbackLastError = data
                    console.warn(data)
                }
            }
        }
        onExited: (code, status) => bridge.fallbackExited()
    }
    Timer {
        id: fallbackRetry
        interval: 3000
        onTriggered: bridge.syncFallback()
    }
    onTargetAddressChanged: if (fallbackAddress !== targetAddress) resetFallback()
    onLocalChanged: if (!local) resetFallback()
    signal control(string name, bool pressed)

    function send(obj) {
        if (proc.running) proc.write(JSON.stringify(obj) + "\n")
    }
    function commit(text) {
        if (active && keyboardVisible && local && !!targetAddress && typeof text === "string" && text.length > 0) send({ commit: text })
    }
    function handle(line) {
        let msg
        try { msg = JSON.parse(line) } catch (e) { return }
        if (!msg || typeof msg !== "object") return
        if (msg.type === "state") {
            available = msg.available === true
            active = msg.active === true
            if (typeof msg.activation_generation === "number") activationGeneration = msg.activation_generation
            purpose = typeof msg.purpose === "string" ? msg.purpose : "none"
            sensitive = msg.sensitive === true
            hostKeyboard = typeof msg.physical_keyboard === "boolean" ? msg.physical_keyboard : null
            hostLocal = msg.local === true
            routed = msg.routed === true
        } else if (msg.type === "control" && typeof msg.control === "string") {
            bridge.control(msg.control, msg.pressed === true)
        }
    }
    function reset() {
        available = false; active = false; purpose = "none"; sensitive = false
        hostKeyboard = null; hostLocal = false; routed = false
    }
    // Keep old bridge visibility messages compatible during a staged rollout:
    // an old binary rejects the new navigation-only message but still sees visibility.
    function syncNavigation() {
        send({ visible: keyboardVisible })
        send({ navigation: navigationRequested })
    }
    onKeyboardVisibleChanged: syncNavigation()
    onNavigationRequestedChanged: syncNavigation()

    Process {
        id: proc
        command: [bridge.program, "osk", "serve"]
        running: bridge.serving
        stdinEnabled: true
        stdout: SplitParser { onRead: data => bridge.handle(data) }
        // The bridge's own lines (state transitions and errors: flags and purpose, never field text) reach the journal.
        stderr: SplitParser { onRead: data => console.info(data) }   // console.log is debug: Quickshell hides it
        onStarted: bridge.syncNavigation()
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
