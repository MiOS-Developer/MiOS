// AI-hint: Runs the status island's own QML functions (PanelWindow.qml tabsOf, islandGoal and placeIsland; Sysmon.qml parseScan) in node.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/islands.rs, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Sysmon.qml
// node islands.js geometry|motion|scan QUICKSHELL_DIR < mios.toml as JSON
const fs = require("fs"), assert = require("assert")
const [mode, dir] = process.argv.slice(2)
const { theme: { shell }, desktop } = JSON.parse(fs.readFileSync(0, "utf8"))
const qml = name => fs.readFileSync(dir + "/" + name + ".qml", "utf8")

// The block after `head` in a QML file, as a function over the names in `scope`.
function lift(source, head, scope, args = "") {
    const at = source.indexOf(head + " {")
    assert(at >= 0, "no " + head)
    let i = source.indexOf("{", at + head.length), depth = 0
    const from = i
    do { depth += { "{": 1, "}": -1 }[source[i++]] || 0 } while (depth)
    return new Function("scope", `with (scope) { return function (${args}) ${source.slice(from, i)} }`)(scope)
}

function geometry() {
    const panel = qml("PanelWindow"), bars = desktop.hyprland.hyprbars, rounding = desktop.hyprland.config.decoration.rounding
    // a window-bar setting is a number, a [theme.shell] key or the size of a button in the bar
    const px = v => ({ "design.control_px": shell.top_height_px - 2 * shell.inset_px })[v] ?? shell[String(v).replace("theme.shell.", "")] ?? v
    const [gap, bar, inset, button] = [shell.edge_margin_px, bars.config.bar_height, bars.config.pill_padding, bars.buttons[bars.mobile.close_button].size].map(px)
    const gaps_out = desktop.mobile.gaps_out_px
    for (const n of [gap, bar, inset, button, rounding, gaps_out]) assert(Number.isFinite(n), "not a number: " + n)
    const Glass = { mobileTabWidth: button + 2 * inset }
    Glass.mobileTabInset = (h, r) => Math.max(0, r) + Glass.tabFillet(h, r)
    Glass.tabFillet = (h, r) => Math.min(Math.max(0, r) / 2, h / 2)
    for (const own of ["function mobileTabInset(h, r) { return Math.max(0, r) + tabFillet(h, r) }",
                       "function tabFillet(h, r) { return Math.min(Math.max(0, r) / 2, h / 2) }",
                       "mobileTabWidth: closeButton.size + 2 * pillPadding"]) assert(qml("Glass").includes(own), own)
    const OUT = 440, TOP = gap + bar + gap, MID = OUT / 2
    const place = (tabs, k = 1) => {
        const scope = { screen: { width: OUT * k }, islandMargin: gap * k, islandTop: gap * k, islandHeight: bar * k, tabRects: tabs }
        const goal = lift(panel, "readonly property var islandGoal:", scope)()
        return { x: goal.x, w: goal.w, y: gap * k, h: bar * k }
    }
    const tabsOf = wins => wins.flatMap(([x, y, w]) => lift(panel, "function tabsOf(t)", {
        hyprMonitor: { x: 0, y: 0 }, screen: null, tabBarHeight: bar, Glass, windowRadius: rounding, barsTabs: true,
        islandTop: gap, islandHeight: bar }, "t")({ lastIpcObject: { at: [x, y], size: [w, 500] } }))
    // Pixels between island and tab on one row; negative when they overlap.
    const room = (isl, t) => t.y >= isl.y + isl.h + isl.y || t.y + t.h <= 0 ? Infinity
        : Math.max(t.x - isl.x - isl.w, isl.x - t.x - t.w)
    const problems = (isl, tabs, k = 1) => {
        if (isl.w <= 0) return []
        const out = tabs.map(t => room(isl, t)).filter(r => r < gap * k - 0.001).map(r => r < 0 ? "overlaps a tab" : "too close to a tab")
        if (isl.h !== bar * k) out.push("wrong height")
        if (isl.y !== gap * k) out.push("wrong top")
        return out
    }
    const check = (what, tabs, want, k = 1) => {
        const isl = place(tabs, k)
        assert.deepStrictEqual(problems(isl, tabs, k), [], what)
        if (want === "hidden") assert.strictEqual(isl.w, 0, what + " must hide the island")
        if (want === "shown") assert(isl.w >= bar * k, what + " must show the island")
        assert(isl.w === 0 || isl.w >= bar * k, what + ": a sliver of an island")
        return isl
    }

    // the tabs sit where the window plugin puts them
    const side = rounding + Math.min(rounding / 2, bar / 2), width = button + 2 * inset
    assert.deepStrictEqual(tabsOf([[10, 100, 300], [0, 5, 200]]).map(t => [t.x, t.y, t.w, t.h]), [
        [10 + side, 100 - bar, width, bar], [310 - side - width, 100 - bar, width, bar],
        [side, 5, width, bar], [200 - side - width, 5, width, bar]])

    assert.deepStrictEqual(check("no window", [], "shown"), { x: gap, w: OUT - 2 * gap, y: gap, h: bar })
    // a tab one edge margin below the island's row, or above it, leaves the whole row free; a pixel nearer blocks it
    for (const [y, nearer] of [[TOP + bar, -1], [-bar, 1]]) {
        const off = "a tab clear of the row, window at " + y
        for (const clear of [y, y - 200 * nearer])
            assert.deepStrictEqual(place(tabsOf([[0, clear, OUT], [100, clear, 240]])), { x: gap, w: OUT - 2 * gap, y: gap, h: bar }, off)
        assert(check("a tab almost clear of the row", tabsOf([[0, y + nearer, OUT]]), "shown").w < OUT - 2 * gap)
    }
    const one = [gaps_out, TOP, OUT - 2 * gaps_out]
    for (const wins of [[one], [one, [70, 64, 300]]]) {
        const tabs = tabsOf(wins), isl = check(wins.length + " windows", tabs, "shown")
        assert.strictEqual(Math.min(...tabs.filter(t => t.x + t.w <= isl.x).map(t => room(isl, t))), gap, "fills the room on the left")
        assert.strictEqual(Math.min(...tabs.filter(t => t.x >= isl.x + isl.w).map(t => room(isl, t))), gap, "fills the room on the right")
    }
    const three = tabsOf([[0, TOP, 140], [140, TOP, 160], [300, TOP, 140]])
    check("three tiled windows", three)
    check("three floating windows", tabsOf([[10, TOP, 180], [130, TOP, 180], [250, TOP, 180]]))
    check("four windows", tabsOf([[6, TOP, 90], [100, TOP, 90], [200, TOP, 110], [320, TOP, 110]]))
    check("three windows with room", tabsOf([[6, TOP, 90], [100, TOP, 90], [340, TOP, 94]]), "shown")

    // two tabs that leave only this gap in the middle of the row
    const walls = (free, k = 1) => [[gap, MID - free / 2], [MID + free / 2, OUT - gap]]
        .map(([a, b]) => ({ x: a * k, y: (TOP - bar) * k, w: (b - a) * k, h: bar * k }))
    const least = bar + 2 * gap
    for (const free of [0, 2, 5, 8, 12, 16, 20, 24, 27, 28, 30, 35, 40, least - 1]) check("a gap of " + free, walls(free), "hidden")
    for (const free of [least, 50, 70, 100]) check("a gap of " + free, walls(free), "shown")
    for (const k of [1, 1.5, 2, 2.5, 3]) {
        check("a narrow gap at scale " + k, walls(20, k), "hidden", k)
        check("a wide gap at scale " + k, walls(60, k), "shown", k)
    }
    const tiny = free => { const w = 2 * side + 2 * width + free; return tabsOf([[MID - w / 2, TOP, w]]) }
    for (const free of [0, 10, 20, 30]) check("a tiny window, " + free, tiny(free))

    // the checks above see each kind of wrong island
    const tabs = tabsOf([one]), good = place(tabs), edge = tabs[0].x + tabs[0].w
    const centred = { x: MID - bar / 2, w: bar, y: gap, h: bar }
    for (const [bad, on, why] of [
        [{ ...good, x: edge, w: good.w + good.x - edge }, tabs, "too close to a tab"],
        [{ ...good, x: edge - 5 }, tabs, "overlaps a tab"],
        [{ ...good, h: bar + 4 }, tabs, "wrong height"], [{ ...good, y: 0 }, tabs, "wrong top"],
        [centred, three, "overlaps a tab"], [centred, tiny(20), "overlaps a tab"]])
        assert(problems(bad, on).includes(why), why)
    assert.deepStrictEqual(tiny(20).map(t => room(centred, t)), [-4, -4])
}

// A tab that arrives moves the island at once; one that leaves is waited for.
function motion() {
    const run = (goal, placed = true) => {
        const did = [], timer = name => ({ stop() {}, restart() { did.push(name) } })
        const scope = { islandGoal: goal, mobile: true, visible: true, islandPlaced: placed, islandMotion: { duration: 200 }, islandX: 100, islandW: 200,
                        islandTarget: { x: 100, w: 200 }, islandAnim: timer(""), islandHold: timer("hold"), animateIsland() { did.push("move") } }
        lift(qml("PanelWindow"), "function placeIsland()", scope)()
        return [did.join(), scope.islandX]
    }
    assert.deepStrictEqual(run({ x: 120, w: 180 }), ["move", 100])
    assert.deepStrictEqual(run({ x: 100, w: 150 }), ["move", 100])
    assert.deepStrictEqual(run({ x: 50, w: 300 }), ["hold", 100])
    assert.deepStrictEqual(run({ x: 100, w: 200 }), ["", 100])
    assert.deepStrictEqual(run({ x: 50, w: 300 }, false), ["", 50])
}

function scan() {
    const set = desktop.topbar.sysmon
    const parse = lift(qml("Sysmon"), "function parseScan(t)", {
        cpuChips: set.cpu_temp_chips, gpuChips: set.gpu_temp_chips, passthrough: set.passthrough_drivers }, "t")
    const gpus = (...rows) => parse(rows.map(r => ["gpu", r[0], r[1], "/busy", ...r.slice(2)].join("\t")).join("\n")).gpus.map(g => g.card)
    for (const driver of set.passthrough_drivers) {
        assert.deepStrictEqual(gpus(["card0", driver, 1, 1, 1]), [], driver + " GPU")
        assert.deepStrictEqual(parse(`temp\tamdgpu\t${driver}\t/t\tedge\n`).temps, [], driver + " sensor")
    }
    assert.deepStrictEqual(gpus(["card1", "amdgpu", 0, 1, 1]), [], "unreadable counter")
    assert.deepStrictEqual(gpus(["card0", "i915", 1, 0, 0], ["card1", "nouveau", 1, 0, 1], ["card2", "amdgpu", 1, 1, 0]), ["card2", "card1", "card0"])
    const temps = parse("temp\tk10temp\tk10temp\t/a\tTctl\ntemp\tamdgpu\tamdgpu\t/b\t\ntemp\tnvme\t\t/c\tComposite\n").temps
    assert.deepStrictEqual(temps.map(t => [t.kind, t.path, t.label]), [["cpu", "/a", "Tctl"], ["gpu", "/b", "amdgpu"]])
}

({ geometry, motion, scan })[mode]()
