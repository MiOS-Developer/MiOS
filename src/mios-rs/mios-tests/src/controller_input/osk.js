// AI-hint: Runs the glass keyboard's own QML functions in Node; `qml` holds the text of each file by name.
// AI-related: src/mios-rs/mios-tests/src/controller_input/controller_rest.rs, usr/share/mios/quickshell/OskPresentation.qml
const assert = require("assert").strict
const fn = (file, name) => {
    const found = qml[file].match(new RegExp(`^( +)function ${name}\\(.*?^\\1\\}$`, "ms"))
    assert(found, `${file}.${name}`)
    return found[0]
}
// The named functions of a file, running on the properties of `state`.
const functions = (file, names, state) => {
    const body = names.map(name => fn(file, name)).join("\n")
    return new Function("state", `with (state) { ${body}\nreturn { ${names} } }`)(state)
}

// OskPresentation: a field opens the keyboard only here and with no typing keyboard; by hand it always opens.
const shown = given => {
    const state = { enabled: true, autoEnabled: true, local: true, physicalKeyboard: false, fieldActive: true,
                    manual: false, dismissed: false, autoPresented: false, ...given }
    for (const [, name, rule] of qml.OskPresentation.matchAll(/readonly property bool (\w+): (.*(?:\n +&& .*)*)/g))
        Object.defineProperty(state, name, { get: new Function(`with (this) { return ${rule} }`) })
    return state.shown
}
for (const [given, want] of [
    [{}, true], [{ physicalKeyboard: true }, false], [{ physicalKeyboard: null }, false], [{ fieldActive: false }, false],
    [{ local: false }, false], [{ autoEnabled: false }, false], [{ dismissed: true }, false], [{ enabled: false }, false],
    [{ manual: true, autoEnabled: false, physicalKeyboard: true }, true], [{ manual: true, enabled: false }, false],
]) assert.equal(shown(given), want, JSON.stringify(given))

// Config: the toggle turns around what is shown.
const shell = { oskBridge: { targetAddress: "0x1" }, oskManual: false, oskDismissed: false, oskManualTarget: "" }
shell.shellRoot = { get oskShown() { return shell.oskManual }, setOsk: functions("Config", ["setOsk"], shell).setOsk }
const toggle = qml.Config.match(/function toggle\(\): void \{ (shellRoot\.setOsk\(.*\)) \}/)
assert(toggle)
for (const want of [true, false]) {
    new Function("shellRoot", toggle[1])(shell.shellRoot)
    assert.deepEqual([shell.oskManual, shell.oskDismissed, shell.oskManualTarget], [want, !want, want ? "0x1" : ""])
}

// OskBridge: only a plain true or false says whether a keyboard is attached.
const sent = [], pressed = []
const bridge = { available: false, active: false, activationGeneration: 0, purpose: "", sensitive: false, hostKeyboard: false,
                 hostLocal: false, onPhone: false, routed: false, keyboardVisible: true, targetAddress: "0x1", send: x => sent.push(x),
                 bridge: { control: (...x) => pressed.push(x) } }
for (const [, name, rule] of qml.OskBridge.matchAll(/readonly property (?:bool|var) (physicalKeyboard|local): (.*)/g))
    Object.defineProperty(bridge, name, { get: new Function(`with (this) { return ${rule} }`) })
const { handle, commit } = functions("OskBridge", ["handle", "commit"], bridge)
for (const [said, want] of [["true", true], ["false", false], ["null", null], ["1", null], ["\"no\"", null]]) {
    handle(`{"type":"state","active":true,"local":true,"physical_keyboard":${said}}`)
    assert.equal(bridge.physicalKeyboard, want, said)
}
handle('{"type":"state","active":true,"local":true}')
assert.deepEqual([bridge.physicalKeyboard, bridge.local], [null, true])
// From a phone, neither this machine's keyboards nor its seat keep the glass keyboard away.
handle('{"type":"state","active":true,"local":false,"physical_keyboard":true}')
assert.deepEqual([bridge.physicalKeyboard, bridge.local], [true, false])
bridge.onPhone = bridge.available = true
assert.deepEqual([bridge.physicalKeyboard, bridge.local], [false, true])
bridge.available = false
assert.equal(bridge.local, false)
bridge.onPhone = false
handle('{"type":"control","control":"up","pressed":true}')
assert.deepEqual(pressed, [["up", true]])

// VirtualKeyboard: a key types through the bridge, and nothing without an active field.
const keyboard = { targetInput: null, imBridge: { active: true, commit }, shiftActive: false, capsActive: false,
                   micOpen: false, ctrlActive: false, altActive: false, superActive: false, clearTemporaryMods() {} }
const { dispatchChar } = functions("VirtualKeyboard", ["dispatchChar"], keyboard)
dispatchChar("x", "x")
assert.deepEqual(sent, [], "typed into a session that is not at this machine")
bridge.hostLocal = true
dispatchChar("a", "a")
assert.deepEqual(sent, [{ commit: "a" }])
bridge.active = false
dispatchChar("b", "b")
commit("")
assert.equal(sent.length, 1)
// While the microphone listens, a key ends that and types nothing.
let cancelled = 0
keyboard.imBridge.cancelVoice = () => cancelled++
bridge.active = keyboard.micOpen = true
dispatchChar("c", "c")
assert.deepEqual([cancelled, sent.length], [1, 1])

// Sidebar: the controller's presses, only while the keyboard is open.
const did = []
const dock = { keyboardOpen: false }, root = { oskHeld: "", oskStep: name => did.push(name), closeOrToggleKeyboard: () => did.push("close") }
const { onControl } = functions("Sidebar", ["onControl"], {
    dock, root, oskRepeater: { stop() {}, restart() {} }, DockConfig: { oskRepeat: [400, 60] },
    mobileKeys: { activateFocused: () => did.push("activate"), character: text => did.push(text) },
})
onControl("up", true)
dock.keyboardOpen = true
for (const name of ["up", "down", "left", "right", "backspace", "activate", "space", "close"]) {
    onControl(name, true)
    onControl(name, false)
}
assert.deepEqual(did, ["up", "down", "left", "right", "backspace", "activate", " ", "close"])
assert.equal(root.oskHeld, "")
assert(qml.Sidebar.includes("navActive: dock.keyboardOpen && !!root.oskBridge && root.oskBridge.routed"))

// KeyboardLayout: left and right wrap in a row, up and down stop at the edges, activate clicks the key.
const clicked = []
const row = y => [0, 1, 2].map(x => ({ x: x * 10, width: 10, clicked: () => clicked.push([y, x]) }))
const rows = [row(0), row(1)]
const layout = { cursorRow: 0, cursorCol: 0, width: 30, visibleRows: () => rows, rowButtons: y => rows[y],
                 exitFocus: () => assert.fail("left the keyboard"), get focusedButton() { return rows[this.cursorRow][this.cursorCol] } }
const { navigate, activateFocused } = functions("KeyboardLayout", ["moveHorizontal", "moveVertical", "navigate", "activateFocused"], layout)
for (const step of ["left", "up", "down", "down", "right", "right"]) {
    navigate(step)
    activateFocused()
}
assert.deepEqual(clicked, [[0, 2], [0, 2], [1, 2], [1, 2], [1, 0], [1, 1]])
