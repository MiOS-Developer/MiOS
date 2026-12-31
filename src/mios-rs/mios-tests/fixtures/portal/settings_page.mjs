// AI-hint: What the settings page and the status card do, run on this tree's own TypeScript and mios.toml: `node settings_page.mjs CASE` runs one case. A broken promise throws; what the Rust side checks further is printed as JSON.
// AI-related: src/mios-rs/mios-tests/src/portal/settings_page.rs, usr/lib/mios/ts/portal/settings.ts, usr/lib/mios/ts/portal/setpage.ts, usr/lib/mios/ts/portal/editor.ts, usr/share/mios/portal/status.js
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const root = new URL("../../../../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");
const toml = await import(new URL("usr/lib/mios/ts/portal/toml.ts", root));
const settings = await import(new URL("usr/lib/mios/ts/portal/settings.ts", root));
const shipped = read("usr/share/mios/mios.toml");
const equal = assert.deepEqual;
const num = (raw) => new toml.TomlNum(raw);
const table = (o) => Object.assign(toml.newTable(), o);
const model = (text = shipped) => settings.makeModel(text, toml.parseToml(shipped), null);
const field = (m, id) => settings.fieldOf(m, settings.splitPath(id));
const page = (m, id) => settings.settingsPage(m, "#", id, "", -1);
const change = (m, id, value) => m.edits.set(id, { path: settings.splitPath(id), value });
const message = (run) => { try { return run(); } catch (e) { return e.message; } };
const plain = (s) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&");
const parsed = (text) => JSON.parse(JSON.stringify(toml.parseToml(text).root));

/** {setting: [kind, label]} of those the page shows; a small table is shown on the page of the table above it. */
function shown(ids, text) {
  const m = model(text), found = {};
  for (const id of ids) {
    const path = settings.splitPath(id), mark = 'data-field="' + toml.pathId(path) + '"';
    if (![1, 2].some((up) => path.length > up && page(m, toml.pathId(path.slice(0, -up))).includes(mark))) continue;
    const f = settings.fieldOf(m, path);
    found[id] = [f.kind, f.label];
  }
  return found;
}

/** Saves a new host name through the Portal's store, with a stand-in for its server. */
async function save(server) {
  const calls = [], marks = [], { texts = [], status = 200 } = server;
  let seen = 0;
  globalThis.window = { location: {} };
  globalThis.fetch = async (url, o) => {
    calls.push([url, o.method || "GET", o.body || ""]);
    if (server.down) throw new Error("gone");
    const post = o.method === "POST";
    if (post) marks.push(o.headers["If-Match"]);
    if (server.signedOut) return { ok: false, status: 401, json: async () => ({}) };
    const late = post && seen < texts.length; // somebody else saved first: the next text is theirs
    const text = seen ? texts[seen - 1] : server.text;
    if (late) seen++;
    const answer = late ? 412 : post ? status : 200;
    return { ok: answer < 300, status: answer, headers: new Headers({ etag: '"' + seen + '"' }), text: async () => text, json: async () => server.body || {} };
  };
  const { serverStore } = await import(new URL("usr/lib/mios/ts/portal/setpage.ts", root));
  const problems = await serverStore("#").write([{ path: ["identity", "hostname"], value: "neu" }], server.refuse ? () => [server.refuse] : undefined);
  const last = calls.at(-1);
  return { calls: calls.map((c) => c.slice(0, 2)), problems, marks, href: window.location.href || "", sent: last[1] === "POST" ? JSON.parse(last[2]).toml : "" };
}

/** Saves the host name "laptop" from the page as a file into a person's file. */
async function saveFile(file = "", more = [], fails = false) {
  globalThis.window = {};
  const { fileStore } = await import(new URL("usr/lib/mios/ts/portal/editor.ts", root));
  const seed = read("usr/share/mios/configurator/mios.html").split('id="ms-seed">\n')[1].split("</script>")[0];
  const written = [];
  const s = fileStore(seed, file, async (text, h) => { if (fails) throw new Error("disk full"); written.push(text); return h; });
  const own = (await s.about()).own;
  const problems = await s.write([{ path: ["identity", "hostname"], value: "laptop" }, ...more]);
  return { written, problems, own: own ? [...own.keys()].sort() : null, host: toml.parseToml(await s.read()).root.identity.hostname };
}

const STATUS = {
  object: "mios.portal.status", schema_version: "1", ts: 1, refresh_s: 15, stale_after_s: 120, node: "blade-a",
  nodes: [{ name: "blade-a", local: true, state: "ok", mios_version: "0.3.0", image_ref: null, git_head: "0".repeat(40), git_branch: "main", git_dirty: 0, bootc_state: "not-bootc", spec_age_s: 3 }],
  agents: { state: "ok", age_s: 1, total: 1, online: 1, pending: 0, sources: [], rows: [{ agent_id: "a", kind: "x", label: "<img src=x onerror=1>", online: true, pending: 0, source: "local", subagent: false }] },
  goal: { objective: "goal", stopping_condition: "stop", status: "IN_PROGRESS", criteria: [{ id: "C-01", description: "d", passed: null }] },
  goals: [{ path: ".devloop/GOALS.md", title: "T", conditions: [{ id: "SC-1", condition: "c" }] }],
  tasks: { state: "ok", total: 1, by_status: { pending: 1 }, overrides: 0, invalid_lines: 0, in_progress: [], ready: [] },
  services: [{ name: "agent-pipe", unit: "mios-agent-pipe.service", active: "active" }],
  sources: [{ name: "agents", state: "ok", detail: "snapshot fresh", age_s: 1 }],
};
const REFRESH = toml.parseToml(shipped).root.portal.status.refresh_s.raw;
const SOURCE = read("usr/share/mios/portal/status.js");
const SERVED = SOURCE.replace("var RETRY_MAX_S=0;", "var RETRY_MAX_S=" + REFRESH + ";");

/** The Portal's own mount of the status card in a small document, with one answer of the server. */
async function status({ script = SERVED, body = STATUS, code = 200, down = false, broken = false, mount = "mountStatus()" }) {
  const seen = { fetch: [], timers: [], html: [] };
  const node = (tag) => {
    const n = { tag, children: [], className: "", style: {}, own: "", appendChild(c) { this.children.push(c); return c; } };
    Object.defineProperty(n, "textContent", { get() { return this.own + this.children.map((c) => c.textContent).join(""); }, set(v) { this.own = String(v); this.children = []; } });
    Object.defineProperty(n, "innerHTML", { set(v) { seen.html.push(String(v)); } });
    return n;
  };
  const section = Object.assign(node("section"), { hidden: true }), grid = node("div"), note = node("span");
  const ids = { '[data-keep="status"]': section, "[data-status-grid]": grid, "[data-status-note]": note };
  const page = { q: (s) => ids[s] || null, grid, Date, Math, String, JSON, document: { hidden: false, createElement: node, addEventListener() {} },
    setTimeout: (_run, ms) => seen.timers.push(ms), clearTimeout() {},
    fetch: async (url, options) => {
      seen.fetch.push([url, { ...options }]);
      if (down) throw new Error("gone");
      return { ok: code === 200, status: code, json: async () => { if (broken) throw new SyntaxError("no JSON"); return body; } };
    } };
  page.window = page;
  vm.createContext(page);
  vm.runInContext(read("usr/share/mios/portal/home.js").match(/^function mountStatus\(\) *\{[\s\S]*?^}/m)[0], page);
  if (script) vm.runInContext(script, page);
  vm.runInContext(mount, page);
  for (let i = 0; i < 6; i++) await new Promise((r) => setImmediate(r));
  return { ...seen, shown: !section.hidden, text: grid.textContent, note: note.textContent, opacity: grid.style.opacity || "", card: grid.children[0]?.className };
}

const cases = {
  description() {
    const data = toml.parseToml(shipped).root, s = data.settings_page, has = (id) => toml.valueAt(data, settings.splitPath(id)) !== undefined;
    const none = (what, wrong) => equal(wrong, [], what), once = (list) => equal([...new Set(list)], list, "named twice");
    const tables = s.groups.flatMap((g) => g.tables), ids = s.groups.map((g) => g.id), typed = s.fields.filter((f) => f.type).map((f) => f.key);
    none("a group names a table that does not exist", tables.filter((t) => !toml.isTable(data[t])));
    none("a group and a table share their address", ids.filter((i) => i in data));
    none("a card in no group", s.cards.filter((c) => !ids.includes(c.group)));
    none("entries nobody can add", typed.filter((k) => k.includes("*") && !s.fields.some((f) => f.key === k.split(".*")[0] && "add" in f)));
    none("a setting with a value needs no type", typed.filter(has));
    // [users] is there only on a machine that declares its people.
    const named = [...s.fields.map((f) => f.key).filter((k) => !k.includes("*")), ...s.cards.flatMap((c) => c.keys), ...s.essentials, ...s.fixed.filter((k) => k !== "users"), ...s.rules.flatMap((r) => [r.key, r.than])];
    none("no such setting", named.filter((k) => !typed.includes(k) && !has(k)));
    none("no such color", s.palettes.flatMap((p) => Object.keys(p.colors)).filter((k) => !(k in data.colors)));
    none("no such table", s.not_in_file.filter((t) => !(t in data)));
    once(tables);
    once(s.fields.map((f) => f.key));
    none("a list is written one per line", s.fields.filter((f) => /\b(CSV|comma|JSON)\b/.test((f.label || "") + (f.text || ""))));
  },
  allowed() {
    const m = model(), { root } = m.doc, at = (id) => toml.valueAt(root, settings.splitPath(id)), bad = [];
    for (const w of root.settings_page.fields) {
      const v = at(w.key);
      if (v === undefined) continue;
      const listed = !w.options?.length || w.other || v === "" || w.options.includes(v);
      if (!listed || (w.from && !(v in at(w.from))) || settings.checkValue(field(m, w.key), v)) bad.push(w.key);
    }
    equal(bad, []);
    const low = m.words.fields.get("mons.animation_frame_ms").min;
    assert(settings.checkValue(field(m, "mons.animation_frame_ms"), num(String(low - 1))), "a value below the smallest is not noticed");
  },
  file_page() {
    const html = read("usr/share/mios/configurator/mios.html"), data = toml.parseToml(shipped).root;
    equal(html.toLowerCase().split("</head>").length, 2, "the staged settings go before the only </head>");
    assert.match(html.split("\n")[1], /GENERATED/);
    assert.doesNotMatch(html, /(?:src|href)="https?:\/\//, "the file needs the network");
    const seed = toml.parseToml(html.split('id="ms-seed">\n')[1].split("</script>")[0]).root;
    equal(data.security.secret_keys.paths.filter((p) => String(toml.valueAt(seed, settings.splitPath(p)) ?? "")), [], "a secret is in the file");
    equal(Object.keys(data).filter((k) => !(k in seed)).sort(), [...data.settings_page.not_in_file].sort(), "a person without a Portal misses settings");
  },
  every_value() {
    const m = model(), seen = new Set([""]), queue = [""], fields = new Set(), missing = [];
    while (queue.length) {
      const html = page(m, queue.shift());
      for (const x of html.matchAll(/data-field="([^"]+)"/g)) fields.add(plain(x[1]));
      for (const x of html.matchAll(/href="#\/([^"]+)"/g)) {
        const to = decodeURIComponent(x[1]);
        if (!seen.has(to)) { seen.add(to); queue.push(to); }
      }
    }
    const walk = (t, path) => {
      for (const k of Object.keys(t)) {
        const at = path.concat(k), id = toml.pathId(at);
        if (m.words.fixed.includes(id)) continue;
        if (toml.isTable(t[k])) walk(t[k], at);
        else if (!fields.has(id)) missing.push(id);
      }
    };
    walk(m.doc.root, []);
    equal(missing, []);
    assert(fields.size > 10000, "only " + fields.size + " settings are shown");
    equal(shown(["settings_page.essentials", "portal.status.snapshot_dir"]), {}, "the page offers what only the machine's own files may set");
  },
  new_setting() {
    const text = shipped.replace("\n[desktop.topbar]\n", "\n[desktop.topbar]\n# Planted.\nplanted_ms = 5\n") + "\n[planted_table]\nonly = true\n";
    const ids = ["desktop.topbar.planted_ms", "planted_table.only"];
    equal(shown(ids, text), { [ids[0]]: ["whole", "Planted (ms)"], [ids[1]]: ["switch", "Only"] });
    equal(shown(ids), {}, "the page shows a setting that does not exist");
  },
  windows() {
    const unattended = ["computer_name", "accounts", "c_partition_gb", "bootstrap_url", "layout.strip_defaults", "layout.strip_folders", "layout.linux_tree", "layout.lowercase_userfolders", "layout.strip_thispc"];
    const branding = ["windows.enable", "wallpaper", "wallpaper_style", "ui_font", "font_substitute", "cursor", "cursor_dir", "cursor_scheme"];
    const want = [...unattended.map((k) => "autounattend." + k), ...branding.map((k) => "branding." + k)];
    equal(Object.keys(shown(want)), want);
  },
  rules() {
    const m = model();
    for (const r of m.words.rules) change(m, r.key, toml.valueAt(m.doc.root, settings.splitPath(r.key)));
    equal(settings.checkRules(m), [], "the shipped settings do not fit together");
    m.edits.clear();
    change(m, "portal.status.cache_s", num("900"));
    change(m, "mons.camera.motion_frame_ms", num("100000"));
    equal(settings.checkRules(m).length, 2);
  },
  card_address() {
    // Any other number of addresses stops the program that finds the cards.
    const wrong = (parts) => {
      const m = model();
      for (const k of Object.keys(parts)) change(m, "gpu.resources.render." + k, parts[k]);
      return settings.checkRules(m);
    };
    const none = wrong({ pci: "" });
    equal([none.length, wrong({ pci: "a", pci_file: "/b" }).length], [1, 1]);
    assert.match(none[0], /Address, File that holds the address/);
    equal([wrong({ pci: "a" }), wrong({ pci: "", pci_file: "/b" })], [[], []]);
    assert.doesNotMatch("Render_1", new RegExp("^(?:" + model().words.fields.get("gpu.resources").names + ")$"));
  },
  reads_back() {
    const m = model(), bad = [];
    let n = 0;
    const walk = (t, path) => {
      for (const k of Object.keys(t)) {
        const at = path.concat(k), v = t[k], f = settings.fieldOf(m, at);
        if (toml.isTable(v) && Object.keys(v).length) { walk(v, at); continue; }
        if (["switch", "rows", "apps", "secret", "choice"].includes(f.kind)) continue;
        const html = settings.renderField(m, at), area = /<textarea[^>]*>([\s\S]*?)<\/textarea>/.exec(html);
        const held = plain(area ? area[1].replace(/^\n/, "") : / value="([^"]*)"/.exec(html)[1]); // the browser drops a newline after <textarea>
        n++;
        if (!toml.sameValue(message(() => settings.readControl(f, held, v)), v)) bad.push(toml.pathId(at));
      }
    };
    walk(m.doc.root, []);
    equal(bad, []);
    assert(n > 10000, "only " + n + " controls");
  },
  entry_parts() {
    const m = model(), f = field(m, "keybindings.global.bindings"), row = (id) => f.value.findIndex((r) => r.id === id);
    const part = (id, k, raw) => settings.withPart(m, f, row(id), k, raw)[row(id)][k];
    equal(part("close-window", "contexts", "terminal, console"), ["terminal", "console"]);
    equal(part("app-drawer", "bypass", ""), undefined);
    equal([part("app-drawer", "tier", "2").raw, part("app-drawer", "chord", "SUPER+P")], ["2", "SUPER+P"]);
    const s = field(m, "keybindings.global.controller.sessions"), one = { ...s, value: [settings.emptyEntry(s)] };
    equal([s.kind, settings.withPart(m, one, 0, "controllers", "/dev/a, /dev/b")[0].controllers], ["rows", ["/dev/a", "/dev/b"]]);
    assert(!("ssh_host" in settings.withPart(m, one, 0, "ssh_host", "")[0]));
  },
  device_columns() {
    // Each shortcut names one chord per device beside its keys.
    const m = model(), f = field(m, "keybindings.global.bindings"), row = (id) => f.value.findIndex((r) => r.id === id);
    const html = settings.renderField(m, f.path), cols = ["mouse", "touch", "touchpad", "controller", "console", "remote"], text = JSON.stringify;
    const shows = (i, k) => { const x = new RegExp('data-row="' + i + '" data-part="' + k + '" value="([^"]*)"').exec(html); return x ? plain(x[1]) : null; };
    const part = (id, k, raw) => { try { return settings.withPart(m, f, row(id), k, raw)[row(id)][k]; } catch { return "refused"; } };
    assert(f.value.length > 10);
    f.value.forEach((r, i) => cols.forEach((k) => {
      assert(shows(i, k) !== null, r.id + " does not show its " + k);
      assert(toml.sameValue(settings.withPart(m, f, i, k, shows(i, k))[i][k], r[k]), r.id + " does not give back the " + k + " it shows");
    }));
    const none = { tmux: "none", native: "none", plain: "none" }, fresh = settings.emptyEntry(f);
    equal(JSON.parse(text(cols.map((k) => fresh[k]))), ["none", "none", "none", "none", none, { rdp_touch: "touch", portal_web: "none", android: "none", windows: "none" }]);
    const own = (chord) => '{ chord = "' + chord + '", passthrough = ["vm-passthrough"] }';
    equal(cols.map((k) => shows(row("app-drawer"), k)), [own("SUPER+mouse:274"), own("touch:edge:bottom:up"), own("touchpad:swipe:4:up"), "guide:tap",
      '{ tmux = "M-Space", native = "tmux:menu", plain = "none" }', '{ rdp_touch = "touch", portal_web = "none", android = "none", windows = "none" }']);
    for (const [id, k, raw, want] of [["app-drawer", "also", "SUPER+r, SUPER+t", ["SUPER+r", "SUPER+t"]], ["app-drawer", "mouse", "SUPER+mouse:275", "SUPER+mouse:275"], ["app-drawer", "touchpad", " none ", "none"],
      ["hypr3d-toggle", "controller", "guide:double", ["guide:double"]], ["terminal", "console", '{ tmux = "none", native = "tmux:desktop new", plain = "key:ESC" }', { ...none, native: "tmux:desktop new", plain: "key:ESC" }],
      ["terminal", "console", '"none"', "none"], ["terminal", "mouse", own("SUPER+mouse:275"), { chord: "SUPER+mouse:275", passthrough: ["vm-passthrough"] }], ["terminal", "mouse", "{ chord = ", "refused"],
      ["terminal", "label", "{not a table", "{not a table"], ["terminal", "console", "tmux:menu", "refused"], ["terminal", "remote", "rdp_touch = touch", "refused"]])
      equal(JSON.parse(text(part(id, k, raw))), want, id + "." + k + " = " + raw);
  },
  screen() {
    const m = model(), id = "desktop.hyprland.monitors.DP-9.";
    for (const [k, v] of Object.entries(m.words.fields.get("desktop.hyprland.monitors").entry)) change(m, id + k, v);
    const html = page(m, "desktop.hyprland.monitors"), kinds = {};
    for (const k of ["mode", "position", "scale", "transform", "primary", "disabled"]) kinds[k] = html.includes('data-field="' + id + k + '"') && field(m, id + k).kind;
    equal(kinds, { mode: "text", position: "text", scale: "number", transform: "whole", primary: "switch", disabled: "switch" });
    equal([settings.readControl(field(m, id + "transform"), "1").raw, settings.readControl(field(m, id + "mode"), "", "preferred")], ["1", undefined]);
  },
  /** Numbers and dates as {raw}. */
  as_read: () => toml.parseToml(shipped).root,
  edited: () => toml.editToml(shipped, [
    { path: ["identity", "hostname"], value: 'neu "x" \\ ä' }, { path: ["desktop", "scaling", "max_scale"], value: num("2.0") }, { path: ["locale", "timezone"], value: undefined },
    { path: ["desktop", "hyprland", "monitors", "DP-9", "scale"], value: num("1.0") }, { path: ["keybindings", "global", "bindings"], value: [table({ id: "a", tier: num("1") })] },
    { path: ["security", "licensing", "replacements", "bootloader", "upstream"], value: "x" }, { path: ["brand_new", "list"], value: ["a", "b"] },
  ]),
  password() {
    const m = model(shipped.replace(/^default_password = .*$/m, 'default_password = "<redacted>"').replace(/^auth_pass .*$/m, 'auth_pass = "fixture-secret"'));
    for (const id of ["identity.default_password", "ttyd.auth_pass", "auth.password", "portal.password"]) {
      const f = field(m, id), was = toml.valueAt(m.doc.root, f.path);
      equal([id, f.kind, settings.readControl(f, "", was)], [id, "secret", was], "a password left alone changes");
    }
    assert.throws(() => settings.readControl(field(m, "identity.default_password"), " <redacted> ", "<redacted>"), /Type the new password/);
    const html = page(m, "identity") + page(m, "ttyd");
    for (const secret of ["<redacted>", "&lt;redacted&gt;", "fixture-secret"]) assert(!html.includes('value="' + secret + '"'), secret + " is on the page");
  },
  async portal_save() {
    const text = '[identity]\nhostname = "alt"\ndefault_password = "<redacted>"\n\n[x]\nscale = 1.0\n';
    const got = await save({ text });
    equal([got.calls, got.sent, got.problems], [[["/portal/config", "GET"], ["/portal/config", "POST"]], text.replace("alt", "neu"), []]);
    const theirs = '[identity]\nhostname = "alt"\nfullname = "theirs"\n';
    const second = await save({ text: '[identity]\nhostname = "alt"\n', texts: [theirs] });
    equal([second.marks, second.problems, second.sent], [['"0"', '"1"'], [], theirs.replace("alt", "neu")], "saved on top of the save that came first");
  },
  async portal_refusal() {
    const text = '[identity]\nhostname = "alt"\n';
    const same = await save({ text, refuse: "changed" });
    equal([same.problems, same.marks], [["changed"], []]);
    const out = await save({ text: "", signedOut: true });
    assert.match(out.problems[0], /signed out/);
    equal([out.marks, out.href], [[], ""], "the page is left and the changes with it");
    for (const [answer, why] of [[{ status: 422, body: { error: "validation failed", errors: ["[ports].x is out of the valid 1-65535 range."] } }, /65535/], [{ status: 409, body: { error: "Reload" } }, /Reload/],
      [{ status: 500 }, /500/], [{ down: true }, /did not answer/]]) assert.match((await save({ text, ...answer })).problems.join(" "), why);
  },
  checked() {
    const m = model(), repeat = "keybindings.global.controller.nav.apps.mon.repeat.LS_UP";
    for (const [id, raw, want] of [
      ["mons.animation_frame_ms", "39", "The smallest value is 40."], ["mons.animation_frame_ms", "40", "40"], ["mons.animation_frame_ms", "4.5", /whole number/], ["mons.animation_frame_ms", "x", /whole number/],
      ["desktop.scaling.max_scale", "2", "2.0"], ["desktop.scaling.max_scale", "007", "7.0"], ["finetune.learning_rate", "3e-4", "3e-4"],
      [repeat, "60\n100", "[60, 100]"], [repeat, "49\n100", /2 numbers/], [repeat, "60", /2 numbers/],
      ["desktop.flatpaks", "https://flathub.org/apps/details/org.example.App", '["org.example.App"]'], ["desktop.flatpaks", "org.example.One, org.example.Two", '["org.example.One", "org.example.Two"]'],
      ["desktop.flatpaks", "not a program", /no name of a program/], ["desktop.hyprland.monitor.scale", "1.5", "1.5"], ["desktop.hyprland.monitor.scale", "2", "2"],
      ["nodes.hardware_allowlist.i2c_addresses", "0x48\n0x7F", "[0x48, 0x7F]"], ["nodes.hardware_allowlist.i2c_addresses", "0xZZ", /is not a number/],
    ]) {
      const f = field(m, id);
      const got = message(() => { const v = settings.readControl(f, raw, toml.valueAt(m.doc.root, f.path)); return settings.checkValue(f, v) || toml.emitValue(v); });
      assert(want instanceof RegExp ? want.test(got) : want === got, id + " = " + JSON.stringify(raw) + " gives " + got);
    }
    change(m, "ai.heavy_engine", "retired-engine");
    assert(field(m, "ai.heavy_engine").options.includes("retired-engine"), "a value that is no longer offered is lost without a word");
  },
  async file_save() {
    const fresh = await saveFile();
    equal([parsed(fresh.written[0]), fresh.problems, fresh.host], [{ identity: { hostname: "laptop" } }, [], "laptop"], "a new file holds only the change");
    const mine = '# mine\n[identity]\nhostname = "alt" # why\nfullname = "Kim"\n\n[custom.x]\ny = 1.0\n';
    const kept = await saveFile(mine);
    equal([kept.written, kept.own], [[mine.replace('"alt"', '"laptop"')], ["custom.x.y", "identity.fullname", "identity.hostname"]]);
    const back = await saveFile(mine, [{ path: ["identity", "fullname"], value: toml.parseToml(shipped).root.identity.fullname }]);
    equal(parsed(back.written[0]).identity, { hostname: "laptop" }, "the shipped value again leaves the person's file");
    const failed = await saveFile("", [], true);
    assert.match(failed.problems[0], /disk full/);
    assert.notEqual(failed.host, "laptop");
  },
  staged_save: async () => (await saveFile(shipped)).written[0],
  async status_card() {
    equal(SOURCE.split("var RETRY_MAX_S=0;").length, 2, "the served retry cap has one placeholder");
    const fresh = { ...STATUS, ts: Math.floor(Date.now() / 1000) };
    const got = await status({ body: fresh });
    equal(got.fetch, [["/portal/status", { credentials: "same-origin", cache: "no-store" }]]);
    equal([got.shown, got.card, got.html, got.timers], [true, "mh-card", [], [15000]]);
    assert(got.text.includes("<img src=x onerror=1>"), "a hostile label is written as text");
    assert(got.text.includes("C-01not evaluated"), "a criterion nobody evaluated is not a failure");
    assert.doesNotMatch(got.note, /stale since/);
    const old = await status({});
    assert.match(old.note, /stale since/);
    equal(old.opacity, "0.5");
    const alone = await status({ body: { ...fresh, refresh_s: 7, nodes: [{ name: "<b>x</b>", state: "ok" }] }, mount: "MiosStatus.mount({ grid, ver: null })" });
    equal([alone.html, alone.timers, alone.card], [[], [7000], "card up"]);
    assert(alone.text.startsWith("<b>x</b>"));
  },
  status_script() {
    // Ways to write into the page or to the outside that the card must not use.
    const wrong = (js) => /outerHTML|insertAdjacentHTML|document\.write|https?:\/\/|innerHTML\s*=\s*(?!(""|'')\s*[;,}])/.test(js);
    assert(!wrong(SOURCE));
    for (const [part, planted] of [["ui.ver.textContent=", "ui.ver.innerHTML="], ['"/portal/status"', '"http://x/portal/status"']]) {
      assert(SOURCE.includes(part) && wrong(SOURCE.replace(part, planted)), planted + " is not noticed");
    }
    const built = spawnSync(process.execPath, ["--no-warnings", "usr/lib/mios/ts/portal/bundle.ts", "--root", ".", "--check"], { cwd: root, encoding: "utf8" });
    assert.match(built.stdout + built.stderr, /status\.js matches its sources/);
  },
  async status_refused() {
    for (const wrong of [{ code: 404 }, { code: 401 }, { down: true }, { broken: true }, { body: { object: "something.else" } }]) {
      const got = await status(wrong);
      equal([got.shown, got.timers, got.fetch.length], [false, [1000], 1], JSON.stringify(wrong));
    }
    const none = await status({ script: "" });
    equal([none.shown, none.timers, none.fetch.length], [false, [], 0]);
    equal((await status({ down: true, script: SOURCE })).timers, [], "the retry comes from the cap that is served");
  },
};
const result = await cases[process.argv[2]]();
if (result !== undefined) process.stdout.write(JSON.stringify(result));
