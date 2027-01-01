// AI-hint: Runs the shell's own QML functions and bindings in node, taken out of the files as they are: the reserved-rows guard, the zones, the volume wheel, the battery glyphs, the terminal button.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/hud.rs, usr/share/mios/quickshell/EdgeReveal.qml, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Sidebar.qml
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
    const pill = { rowHeight: theme.top_height_px, visible: true, overFullscreen: false, reveal: { islandShown: false }, mobile: false, statusInset: 0 }
    pill.pill = pill
    shared(pill, src)
    live(pill, src, "headerOn", "readonly property bool headerOn: ")
    live(pill, src, "islandTop", "readonly property real islandTop: ")
    const modes = src.match(/exclusionMode: .*/g).map(line => line.trim())
    same([...new Set(modes)], ["exclusionMode: QS.ExclusionMode.Normal"], "the mode is constant: a binding races the zone's own write")
    surface(pill, theme.top_height_px, [["fullscreen", () => { pill.overFullscreen = true }, () => { pill.overFullscreen = false }]], shownBy(pill, src),
        { over_fullscreen: false, row: theme.top_height_px })
    pill.mobile = true; pill.statusInset = 93
    same([pill.zone, pill.reserveExpectedNow()], [theme.top_height_px + Glass.gap, theme.top_height_px + Glass.gap + 93], "the row moves below a phone's status line")
    pill.overFullscreen = true
    same([pill.islandTop, pill.reserveExpectedNow()], [0, 0], "a fullscreen window takes a phone's whole screen")

    src = read("Sidebar")
    const root = { autohide: false, fullscreen: false, fullscreenReveal: false, revealed: true }
    const dock = { root, visible: true, keyboardOpen: false, compactHeight: theme.dock_height_px, expanded: false, drawerProgress: 0, keyboardReveal: 0,
        expandedPanel: { loginWindow: null }, WlrKeyboardFocus: { Exclusive: "exclusive", None: "none" } }
    dock.dock = dock
    live(dock, src, "reserveNone", "readonly property bool reserveNone: ")
    shared(dock, src)
    assert.ok(!src.includes("exclusionMode:"), "the dock's zone write already sets the mode")
    const flip = (on, name, from = false) => [name, () => { on[name] = !from }, () => { on[name] = from }]
    surface(dock, theme.dock_height_px, [flip(root, "autohide"), flip(root, "fullscreen"), flip(dock, "visible", true)],
        shownBy(dock, src), { fullscreen: false, autohide: false, height: theme.dock_height_px })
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

    // The settings reach the wheel; the first level seen shows nothing, a change shows the chip.
    Object.assign(pill, { bar: { volume_scroll: false, volume_scroll_step_pct: 7, volume_max_pct: 130, volume_osd_ms: 900 }, volumeSeen: -1, volumeSeenSink: "",
        volumeOsd: false, volumeOsdHide: { restart() {} }, soundGlyph: { visible: false }, mobile: false, volumePct: 30 })
    const setting = type => binding(pill, src, "readonly property " + type + ": ")()
    same([setting("bool volumeScroll"), setting("real volumeStepPct"), setting("real volumeMax"), setting("int volumeOsdMs")], [false, 7, 1.3, 900])
    pill.volumeOsdMs = 900
    functions(pill, src, "showVolumeOsd", "volumeChanged")
    const chip = binding(pill, src.slice(src.indexOf("id: volumeChip")), "visible: ")
    pill.volumeChanged()
    assert.ok(!chip(), "nothing at startup")
    pill.volumePct = 35
    pill.volumeChanged()
    assert.ok(chip(), "the chip shows while the sound item is hidden")
    pill.volumePct = -1
    assert.ok(!chip(), "no chip without a level")
    pill.volumePct = 35
    pill.soundGlyph.visible = true
    assert.ok(!chip(), "the sound item carries the level itself")
    assert.match(src, /WheelHandler \{[^}]*pill\.volumeWheel\(event\.angleDelta\.y\)/, "the wheel over the whole island")
    // The same wheel as a command.
    const ipc = src.slice(src.indexOf('target: "topbar"')).match(/function volumeWheel\(deltaY: int\): int (\{.*\})\n/)
    assert.ok(ipc, "no volumeWheel command")
    const command = inside({ pill: { volumeWheel: d => d * 2 } }, "return (deltaY) => " + ipc[1])
    same([command(120), command(-60)], [240, -120], "the command turns the wheel and answers with the level")
}

function battery() {
    const src = read("PanelWindow"), names = new Proxy({}, { get: (_, name) => name })
    const pill = { UPowerDeviceType: names, UPowerDeviceState: names }
    functions(pill, src, "batteryIcon", "batteryLevelIcon", "batteryIsSystem", "batteryGlyphs")
    const glyphs = (type, percentage, state) => [...pill.batteryGlyphs({ type, percentage, state })].map(c => c.codePointAt(0).toString(16)).join(" ")
    same([0, 0.1, 0.55, 0.9, 1].map(p => glyphs("Battery", p)), ["f008e", "f007a", "f007f", "f0082", "f0079"], "a laptop shows its level alone")
    same(glyphs("Battery", 0.5, "Charging"), "f0084", "charging")
    const kinds = ["GamingInput", "Phone", "Mouse", "Keyboard", "Headphones", "Headset", "Speakers", "Tablet", "Pen", "Ups"].map(t => glyphs(t, 1))
    assert.ok(kinds.every(k => /^f0\w{3} 20 f0079$/.test(k)) && new Set(kinds).size === kinds.length, "any other device shows its own glyph, then the level: " + kinds)
    assert.equal(src.match(/text: pill\.batteryGlyphs\((batteryRow\.)?modelData\)/g).length, 2, "in the island and in its popup")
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
        ["PanelWindow", "pill.volumeOsd && pill.volumePct >= 0", "pill.volumeOsd", "no chip without a level"],
        ["PanelWindow", "(!soundGlyph.visible || pill.mobile)", "soundGlyph.visible", "while the sound item is hidden"],
    ],
    battery: [["PanelWindow", 'batteryIcon(d) + " " + batteryLevelIcon(d)', "batteryIcon(d)", "any other device"]],
    terminal: [["AppLaunch", "cfg.terminal_command || []", '["xterm"]', "the configured terminal"]],
}
const run = { guard, zones, volume, battery, terminal }[suite]
run()
for (const [file, good, bad, why] of breaks[suite]) {
    assert.ok(shipped(file).includes(good), file + ".qml has no: " + good)
    read = name => name === file ? shipped(name).replaceAll(good, bad) : shipped(name)
    assert.throws(run, e => e.message.includes(why), file + ".qml passes with: " + bad)
}
