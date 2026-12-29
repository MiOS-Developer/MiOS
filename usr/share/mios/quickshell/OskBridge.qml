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
import Quickshell.Services.Pipewire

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

    // One native activation, one visible dock, one explicitly selected mic.
    // Never arm on accessibility/manual navigation alone or on a phone session.
    // PipeWire already powers the panel. Track only the source nodes while
    // the local keyboard is visible. This never creates a capture stream.
    readonly property var sourceNodes: serving && keyboardVisible && hostLocal && !onPhone
        ? Pipewire.nodes.values.filter(n => n && n.type === PwNodeType.AudioSource) : []
    PwObjectTracker { objects: bridge.sourceNodes }
    function microphoneList(nodes, preferred) {
        const list = []
        for (const node of nodes) {
            if (!node || !node.ready) continue
            const props = node.properties
            const serial = Number(props["object.serial"])
            if (!Number.isSafeInteger(serial) || serial <= 0 || !node.id || !node.name
                    || !props["device.id"] || props["media.class"] !== "Audio/Source"
                    || !["alsa", "bluez5"].includes(props["device.api"])
                    || ["true", "1"].includes(String(props["node.virtual"]))
                    || ["true", "1"].includes(String(props["stream.capture.sink"]))) continue
            const label = node.description || node.nickname || node.name
            const pad = /dualsense/i.test(label)
            list.push({ node: node, id: node.id, serial: serial, name: node.name,
                        label: pad ? "DualSense" : label, priority: pad ? 0 : node === preferred ? 1 : 2 })
        }
        return list.sort((a,b) => a.priority - b.priority || a.serial - b.serial)
    }
    readonly property var microphones: microphoneList(sourceNodes, Pipewire.defaultAudioSource)
    property string chosenName: ""
    property string lostName: ""
    property var recordingSource: null
    readonly property var selectedMic: chooseMic(microphones, chosenName || lostName)
    function chooseMic(list, name) {
        return name ? list.find(m => m.name === name) || null : list[0] || null
    }
    function nextMic() {
        if (voiceState || !microphones.length) return
        const index = microphones.indexOf(selectedMic)
        chosenName = microphones[(index + 1) % microphones.length].name
        lostName = ""
    }
    property string lastMicName: ""
    onMicrophonesChanged: {
        // Fail closed on unplug, even if the session default switches. An
        // explicit selection or the same device returning can clear the gap.
        if (keyboardVisible && lastMicName && !chosenName && !lostName
                && !microphones.some(m => m.name === lastMicName)) lostName = lastMicName
        const next = chooseMic(microphones, chosenName || lostName)
        lastMicName = next ? next.name : ""
    }
    readonly property bool sourcePresent: !!recordingSource && microphones.some(m =>
        m.node === recordingSource.node && m.id === recordingSource.id && m.serial === recordingSource.serial)
    // voiceBound includes sourcePresent, so disconnect and blur use the same revocation.
    property bool voiceStream: false
    property int voiceEpoch: -1
    property int voiceId: 0
    property string voiceState: ""
    property string voiceText: ""
    property string voiceTarget: ""
    property int voiceGeneration: 0
    property int voiceStartEpoch: 0
    // Native IM activation is mandatory. AT-SPI can report the same field
    // later, particularly for deeply nested Chromium contenteditable nodes.
    property int voiceFallbackGeneration: -1
    property int voiceFallbackBaseline: 0
    readonly property bool voiceAllowed: voiceStream && running && serving && keyboardVisible && hostLocal && !onPhone
        && available && active && !!targetAddress && !sensitive && !fallbackSensitive && voiceEpoch >= 0
    readonly property bool voiceBound: voiceAllowed && sourcePresent && activationGeneration === voiceGeneration
        && voiceTarget === targetAddress && voiceStartEpoch === voiceEpoch
        && (voiceFallbackGeneration < 0 || (fallbackActive && fallbackGeneration === voiceFallbackGeneration))
    onVoiceBoundChanged: if (!voiceBound) cancelVoice()
    onFallbackGenerationChanged: syncVoiceFocus()
    function syncVoiceFocus() {
        if (!voiceState) return
        // Only the first matching positive observation can join the native
        // binding. A new field, stale lease, blur or conflicting report revokes it.
        if (!voiceBound || voiceFallbackGeneration >= 0 || !fallbackActive
                || fallbackSensitive || fallbackGeneration !== voiceFallbackBaseline + 1
                || fallbackAddress !== voiceTarget) {
            cancelVoice()
            return
        }
        voiceFallbackGeneration = fallbackGeneration
    }
    onPurposeChanged: cancelVoice()
    function voiceSend(action) {
        const request = { action: action, id: voiceId, generation: voiceGeneration, epoch: voiceStartEpoch }
        if (action === "record") request.source = [recordingSource.id, recordingSource.serial]
        send({ voice: request })
    }
    function cancelVoice() {
        if (voiceState) voiceSend("cancel")
        voiceState = ""
        voiceText = ""
        // Revoke synchronously. Clear the inputs to the voiceBound binding
        // after its change notification, unless another recording has started.
        const cancelled = voiceId
        Qt.callLater(() => {
            if (voiceId !== cancelled || voiceState) return
            voiceTarget = ""
            recordingSource = null
            voiceFallbackGeneration = -1
        })
    }
    function voiceAction(action) {
        if (action === "cancel") { cancelVoice(); return }
        if (!voiceAllowed) return
        if (action === "next") { nextMic(); return }
        if (action === "record" && !voiceState) {
            if (!selectedMic || !selectedMic.node || !selectedMic.node.ready) return
            voiceFallbackBaseline = fallbackGeneration
            voiceFallbackGeneration = fallbackActive ? fallbackGeneration : -1
            recordingSource = selectedMic
            voiceId = voiceId >= 2147483647 ? 1 : voiceId + 1
            voiceGeneration = activationGeneration
            voiceStartEpoch = voiceEpoch
            voiceTarget = targetAddress
            if (!voiceBound) { cancelVoice(); return }
            voiceState = "starting"
            voiceText = recordingSource.label
        } else if (!voiceBound || !voiceState) return
        else if (action === "stop" && voiceState === "starting") { cancelVoice(); return }
        else if (action === "stop" && voiceState === "recording") voiceState = "stopping"
        else return
        voiceSend(action)
    }
    Timer {
        interval: 200
        repeat: true
        // The helper exits after answering the final insert. Another write
        // to its closed stdin can tear down the native job before commit_string.
        // The native one-second lease still expires and cancel stays available.
        running: bridge.voiceBound && !!bridge.voiceState
            && bridge.voiceState !== "error" && bridge.voiceState !== "inserting"
        onTriggered: if (running) bridge.voiceSend("keep")
    }
    function voiceEvent(msg) {
        if (!voiceBound || !voiceState || msg.id !== voiceId || voiceState === "error") return
        if (msg.state === "closed") {
            if (voiceState === "starting") {
                voiceState = "error"
                voiceText = "Local dictation unavailable"
            } else cancelVoice()
            return
        }
        if (msg.state === "partial") {
            if (voiceState === "recording") voiceText = msg.text
            return
        }
        // Only one outstanding offer per helper. Each acknowledgement is
        // bound to the recording-start window, device and IM generation.
        if (msg.state === "stable") {
            if (["recording", "stopping", "processing"].includes(voiceState) && msg.text) {
                voiceText = ""
                voiceSend("insert")
            }
            return
        }
        if (msg.state === "final") {
            if (voiceState !== "processing" || !msg.text) return
            voiceState = "inserting"
            voiceText = ""
            voiceSend("insert")
            return
        }
        if (msg.state === "processing" && voiceState !== "stopping") return
        if (voiceState === "inserting" && msg.state !== "error") return
        voiceState = msg.state
        voiceText = msg.text || ""
    }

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
            voiceStream = msg.voice_stream === true
            voiceEpoch = typeof msg.voice_epoch === "number" ? msg.voice_epoch : -1
            available = msg.available === true
            active = msg.active === true
            if (typeof msg.activation_generation === "number") activationGeneration = msg.activation_generation
            purpose = typeof msg.purpose === "string" ? msg.purpose : "none"
            sensitive = msg.sensitive === true
            hostKeyboard = typeof msg.physical_keyboard === "boolean" ? msg.physical_keyboard : null
            hostLocal = msg.local === true
            routed = msg.routed === true
        } else if (msg.type === "voice") {
            voiceEvent(msg)
        } else if (msg.type === "control" && typeof msg.control === "string") {
            bridge.control(msg.control, msg.pressed === true)
        }
    }
    function reset() {
        cancelVoice()
        voiceEpoch = -1
        available = false; active = false; purpose = "none"; sensitive = false
        hostKeyboard = null; hostLocal = false; routed = false
    }
    // Keep old bridge visibility messages compatible during a staged rollout:
    // an old binary rejects the new navigation-only message but still sees visibility.
    function syncNavigation() {
        send({ visible: keyboardVisible })
        send({ navigation: navigationRequested })
    }
    onKeyboardVisibleChanged: {
        if (!keyboardVisible) { chosenName = ""; lostName = ""; lastMicName = "" }
        syncNavigation()
    }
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
