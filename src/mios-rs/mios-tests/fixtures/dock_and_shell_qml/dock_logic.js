// AI-hint: Runs the dock's own JavaScript, cut out of the QML files, against small stand-ins. Usage: node dock_logic.js QML_DIR CASE < FOLDERS, the shipped app folders as JSON.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs, usr/share/mios/quickshell/Sidebar.qml
const assert = require("assert"), vm = require("vm"), fs = require("fs"), path = require("path");
const qml = name => fs.readFileSync(path.join(process.argv[2], name + ".qml"), "utf8");
const plain = value => JSON.parse(JSON.stringify(value));

// The text from `at` to the brace that closes the first one after it.
function block(text, at) {
  let end = text.indexOf("{", at) + 1;
  for (let depth = 1; depth; end++) depth += (text[end] === "{") - (text[end] === "}");
  return text.slice(at, end);
}
function method(text, name) {
  const at = text.indexOf("function " + name + "(");
  assert(at >= 0, "no function " + name);
  return "(" + block(text, at) + ")";
}
// What a QML binding evaluates: a { block } or an expression with its continuation lines.
function binding(text, start) {
  const at = text.indexOf(start);
  assert(at >= 0, "no binding " + start);
  const rest = text.slice(at + start.length).trimStart();
  if (rest[0] === "{") return "(function()" + block(rest, 0) + ")()";
  if (rest.startsWith("({")) return block(rest, 0) + ")";
  const lines = rest.split("\n");
  let n = 1;
  while (/^\s*(\|\||&&|\?|:|\+|Math\.)/.test(lines[n]) || /[,(]$/.test(lines[n - 1].trimEnd())) n++;
  return "(" + lines.slice(0, n).map(line => line.replace(/\s\/\/.*$/, "")).join("\n") + ")";
}
function world(names, source, extra) {
  const ctx = vm.createContext(Object.assign({}, extra));
  for (const name of names) ctx[name] = vm.runInContext(method(source, name), ctx);
  return ctx;
}
const getter = (object, name, ctx, code) => Object.defineProperty(object, name, { configurable: true, get: () => vm.runInContext(code, ctx) });

// A name that is missing here is one the code must not read: the tile model knows no Hyprland, the app menu no window screen.
// Sidebar.qml's model of the dock with these installed apps, pins, open windows and minimized windows.
// `seen` is the screen the dock is on and the one that has the focus.
function dockModel(minimized, toplevels = [], keyboardSeat = false, seen = ["A", "A"], widget = 0) {
  const lampQml = qml("DockLamp"), side = qml("Sidebar");
  const apps = [
    { id: "org.gnome.Nautilus.desktop", startupClass: "nautilus", icon: "org.gnome.Nautilus" },
    { id: "mios-terminal.desktop", startupClass: "Alacritty", icon: "terminal" },
    { id: "app.zen_browser.zen.desktop", startupClass: "zen", icon: "zen" }];
  const lookup = query => apps.find(e => [e.id, e.id.slice(0, -8), e.startupClass, e.icon].some(v => v.toLowerCase() === String(query).toLowerCase()));
  const lamp = world(["stripDesktop", "classesForEntry", "canonAppId", "effectivePinned", "displayedPins", "arrangeTiles", "isLiveMonitorName", "minimizedForOutput"], lampQml, {
    layoutOwner: null, trialLayout: null, lamp: { customPinned: null, originOutput: {}, fixtureView: { path: "" } }, minimizedWindows: minimized, Hyprland: { monitors: { values: [{ name: "A" }, { name: "B" }] } } });
  lamp.activeLayout = vm.runInContext(binding(lampQml, "readonly property var layoutSchema:"), lamp);
  const ctx = vm.createContext({ DockLamp: lamp, QS: { DesktopEntries: { heuristicLookup: lookup } }, ToplevelManager: { toplevels: { values: toplevels } },
    theme: { dockPinned: ["mios-terminal.desktop", "app.zen_browser.zen.desktop"] }, dock: { keyboardSeat }, addressForToplevel: () => "" });
  ctx.root = { applications: apps };
  for (const name of ["ownsClass", "isToplevelMinimized", "minimizedWindowFor"]) ctx.root[name] = vm.runInContext(method(side, name), ctx);
  ctx.root.owns = (entry, t) => ctx.root.ownsClass(entry, t.appId);
  // Only the list of minimized windows goes by the screen.
  const onScreen = vm.createContext({ DockLamp: lamp, root: { screen: { name: seen[0] }, hyprMonitor: { id: "AB".indexOf(seen[0]) } }, Hyprland: { focusedMonitor: { name: seen[1] } } });
  getter(ctx.dock, "allMinimizedTiles", onScreen, binding(side, "readonly property var allMinimizedTiles:"));
  getter(ctx.dock, "dockApps", ctx, binding(side, "property var dockApps:"));
  getter(ctx.dock, "minimizedTiles", ctx, binding(side, "readonly property var minimizedTiles:"));
  // The row reads the dock's own properties by their bare names.
  const row = vm.createContext({ DockLamp: lamp, keyboardSeat, provision: { visible: widget > 0, implicitWidth: widget }, Glass: { gap: 8 }, screenW: 1920,
    theme: { ...ctx.theme, dockHeight: 56 }, get dockApps() { return ctx.dock.dockApps; }, get minimizedTiles() { return ctx.dock.minimizedTiles; } });
  getter(ctx.dock, "rowPlan", row, binding(side, "readonly property var rowPlan:"));
  ctx.dock.tiles = vm.runInContext(method(side, "buildTileDescriptors"), ctx);
  return { ids: () => ctx.dock.dockApps.map(e => e.id), loose: () => ctx.dock.minimizedTiles.map(m => m.address), apps: () => ctx.dock.dockApps,
    restores: id => (ctx.root.minimizedWindowFor(lookup(id)) || {}).address, kinds: () => ctx.dock.tiles().map(t => t.kind) };
}
const win = (address, appId, initialClass = "", title = "") => ({ address, appId, initialClass, title });
const PINNED = ["mios-terminal.desktop", "app.zen_browser.zen.desktop"];

const cases = {
  tiles() {
    for (const [why, id, window] of [["the first class names the app", "zen", win("0x1", "steam_proton_wrapper", "app.zen_browser.zen")],
      ["only the current class is known", "Alacritty", win("0x2", "Alacritty")], ["another case", "Alacritty", win("0x3", "ALACRITTY", "alacritty")]]) {
      const dock = dockModel([window]);
      assert.deepStrictEqual([plain(dock.loose()), dock.restores(id), plain(dock.ids())], [[], window.address, PINNED], "stacks on its icon when " + why);
    }
    const files = dockModel([win("0x4", "org.gnome.Nautilus", "nautilus")]);
    assert(files.ids().includes("org.gnome.Nautilus.desktop") && !files.loose().length, "an app that is not pinned gets its icon");
    const open = appId => dockModel([], [{ appId, title: "Window" }]).apps().slice(PINNED.length);
    for (const name of ["org.gnome.Nautilus", "nautilus"])
      assert.deepStrictEqual(plain(open(name).map(e => [e.id, e.icon, !!e.runtimeOnly])), [["org.gnome.Nautilus.desktop", "org.gnome.Nautilus", false]], "an open app that is not pinned gets its real entry");
    assert.equal(open("Alacritty").length, 0, "an open pinned app stays one icon");
    const five = dockModel([0, 1, 2, 3, 4].map(i => win("0x300" + i, "Alacritty", "Alacritty")));
    assert.deepStrictEqual([plain(five.loose()), five.restores("Alacritty")], [[], "0x3000"], "five windows are one icon, the first comes back first");
    const unknown = dockModel([win("0x9001", "scratch-script.sh", "scratch"), win("0x9002", "scratch-script.sh", "scratch"), win("0x9003", "x11_legacy_tool", "X11Tool")]);
    assert.deepStrictEqual([plain(unknown.ids()), plain(unknown.loose())], [PINNED, ["0x9001", "0x9002", "0x9003"]], "every window without an app keeps its own tile");
    const [odd] = open("odd-tool");
    assert.deepStrictEqual([odd.id, odd.name, odd.runtimeOnly, odd.execute], ["odd-tool.desktop", "Window", true, undefined], "an open window without an app gets a tile that cannot be launched");
    assert.deepStrictEqual(plain(dockModel([win("0x5", "odd-tool", "", "Odd")], [{ appId: "odd-tool", title: "Odd" }]).ids()), PINNED, "but not while it is minimized");
    const spread = [{ ...win("0xa", "one"), monitorName: "A" }, { ...win("0xb", "two"), monitorName: "B" }, { ...win("0xc", "three"), monitor: 1 }, win("0xd", "four")];
    assert.deepStrictEqual([["A", "A"], ["B", "A"], ["A", "B"], ["B", "B"]].map(seen => plain(dockModel(spread, [], false, seen).loose())),
      [["0xa", "0xc", "0xd"], ["0xb", "0xc"], ["0xa"], ["0xb", "0xc", "0xd"]], "a minimized window is on its own screen's dock, one without a screen on the focused one");
    const drawn = (seat, widget) => dockModel([win("0x9001", "scratch")], [], seat, undefined, widget).kinds();
    assert.deepStrictEqual(plain(drawn(true)), ["drawer", "keyboard", "icon", "icon", "minimized"], "the published places are the drawn tiles in order");
    assert.deepStrictEqual(plain(drawn(true, 72)), ["drawer", "keyboard", "provision", "icon", "icon", "minimized"], "the model download has its place while it is shown");
    assert.deepStrictEqual(plain(drawn(false)), ["drawer", "icon", "icon", "minimized"], "no keyboard seat, no keyboard place");
    const height = vm.runInNewContext(method(qml("DockConfig"), "expandedHeight"), { expandHeightFraction: 0.5, expandMinHeight: 260, expandMaxHeight: 760 });
    assert.deepStrictEqual([[1000, 80], [300, 80], [4000, 80], [200, 80]].map(a => height(...a)), [500, 220, 760, 120], "the open dock never covers the top bar");
  },

  popups() {
    const source = qml("DockPopup"), log = [], settle = { forceLayout: () => log.push("layout") };
    const ctx = world(["showPreview", "finishPreview", "hidePreviewImmediate", "openContextMenu", "originFor", "place"], source, {
      previewDismissTimer: { stop() {} }, previewOpen: false, previewEntry: null, previewSourceKind: "icon", previewWindows: [], menuOpen: false, nextPreview: null,
      previewWin: { shown: false }, previewSettingsColumn: settle, menuContentCol: settle, previewGlass: {}, cardsViewport: {}, menuViewport: {},
      screenW: 1920, screenH: 1080, ui: 1, edge: 8, topLimit: 56, bottomLimit: 1008, dockRoot: { monX: 100, monY: 50, tilePreviewHold: false },
      theme: { edgeMargin: 8, topHeight: 40, dockHeight: 56 }, Qt: { rect: (x, y, width, height) => ({ x, y, width, height }) }, DockLamp: { canonAppId: id => id.replace(/\.desktop$/, "") } });
    const [files, other, third] = ["Files", "Other", "Third"].map(name => ({ name })), shown = () => [ctx.previewOpen, ctx.menuOpen, ctx.previewTitle];
    ctx.menuOpen = true;
    ctx.showPreview({ entry: files, windows: [{ address: "0x1" }] });
    assert.deepStrictEqual([ctx.previewOpen, ctx.menuOpen], [false, true], "a hover takes no focus from the menu");
    ctx.showPreview({ entry: files, windows: [{ address: "0x1" }], pinned: true, settingsAddress: "0x1" });
    assert.deepStrictEqual(shown(), [true, false, "Files"], "a preview that was asked for closes the menu");
    log.length = 0;
    ctx.showPreview({ entry: files, windows: [{ address: "0x1" }, { address: "0x2" }] });
    assert.deepStrictEqual([ctx.previewPinned, ctx.previewSettingsAddress, ctx.previewWindows.length, log], [true, "0x1", 2, []], "the same app keeps its open preview");
    const views = ctx.previewWindows;
    ctx.showPreview({ entry: files, windows: [{ address: "0x1" }, { address: "0x2" }] });
    assert.equal(ctx.previewWindows, views, "unchanged windows keep their live pictures");
    ctx.previewOpen = false; ctx.previewWin.shown = true;
    ctx.showPreview({ entry: files, windows: views });
    assert.deepStrictEqual([ctx.previewOpen, log], [true, []], "a preview that melts away comes back as it was");
    // Another app waits until the visible preview has melted; only the latest one counts, and only while it is still wanted.
    for (const [pinned, hold, title] of [[false, true, "Third"], [true, false, "Third"], [false, false, "Files"]]) {
      ctx.previewWin.shown = false; ctx.hidePreviewImmediate(); ctx.showPreview({ entry: files, windows: views });
      ctx.previewWin.shown = true;
      for (const entry of [other, third]) ctx.showPreview({ entry, windows: views, pinned });
      assert.deepStrictEqual(shown(), [false, false, "Files"], "a visible preview does not jump to another icon");
      ctx.finishPreview(); assert.equal(ctx.previewOpen, false, "not before it is gone");
      ctx.previewWin.shown = false; ctx.dockRoot.tilePreviewHold = hold; ctx.finishPreview();
      assert.deepStrictEqual(shown(), [title === "Third", false, title], "then the latest app that is still wanted opens");
    }
    ctx.showPreview({ entry: files, windows: views, pinned: true, settingsAddress: "0x1" }); ctx.showPreview({ entry: other, windows: [{ address: "0x3" }] });
    assert.deepStrictEqual([ctx.previewPinned, ctx.previewSettingsAddress, ctx.previewTitle], [false, "", "Other"], "another app starts afresh");
    ctx.showPreview({ entry: other, windows: [] });
    assert.equal(ctx.previewOpen, false, "nothing to show closes the preview");
    for (const drawer of [false, true]) for (const rect of [[-1e9, -1e9, 48, 48], [1e9, 1e9, 48, 48], [100, 5050, 48, 48], [NaN, Infinity, 48, 48], undefined, [0, 0, 48, 48], [1060, 550, 48, 48], [1060, 110, 48, 48], [1060, 1058, 48, 56], [1960, 1058, 48, 56]]) {
      const from = ctx.originFor(rect), to = ctx.place(from, 268, 316, drawer), where = JSON.stringify([rect, drawer, from, to]);
      assert(from.width > 0 && from.height > 0 && from.x >= 0 && from.x + from.width <= 1920 && from.y >= 0 && from.y + from.height <= 1080, "a popup grows from a place on its screen " + where);
      assert(to.x >= 8 && to.x + to.width <= 1912 && to.y >= 56 && to.y + to.height <= 1008, "the menu stays on the screen " + where);
    }
    for (const [entry, id] of [[{ id: "a.desktop" }, "a"], [{ id: "a.desktop", runtimeOnly: true }, ""]]) {
      ctx.openContextMenu({ entry });
      assert.equal(ctx.menuAppId, id, "only an installed app can be pinned");
    }

    const preview = qml("DockPreview"), look = vm.createContext({ DockConfig: { previewsEnabled: true }, active: true });
    const capturable = (win, info) => (Object.assign(look, { win, info }), !!vm.runInContext(binding(preview, "readonly property bool capturable:"), look));
    const live = { toplevel: {} };
    assert.equal(capturable(live, { monitor: 0 }), true);
    for (const [win, info, why] of [[null, null, "no window"], [{ toplevel: null }, { monitor: 0 }, "a closed window"], [live, null, "an unknown window"],
      [live, { monitor: -1 }, "a window without a screen"], [live, {}, "a window without a screen number"], [live, { monitor: 0, mapped: false }, "an unmapped window"]])
      assert.equal(capturable(win, info), false, "no capture of " + why);

    const enter = block(qml("Sidebar"), qml("Sidebar").lastIndexOf("onContainsMouseChanged:", qml("Sidebar").indexOf("dock.hoveredAppIndex = appTile.index")));
    for (const windows of [[], [1]]) {
      const calls = [], hover = vm.createContext({ containsMouse: true, dock: { expanded: false }, root: {}, appTile: { index: 3, allWindows: windows }, DockLamp: { reorderMode: false },
        hoverPreviewTimer: { restart: () => calls.push("open"), stop() {} }, dockPopups: { scheduleHidePreview: () => calls.push("close") } });
      vm.runInContext("(function()" + enter.slice(enter.indexOf("{")) + ")()", hover);
      assert.deepStrictEqual([hover.root.tilePreviewHold, calls], windows.length ? [true, ["open"]] : [false, ["close"]], "only an icon with windows holds a preview open");
    }

    const width = labels => vm.runInNewContext(binding(qml("SysmonDetails"), "readonly property real labelWidth:"),
      { rows: labels.map(label => ({ label })), cell: { advanceWidth: 100 }, Glass: { inset: 6 } });
    assert.deepStrictEqual([["cpu"], ["enp1s0f0np0-lan"], ["x".repeat(40)]].map(width), [126, 156, 186], "the label column fits the longest label");
  },

  // The curve of the popups: even, never backwards, and a late frame moves it by one step at most.
  motion() {
    const source = qml("Emerge"), ctx = world(["cubic", "valueAt"], source, { motionSpline: [0.37, 0, 0.63, 1, 1, 1], duration: 200, maxStepMs: 18, phase: 0, progress: 0 });
    ctx.em = ctx; ctx.stop = () => { ctx.running = false; };
    const tick = vm.runInContext("(function()" + block(source, source.indexOf("onTriggered:")).slice("onTriggered:".length) + ")", ctx);
    const advance = (origin, goal, elapsedTime) => { Object.assign(ctx, { origin, goal, elapsedTime }); tick(); };
    for (let i = 0, last = 0; i <= 200; i++) {
      const p = ctx.valueAt(i / 200);
      assert(p >= last && p <= 1, "the curve runs back at " + i);
      assert(Math.abs(1 - p - ctx.valueAt(1 - i / 200)) < 0.0001, "the curve is uneven at " + i);
      last = p;
    }
    for (let start = 0; start <= 1; start += 0.125) for (const goal of [0, 1]) {
      ctx.phase = start; ctx.running = true;
      for (let frame = 0; frame < 22 && ctx.running; frame++) {
        const was = ctx.phase;
        advance(start, goal, 0.055 + frame * 0.012);
        assert(Math.abs(ctx.phase - was) <= 0.090001, "a late frame jumps");
        assert(Math.abs(ctx.phase - goal) <= Math.abs(was - goal), "a frame goes away from the goal");
      }
      assert.deepStrictEqual([ctx.progress, ctx.running], [goal, false], "the movement ends at its goal");
    }
    const halfway = ctx.valueAt(0.5);
    ctx.phase = 0.5; advance(0.5, 0, 0);
    assert.equal(ctx.progress, halfway, "turning back starts where it is");
    advance(0.5, 0, 0.5); assert.equal(ctx.progress, 0, "a hidden popup does not replay lost time");
  },

  // The layout of the dock and the HUD while somebody edits it, when it is saved, and where the tiles then are.
  layout() {
    const source = qml("DockLamp"), saved = [], pins = ["alpha", "beta", "gamma"], back = pins.slice().reverse(), owner = {}, other = {};
    const lamp = world(["checkBands", "checkedLayout", "samePins", "previewLayout", "endLayout", "displayedPins", "effectivePinned", "stripDesktop", "canonAppId", "applyLayout",
      "finishLayoutWrite", "prefsPayload", "arrangeTiles", "computeOutputGeometry", "normAddress"], source, { layoutBusy: false, pinsTimer: { running: false }, prefsWriter: {},
      starredApps: ["alpha"], pinsRevision: 7, pinsBeforeSync: ["local"], pinsUnsent: false, layoutOwner: null, trialLayout: null, userLayout: null, pendingLayout: null,
      customPinned: pins.slice(), layoutSaved: (who, ok) => saved.push(who === owner && ok) });
    lamp.lamp = lamp;
    lamp.layoutSchema = vm.runInContext(binding(source, "readonly property var layoutSchema:"), lamp);
    const first = lamp.layoutDefaults = lamp.savedLayout = { version: 1, ...plain(lamp.layoutSchema) };
    for (const bad of [null, {}, { ...first, version: 2 }, { ...first, dock: [["pins"], [], []] }, { ...first, hud: [["date", "date"], [], []] }, { ...first, dock: [null, {}, []] }])
      assert.equal(lamp.checkedLayout(bad), null, "no layout: " + JSON.stringify(bad));
    const changed = { ...first, dock: [first.dock[1], first.dock[0], first.dock[2]] };
    assert.equal(lamp.previewLayout(owner, changed, ["alpha", "beta", "beta"], pins), false, "a pin twice is no layout");
    assert(lamp.previewLayout(owner, changed, back, pins));
    assert.equal(lamp.previewLayout(other, changed, pins, pins), false, "only one editor at a time");
    assert.deepStrictEqual([plain(lamp.displayedPins([])), lamp.prefsWriter.running], [back, undefined], "a trial is shown, not written");
    for (lamp.customPinned of [["other"], ["beta", "alpha", "gamma"]])
      assert.deepStrictEqual([lamp.applyLayout(owner, []), lamp.prefsWriter.running], [false, undefined], "pins that changed meanwhile are kept");
    lamp.customPinned = pins.slice();
    assert(lamp.applyLayout(owner, [])); lamp.finishLayoutWrite(false);
    assert.deepStrictEqual([saved, lamp.layoutOwner === owner, lamp.userLayout, plain(lamp.customPinned)], [[false], true, null, pins], "a failed save stays in the editor");
    assert(lamp.applyLayout(owner, []));
    const { layout, starred, before_sync, sync } = JSON.parse(lamp.prefsWriter.payload);
    lamp.finishLayoutWrite(true);
    assert.deepStrictEqual([layout, starred, before_sync, sync], [changed, ["alpha"], ["local"], { revision: 7, unsent: true }], "a save keeps the favourites and what is still to be sent");
    assert.deepStrictEqual([plain(lamp.customPinned), saved, lamp.layoutOwner], [back, [false, true], null], "a save ends the editing");

    const row = { DockLamp: { activeLayout: { move: { pin: "alpha" } }, canonAppId: lamp.canonAppId }, dockApps: pins.map(id => ({ id })) };
    const crossing = world(["crossingTiles"], qml("Sidebar"), row), start = { drawer: 0, app0: 56, app1: 112, app2: 168 };
    const target = lamp.arrangeTiles(first.dock, [true, true, true], 0, false, 0, 48, 8, 2000, { app0: 1, app1: 0, app2: 2 });
    assert.deepStrictEqual(plain(crossing.crossingTiles(target, start, "app1")), { app0: true }, "the moved pin passes below the others");
    row.DockLamp.activeLayout.move = { sections: ["pins"] };
    assert.deepStrictEqual(plain(crossing.crossingTiles(target, start, "app1")), { app1: true, app0: true }, "a moved section passes as a whole");
    for (const width of [360, 800, 1920, 2560]) for (const ui of [1, 1.25, 1.5, 2]) for (const order of [first.dock, changed.dock]) for (const widget of [0, 72])
      for (const keyboard of [true, false]) for (const minimized of [0, 1, 3]) {
        const plan = lamp.arrangeTiles(order, [true, true, false], minimized, keyboard, widget, 48, 8, width / ui - 32, { app0: 1, app1: 0 });
        const where = JSON.stringify({ width, ui, widget, keyboard, minimized, plan });
        assert(plan.row <= width / ui - 32, "the row fits its screen " + where);
        assert.equal(new Set(plan.order).size, plan.order.length, "every tile is there once " + where);
        assert(plan.x.app1 < plan.x.app0, "the pins have the chosen order " + where);
        assert.deepStrictEqual([plan.order.includes("keyboard"), plan.order.includes("provision")], [keyboard, widget > 0], where);
        const tiles = plan.order.map(k => k.startsWith("app") ? { kind: "icon", app_id: k } : k.startsWith("min") ? { kind: "minimized", address: "0x" + (Number(k.slice(3)) + 1) } : { kind: k });
        const places = lamp.computeOutputGeometry({ ui, monX: -width, monY: 35, screenLogicalW: width, screenLogicalH: 768, edgeMargin: 8, dockHeight: 56, rowPlan: plan, tiles });
        assert.equal(places.minimized.length, minimized, where);
        for (const icon of places.icons)
          assert(Math.abs(icon.rect[0] - (places.dock_rect[0] + (8 + plan.x[icon.app_id]) * ui)) <= 1, "a published place is the drawn one " + icon.app_id + where);
      }
  },

  // The folder each installed app is shown in; what the image ships comes from mios-dock-app-inventory.
  folders() {
    const groups = JSON.parse(fs.readFileSync(0, "utf8"));
    const apps = [ // id, categories, package roles, shipped, folder
      ["user-app", ["Utility"], [], false, "loose"], ["mios-term", ["TerminalEmulator"], [], true, "development"],
      ["vendor", ["WebBrowser"], [], true, "network"], ["org.libretro.RetroArch", ["Game", "Emulator"], [], true, "games"],
      ["by-package", ["X-Other"], ["docgen"], true, "office"], ["unsorted", ["X-Other"], [], true, "system"], ["unknown", null, null, null, "loose"],
      ["starred", ["Graphics"], [], true, "loose"], ["mios-svc-forge", [], [], false, "mesh-services"]];
    const entries = apps.map(([id]) => ({ id: id + ".desktop", name: id })), starred = entries.filter(e => e.name === "starred");
    const inventory = {};
    for (const [id, categories, package_roles, bundled] of apps)
      if (categories) inventory[id.toLowerCase()] = { visible: true, bundled, categories, package_roles };
    const shown = groups => {
      const ctx = world(["appGridRows", "desktopVisible"], qml("DockLamp"), { DockConfig: { appFoldersEnabled: true, appFolderGroups: groups, folderIcon: "", folderBackIcon: "" } });
      ctx.lamp = { desktopInventory: inventory, desktopVisible: ctx.desktopVisible, mergeAgentApps: list => list, canonAppId: e => e.id.replace(/\.desktop$/, "") };
      const folders = { loose: [] };
      for (const row of ctx.appGridRows(entries, starred, "", "")) if (row.folder) folders[row.folderId] = row.apps.map(a => a.name); else folders.loose.push(row.name);
      return folders;
    };
    const why = { "user-app": "a person's own app stays loose", unsorted: "an app of no category is in the folder for the rest", "by-package": "an app is sorted by the package that brings it",
      starred: "a favourite is not hidden in a folder" };
    const sorted = shown(groups);
    for (const [id, , , , folder] of apps)
      assert.deepStrictEqual(Object.keys(sorted).filter(name => sorted[name].includes(id)), [folder], why[id] || id);
    const named = [{ id: "system", name: "System", ids: ["vendor"], categories: ["System"] }];
    assert.deepStrictEqual(Object.keys(shown(named)), ["loose"], "a folder cannot name its apps");
  },

  input() {
    const config = qml("Config");
    const ctx = vm.createContext({ drawerOpen: false, searchOpen: false, drawerScreen: "LOCAL", searchScreen: "OTHER", Date: { now: () => 1000 } });
    const snapshot = vm.runInContext(method(config, "inputSnapshot"), ctx);
    assert.deepStrictEqual(plain(snapshot(false)), { version: 1, open: false, surface: "", output: "", timestamp_ms: 1000 });
    ctx.drawerOpen = true;
    assert.deepStrictEqual([snapshot(false).surface, snapshot(false).output, snapshot(true).open, snapshot(true).output], ["drawer", "LOCAL", false, ""], "the drawer has the keys");
    ctx.drawerOpen = false; ctx.searchOpen = true; ctx.Date.now = () => 1250;
    assert.deepStrictEqual([snapshot(false).surface, snapshot(false).output, snapshot(false).timestamp_ms], ["search", "OTHER", 1250], "the search has the keys");
    const file = vm.runInContext(method(config, "inputPath"), ctx), good = "mios-shell-input.json";
    assert.equal(file("/run/user/1000", good), "/run/user/1000/" + good);
    for (const bad of ["../other.json", "/tmp/other.json", "x\ny.json", "", null, {}, "x.txt"]) assert.equal(file("/run/user/1000", bad), "", "the state file stays in the runtime folder");
    assert.equal(file("", good), "");

    const calls = [], row = name => ({ forceActiveFocus: () => calls.push(name) });
    const focus = vm.createContext({ open: false, visible: true, section: 0, search: row("search"), targetRow: row("targets"), windowRow: row("windows"), appGrid: row("apps"), paneRow: row("panes") });
    const focusSection = vm.runInContext(method(qml("DockExpanded"), "focusSection"), focus);
    focusSection(); focus.open = true; focus.visible = false; focusSection();
    assert.equal(calls.length, 0, "a hidden dock takes no focus");
    focus.visible = true;
    for (focus.section of [0, 1, 2, 3, 4]) focusSection();
    assert.deepStrictEqual(calls, ["search", "targets", "windows", "apps", "panes"]);

    const keys = vm.createContext({ expanded: true, expandedPanel: { loginWindow: null }, root: { oskWanted: true }, WlrKeyboardFocus: { Exclusive: "exclusive", None: "none" } });
    const holds = () => vm.runInContext(binding(qml("Sidebar"), "WlrLayershell.keyboardFocus:"), keys);
    assert.equal(holds(), "exclusive", "the open dock has the keyboard, on-screen keyboard or not");
    keys.expandedPanel.loginWindow = {}; assert.equal(holds(), "none", "the sign-in prompt has it");
    keys.expandedPanel.loginWindow = null; keys.expanded = false; assert.equal(holds(), "none");

    // The app menu goes by the screen of its edge, never by its own window's, which changes while it is unmapped.
    const menu = vm.createContext({ reveal: { screen: { name: "LOCAL", width: 1920 }, topShown: false }, appName: "Terminal", bar: { app_menu: true },
      shellState: { topbarShown: () => true }, overFullscreen: false, Mobile: { isMobile: () => false } });
    menu.outputScreen = vm.runInContext(binding(qml("AppMenu"), "readonly property var outputScreen:"), menu);
    const shown = change => { const was = {}; for (const k in change) { was[k] = menu[k]; menu[k] = change[k]; } const v = vm.runInContext(binding(qml("AppMenu"), "\n    visible:"), menu); Object.assign(menu, was); return v; };
    assert.deepStrictEqual([{}, { bar: { app_menu: false } }, { Mobile: { isMobile: () => true } }, { overFullscreen: true },
      { overFullscreen: true, reveal: { topShown: true } }, { appName: "" }].map(shown), [true, false, false, false, true, false]);
  },

  capture() {
    const visible = vm.runInNewContext(method(qml("Config"), "visibleWindowRects"));
    const valid = { address: "0x1", class: "Alacritty", at: [110, 220], size: [200, 100], workspace: { name: "1" } };
    const odd = [{ hidden: true }, { mapped: false }, { workspace: { name: "special:minimized" } }, { class: "phosh-osk-stevia" }, { class: "quickshell" },
      { class: "org.quickshell" }, { at: [10000, 20000] }, { size: [0, 10] }, { size: ["invalid", 10] }];
    const values = [valid, ...odd.map((change, i) => ({ ...valid, address: "odd" + i, ...change }))].map(lastIpcObject => ({ lastIpcObject }));
    const monitor = { x: 100, y: 200, activeWorkspace: { toplevels: { values } } };
    assert.deepStrictEqual(plain(visible(monitor, 1920, 1080)), [{ address: "0x1", x: 10, y: 20, width: 200, height: 100 }], "only visible windows glow");
    assert.deepStrictEqual(plain(visible(null, 1920, 1080)), []);
    const here = vm.createContext({ workspaceState: {}, outputScope: { outputName: "A" } });
    const on = state => (here.workspaceState = state, !!vm.runInContext(binding(qml("Config"), "readonly property bool capturedHere:"), here));
    assert.deepStrictEqual([{}, { drawerOpen: true, drawerScreen: "A" }, { drawerOpen: true, drawerScreen: "B" }, { drawerOpen: true }, { searchOpen: true, searchScreen: "A" },
      { searchOpen: true, searchScreen: "B" }].map(on), [false, true, false, true, true, false], "the glow is on the screen that has the keys");
  },

  // The swipe from the bottom edge of a touchscreen: when the strip listens, what counts as the swipe, and what it then runs.
  edge() {
    const side = qml("Sidebar"), strip = qml("DockHotZone"), wrong = [];
    const swipe = /property string touchEdgeGesture: "([^"]+)"/.exec(side)[1], bound = /property bool touchEdgeBound: ([\s\S]*?\n    \}\))/.exec(side)[1];
    for (const [why, keymap, want] of [["its row", [{ touch: "none" }, { touch: swipe }], true], ["one of two gestures", [{ touch: "touch:swipe:3:down / " + swipe }], true],
      ["a nested column", [{ devices: { touch: swipe } }], true], ["only none", [{ touch: "none" }, { touch: "none" }], false], ["an empty key map", [], false], ["no key map", undefined, false],
      ["another gesture", [{ touch: "touch:edge:top:down" }, { touch: "touch:swipe:3:down" }, { label: "no column" }], false], ["a held key", [{ touch: "SUPER + " + swipe }], false]])
      if (vm.runInNewContext(bound, { theme: { keymap }, touchEdgeGesture: swipe }) !== want) wrong.push(why);
    assert(!wrong.length, "the strip listens wrongly with: " + wrong.join(", "));

    const value = (text, start, names) => vm.runInNewContext(binding(text, start), names);
    const zone = (active, touchEdge, overlay) => { const names = { active, touchEdge, overlay, theme: { edgeMargin: 8 }, zone: { touchEdge }, touchHeight: 8.4, revealHeight: 2, Math };
      return ["\n    visible:", "\n            enabled:", "\n    exclusiveZone:", "\n    implicitHeight:"].map(start => value(strip, start, names)); };
    assert.deepStrictEqual([zone(false, false, false), zone(false, true, false), zone(true, false, false), zone(true, true, false), zone(true, true, true)],
      [[false, false, -1, 2], [true, true, -1, 8], [true, false, 8, 2], [true, true, 8, 8], [true, true, 0, 2]], "the strip is there only while used and reserves nothing for touch");
    assert.equal(value(strip, "mouseEnabled:"), false, "a mouse is not a finger");
    const listens = (touchEdgeBound, fullscreen, fullscreenReveal) => value(side, "\n        touchEdge:", { root: { touchEdgeBound, fullscreen, fullscreenReveal } });
    assert.deepStrictEqual([listens(false, false, true), listens(true, false, false), listens(true, true, false), listens(true, true, true)], [false, true, false, true]);
    const ran = [];
    value(side, "onEdgeSwipe:", { root: { touchEdgeGesture: swipe }, QS: { Quickshell: { execDetached: argv => ran.push(plain(argv)) } } });
    assert.deepStrictEqual(ran, [["/usr/bin/hyprctl", "eval", `local p = rawget(_G, 'MIOS_INPUT_POLICY') if p and p.gesture then p.gesture('${swipe}') end`]], "the swipe is only reported to the compositor");

    // A finger is [x at the start, y at the start, x, y]; the strip is 8 pixels high and the dock 56.
    const handler = name => { const at = strip.indexOf("(points) =>", strip.indexOf(name)), line = strip.slice(at, strip.indexOf("\n", at)); return line.endsWith("{") ? block(strip, at) : line; };
    const count = events => {
      const area = vm.createContext({ down: 0, single: false, zone: { swipeDistance: 56, count: 0, edgeSwipe() { this.count++; } } });
      area.reset = vm.runInContext(method(strip, "reset"), area);
      const on = { press: "onPressed:", release: "onReleased:", cancel: "onCanceled:" };
      for (const kind in on) on[kind] = vm.runInContext(handler(on[kind]), area);
      for (const [kind, ...fingers] of events) on[kind](fingers.map(([startX, startY, x, y]) => ({ startX, startY, x, y })));
      return area.zone.count;
    };
    const press = ["press", [100, 4, 100, 4]], up = ["release", [100, 4, 100, -60]], second = [["press", [300, 4, 300, 4]], ["release", [300, 4, 300, -60]]];
    for (const [why, want, ...events] of [["a swipe", 1, press, ["release", [100, 4, 104, -60]]], ["a short one", 0, press, ["release", [100, 4, 100, -40]]], ["a sideways one", 0, press, ["release", [100, 4, 260, -60]]],
      ["a downward one", 0, press, ["release", [100, 4, 100, 70]]], ["a cancelled one", 0, press, ["cancel", [100, 4, 100, -60]]], ["two fingers", 0, press, ...second, up],
      ["two fingers at once", 0, ["press", [100, 4, 100, 4], [300, 4, 300, 4]], ["release", [100, 4, 100, -60], [300, 4, 300, -60]]],
      ["one after a cancelled one", 1, press, ["cancel", [100, 4, 100, -20]], press, up], ["one after two fingers", 1, press, ...second, up, press, up]])
      if (count(events) !== want) wrong.push(why);
    assert(!wrong.length, "counted wrongly: " + wrong.join(", "));
  },

  // Prints the Lua sent to the compositor, for the Lua side of the check.
  feedback() {
    let now = 100, callbacks = [], killed = 0, expiryRestarts = 0;
    const commands = [];
    const ctx = world(["feedbackSpec", "feedbackLua", "feedbackReply", "flatFeedbackAllowed", "queueNativeFeedback", "pumpNativeFeedback", "finishNativeFeedback", "timeoutNativeFeedback"], qml("Config"), {
      feedbackSettings: { enabled: true, color: "#F35C15", width_px: 4, period_ms: 2400 }, feedbackLeaseMs: 1000, feedbackPalette: ["#F35C15", "#1A407F"], feedbackBloom: 24,
      feedbackShadowAlpha: 28, feedbackDesired: "", feedbackQueued: "", feedbackPending: "", feedbackBusy: false, feedbackConfirmed: false, feedbackRoom: false,
      feedbackSequence: 0, feedbackAcceptedAt: 0, feedbackNow: 0, Date: { now: () => now }, Qt: { callLater: fn => callbacks.push(fn) },
      feedbackExpiry: { restart() { expiryRestarts++; } },
      captureFeedback: { running: false, reply: "", expired: false, set command(argv) { commands.push(argv); }, signal(n) { assert.equal(n, 9); killed++; this.running = false; } } });
    ctx.shellRoot = ctx;
    const open = output => ({ open: true, output }), closed = { open: false, output: "" };
    const pump = () => { const due = callbacks; callbacks = []; for (const fn of due) fn(); };
    const complete = reply => { ctx.captureFeedback.running = false; ctx.captureFeedback.reply = reply; ctx.finishNativeFeedback(); pump(); };
    const reply = (mode, id = ctx.feedbackSequence) => "MIOS_DOCK_CAPTURE_FEEDBACK:" + id + ":" + mode;
    const flat = () => ctx.flatFeedbackAllowed(now), active = () => JSON.parse(ctx.feedbackPending).active;
    assert.equal(flat(), false, "the room is unknown at first");
    ctx.queueNativeFeedback(open("A"));
    assert.deepStrictEqual([commands.length, ctx.feedbackBusy, flat()], [1, true, false], "no flat glow before an answer");
    ctx.queueNativeFeedback(open("A")); ctx.queueNativeFeedback(open("B")); ctx.queueNativeFeedback(closed);
    assert.deepStrictEqual([commands.length, JSON.parse(ctx.feedbackQueued).active], [1, false], "the newest close replaces every waiting request");
    complete(reply("flat", 1));
    assert.deepStrictEqual([ctx.feedbackConfirmed, commands.length, active()], [false, 2, false], "an old answer does not confirm a newer close");
    complete(reply("room", 2)); assert.equal(flat(), false);
    ctx.queueNativeFeedback(open("C")); complete(reply("flat"));
    assert.deepStrictEqual([flat(), expiryRestarts], [true, 1], "a fresh 2D answer allows the flat glow and starts its expiry");
    const accepted = now;
    now += 1000; assert.equal(flat(), false, "the answer expires with the lease");
    now = accepted - 1; assert.equal(flat(), false, "a clock set back is not a fresh answer");
    now = accepted + 1; ctx.queueNativeFeedback(open("C")); complete(reply("room"));
    assert.equal(flat(), false, "a 3D room never gets the flat glow");
    ctx.queueNativeFeedback(open("C")); complete(reply("flat")); assert.equal(flat(), true);
    ctx.queueNativeFeedback(open("C")); ctx.timeoutNativeFeedback();
    assert.deepStrictEqual([killed, flat()], [1, false], "a time-out takes the glow back");
    complete(reply("flat")); assert.equal(ctx.feedbackConfirmed, false, "a late answer changes nothing");
    ctx.queueNativeFeedback(open("D")); ctx.captureFeedback.running = false;
    ctx.queueNativeFeedback(closed); ctx.timeoutNativeFeedback(); pump();
    assert.deepStrictEqual([active(), ctx.feedbackBusy], [false, true], "a program that never started frees its slot for the newest close");
    complete(reply("flat")); assert.equal(ctx.feedbackConfirmed, false);
    for (const text of [() => reply("flat", ctx.feedbackSequence - 1), () => "not an answer"]) {
      ctx.queueNativeFeedback(open("E")); complete(text());
      assert.equal(ctx.feedbackConfirmed, false, "only this request's answer counts");
    }
    assert.equal(ctx.feedbackReply(reply("flat") + "\n" + reply("room"), ctx.feedbackSequence), "", "two answers are none");
    assert.equal(ctx.feedbackReply("x".repeat(8193), ctx.feedbackSequence), "", "a huge answer is none");
    const valid = ctx.feedbackSpec(open('HDMI-"quoted\\output'));
    assert.deepStrictEqual([valid.active, valid.lease_ms, plain(valid.palette), valid.bloom_px, valid.shadow_alpha_pct], [true, 1000, ["#F35C15", "#1A407F"], 24, 28]);
    const refused = output => assert.equal(ctx.feedbackSpec(open(output)).active, false, "bad settings switch the glow off");
    ["", "bad\noutput", "bad\0output"].forEach(refused);
    for (const [key, bad] of [["width_px", 0], ["width_px", 33], ["width_px", NaN], ["period_ms", 99], ["period_ms", 20001], ["period_ms", 100.5], ["color", "red"], ["color", "#12345"]]) {
      const was = ctx.feedbackSettings[key];
      ctx.feedbackSettings[key] = bad; refused("C"); ctx.feedbackSettings[key] = was;
    }
    ctx.feedbackLeaseMs = 0; refused("C"); ctx.feedbackLeaseMs = 1000;
    ctx.feedbackSettings.color = "#F35C157F"; assert.equal(ctx.feedbackSpec(open("C")).active, true, "a colour may have an alpha");
    const query = ctx.feedbackLua(JSON.stringify(valid), 7), off = ctx.feedbackLua(JSON.stringify({ active: false }), 8);
    assert.equal(ctx.feedbackReply(query, 7), "", "the echoed request is not an answer");
    console.log(JSON.stringify({ query, off, output: valid.output }));
  },
};
cases[process.argv[3]]();
