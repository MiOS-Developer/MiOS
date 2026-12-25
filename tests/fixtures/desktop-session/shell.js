// AI-hint: Runs the shell's own QML functions and bindings under node: the on-screen keyboard, the dock around it, the app list.
// AI-related: src/mios-rs/mios-tests/src/theme_and_apps/session.rs, usr/share/mios/quickshell/KeyboardLayout.qml, usr/share/mios/quickshell/Sidebar.qml
// usage: node shell.js CHECK, from the top of the checkout
const assert = require("node:assert/strict"), fs = require("node:fs")
const same = assert.deepEqual

// Source with every string replaced by $S[n] and no comments, so that brackets and separators are only code.
const $S = []
const mask = text => text.replace(/"(?:\\.|[^"\\\n])*"|\/\/[^\n]*/g,
    m => m[0] === "/" ? "" : `$S[${$S.push(eval(m)) - 1}]`)
const qml = name => mask(fs.readFileSync(`usr/share/mios/${name.includes("/") ? name : "quickshell/" + name}`, "utf8"))

// The code bound to a property or signal: up to a line end or ";" outside brackets, unless the next line goes on.
function binding(src, name) {
    const at = new RegExp(`(?:^|[;{\\n])[ \\t]*(?:readonly )?(?:property \\w+ )?${name}: *`).exec(src)
    assert.ok(at, `nothing is bound to ${name}`)
    const start = at.index + at[0].length
    let i = start
    for (let depth = 0; i < src.length; i++) {
        const c = src[i]
        if ("([{".includes(c)) depth++
        else if (")]}".includes(c) && --depth < 0) break
        else if (!depth && (c === ";" || c === "\n" && !/^\s*(\?|:|&&|\|\||[+*-])/.test(src.slice(i + 1)))) break
    }
    return src.slice(start, i)
}
const inside = (scope, code) => new Function("s", "$S", `with (s) { ${code} }`)(scope, $S)
function value(src, name, scope) {
    const code = binding(src, name)
    return inside(scope, /^\{[^]*\breturn\b/.test(code) ? code : `return (${code}\n)`)
}
const run = (src, name, scope) => inside(scope, binding(src, name))
// Adds the source's own properties and functions to a scope that stands in for the rest of the shell.
function own(scope, src, properties, functions = "") {
    for (const name of properties.split(" ").filter(Boolean))
        Object.defineProperty(scope, name, {get: () => value(src, name, scope), configurable: true})
    for (const name of functions.split(" ").filter(Boolean)) {
        const found = new RegExp(`^( *)function ${name}\\((?:.*\\}$|[^]*?^\\1\\})`, "m").exec(src)
        assert.ok(found, `no function ${name}`)
        scope[name] = inside(scope, `return (${found[0].trim()})`)
    }
    return scope
}
// The elements directly inside a block.
function elements(text) {
    const out = [], open = /\b([A-Z]\w*) \{/g
    for (let m; (m = open.exec(text));) {
        let end = open.lastIndex
        for (let depth = 1; depth && end < text.length; end++) depth += {"{": 1, "}": -1}[text[end]] || 0
        out.push({type: m[1], body: text.slice(open.lastIndex, end - 1)})
        open.lastIndex = end
    }
    return out
}

const layout = qml("KeyboardLayout.qml")
const released = {shiftActive: false, capsActive: false, ctrlActive: false, altActive: false, superActive: false, symbolsActive: false}

// Every key each row shows, as [label, key].
function rows(state) {
    const scope = {...released, loginOnly: false, theme: {appIcon: 48}, Glass: {inset: 8}, ...state}
    scope.keyboardRoot = own(scope, layout, "isUpper shiftLabels compact")
    const shown = (body, modelData) => {
        const key = Object.assign(Object.create(scope), {modelData})
        return /\bvisible: /.test(body) && !value(body, "visible", key) ? [] : [["text", "key"].map(name => value(body, name, key))]
    }
    return elements(layout.split("id: layoutCol")[1]).filter(e => e.type === "Row").map(row => elements(row.body).flatMap(e =>
        e.type === "KeyButton" ? shown(e.body) : value(e.body, "model", scope).flatMap(data => shown(elements(e.body)[0].body, data))))
}
const highlight = scope => own(scope, layout, "homeRow focusedButton",
    "rowButtons moveHorizontal moveVertical navigate activateFocused home")

function typed(char, key, state, bridge) {
    const sent = [], active = {address: "0x1f"}
    const scope = {...released, targetInput: null, Hyprland: {activeToplevel: active, dispatch: e => sent.push(e)},
        DockLamp: {addressOf: w => w.address}, ...state,
        imBridge: {active: false, local: true, keyboardVisible: true, navigationRequested: true, targetAddress: "0x1f",
            commit: t => sent.push("commit:" + t), ...bridge}}
    own(scope, qml("VirtualKeyboard.qml"), "", "dispatchChar buildMods clearTemporaryMods chordFor shortcutExpr sendHyprShortcut")
    scope.dispatchChar(char, key)
    return sent
}
const shortcut = (mods, key) => [`hl.dsp.send_shortcut({mods = "${mods}", key = "${key}", window = "address:0x1f"})`]

const checks = {
    keys() {
        const shift = {shiftActive: true}, caps = {capsActive: true}, ctrl = {ctrlActive: true}
        for (const [char, key, state, mods, want] of [
            ["a", "a", {}, "", "a"], ["A", "a", shift, "SHIFT", "a"], ["A", "a", caps, "SHIFT", "a"], ["!", "1", shift, "SHIFT", "1"],
            ["@", "@", {symbolsActive: true}, "SHIFT", "2"], ["|", "bar", {}, "SHIFT", "backslash"], ["\\", "backslash", {}, "", "backslash"],
            ["'", "apostrophe", {}, "", "apostrophe"], [" ", "space", {}, "", "space"], ["c", "c", ctrl, "CTRL", "c"],
            ["C", "c", {...ctrl, ...caps}, "CTRL", "c"], ["C", "c", {...ctrl, ...shift}, "CTRL SHIFT", "c"], ["_", "minus", ctrl, "CTRL SHIFT", "minus"]])
            same(typed(char, key, state), shortcut(mods, want), `${char} ${JSON.stringify(state)}`)
        // A key goes to the window the keyboard was opened for, or nowhere.
        for (const bridge of [{targetAddress: "0x2"}, {targetAddress: ""}, {keyboardVisible: false}, {local: false}, {navigationRequested: false}])
            same(typed("a", "a", {}, bridge), [], JSON.stringify(bridge))
        // A text field with an input method gets the text as labelled; a Ctrl chord is still a shortcut.
        for (const [char, key, state] of [["a", "a", {}], ["A", "a", shift], ["é", "eacute", {}], [" ", "space", {}], ["!", "1", shift]])
            same(typed(char, key, state, {active: true}), ["commit:" + char])
        same(typed("c", "c", ctrl, {active: true}), shortcut("CTRL", "c"))
    },
    fingers() {
        const letters = [], scope = {...released, keyAt: point => point.button, compact: true, contacts: {}, touchCount: 0, maxConcurrent: 0,
            Qt: {styleHints: {mousePressAndHoldInterval: 600}}}
        scope.keyboardRoot = own(scope, layout, "", "modifierName beginContacts endContacts markModifiers restoreHeld releaseContacts")
        const key = (pointId, name, clicked) => ({pointId, button: {key: name, heldCount: 0, clicked}})
        const ctrl = key(7, "Control_L", () => { scope.ctrlActive = !scope.ctrlActive })
        const c = key(2, "c", () => { letters.push(scope.ctrlActive ? "Ctrl+C" : "c"); scope.ctrlActive = false })
        const enter = key(9, "Return", () => letters.push("Enter"))
        const {onPressed, onReleased, onCanceled} = own({keyboardRoot: scope}, layout, "onPressed onReleased onCanceled")
        onPressed([c, ctrl]); assert.equal(scope.maxConcurrent, 2)
        onReleased([c]); onPressed([c]); onReleased([ctrl, c])
        same([letters.splice(0), scope.ctrlActive, scope.touchCount], [["Ctrl+C", "Ctrl+C"], false, 0])
        onPressed([ctrl]); onCanceled([ctrl]); assert.equal(scope.ctrlActive, false)
        onPressed([ctrl]); scope.releaseContacts(); same([ctrl.button.heldCount, scope.ctrlActive], [0, false])
        onPressed([enter]); onCanceled([enter]); same(letters, [])
        onPressed([enter]); onReleased([enter]); same(letters, ["Enter"])
    },
    layouts() {
        const printable = Array.from({length: 94}, (_, i) => String.fromCharCode(33 + i))
        for (const [width, count] of [[1600, 14], [400, 10]]) {
            const seen = new Set()
            for (const symbolsActive of [false, true]) for (const shiftActive of [false, true]) {
                const all = rows({width, symbolsActive, shiftActive}), keys = all.flat(), labels = keys.map(k => k[0])
                same([all.length, all[1].length], [6, count])
                same(labels.filter((l, i) => labels.indexOf(l) !== i), [], "a label repeats")
                for (const name of ["Alt_", "Super_", "Control_", "Shift_", "Tab"])
                    assert.equal(keys.filter(k => k[1].startsWith(name)).length, 1, name)
                labels.forEach(l => seen.add(l))
            }
            same([...printable, "Space"].filter(c => !seen.has(c)), [], "characters no layer shows")
        }
        assert.match(binding(layout, "fontSizeMode"), /HorizontalFit/)
        // The Portal app's Android keyboard has the compact symbol rows.
        const java = fs.readFileSync("tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java", "utf8")
        const symbols = [1, 2, 3].map(n => eval(`[${new RegExp(`SYMBOLS_${n} = \\{(.*?)\\};`).exec(java)[1]}]`))
        same(symbols, rows({width: 400, symbolsActive: true}).slice(2, 5).map(r => r.map(k => k[0]).filter(t => !"⇧⌫".includes(t))))
        assert.ok(!java.includes("SYMBOL_NUMBER_ROW"), "the symbol layer has its own number row again")
    },
    controller() {
        const clicked = [], key = (x, n) => ({x, width: 10, n, clicked: () => clicked.push(n)})
        const grid = [[key(0, "esc"), key(10, "tab")], [key(0, "1"), key(10, "2"), key(20, "3")], [key(0, "q"), key(10, "w"), key(20, "e")]]
        const scope = highlight({...released, compact: false, visibleRows: () => grid, width: 30, cursorRow: 2, cursorCol: 0, activeFocus: false, navActive: true,
            exitFocus: d => { throw new Error("left the keyboard " + d) }})
        for (const [way, want] of [["down", "q"], ["left", "e"], ["up", "3"], ["up", "tab"], ["up", "tab"], ["right", "esc"]]) {
            scope.navigate(way)
            assert.equal(scope.focusedButton.n, want, way)
        }
        scope.activateFocused(); same(clicked, ["esc"])
        scope.navActive = false; scope.activateFocused(); same(clicked, ["esc"])
        for (const [navActive, activeFocus, lit] of [[true, false, true], [false, true, true], [false, false, false]])
            assert.equal(value(layout, "keyFocused", {keyboardRoot: {navActive, activeFocus, focusedButton: 1}, btn: 1}), lit)
        // Wherever the last use left the highlight (here on Enter), it is on q when the keyboard opens again.
        const keys = rows({width: 1600}), real = highlight({...released, compact: false, visibleRows: () => keys, cursorRow: 3, cursorCol: 12,
            activeFocus: false, navActive: true, visible: true, touchCount: 0})
        for (const opened of ["onNavActiveChanged", "onVisibleChanged"]) {
            Object.assign(real, {cursorRow: 3, cursorCol: 12})
            assert.equal(real.focusedButton[1], "Return")
            run(layout, opened, real)
            assert.equal(real.focusedButton[1], "q", opened)
        }
    },
    dock() {
        const src = qml("Sidebar.qml").split("id: dock\n")[1]
        const dock = (root, more = {}) => {
            const scope = {root: {mobile: false, fullscreen: false, fieldKeyboard: false, oskWanted: false, autohide: false, outputName: "A", ...root},
                DockConfig: {oskEnabled: true, oskHeight: 300}, QS: {Quickshell: {screens: [1]}}, Hyprland: {focusedMonitor: null},
                theme: {dockHeight: 50, topHeight: 30}, Glass: {gap: 5}, screenW: 400, screenH: 1000, visible: true, ui: 1, drawerProgress: 0,
                expandedHeight: 500, expandedReserved: 100, reserveNudge: 0, ...more}
            return own(scope, src, "keyboardSeat keyboardOpen keyboardHeight compactHeight keyboardReveal compactVisualHeight reserveNone "
                + "toggleKeyboardShown expandedTarget implicitHeight exclusiveZone", "zoneFor reserveExpectedNow")
        }
        const osk = {mobile: true, oskWanted: true}, two = {screens: [1, 2]}
        for (const [name, root, more, height, zone] of [
            ["closed", {mobile: true}, {}, 0, 55],
            ["closed and hidden", {mobile: true, autohide: true}, {}, 0, 0],
            ["open on a phone", osk, {}, 350, 405],
            ["an open keyboard keeps its room although the dock hides", {...osk, autohide: true}, {}, 350, 405],
            ["the phone's keyboard yields to fullscreen", {...osk, fullscreen: true}, {}, 0, 0],
            ["a text field's does not, and moves no window", {fieldKeyboard: true, fullscreen: true}, {}, 350, 0],
            ["a text field's on a desktop", {fieldKeyboard: true}, {}, 350, 405],
            ["a short output", osk, {screenH: 400}, 150, 205],
            ["turned off", osk, {DockConfig: {oskEnabled: false, oskHeight: 300}}, 0, 55],
            ["another output is active", osk, {QS: {Quickshell: two}, Hyprland: {focusedMonitor: {name: "B"}}}, 0, 55],
            ["this output is active", osk, {QS: {Quickshell: two}, Hyprland: {focusedMonitor: {name: "A"}}}, 350, 405]]) {
            const d = dock(root, more)
            same([d.keyboardHeight, d.exclusiveZone, d.implicitHeight], [height, zone, 50 + height], name)
            assert.equal(d.reserveExpectedNow(), zone && zone + 5, `the reserve guard, ${name}`)
        }
        // The open drawer grows by the keyboard's height, up to the top bar.
        for (const [root, screenH, toggle, height] of [[{}, 1000, false, 500], [{oskWanted: true}, 1000, true, 800],
            [{oskWanted: true}, 700, true, 600], [osk, 1000, false, 850], [osk, 900, false, 800]]) {
            const d = dock(root, {drawerProgress: 1, screenH})
            same([d.toggleKeyboardShown, d.implicitHeight], [toggle, height], JSON.stringify([root, screenH]))
        }
        const focus = (expanded, loginWindow) => value(src, "WlrLayershell.keyboardFocus",
            {expanded, expandedPanel: {loginWindow}, WlrKeyboardFocus: {Exclusive: "all", None: "none"}})
        same([focus(true, false), focus(true, true), focus(false, false)], ["all", "none", "none"])
        // The panel ends above what shows of the keyboard, not at the item, which keeps its height after closing.
        const panel = {dock: {keyboardReveal: 7, keyboardHeldHeight: 9, keyboardHeight: 0, toggleKeyboardShown: true}}
        same(["anchors.bottomMargin", "oskShown", "dockKeyboardVisible"].map(n => value(src.split("anchors.bottom: tiles.top")[1], n, panel)), [7, true, false])
        assert.equal(value(src.split("anchors.bottom: tiles.top")[2], "height", panel), 9)
        assert.ok(!/anchors\.bottom: mobileKeys\.top/.test(src) && !$S.includes("sm.puri.OSK0") && !$S.some((s, i) => s === "dock" && $S[i + 1] === "osk"),
            "the old keyboard is back")
        for (const shell of ["Config.qml", "Nested.qml"]) assert.match(qml(shell), /\bMiOS\.Sidebar \{/, shell)
        // On a short output the window previews go first.
        const previews = qml("DockExpanded.qml").split("id: windowRow")[1]
        for (const [windows, previewRoom, want] of [[[1], 200, 100], [[1], 60, 60], [[1], 40, 0], [[], 200, 0]])
            assert.equal(own({ex: {windows, previewRoom}, DockConfig: {previewHeight: 100}}, previews, "visible height").height, want)
    },
    apps() {
        const entries = [["app.zen_browser.zen", "Zen Browser"], ["mios-zen", "Zen Browser"], ["hidden", "Hidden"], ["org.gnome.Nautilus", "Files"],
            ["org.gnome.Nautilus.Devel", "Files"], ["org.one", "Notes"], ["org.two", "Notes"]].map(([id, name]) => ({id, name, noDisplay: id === "hidden"}))
        const pinned = ["app.zen_browser.zen", "org.gnome.Nautilus.Devel"], want = ["mios-zen", "org.gnome.Nautilus.Devel", "org.one", "org.two"]
        const DockLamp = {isPinned: (e, pins) => pins.includes(e.id), canonAppId: e => e.id, desktopVisible: () => true}
        const AppLaunch = own({DockLamp}, qml("AppLaunch.qml"), "", "choices"), ids = list => list.map(e => e.id)
        same(ids(AppLaunch.choices(entries, pinned)), want)
        // The search and the drawer show those choices.
        const found = [], shell = {AppLaunch: {choices: (e, p) => ({forEach: () => found.push(e, p)})}, theme: {dockPinned: pinned},
            QS: {DesktopEntries: {applications: {values: entries}}}}
        inside(shell, /AppLaunch\.choices\([^)]*\)/.exec(qml("Search.qml"))[0] + ".forEach()")
        same(found, [entries, pinned])
        shell.DockLamp = own({AppLaunch, lamp: {meshApplications: apps => apps}}, qml("DockLamp.qml"), "", "catalogApplications")
        same(ids(value(qml("Sidebar.qml"), "applications", shell)).sort(), want)
        for (const view of ["Search.qml", "Sidebar.qml"]) assert.ok(!qml(view).includes("applications.values.filter"), view)
    },
    menus() {
        const host = qml("portal/Host.qml"), asks = (event, width, request = {}, lastTouchMs = 0) => {
            const scope = {root: {screen: {width, height: 2000}, opts: {mobile_breakpoint: "800"}}, Qt: {styleHints: {mousePressAndHoldInterval: 600}}}
            scope.view = own({...scope, lastTouchMs}, host, "mobileSurface")
            value(host, event, scope)(request)
            return request.accepted === true
        }
        const [touch, menu] = ["onTouchSelectionMenuRequested", "onContextMenuRequested"]
        same([asks(touch, 400), asks(touch, 1200)], [true, false])
        same([asks(menu, 400, {isContentEditable: true}), asks(menu, 400, {}, Date.now()), asks(menu, 400), asks(menu, 1200, {}, Date.now())],
            [true, true, false, false])
    },
}
checks[process.argv[2]]()
