// AI-hint: Runs the JavaScript of the shell's keyboard link, phone verdict and Portal login outside Quickshell, on fake processes, timers and windows.
// AI-related: usr/share/mios/quickshell/OskBridge.qml, usr/share/mios/quickshell/Mobile.qml, usr/share/mios/quickshell/VirtualKeyboard.qml, usr/share/mios/quickshell/Config.qml, usr/share/mios/quickshell/PortalLoginPopup.qml
// Usage: MOBILE=[desktop.mobile] as JSON node qml_functions.js QUICKSHELL_DIR CASE
const fs = require("fs"), { deepEqual } = require("assert").strict, [dir, wanted] = process.argv.slice(2)

// An object with the properties, computed properties, on...Changed handlers and functions of the block that starts at `from`.
function load(file, from, fakes) {
    let text = fs.readFileSync(`${dir}/${file}.qml`, "utf8"), at = text.indexOf(from)
    if (at < 0) throw Error(`${file}.qml has no ${from}`)
    const indent = " ".repeat(at - text.lastIndexOf("\n", at) - 1)
    text = text.slice(at, text.indexOf(`\n${indent}}`, at)).replaceAll(`\n${indent}    `, "\n    ")
    const me = { ...fakes }, inside = code => new Function("me", `with (me) { return ${code} }`)
    for (const [, name, value] of text.matchAll(/^    property \w+ (\w+): (.*?)(?: +\/\/.*)?$/gm))
        if (!(name in me)) me[name] = inside(`(${value})`)(me)
    for (const [, name, value] of text.matchAll(/^    (?:readonly property \w+ )?([a-z]\w*): ((?!\{).+(?:\n {8,}&&.+)*)/gm))
        if (!(name in me) && !/^(id|serving|on(?!Phone)[A-Z]\w*)$/.test(name))
            Object.defineProperty(me, name, { get: () => inside(`(${value})`)(me), enumerable: true })
    for (const [, name, body] of text.matchAll(/^    (?:function |)(\w+)(?=\(|: \{)((?:\([^)]*\) |: )\{\n.*?^    \}|\([^\n]*?\) \{ [^\n]* \}$)/gms))
        if (body.startsWith("(")) me[name] = inside(`function ${body}`)(me)
        else if (/^on[A-Z]/.test(name)) me[name] = inside(`function () ${body.slice(2)}`)(me)
    return me
}
const timer = () => ({ running: false, interval: 0, stop() { this.running = false }, restart() { this.running = true }, start() { this.running = true } })

function bridge() {
    const sent = [], Hyprland = { activeToplevel: "0x123", dispatch: text => sent.push(text) }, DockLamp = { addressOf: window => window }
    const QS = { Quickshell: { env: () => "" } }
    const me = load("OskBridge", "QS.Scope {", { Hyprland, DockLamp, QS, serving: true, sent, proc: { running: true, write: line => sent.push(JSON.parse(line)) },
        fallbackProc: { running: false }, fallbackLease: timer(), fallbackRetry: timer() })
    me.bridge = me
    me.state = values => { me.handle(JSON.stringify({ type: "state", local: true, physical_keyboard: false, ...values })); me.syncFallback() }
    return me
}

// Mobile.qml with the shipped [desktop.mobile]; `see` publishes these outputs.
function phones() {
    const config = JSON.parse(process.env.MOBILE)
    const me = load("Mobile", "Singleton {", { Quickshell: { env: () => "" }, Hyprland: {}, file: {}, motionReader: {}, refreshNow: timer(), refreshSettled: timer(), hyprEvents: {}, poll: timer() })
    me.mobile = me
    me.see = outputs => me.parse(JSON.stringify({ config, outputs }))
    return me
}

const cases = {
    "typing needs a focused field, a visible keyboard, this seat and the same window"() {
        const link = bridge(), keyboard = load("VirtualKeyboard", "KeyboardLayout {", { Hyprland: link.Hyprland, DockLamp: link.DockLamp, imBridge: link, targetInput: null,
            ctrlActive: false, altActive: false, superActive: false, shiftActive: false, capsActive: false })
        const typed = () => { link.sent.length = 0; keyboard.dispatchChar("a", "a"); keyboard.sendHyprShortcut("", "A"); return link.sent.slice() }
        const key = name => `hl.dsp.send_shortcut({mods = "", key = "${name}", window = "address:0x123"})`
        link.state({ active: true })
        deepEqual(link.fieldActive, true, "a field with the input method counts")
        deepEqual(typed(), [], "typed while the keyboard is only fading out")
        link.keyboardVisible = true
        deepEqual(typed(), [{ commit: "a" }, key("A")], "a field with the input method gets text")
        for (const [mod, name] of [["ctrlActive", "CTRL"], ["altActive", "ALT"], ["superActive", "SUPER"]]) {
            keyboard[mod] = true
            deepEqual(typed()[0], key("a").replace('mods = ""', `mods = "${name}"`), `a chord with ${name} is a shortcut, not text`)
            deepEqual(keyboard[mod], false, `${name} stays down`)
        }
        for (const nothing of ["", null, 7, {}]) {
            link.sent.length = 0; link.commit(nothing)
            deepEqual(link.sent, [], `${JSON.stringify(nothing)} is not text`)
        }
        link.Hyprland.activeToplevel = ""
        deepEqual(typed(), [], "typed while no window has the focus")
        link.Hyprland.activeToplevel = "0x456"
        keyboard.imBridge = Object.create(link, { targetAddress: { value: "0x123" } })
        deepEqual(typed(), [{ commit: "a" }], "a window that lost the focus got a key")
        keyboard.imBridge = link
        link.Hyprland.activeToplevel = "0x123"
        link.state({ active: true, local: false })
        deepEqual(typed(), [], "typed into another seat")
        // Only the accessibility report knows this field: no text is committed, keys need the navigation permission.
        link.state({ active: false })
        link.handleFallback('{"address":"0x123","sensitive":true,"generation":4}')
        deepEqual([link.fieldActive, link.fallbackSensitive, link.fallbackGeneration], [true, true, 4])
        deepEqual(typed(), [])
        link.navigationRequested = true
        deepEqual(typed(), [key("a"), key("A")])
        link.commit("a")
        deepEqual(link.sent.length, 2, "text went out without an input method")
        deepEqual(keyboard.shortcutExpr("", "A", "activewindow"), "")
    },
    "the accessibility reporter runs only without a keyboard on this seat and restarts ever slower"() {
        const link = bridge()
        for (const [values, runs] of [[{}, true], [{ physical_keyboard: true }, false], [{ physical_keyboard: null }, false], [{ local: false }, false], [{}, true]]) {
            link.state(values)
            deepEqual([link.fallbackEligible, link.fallbackProc.running], [runs, runs], JSON.stringify(values))
        }
        link.serving = false; link.syncFallback()
        deepEqual([link.fallbackEligible, link.fallbackProc.running], [false, false], "runs with the keyboard turned off in the settings")
        link.serving = true; link.syncFallback()
        const waits = Array.from({ length: 6 }, () => {
            link.fallbackProc.running = false; link.fallbackExited(); link.syncFallback()
            deepEqual([link.fallbackProc.running, link.fallbackRetry.running], [false, true], "restarted before the wait was over")
            link.fallbackRetry.running = false; link.syncFallback()
            deepEqual(link.fallbackProc.running, true)
            return link.fallbackRetry.interval
        })
        deepEqual(waits, [3000, 6000, 12000, 24000, 30000, 30000])
        link.handleFallback('{"address":""}')
        deepEqual(link.fallbackRetryDelay, 3000, "a reporter that answers starts over")
        link.handleFallback('{"address":"0x456"}')
        deepEqual(link.fallbackActive, false, "a field of another window counts")
        link.handleFallback('{"address":"0x123"}')
        deepEqual([link.fallbackActive, link.fallbackLease.running], [true, true])
        // A keyboard is plugged in while the restart is waiting.
        link.fallbackProc.running = false; link.fallbackExited(); link.state({ physical_keyboard: true })
        deepEqual([link.fallbackActive, link.fallbackRetry.running, link.fallbackProc.running, link.fallbackAddress], [false, false, false, ""])
        link.fallbackExited()
        deepEqual(link.fallbackRetry.running, false, "restarts with a keyboard attached")
    },
    "a keyboard opened by hand keeps the controller only on the window it was opened for"() {
        const shellRoot = { oskManual: true, oskManualTarget: "0x123", oskShown: true, oskDismissed: true }
        const link = load("Config", "MiOS.OskBridge {", { shellRoot, targetAddress: "0x123", keyboardVisible: true, fallbackActive: false })
        link.onTargetAddressChanged()
        deepEqual([shellRoot.oskManual, shellRoot.oskDismissed, link.navigationRequested], [true, false, true])
        link.targetAddress = "0x456"
        deepEqual(link.navigationRequested, false)
        link.onTargetAddressChanged()
        deepEqual(shellRoot.oskManual, false)
        deepEqual([link.navigationRequested, link.fallbackActive = true, link.navigationRequested], [false, true, true])
        link.keyboardVisible = false
        deepEqual(link.navigationRequested, false)
        shellRoot.oskDocks = {}; shellRoot.oskIndependentDocks = {}
        const shell = load("Config", "QS.ShellRoot {", { ...shellRoot, MiOS: {}, QS: {}, Quickshell: {} })
        shell.setDockKeyboard("A", true, true); shell.setDockKeyboard("B", true, false); shell.setDockKeyboard("A", true, false)
        deepEqual([shell.oskDocks, shell.oskIndependentDocks], [{ A: true, B: true }, {}])
        shell.setDockKeyboard("B", false, true)
        deepEqual([shell.oskDocks, shell.oskIndependentDocks], [{ A: true }, {}])
    },
    "a phone's status line keeps its place while its keyboard is open, and a turn drops it"() {
        // The output's [width, height, origin] in turn, and the room kept free on top after the last of them.
        const phone = [735, 1599, "remote"], side = [1599, 735, "remote"], short = [735, 900, "remote"]
        for (const [what, seen, room] of [["a whole screen", [phone], 93], ["a browser tab", [[735, 1250, "remote"]], 0], ["a local screen", [[735, 1599, "local"]], 0],
            ["a phone on its side", [phone, side], 0], ["the keyboard open", [phone, short], 93], ["never a whole screen", [short], 0], ["turned back", [phone, side, phone], 93]]) {
            const mobile = phones()
            for (const [logical_width, logical_height, origin] of seen) mobile.see({ X: { mobile: true, origin, logical_width, logical_height } })
            deepEqual(mobile.statusInset("X"), room, what)
        }
    },
    "the keyboard and the seat of this machine do not count for a person on a phone"() {
        const link = bridge(), mobile = phones(), seen = []
        for (link.onPhone of [false, true]) for (const local of [true, false]) {
            link.state({ available: true, active: true, physical_keyboard: true, local })
            seen.push([link.physicalKeyboard, link.local])
        }
        deepEqual(seen, [[true, true], [true, false], [false, true], [false, true]])
        link.state({ available: false, local: false })
        deepEqual(link.local, false, "a phone without an input method is no seat")
        mobile.see({ P: { mobile: true, origin: "remote" }, L: { mobile: true, origin: "local" }, D: { mobile: false, origin: "remote" } })
        deepEqual(["P", "L", "D", "gone"].map(name => mobile.onPhone(name)), [true, false, false, false], "who is on a phone")
        const Hyprland = { focusedMonitor: { name: "P" } }, config = load("Config", "MiOS.OskBridge {", { Hyprland, MiOS: { Mobile: mobile } })
        deepEqual([config.onPhone, (Hyprland.focusedMonitor = { name: "L" }, config.onPhone), (Hyprland.focusedMonitor = null, config.onPhone)], [true, false, false], "the shell's own link")
    },
    "the Portal prompt hands the password to the Portal session once and forgets it"() {
        const calls = [], passwordInput = { text: "", forceActiveFocus() { calls.push("focus") } }
        const portalData = { loading: false, lastError: "old", login: password => calls.push(password) }
        const popup = load("PortalLoginPopup", "QS.PanelWindow {", { portalData, passwordInput, primaryOutput: true, open: true, theme: {}, mask: 0 })
        popup.submitLogin()
        deepEqual([calls, portalData.lastError], [["focus"], "Enter your Portal password."])
        passwordInput.text = "secret"; portalData.loading = true; popup.submitLogin()
        deepEqual(calls, ["focus"], "a second sign-in while one runs")
        portalData.loading = false; popup.submitLogin()
        deepEqual([calls, passwordInput.text, portalData.lastError], [["focus", "secret"], "", ""])
        deepEqual([popup.countOf([1, 2]), popup.countOf({ a: 1 }), popup.countOf(null)], [2, 1, 0])
    },
}
cases[wanted]()
