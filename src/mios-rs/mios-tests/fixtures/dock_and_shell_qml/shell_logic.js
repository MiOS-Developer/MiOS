// AI-hint: Runs the shell's own QML functions and bindings in node, taken out of the files as they are: the reserved-rows guard, the zones, the volume wheel, the devices and their charge, what fits in the HUD, the frame rate, the terminal button.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs, usr/share/mios/quickshell/EdgeReveal.qml, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/Config.qml
// usage: node shell_logic.js SUITE QML_DIR [JSON]
const fs = require("node:fs"), os = require("node:os"), path = require("node:path")
const assert = require("node:assert/strict")
const { spawnSync } = require("node:child_process")
const [suite, dir, extra] = process.argv.slice(2)
const shipped = name => fs.readFileSync(path.join(dir, name + ".qml"), "utf8")
let read = shipped
const same = (got, want, what) => assert.deepEqual(JSON.parse(JSON.stringify(got)), want, what)

// The text from `from` up to where its brackets are closed and the line ends.
function balanced(src, from) {
    let depth = 0
    for (let i = from; i < src.length; i++) {
        if ("{([".includes(src[i])) depth++
        else if ("})]".includes(src[i])) depth--
        else if (src[i] === "\n" && depth === 0) return src.slice(from, i)
    }
    throw new Error("unbalanced brackets")
}
// `with` lets the QML text see an object's members the way a QML scope does.
const inside = (scope, code) => new Function("scope", "with (scope) { " + code + " }")(scope)
function functions(scope, src, ...names) {
    for (const name of names) {
        const at = src.search(new RegExp("function " + name + "\\("))
        assert.ok(at >= 0, "no function " + name)
        scope[name] = inside(scope, "return (" + balanced(src, at) + ")")
    }
}
// The value of the binding that follows `head`, computed anew at each call.
function binding(scope, src, head) {
    const at = src.indexOf(head)
    assert.ok(at >= 0, "no binding " + head)
    const text = balanced(src, at + head.length).trim()
    return () => inside(scope, text.startsWith("{") ? text : "return (" + text + "\n)")
}
const live = (scope, src, name, head) => Object.defineProperty(scope, name, { get: binding(scope, src, head), enumerable: true })

function guard() {
    const src = read("EdgeReveal")
    const surface = (rows) => ({ expected: rows, nudged: 0, rebuilt: 0, reserveExpectedNow() { return this.expected },
        reserveDiag: () => ({ rows }), nudgeReserve() { this.nudged++ }, recreateReserve() { this.rebuilt++ } })
    const make = () => {
        const edge = { screen: { name: "DP-1" }, topSurface: surface(44), bottomSurface: surface(72), log: [], spawned: [], settled: 0,
            reserveStage: 0, reserveShortCount: 0, reserveReasserts: 0, reserveBackoff: 0, reserveLast: "", reserveFailures: 0,
            qtBindingsFrozen: false, reserveFrozenNotified: false, stuck: false, toplevels: [],
            monitor: { id: 1, activeWorkspace: { id: 3 }, lastIpcObject: { reserved: [0, 44, 0, 72] } } }
        edge.edge = edge
        edge.console = { info: t => edge.log.push(t), warn: t => edge.log.push(t) }
        edge.reserveSettle = { restart: () => edge.settled++ }
        edge.reserveVerify = { restart: () => edge.reserveEvaluate("check") }
        edge.QS = { Quickshell: { execDetached: argv => edge.spawned.push(argv) } }
        edge.Hyprland = { refreshMonitors() {}, refreshToplevels() {}, get toplevels() { return { values: edge.toplevels } } }
        edge.Qt = { createQmlObject: () => {
            const probe = { width: 10, destroy() {} }, seen = () => edge.stuck ? 10 : probe.width
            return Object.assign(probe, { b: { get width() { return seen() + 1 } }, w: { get implicitWidth() { return edge.stuck ? 50 : 56 } } })
        } }
        live(edge, src, "fullscreen", "readonly property bool fullscreen: ")
        live(edge, src, "reservedNow", "readonly property var reservedNow: ")
        functions(edge, src, "refresh", "reserveExpected", "reserveSnapshot", "probeQtBindings", "reserveAct", "reserveEvaluate")
        const beat = src.match(/interval: 5000\n\s*repeat: true\n\s*running: !!edge\.topSurface \|\| !!edge\.bottomSurface\n\s*onTriggered: (?=\{)/)
        assert.ok(beat, "no heartbeat")
        edge.heartbeat = () => inside(edge, balanced(src, beat.index + beat[0].length))
        functions(edge, src, "onRawEvent")
        return edge
    }
    const holds = (edge, rows) => { edge.monitor.lastIpcObject = Object.assign({}, edge.monitor.lastIpcObject, { reserved: rows }) }
    const check = (edge, times) => { for (let i = 0; i < times; i++) edge.reserveEvaluate("check") }

    let edge = make()
    const details = edge.reserveSnapshot()
    same([details.top, details.bottom], [{ rows: 44 }, { rows: 72 }], "the state command tells both surfaces' details")
    check(edge, 5)
    same([edge.reserveStage, edge.reserveReasserts], [0, 0], "rows that are held are left alone")
    holds(edge, [0, 0, 0, 0])
    check(edge, 1)
    same(edge.reserveReasserts, 0, "one short look is a transition")
    check(edge, 1)
    same([edge.reserveStage, edge.reserveLast, edge.topSurface.nudged, edge.bottomSurface.nudged], [1, "nudge", 1, 1], "first both zones are sent again")
    check(edge, 2)
    same([edge.reserveStage, edge.reserveLast, edge.topSurface.rebuilt, edge.bottomSurface.rebuilt], [2, "recreate", 1, 1], "then both surfaces are rebuilt")
    check(edge, 2)
    same([edge.reserveStage, edge.reserveLast, edge.reserveBackoff], [3, "backoff", 12], "then it waits")
    check(edge, 9)
    same(edge.reserveReasserts, 3, "nothing is sent again while it waits")
    const waits = []
    for (let round = 0; round < 5; round++) {
        let beats = 0
        while (edge.reserveStage === 3) { edge.heartbeat(); beats++ }
        while (edge.reserveStage !== 3) check(edge, 1)
        waits.push(beats)
    }
    same(waits, [12, 24, 48, 96, 120], "another client's zone is retried less and less often")
    holds(edge, [0, 44, 0, 72])
    check(edge, 1)
    same([edge.reserveStage, edge.reserveFailures], [0, 0], "held rows end the wait")
    assert.match(edge.log.at(-1), /DP-1: reserved \[0,44,0,72\] restored after backoff/)
    assert.equal(edge.spawned.length, 0)

    edge = make()
    holds(edge, [0, 0, 0, 72])
    check(edge, 2)
    same([edge.topSurface.nudged, edge.bottomSurface.nudged], [1, 0], "only the short edge is touched")

    edge = make()
    holds(edge, null)
    check(edge, 4)
    same(edge.reserveReasserts, 0, "without the compositor's numbers nothing is done")
    holds(edge, [0, 0, 0, 0])
    while (edge.reserveStage !== 3) check(edge, 1)
    const waiting = [edge.reserveStage, edge.reserveFailures]
    holds(edge, null)
    check(edge, 1)
    same([edge.reserveStage, edge.reserveFailures], waiting, "missing numbers do not end the wait")

    edge = make()
    const window = (o) => [{ lastIpcObject: Object.assign({ workspace: { id: 3 }, monitor: 1, hidden: false, fullscreen: 2 }, o) }]
    const seen = o => { edge.toplevels = window(o); return edge.fullscreen }
    same([seen({}), seen({ fullscreen: 1 }), seen({ hidden: true }), seen({ monitor: 2 }), seen({ workspace: { id: 4 } })],
        [true, false, false, false, false], "only a true fullscreen window that shows here counts")
    edge.monitor.lastIpcObject.specialWorkspace = { id: -98 }
    same(seen({ workspace: { id: -98 } }), true, "one on the open special workspace counts too")
    holds(edge, [0, 0, 0, 0])
    check(edge, 6)
    same([edge.reserveStage, edge.reserveReasserts], [0, 0], "the guard stands down under a fullscreen window")

    edge = make()
    edge.stuck = true
    holds(edge, [0, 0, 0, 0])
    check(edge, 9)
    same([edge.reserveStage, edge.reserveLast, edge.topSurface.rebuilt], [3, "frozen", 0], "frozen bindings: rebuilding is pointless")
    assert.ok(edge.log.some(l => l.includes("Qt property bindings are frozen")))
    while (edge.reserveStage === 3) edge.heartbeat()
    check(edge, 9)
    same(edge.spawned.length, 1, "the operator is told once")
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "mios-guard-")), told = path.join(tmp, "told")
    try {
        fs.writeFileSync(path.join(tmp, "hyprctl"), '#!/bin/sh\nprintf "%s\\n" "$*" >> "' + told + '"\n', { mode: 0o755 })
        const [program, ...args] = edge.spawned[0]
        const tell = () => { spawnSync(program, args, { env: { PATH: tmp + ":" + process.env.PATH, XDG_RUNTIME_DIR: tmp } })
            return fs.existsSync(told) ? fs.readFileSync(told, "utf8").trim().split("\n").length : 0 }
        same([tell(), tell()], [1, 1], "at most once an hour across shells")
        assert.match(fs.readFileSync(told, "utf8"), /^notify 0 30000 0 MiOS shell: .*restart mios-shell/)
        const old = new Date(Date.now() - 7200e3)
        fs.utimesSync(path.join(tmp, "mios-shell-bindings-frozen.notified"), old, old)
        same(tell(), 2, "told again after an hour")
    } finally { fs.rmSync(tmp, { recursive: true }) }

    edge = make()
    for (const name of ["fullscreen", "openlayer", "closelayer", "monitoraddedv2", "monitorremovedv2", "configreloaded", "workspacev2"]) {
        const before = edge.settled
        edge.onRawEvent({ name })
        assert.equal(edge.settled, before + 1, "looks again after " + name)
    }
    edge.onRawEvent({ name: "windowtitle" })
    assert.equal(edge.settled, 7, "a title change is no reason")
}

function zones() {
    const theme = JSON.parse(extra), Glass = { gap: theme.edge_margin_px }
    const rows = height => height + 2 * Glass.gap
    const QS = { ExclusionMode: { Normal: "normal", Ignore: "ignore" } }, Qt = { callLater: run => later.push(run) }, later = []
    const shared = (self, src) => {
        Object.assign(self, { Glass, QS, Qt, WlrLayershell: { layer: "top" }, exclusionMode: "normal", ui: 1, reserveNudge: 0, reserveRebuild: false, reserveNudgeBack: { restart() {} } })
        functions(self, src, "zoneFor", "reserveExpectedNow", "nudgeReserve", "recreateReserve")
        live(self, src, "zone", "    exclusiveZone: ")
        live(self, src, "exclusiveZone", "    exclusiveZone: ")
        functions(self, src, "reserveDiag")
    }
    const shownBy = (self, src) => binding(self, src.slice(src.search(/^ +visible: .*reserveRebuild/m)), "visible: ")
    // Each change in `hidden` must leave the surface nothing reserved.
    const surface = (self, height, hidden, shown, more) => {
        same([self.zone, self.reserveExpectedNow()], [height + Glass.gap, rows(height)], "the row and an edge margin on both sides")
        self.nudgeReserve()
        same([self.zone, self.reserveExpectedNow()], [height + Glass.gap + 1, rows(height)], "a nudge sends a new zone, the goal stays")
        same(self.reserveDiag(), { zone: height + Glass.gap + 1, mode: "normal", layer: "top", visible: true, nudge: 1, ui: 1, margin: Glass.gap, ...more },
            "the state command tells what the surface asked for")
        for (const [what, change, back] of hidden) {
            change()
            same([self.zone, self.reserveExpectedNow()], [0, 0], "nothing reserved, nudged or not: " + what)
            back()
        }
        self.reserveNudge = 0
        self.ui = 1.5
        same(self.reserveExpectedNow(), Math.round((height + Glass.gap) * 1.5) + Math.round(Glass.gap * 1.5), "scaled")
        self.ui = 1
        assert.ok(shown(), "shows")
        self.recreateReserve()
        assert.ok(!shown(), "a rebuild takes the surface away")
        later.splice(0).forEach(run => run())
        assert.ok(shown(), "and brings it back")
    }
    let src = read("PanelWindow")
    const pill = { rowHeight: theme.top_height_px, visible: true, overFullscreen: false, reveal: { islandShown: false }, mobile: false, statusInset: 0, levelOsdKind: "" }
    pill.pill = pill
    shared(pill, src)
    live(pill, src, "headerOn", "readonly property bool headerOn: ")
    live(pill, src, "islandTop", "readonly property real islandTop: ")
    const modes = src.match(/exclusionMode: .*/g).map(line => line.trim())
    same([...new Set(modes)], ["exclusionMode: QS.ExclusionMode.Normal"], "the mode is constant: a binding races the zone's own write")
    surface(pill, theme.top_height_px, [["fullscreen", () => { pill.overFullscreen = true }, () => { pill.overFullscreen = false }]], shownBy(pill, src),
        { over_fullscreen: false, row: theme.top_height_px })
    const shown = shownBy(pill, src)
    pill.overFullscreen = true
    same([shown(), (pill.levelOsdKind = "volume", shown()), pill.reserveExpectedNow()], [false, true, 0], "a level shows over a fullscreen window and reserves nothing")
    pill.overFullscreen = false; pill.levelOsdKind = ""
    pill.mobile = true; pill.statusInset = 93
    same([pill.zone, pill.reserveExpectedNow()], [theme.top_height_px + Glass.gap, theme.top_height_px + Glass.gap + 93], "the row moves below a phone's status line")
    pill.overFullscreen = true
    same([pill.islandTop, pill.reserveExpectedNow()], [0, 0], "a fullscreen window takes a phone's whole screen")

    src = read("Sidebar")
    const root = { autohide: false, fullscreen: false, fullscreenReveal: false, revealed: true }
    const dock = { root, visible: true, keyboardOpen: false, compactHeight: theme.dock_height_px, expanded: false, drawerProgress: 0, keyboardReveal: 0,
        expandedPanel: { loginWindow: null }, WlrKeyboardFocus: { Exclusive: "exclusive", None: "none" },
        visualRect: { width: 300, height: 56 }, targetWidth: 400, targetHeight: 60, width: 500, height: 70, atTarget: false, reordering: true, longSlide: true,
        rowPlan: { row: 104, x: { drawer: 56, app0: 0 }, order: ["app0", "drawer"] }, drawerSlot: { x: 30, z: -1, depth: 0.5 },
        rowMotion: { easing: { type: "gentle" } }, Easing: { InOutSine: "gentle" }, DockLamp: { layoutOwner: null } }
    dock.dock = dock
    live(dock, src, "reserveNone", "readonly property bool reserveNone: ")
    shared(dock, src)
    assert.ok(!src.includes("exclusionMode:"), "the dock's zone write already sets the mode")
    const flip = (on, name, from = false) => [name, () => { on[name] = !from }, () => { on[name] = from }]
    surface(dock, theme.dock_height_px, [flip(root, "autohide"), flip(root, "fullscreen"), flip(dock, "visible", true)],
        shownBy(dock, src), { fullscreen: false, autohide: false, height: theme.dock_height_px,
        visual: [300, 56], target: [400, 60], surface: [500, 70], settled: false,
        row: { width: 104, drawer: 56, count: 2, moving: true, drawn: 30, underneath: true, depth: 0.5, gentle: true, preview: false, positions: [0, 56] } })
    root.autohide = dock.keyboardOpen = true
    same(dock.reserveExpectedNow(), rows(theme.dock_height_px), "an open keyboard reserves its place even with auto-hide")
    same(rows(theme.top_height_px) - theme.top_height_px, rows(theme.dock_height_px) - theme.dock_height_px, "the same gap at both edges")

    // The sign-in prompt sits inside the dock's focus grab and takes its keys.
    const grab = binding(dock, src.slice(src.indexOf("HyprlandFocusGrab {")), " windows: "), keys = binding(dock, src, "WlrLayershell.keyboardFocus: ")
    dock.expanded = true
    same([grab().length, keys()], [1, "exclusive"])
    dock.expandedPanel.loginWindow = "prompt"
    assert.ok(grab()[0] === dock && grab()[1] === "prompt", "the prompt is inside the grab")
    same(keys(), "none", "the prompt gets the keys")
}

function volume() {
    const src = read("PanelWindow"), audio = { volume: 0, muted: false }
    const pill = { volumeScroll: true, volumeStepPct: 5, volumeMax: 1, volumeWheelAcc: 0, sink: { id: 1, audio }, shown: 0, showVolumeOsd() { pill.shown++ } }
    pill.pill = pill
    functions(pill, src, "volumeWheel")
    for (const [what, level, muted, turns, want] of [
        ["up", 0.3, false, [120], [0.35, false, 35]],
        ["down", 0.3, false, [-120], [0.25, false, 25]],
        ["stops at the highest", 0.98, false, [120], [1, false, 100]],
        ["stops at zero", 0.02, false, [-120], [0, false, 0]],
        ["up never lowers a louder sink", 1.3, false, [120], [1.3, false, 130]],
        ["down starts at a louder sink's level", 1.3, false, [-120], [1.25, false, 125]],
        ["up unmutes", 0.3, true, [120], [0.35, false, 35]],
        ["down stays muted", 0.3, true, [-120], [0.25, true, 25]],
        ["half notches add up", 0.3, false, [60, 60], [0.35, false, 35]],
        ["one half notch is nothing yet", 0.3, false, [60], [0.3, false, -1]],
    ]) {
        Object.assign(audio, { volume: level, muted }); pill.volumeWheelAcc = 0; pill.shown = 0
        const said = turns.map(d => pill.volumeWheel(d)).at(-1)
        same([Math.round(audio.volume * 100) / 100, audio.muted, said, pill.shown], [...want, said < 0 ? 0 : 1], what)
    }
    pill.volumeScroll = false
    same([pill.volumeWheel(120), audio.volume], [-1, 0.3], "switched off")

    // The settings reach the wheel; the first level seen shows nothing, a change shows the shade.
    Object.assign(pill, { bar: { volume_scroll: false, volume_scroll_step_pct: 7, volume_max_pct: 130, volume_osd_ms: 900 }, volumeSeen: -1, volumeSeenSink: "",
        levelOsdKind: "", levelShadeKind: "", volumeOsdHide: { restart() {} }, soundGlyph: { visible: false }, volumePct: 30, volumeMuted: false, brightness: { fraction: 0.4 } })
    const setting = type => binding(pill, src, "readonly property " + type + ": ")()
    same([setting("bool volumeScroll"), setting("real volumeStepPct"), setting("real volumeMax"), setting("int volumeOsdMs")], [false, 7, 1.3, 900])
    Object.assign(pill, { volumeOsdMs: 900, volumeMax: 1.3 })
    functions(pill, src, "showLevelOsd", "showVolumeOsd", "volumeChanged")
    const at = src.indexOf("id: levelShade"), shadeSource = src.slice(at, src.indexOf("Item {", at))
    const shade = binding(pill, shadeSource, "open: "), fraction = binding(pill, src, "readonly property real levelFraction: ")
    assert.ok(binding(pill, shadeSource, "passive: ")(), "the shade takes no clicks")
    const hides = src.match(/Timer \{ id: volumeOsdHide; interval: .*; onTriggered: (.*) \}\n/)
    assert.ok(hides, "nothing hides the shade")
    const change = level => { pill.volumePct = level; pill.volumeChanged(); const seen = shade(); inside(pill, hides[1]); assert.ok(!shade(), "the shade goes away"); return seen }
    same(change(30), false, "nothing at startup")
    same(change(35), true, "the shade shows while the sound item is hidden")
    same(change(-1), false, "no shade without a level")
    change(30); pill.soundGlyph.visible = true
    same(change(35), true, "the shade shows with the sound item too")
    const filled = [fraction()]
    pill.volumeMuted = true; filled.push(fraction())
    pill.levelShadeKind = "brightness"; filled.push(fraction())
    same(filled, [35 / 130, 0, 0.4], "the shade is filled as far as the level")
    pill.volumeOsdMs = 0
    same(change(30), false, "switched off, no shade")
    // The wheel over the whole island; over the brightness it steps that, never the volume.
    const area = src.slice(src.indexOf("WheelHandler {")), turned = []
    Object.assign(pill, { volumeScroll: true, island: "island", volumeWheel: d => { turned.push(["volume", d]); return 40 }, brightnessWheel: d => { turned.push(["brightness", d]) },
        brightnessGlyph: { visible: true, mapFromItem: (from, x, y) => from === "island" && { x: x - 50, y }, contains: p => p.x >= 0 && p.x < 20 } })
    const wheel = binding(pill, area, "onWheel: ")(), listens = binding(pill, area, "enabled: ")
    const turn = x => { const event = { x, y: 4, angleDelta: { y: 120 } }; wheel(event); return event.accepted }
    same([turn(55), turn(10)], [true, true])
    pill.brightnessGlyph.visible = false
    same([turn(55), listens()], [true, true])
    pill.volumeScroll = false
    same([turn(55), listens()], [false, false], "switched off, the wheel is left to others")
    same(turned, [["brightness", 120], ["volume", 120], ["volume", 120]], "the wheel over the whole island")
    // The same wheel as a command.
    const ipc = src.slice(src.indexOf('target: "topbar"')).match(/function volumeWheel\(deltaY: int\): int (\{.*\})\n/)
    assert.ok(ipc, "no volumeWheel command")
    const command = inside({ pill: { volumeWheel: d => d * 2 } }, "return (deltaY) => " + ipc[1])
    same([command(120), command(-60)], [240, -120], "the command turns the wheel and answers with the level")
}

function battery() {
    const src = read("PanelWindow"), names = new Proxy({}, { get: (_, name) => name === "toString" ? kind => String(kind) : name })
    const pill = { UPowerDeviceType: names, UPowerDeviceState: names, UPower: { onBattery: true }, theme: { fg: "fg", warning: "low", success: "good" }, lowCharge: 0.1, qsTr: s => s }
    functions(pill, src, "cleanName", "commonName", "companionType", "peripheralRows", "usbRow", "batteryKind", "batteryIcon", "batteryLevelIcon", "batteryIsSystem",
        "batteryPlugged", "batteryGlyphs", "batteryColor")
    const glyphs = (type, percentage, state, more) => [...pill.batteryGlyphs({ type, percentage, state, ...more })].map(c => c.codePointAt(0).toString(16)).join(" ")
    same([0, 0.1, 0.55, 0.9, 1].map(p => glyphs("Battery", p)), ["f008e", "f007a", "f007f", "f0082", "f0079"], "a laptop shows its level alone")
    same([glyphs("Battery", 0.5, "Charging"), glyphs("Battery", 0.5, "PendingCharge")], ["f007e 20 f06a5", "f007e 20 f06a5"], "a plug while charging")
    const mains = { isLaptopBattery: true, powerSupply: true }
    same([glyphs("Battery", 1, "FullyCharged", mains), (pill.UPower.onBattery = false, glyphs("Battery", 1, "FullyCharged", mains))], ["f0079", "f0079 20 f06a5"], "a full laptop on mains has its plug")
    const kinds = ["GamingInput", "Phone", "Mouse", "Keyboard", "Headphones", "Headset", "Speakers", "Tablet", "Pen", "Ups"].map(t => glyphs(t, 1))
    assert.ok(kinds.every(k => /^f0\w{3} 20 f0079$/.test(k)) && new Set(kinds).size === kinds.length, "any other device shows its own glyph, then the level: " + kinds)
    same([{ percentage: 0.5, state: "Charging" }, { percentage: 0.1 }, { percentage: 0.5, state: "Empty" }, { percentage: 0.5, iconName: "battery-caution-symbolic" }, { percentage: 0.5 }]
        .map(d => pill.batteryColor(d)), ["good", "low", "low", "low", "fg"], "the colour tells charging and low")

    // What is connected, by what it says it can do.
    same(["phone", "smartphone", "phone-symbolic", "cellphone", "audio-headphones"].map(icon => pill.companionType(icon)), ["Phone", "Phone", "Phone", "Phone", "Headphones"])
    assert.notEqual(pill.companionType("audio-input-microphone"), "Phone", "a microphone is no phone")
    const rows = pill.peripheralRows([{ type: "Battery", percentage: 0.55, state: "Discharging" }], [{ connected: true, icon: "input-gaming", batteryAvailable: true, battery: 0.06 },
        { connected: true, icon: "audio-headphones", batteryAvailable: false }, { connected: false, icon: "phone" }], [])
    same(rows.map(row => [row.type, row.level, row.ink, row.phone]), [["Battery", 0.55, "fg", false], ["GamingInput", 0.06, "low", false], ["Headphones", -1, "fg", false]], "only what is connected")
    same([rows[0].glyph, rows[1].glyph, rows[2].glyph], ["\u{f007f}", "\u{f02b4} \u{f007a}", "\u{f02cb}"], "each row has its device's glyphs")
    const usb = text => { const row = pill.usbRow(text); return row && [row.kind, row.phone, row.files, row.connection] }
    same(usb("E:ID_USB_INTERFACES=:020d00:"), ["USB network", false, false, "USB · NCM"], "a network adapter is no phone")
    same(usb("E:ID_USB_INTERFACES=:090000:"), null, "a hub is not shown")
    same(usb("E:ID_MTP_DEVICE=1\nE:ID_USB_INTERFACES=:060101:e00103:"), ["Media device", false, true, "USB · MTP + RNDIS"])
    same(usb("E:ID_GPHOTO2=1"), ["Camera", false, true, "USB · PTP"])
    same(usb("E:ID_USBMUX_SUPPORTED=1").slice(0, 3), ["Mobile device", true, true])
    // The island gives each glyph its own cell; the popup shows them in one text.
    const island = src.slice(src.indexOf("id: deviceButton"), src.indexOf("id: sysmonItems"))
    for (const part of ["modelData.glyph.trim().split(/\\s+/)", "width: deviceButton.cellWidth", "width + deviceButton.gutter", "inkBox.tightBoundingRect", "pill.deviceSummary(modelData)", "clip: true"])
        assert.ok(island.includes(part), "the island's device has no " + part)
    assert.ok(src.includes("text: deviceCard.modelData.glyph"), "the popup does not show the glyphs")
}

// The HUD at every width: what does not fit goes to More, and the clock and date stay in the middle while the volume unfolds.
function fit() {
    const src = read("PanelWindow"), priority = JSON.parse(extra), Glass = { hairline: 1, gap: 8, bar: 28 }, elements = {}
    const pill = { hudGroups: [["fps", "brightness", "sound", "network", "workspaces", "sysmon"], ["clock", "date"], ["batteries", "remote", "settings", "power", "notifications"]] }
    const row = { pill, Glass, elements, spacing: 2, soundGlyph: { visible: true, width: 28, fullWidth: 57 } }
    functions(pill, src, "fitHud")
    const plan = binding(row, src, "readonly property var plan: ")
    function verify(sizes, room, groups = pill.hudGroups) {
        pill.hudRoom = room
        pill.fittedHud = pill.fitHud(groups, sizes, room, row.spacing, Glass.bar, Glass.hairline, row.soundGlyph.fullWidth, priority)
        const { groups: visible, overflow } = pill.fittedHud, where = JSON.stringify({ room, sizes, visible, overflow })
        const active = visible.flat(), keys = groups.flat().filter(k => sizes[k] > 0)
        same(active.filter(k => k !== "more").concat(overflow).sort(), keys.slice().sort(), "every item is shown or in More " + where)
        same([active.includes("more"), overflow], [overflow.length > 0, keys.filter(k => !active.includes(k))], "More holds the rest in order " + where)
        for (let i = 0; i < 3; i++) same(visible[i].filter(k => k !== "more"), groups[i].filter(k => active.includes(k)), "each side keeps its order " + where)
        pill.sharingMeter = visible.some(band => band.includes("fps") && band.includes("sound"))
        for (const k of active) elements[k] = { visible: true, width: k === "more" ? Glass.bar : sizes[k] }
        let stable
        for (let width = 28; width <= 57; width++) {
            if (active.includes("sound")) elements.sound.width = width
            if (active.includes("fps")) elements.fps.width = sizes.fps - (pill.sharingMeter ? width - 28 : 0)
            const p = plan(), x = p.x
            stable ??= p.width
            assert.equal(p.width, stable, "the HUD keeps its width while the volume unfolds " + where)
            assert.ok(p.width <= room, "the HUD fits its room " + where)
            if (visible[1].length === 2 && visible[1][0] === "clock" && visible[1][1] === "date")
                assert.ok(Math.abs((x.clock + x.date + elements.date.width) / 2 - p.width / 2) <= 1, "the clock and date are in the middle " + where)
            let end = 0
            for (const key of active) {
                assert.ok(elements[key].width >= Glass.bar && x[key] >= end, "items overlap: " + key + where)
                end = x[key] + elements[key].width
            }
            assert.ok(end <= p.width + 0.5, "the last item is cut off " + where)
        }
        return pill.fittedHud
    }
    const saved = { sysmon: 28, clock: 39, date: 47, remote: 28, settings: 28, power: 28, notifications: 28 }
    for (const room of [366 - 16 - 12, 393 - 16 - 12, 1174, 2528])
        same(verify(saved, room), { groups: [["sysmon"], ["clock", "date"], ["remote", "settings", "power", "notifications"]], overflow: [] }, "a phone has room for the usual items")
    for (const fps of [0, 57]) for (const batteries of [0, 28]) for (const remote of [0, 28]) {
        const sizes = { fps, brightness: 28, sound: 28, network: 28, clock: 65, date: 47, batteries, remote, settings: 28, power: 28, notifications: 28 }
        for (const room of [28, 60, 95, 140, 180, 206, 238, 282, 338, 365, 490, 2528]) {
            const fitted = verify(sizes, room)
            if (room >= 180) same(fitted.groups[1], ["clock", "date"], "the clock and date go last")
            if (room >= 490) same(fitted.overflow, [], "nothing is hidden while there is room")
        }
    }
    for (const room of [64, 192, 338, 600]) verify(saved, room, [["notifications", "network"], ["date", "clock"], ["power", "remote", "settings", "sysmon"]])
}

// The frames per second of an output: what its remote viewer got, else what was drawn; never another output's number.
function rate() {
    const shell = { rdpOutput: "rdp", MiOS: { Mobile: { outputs: { desk: { origin: "local" }, phone: { origin: "remote" } } } }, remoteAttached: false, rdpStats: { output: "rdp", fps: 59.94 },
        frameOutputs: [{ name: "desk", rendered_fps: 144 }, { name: "phone", rendered_fps: 28.6 }, { name: "rdp", rendered_fps: 120 }, { name: "bad", rendered_fps: null }] }
    functions(shell, read("Config"), "isRemoteOutput", "reportsDelivery", "fpsFor")
    const rates = (...names) => names.map(name => shell.fpsFor(name))
    same(rates("desk", "phone", "rdp", "unknown", "bad"), [144, 29, -1, -1, -1], "nobody attached: only what is drawn")
    shell.remoteAttached = true
    same(rates("rdp", "rdp-other", "phone"), [59.94, -1, 29], "the attached viewer's own rate")
    shell.rdpStats.output = "phone"
    same(rates("phone", "desk"), [59.94, 144], "the rate belongs to the output it came from")
    shell.rdpStats.output = "desk"
    same(rates("desk"), [144], "the screen in front of somebody shows what it draws")
    shell.rdpStats.output = "phone"
    for (const fps of [null, -1, Infinity, "", undefined]) {
        shell.rdpStats.fps = fps
        same(rates("phone"), [-1], "no rate: " + fps)
    }
    shell.rdpStats.fps = 0
    same(rates("phone"), [0], "nothing arrives")
    shell.remoteAttached = false
    same(rates("phone"), [29], "detached again")
}

function terminal() {
    const src = read("AppLaunch"), ran = [], failed = []
    const apps = { cfg: { terminal_command: ["foot", "--title={name}", "-e"], terminal_shell: "zsh" }, failed: (_, why) => failed.push(why),
        Quickshell: { env: () => "/bin/fish", execDetached: o => ran.push(o.command) } }
    functions(apps, src, "openTerminal")
    assert.ok(apps.openTerminal("MiOS"))
    delete apps.cfg.terminal_shell
    assert.ok(apps.openTerminal())
    same(ran, [["foot", "--title=MiOS", "-e", "zsh"], ["foot", "--title=MiOS", "-e", "/bin/fish"]], "the configured terminal, then the shell")
    apps.cfg = {}
    same([apps.openTerminal("MiOS"), ran.length, failed.length], [false, 2, 1], "no terminal configured: said so, nothing started")
    let closed = 0
    const ex = { pane: "apps", closeRequested: () => closed++ }, pane = { ex, AppLaunch: { openTerminal: () => true } }
    functions(pane, read("DockExpanded"), "activate")
    pane.activate("terminals")
    same([ex.pane, closed], ["apps", 1], "Terminals opens a window and closes the dock")
    pane.activate("swarm")
    same([ex.pane, closed], ["swarm", 1], "Swarm is a page of the dock")
}

// Each suite refuses these breaks of the shipped files: [file, shipped text, broken text, what the suite must say].
const breaks = {
    guard: [
        ["EdgeReveal", "interval: 5000\n", "interval: 50000\n", "no heartbeat"],
        ["EdgeReveal", "interval: 5000\n        repeat: true", "interval: 5000\n        repeat: false", "no heartbeat"],
        ["EdgeReveal", "reserveShortCount >= 2", "reserveShortCount >= 1", "one short look is a transition"],
        ["EdgeReveal", "Math.pow(2, reserveFailures)", "1", "less and less often"],
        ["EdgeReveal", "reserveStage === 1 && !probeQtBindings()", "reserveStage === 1", "frozen bindings"],
        ["EdgeReveal", "for (const t of targets) t.recreateReserve()", "", "both surfaces are rebuilt"],
        ["EdgeReveal", "!fullscreen && e.top > 0", "e.top > 0", "stands down under a fullscreen window"],
        ["EdgeReveal", "o.fullscreen >= 2", "o.fullscreen >= 1", "only a true fullscreen window"],
        ["EdgeReveal", "o ? o.reserved", "o ? o.size", "first both zones are sent again"],
        ["EdgeReveal", "if (!snap.reserved) return snap", "", "missing numbers do not end the wait"],
        ["EdgeReveal", "-mmin -60", "-mmin -0", "once an hour"],
        ["EdgeReveal", "exec hyprctl notify", "exec true notify", "once an hour"],
        ["EdgeReveal", "? topSurface.reserveDiag() : null", "? null : null", "both surfaces' details"],
        ["EdgeReveal", '"closelayer"', '"closewindow"', "after closelayer"],
    ],
    zones: [
        ["PanelWindow", "function reserveDiag(", "function reserveDetails(", "no function reserveDiag"],
        ["Sidebar", "function reserveDiag(", "function reserveDetails(", "no function reserveDiag"],
        ["PanelWindow", "exclusionMode: QS.ExclusionMode.Normal", "exclusionMode: overFullscreen ? QS.ExclusionMode.Ignore : QS.ExclusionMode.Normal", "the mode is constant"],
        ["PanelWindow", "+ (overFullscreen ? 0 : reserveNudge)", "", "a nudge sends a new zone"],
        ["PanelWindow", "+ (overFullscreen ? 0 : reserveNudge)", "+ reserveNudge", "nudged or not: fullscreen"],
        ["PanelWindow", 'reveal.islandShown || levelOsdKind !== ""', "reveal.islandShown", "a level shows over a fullscreen window"],
        ["PanelWindow", "headerOn ? statusInset : ", "", "below a phone's status line"],
        ["PanelWindow", "statusInset > 0 && !overFullscreen", "statusInset > 0", "a phone's whole screen"],
        ["PanelWindow", "return z > 0 ? z + islandTop : 0", "return z > 0 ? z + Math.round(Glass.gap * ui) : 0", "below a phone's status line"],
        ["PanelWindow", "&& !reserveRebuild", "&& (!reserveRebuild || true)", "a rebuild takes the surface away"],
        ["Sidebar", "+ (reserveNudge > 0 && !reserveNone ? reserveNudge : 0)", "", "a nudge sends a new zone"],
        ["Sidebar", "(root.autohide && !keyboardOpen) || !visible", "!visible", "nudged or not: autohide"],
        ["Sidebar", "!visible || root.fullscreen", "!visible", "nudged or not: fullscreen"],
        ["Sidebar", "visible: !reserveRebuild && (", "visible: (reserveRebuild || true) && (", "a rebuild takes the surface away"],
        ["Sidebar", "? [dock, expandedPanel.loginWindow] : [dock]", "? [dock] : [dock]", "inside the grab"],
    ],
    volume: [
        ["PanelWindow", "function volumeWheel(deltaY: int): int { return pill.volumeWheel(deltaY) }", "", "no volumeWheel command"],
        ["PanelWindow", "int { return pill.volumeWheel(deltaY) }", "int { return pill.volumeWheel(-deltaY) }", "the command turns the wheel"],
        ["PanelWindow", "Math.max(current, Math.min(volumeMax, stepped))", "Math.min(volumeMax, stepped)", "up never lowers a louder sink"],
        ["PanelWindow", "if (sink.audio.muted && notches > 0)", "if (false)", "up unmutes"],
        ["PanelWindow", "if (volumePct >= 0 && volumeSeen >= 0", "if (volumeSeen >= 0", "no shade without a level"],
        ["PanelWindow", 'open: pill.levelOsdKind !== ""', 'open: pill.levelOsdKind !== "" && !soundGlyph.visible', "with the sound item too"],
        ["PanelWindow", "passive: true", "passive: false", "takes no clicks"],
        ["PanelWindow", "volumeMuted ? 0 : Math.max", "Math.max", "as far as the level"],
        ["PanelWindow", "pill.volumeScroll && (pill.volumeWheel", "(pill.volumeWheel", "left to others"],
        ["PanelWindow", "brightnessGlyph.contains(brightnessGlyph.mapFromItem(island, event.x, event.y))", "false", "over the whole island"],
    ],
    battery: [
        ["PanelWindow", '(batteryIsSystem(d) ? "" : batteryIcon(d) + " ") + batteryLevelIcon(d)', "batteryIcon(d)", "any other device"],
        ["PanelWindow", '+ (batteryPlugged(d) ? " \\u{f06a5}" : "")', "", "a plug while charging"],
        ["PanelWindow", "d.percentage <= lowCharge", "false", "the colour tells"],
        ["PanelWindow", "if (!device.connected) continue", "", "only what is connected"],
        ["PanelWindow", "const phone = ios", "const phone = ios || ncm", "a network adapter is no phone"],
    ],
    fit: [
        ["PanelWindow", "overflow: keys.filter(k => hidden.includes(k))", "overflow: []", "every item is shown or in More"],
        ["PanelWindow", 'filter(k => k !== "clock" && k !== "date").concat(["date", "clock"])', "reverse()", "the clock and date go last"],
        ["PanelWindow", 'key === "sound" && !pill.sharingMeter ? soundGlyph.fullWidth : item.width', "item.width", "the HUD keeps its width"],
        ["PanelWindow", "Math.min((width - middle.space) / 2, ", "Math.min(0, ", "in the middle"],
    ],
    rate: [
        ["Config", 'MiOS.Mobile.outputs[name]?.origin === "remote"', "true", "the screen in front of somebody"],
        ["Config", "remoteAttached && s.output === name", "s.output === name", "only what is drawn"],
        ["Config", "s.output === name && Number", "Number", "the attached viewer's own rate"],
        ["Config", "Number.isFinite(s.fps) && s.fps >= 0", "s.fps !== undefined", "no rate"],
    ],
    terminal: [["AppLaunch", "cfg.terminal_command || []", '["xterm"]', "the configured terminal"]],
}
const run = { guard, zones, volume, battery, fit, rate, terminal }[suite]
run()
for (const [file, good, bad, why] of breaks[suite]) {
    assert.ok(shipped(file).includes(good), file + ".qml has no: " + good)
    read = name => name === file ? shipped(name).replaceAll(good, bad) : shipped(name)
    assert.throws(run, e => e.message.includes(why), file + ".qml passes with: " + bad)
}
