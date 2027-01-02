#!/usr/bin/env python3
# AI-hint: The Settings page (Portal, and usr/share/mios/configurator/mios.html as a file): every value of mios.toml is on it, [settings_page] only names things that exist, a save changes what was changed and nothing else, a hidden password is never replaced by its placeholder, and the file edits a person's own mios.toml. Runs the page's own TypeScript in node.
# AI-related: /usr/lib/mios/ts/portal/settings.ts, /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/ts/portal/editor.ts, /usr/lib/mios/ts/portal/toml.ts, /tests/settings_page.py, /usr/share/mios/mios.toml [settings_page]
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import settings_page  # noqa: E402
from settings_page import ROOT, fields, run_node  # noqa: E402

TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
HTML = os.path.join(ROOT, "usr/share/mios/configurator/mios.html")


def ssot():
    with open(TOML, "rb") as fh:
        return tomllib.load(fh)


def at(data, dotted):
    for quoted, plain in re.findall(r'"((?:[^"\\]|\\.)*)"|([^."]+)', dotted):
        key = quoted or plain
        if not isinstance(data, dict) or key not in data:
            return None
        data = data[key]
    return data


def different(a, b, path=()):
    """The paths at which two settings files differ; 1 and 1.0 do."""
    if isinstance(a, dict) and isinstance(b, dict):
        return [p for k in a.keys() | b.keys() for p in different(a.get(k), b.get(k), path + (k,))]
    return [] if type(a) is type(b) and a == b else [".".join(path)]


class EverySettingIsOnThePage(unittest.TestCase):
    WALK = r"""
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
const seen = new Set([""]), queue = [""], shown = new Set();
while (queue.length) {
  const html = settings.settingsPage(m, "#", queue.shift(), "", -1);
  for (const x of html.matchAll(/data-field="([^"]+)"/g)) shown.add(x[1].replace(/&quot;/g, '"'));
  for (const x of html.matchAll(/href="#\/([^"]+)"/g)) { const to = decodeURIComponent(x[1]); if (!seen.has(to)) { seen.add(to); queue.push(to); } }
}
const missing = [];
const walk = (t, path) => { for (const k of Object.keys(t)) { const at = path.concat(k); if (m.words.fixed.some((f) => toml.pathId(at) === f)) continue;
  if (toml.isTable(t[k])) walk(t[k], at); else if (!shown.has(toml.pathId(at))) missing.push(toml.pathId(at)); } };
walk(m.doc.root, []);
out({ missing: missing.slice(0, 20), shown: shown.size, pages: seen.size });
"""

    def test_a_person_can_click_to_every_value_of_the_settings_file(self):
        got = run_node(self.WALK)
        self.assertEqual(got["missing"], [])
        self.assertFalse(fields("settings_page.essentials", "portal.status.snapshot_dir"), "the page offers what only the machine's own files may set")
        self.assertGreater(got["shown"], 10000)

    def test_a_new_setting_appears_without_touching_the_page(self):
        with open(TOML, encoding="utf-8") as fh:
            text = fh.read()
        with tempfile.NamedTemporaryFile("w", suffix=".toml", encoding="utf-8") as tmp:
            tmp.write(text.replace("\n[desktop.topbar]\n", "\n[desktop.topbar]\n# Planted.\nplanted_ms = 5\n", 1) + "\n[planted_table]\nonly = true\n")
            tmp.flush()
            got = fields("desktop.topbar.planted_ms", "planted_table.only", toml=tmp.name)
        self.assertEqual({k: (v["kind"], v["label"]) for k, v in got.items()},
                         {"desktop.topbar.planted_ms": ("whole", "Planted (ms)"), "planted_table.only": ("switch", "Only")})
        self.assertEqual(fields("desktop.topbar.planted_ms"), {}, "the page shows a setting that does not exist")


class TheDescriptionIsChecked(unittest.TestCase):
    def test_it_only_names_things_that_exist(self):
        data = ssot()
        s = data["settings_page"]
        tables = [t for g in s["groups"] for t in g["tables"]]
        self.assertEqual([t for t in tables if not isinstance(data.get(t), dict)], [], "a group names a table that does not exist")
        self.assertEqual(sorted(set(tables)), sorted(tables), "a table is in two groups")
        ids = [g["id"] for g in s["groups"]]
        self.assertEqual([i for i in ids if i in data], [], "a group and a table share their address")
        self.assertEqual([c["group"] for c in s["cards"] if c["group"] not in ids], [])
        typed = {f["key"] for f in s["fields"] if "type" in f}
        self.assertEqual([k for k in typed if "*" in k and not any(f["key"] == k.split(".*")[0] and "add" in f for f in s["fields"])], [], "entries nobody can add")
        known = [f["key"] for f in s["fields"]] + [k for c in s["cards"] for k in c["keys"]] + s["essentials"] + s["fixed"] + [r[k] for r in s["rules"] for k in ("key", "than")]
        self.assertEqual([k for k in known if k not in typed and at(data, k) is None], [], "no such setting")
        self.assertEqual([k for k in typed if at(data, k) is not None], [], "a setting with a value needs no type")
        self.assertEqual(len({f["key"] for f in s["fields"]}), len(s["fields"]), "a setting is described twice")
        for p in s["palettes"]:
            self.assertEqual([k for k in p["colors"] if k not in data["colors"]], [], p["label"])
        self.assertEqual([t for t in s["not_in_file"] if t not in data], [])

    def test_the_shipped_values_are_allowed(self):
        data = ssot()
        for f in data["settings_page"]["fields"]:
            v = at(data, f["key"])
            with self.subTest(f["key"]):
                if isinstance(v, (int, float)):
                    self.assertTrue(f.get("min", v) <= v <= f.get("max", v))
                if f.get("options") and v and not f.get("other"):
                    self.assertIn(v, f["options"])
                if f.get("from"):
                    self.assertIn(v, at(data, f["from"]))
                for n, (low, high) in zip(v, f["each"]) if "each" in f else ():
                    self.assertTrue(low <= n <= high)

    def test_no_description_asks_for_commas(self):
        """A list is written one per line; the old page's hints said otherwise."""
        self.assertEqual([f["key"] for f in ssot()["settings_page"]["fields"] if re.search(r"\b(CSV|comma|JSON)\b", f.get("label", "") + f.get("text", ""))], [])

    def test_what_the_windows_installation_reads_is_on_the_page(self):
        """mios-bootstrap reads these (New-MiOSAutounattend.ps1, MiOS-Provision.lib.ps1); the old page offered them."""
        want = ["autounattend." + k for k in ("computer_name", "accounts", "c_partition_gb", "bootstrap_url", "layout.strip_defaults", "layout.strip_folders", "layout.linux_tree",
                                              "layout.lowercase_userfolders", "layout.strip_thispc")]
        want += ["branding." + k for k in ("windows.enable", "wallpaper", "wallpaper_style", "ui_font", "font_substitute", "cursor", "cursor_dir", "cursor_scheme")]
        self.assertEqual([k for k in want if k not in fields(*want)], [])

    def test_settings_have_to_fit_together(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, null, null);
const set = (id, v) => m.edits.set(id, { path: settings.splitPath(id), value: v });
for (const r of m.words.rules) set(toml.pathId(settings.splitPath(r.key)), toml.valueAt(m.doc.root, settings.splitPath(r.key)));
const fine = settings.checkRules(m);
m.edits.clear(); set("portal.status.cache_s", new toml.TomlNum("900")); set("mons.camera.motion_frame_ms", new toml.TomlNum("100000"));
out({ fine, wrong: settings.checkRules(m) });
""")
        self.assertEqual(got["fine"], [], "the shipped settings do not fit together")
        self.assertEqual(len(got["wrong"]), 2, got["wrong"])


    def test_a_graphics_card_has_exactly_one_address(self):
        """Any other number of them stops the program that finds the cards (gpu_topology.rs)."""
        got = run_node(r"""
const tryIt = (parts) => { const m = settings.makeModel(shipped, null, null); for (const k of Object.keys(parts)) m.edits.set("gpu.resources.render." + k, { path: ["gpu", "resources", "render", k], value: parts[k] }); return settings.checkRules(m); };
const m = settings.makeModel(shipped, null, null), w = m.words.fields.get("gpu.resources");
out({ none: tryIt({ pci: "" }), both: tryIt({ pci: "a", pci_file: "/b" }), one: tryIt({ pci: "a" }), file: tryIt({ pci: "", pci_file: "/b" }), name: new RegExp("^(?:" + w.names + ")$").test("Render_1") });
""")
        self.assertEqual((len(got["none"]), len(got["both"]), got["one"], got["file"], got["name"]), (1, 1, [], [], False))
        self.assertIn("Address, File that holds the address", got["none"][0])


class WhatIsSaved(unittest.TestCase):
    def test_a_field_gives_back_the_value_it_shows(self):
        """Changing one line of a list, or a letter, changes nothing else: what a control holds is read back as the value it stands for."""
        got = run_node(r"""
const m = settings.makeModel(shipped, toml.parseToml(shipped), null), bad = []; let n = 0;
const plain = (s) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&");
const walk = (t, path) => { for (const k of Object.keys(t)) {
  const at = path.concat(k), v = t[k], f = settings.fieldOf(m, at);
  if (toml.isTable(v) && Object.keys(v).length) { walk(v, at); continue; }
  if (["switch", "rows", "apps", "secret", "choice"].includes(f.kind)) continue;
  const html = settings.renderField(m, at), area = /<textarea[^>]*>([\s\S]*?)<\/textarea>/.exec(html); n++;
  const held = plain(area ? area[1].replace(/^\n/, "") : / value="([^"]*)"/.exec(html)[1]); // the browser drops a newline after <textarea>
  let back; try { back = settings.readControl(f, held, v); } catch (e) { back = e.message; }
  if (!toml.sameValue(back, v)) bad.push(toml.pathId(at));
} };
walk(m.doc.root, []);
out({ bad, n });
""")
        self.assertEqual(got["bad"], [])
        self.assertGreater(got["n"], 10000)

    def test_an_entry_keeps_the_type_of_its_parts(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, null, null), f = settings.fieldOf(m, ["keybindings", "global", "bindings"]), rows = f.value, row = (id) => rows.findIndex((r) => r.id === id);
const part = (id, k, raw) => settings.withPart(m, f, row(id), k, raw)[row(id)][k];
const s = settings.fieldOf(m, ["keybindings", "global", "controller", "sessions"]), one = { ...s, value: [settings.emptyEntry(s)] };
out({ list: part("close-window", "contexts", "terminal, console"), gone: part("app-drawer", "bypass", "") === undefined, tier: part("app-drawer", "tier", "2").raw, text: part("app-drawer", "chord", "SUPER+P"),
  kind: s.kind, controllers: settings.withPart(m, one, 0, "controllers", "/dev/a, /dev/b")[0].controllers, host: "ssh_host" in settings.withPart(m, one, 0, "ssh_host", "")[0] });
""")
        self.assertEqual(got, {"list": ["terminal", "console"], "gone": True, "tier": "2", "text": "SUPER+P", "kind": "rows", "controllers": ["/dev/a", "/dev/b"], "host": False})

    def test_a_shortcut_shows_every_device_and_keeps_what_each_holds(self):
        """A row of [[keybindings.global.bindings]] holds a column per device beside its chord (mouse, touch,
        touchpad, controller, console, remote): each is a part of the entry, a new entry starts with all of them
        unbound, and a part gives back the text, list or table it shows."""
        got = run_node(r"""
const m = settings.makeModel(shipped, null, null), where = ["keybindings", "global", "bindings"], f = settings.fieldOf(m, where), rows = f.value, row = (id) => rows.findIndex((r) => r.id === id);
const plain = (s) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&");
const html = settings.renderField(m, where), cols = ["mouse", "touch", "touchpad", "controller", "console", "remote"];
const shown = (i, p) => { const x = new RegExp('data-row="' + i + '" data-part="' + p + '" value="([^"]*)"').exec(html); return x ? plain(x[1]) : null; };
const part = (id, k, raw) => { try { return settings.withPart(m, f, row(id), k, raw)[row(id)][k]; } catch (e) { return "refused"; } };
const missing = [], changed = [];
rows.forEach((r, i) => { for (const c of cols) { const text = shown(i, c);
  if (text === null) missing.push(r.id + "." + c); else if (!toml.sameValue(settings.withPart(m, f, i, c, text)[i][c], r[c])) changed.push(r.id + "." + c); } });
const fresh = settings.emptyEntry(f);
out({ rows: rows.length, missing, changed, fresh: Object.fromEntries(cols.map((c) => [c, fresh[c]])), drawer: Object.fromEntries(cols.map((c) => [c, shown(row("app-drawer"), c)])),
  also: part("app-drawer", "also", "SUPER+r, SUPER+t"), mouse: part("app-drawer", "mouse", "SUPER+mouse:275"), unbound: part("app-drawer", "touchpad", " none "), tabled: part("terminal", "mouse", '{ chord = "SUPER+mouse:275", passthrough = ["vm-passthrough"] }'),
  broken: part("terminal", "mouse", "{ chord = "), label: part("terminal", "label", "{not a table"), controller: part("hypr3d-toggle", "controller", "guide:double"),
  console: part("terminal", "console", '{ tmux = "none", native = "tmux:desktop new", plain = "key:ESC" }'), short: part("terminal", "console", '"none"'),
  bare: part("terminal", "console", "tmux:menu"), remote: part("terminal", "remote", "rdp_touch = touch") });
""")
        self.assertGreater(got["rows"], 10)
        self.assertEqual(got["missing"], [], "a shipped shortcut does not show one of its devices")
        self.assertEqual(got["changed"], [], "a device column is not read back as the value it shows")
        none = {"tmux": "none", "native": "none", "plain": "none"}
        self.assertEqual(got["fresh"], {"mouse": "none", "touch": "none", "touchpad": "none", "controller": "none", "console": none,
                                        "remote": {"rdp_touch": "touch", "portal_web": "none", "android": "none", "windows": "none"}})
        device = '{ chord = "%s", passthrough = ["vm-passthrough"] }'   # a device chord states its own passthrough
        self.assertEqual(got["drawer"], {"mouse": device % "SUPER+mouse:274", "touch": device % "touch:edge:bottom:up",
                                         "touchpad": device % "touchpad:swipe:4:up", "controller": "guide:tap",
                                         "console": '{ tmux = "M-Space", native = "tmux:menu", plain = "none" }',
                                         "remote": '{ rdp_touch = "touch", portal_web = "none", android = "none", windows = "none" }'})
        self.assertEqual({k: got[k] for k in ("also", "mouse", "unbound", "controller", "console", "short")},
                         {"also": ["SUPER+r", "SUPER+t"], "mouse": "SUPER+mouse:275", "unbound": "none", "controller": ["guide:double"],
                          "console": {"tmux": "none", "native": "tmux:desktop new", "plain": "key:ESC"}, "short": "none"})
        # a device column takes a word ("none", a chord) or a table in braces, whatever the row holds now; a
        # column that is never a table (the label) keeps its text as typed
        self.assertEqual([got["tabled"], got["broken"], got["label"]],
                         [{"chord": "SUPER+mouse:275", "passthrough": ["vm-passthrough"]}, "refused", "{not a table"])
        # the console and remote columns are records: text that is not one is refused, never stored as a string
        self.assertEqual([got["bare"], got["remote"]], ["refused", "refused"])

    def test_a_screen_can_be_turned_and_switched_off(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, null, null), of = (k) => ["desktop", "hyprland", "monitors", "DP-9", k];
for (const [k, v] of Object.entries(m.words.fields.get("desktop.hyprland.monitors").entry)) m.edits.set(toml.pathId(of(k)), { path: of(k), value: v });
const html = settings.settingsPage(m, "#", "desktop.hyprland.monitors", "", -1), res = {};
for (const k of ["mode", "position", "scale", "transform", "primary", "disabled"]) res[k] = html.includes('data-field="desktop.hyprland.monitors.DP-9.' + k + '"') && settings.fieldOf(m, of(k)).kind;
out({ ...res, turned: settings.readControl(settings.fieldOf(m, of("transform")), "1", undefined).raw, cleared: settings.readControl(settings.fieldOf(m, of("mode")), "", "preferred") === undefined });
""")
        self.assertEqual(got, {"mode": "text", "position": "text", "scale": "number", "transform": "whole", "primary": "switch", "disabled": "switch", "turned": "1", "cleared": True})

    def test_the_text_is_read_as_the_machine_reads_it(self):
        got = run_node(r"""
const plain = (v) => (v instanceof toml.TomlNum ? (/^[+-]?[\d_]+$/.test(v.raw) ? ["int", v.raw] : ["float", String(Number(v.raw))]) : Array.isArray(v) ? v.map(plain)
  : toml.isTable(v) ? Object.fromEntries(Object.keys(v).map((k) => [k, plain(v[k])])) : v);
out(plain(toml.parseToml(shipped).root));
""")

        def plain(v):
            if isinstance(v, (bool, str)):
                return v
            if isinstance(v, int):
                return ["int", v]
            if isinstance(v, float):
                return ["float", v]
            return [plain(x) for x in v] if isinstance(v, list) else {k: plain(x) for k, x in v.items()}

        def numbers(v):
            if isinstance(v, list) and len(v) == 2 and v[0] in ("int", "float") and isinstance(v[1], str):
                return [v[0], int(v[1].replace("_", "")) if v[0] == "int" else float(v[1])]
            return [numbers(x) for x in v] if isinstance(v, list) else {k: numbers(x) for k, x in v.items()} if isinstance(v, dict) else v

        self.assertEqual(different(numbers(got), plain(ssot())), [])

    def test_a_save_changes_what_was_changed_and_nothing_else(self):
        got = run_node(r"""
const n = (raw) => new toml.TomlNum(raw), t = (o) => Object.assign(toml.newTable(), o);
out(toml.editToml(shipped, [{ path: ["identity", "hostname"], value: "neu \"x\" \\ ä" }, { path: ["desktop", "scaling", "max_scale"], value: n("2.0") }, { path: ["locale", "timezone"], value: undefined },
  { path: ["desktop", "hyprland", "monitors", "DP-9", "scale"], value: n("1.0") }, { path: ["keybindings", "global", "bindings"], value: [t({ id: "a", tier: n("1") })] },
  { path: ["security", "licensing", "replacements", "bootloader", "upstream"], value: "x" }, { path: ["brand_new", "list"], value: ["a", "b"] }]));
""")
        new, old = tomllib.loads(got), ssot()
        self.assertEqual(sorted(different(old, new)), sorted(["identity.hostname", "desktop.scaling.max_scale", "locale.timezone", "desktop.hyprland.monitors.DP-9",
                                                              "keybindings.global.bindings", "security.licensing.replacements.bootloader.upstream", "brand_new"]))
        self.assertEqual(new["identity"]["hostname"], 'neu "x" \\ ä')
        self.assertIs(type(new["desktop"]["scaling"]["max_scale"]), float)
        with open(TOML, encoding="utf-8") as fh:
            self.assertGreaterEqual(got.count("\n#"), fh.read().count("\n#") - 40, "the comments stay")

    def test_a_hidden_password_is_never_shown_and_its_placeholder_never_saved(self):
        got = run_node(r"""
const text = shipped.replace(/^default_password = .*$/m, 'default_password = "<redacted>"').replace(/^auth_pass .*$/m, 'auth_pass = "fixture-secret"');
const m = settings.makeModel(text, toml.parseToml(shipped), null);
const res = { html: settings.settingsPage(m, "#", "identity", "", -1) + settings.settingsPage(m, "#", "ttyd", "", -1), kinds: [], typed: "" };
for (const id of ["identity.default_password", "ttyd.auth_pass", "auth.password", "portal.password"]) {
  const f = settings.fieldOf(m, settings.splitPath(id)), was = toml.valueAt(m.doc.root, f.path);
  res.kinds.push([f.kind, settings.readControl(f, "", was) === was]);
}
try { settings.readControl(settings.fieldOf(m, ["identity", "default_password"]), " <redacted> ", "<redacted>"); } catch (e) { res.typed = e.message; }
out(res);
""")
        self.assertEqual(got["kinds"], [["secret", True]] * 4, "a password left alone changes")
        self.assertTrue(got["typed"], "the placeholder is taken for a password")
        for secret in ("<redacted>", "&lt;redacted&gt;", "fixture-secret"):
            self.assertNotIn(f'value="{secret}"', got["html"])

    SERVER = r"""
const calls = []; let status = input.status || 200, body = input.body || { status: "ok" }, seen = 0;
const marks = [];
globalThis.window = { location: {} };
globalThis.fetch = async (url, o) => { calls.push([url, o.method || "GET", o.body || ""]);
  if (input.down) throw new Error("gone");
  const post = o.method === "POST"; if (post) marks.push(o.headers["If-Match"]);
  if (input.signed_out) return { ok: false, status: 401, json: async () => ({}) };
  const now = post && input.texts && seen < input.texts.length ? 412 : status; // somebody else saved: the next text is theirs
  const text = input.texts && seen ? input.texts[seen - 1] : input.text; if (now === 412) seen++;
  return { ok: !post || now < 300, status: post ? now : 200, headers: new Headers({ etag: '"' + seen + '"' }), text: async () => text, json: async () => body }; };
const { serverStore } = await import(at + "/usr/lib/mios/ts/portal/setpage.ts");
const problems = await serverStore("#").write([{ path: ["identity", "hostname"], value: "neu" }], input.refuse ? () => [input.refuse] : undefined);
out({ calls, problems, marks, href: window.location.href || "", sent: calls.length > 1 ? JSON.parse(calls[calls.length - 1][2]).toml : "" });
"""

    def test_the_portal_gets_the_settings_in_use_with_the_change_in_them(self):
        text = '[identity]\nhostname = "alt"\ndefault_password = "<redacted>"\n\n[x]\nscale = 1.0\n'
        got = run_node(self.SERVER, {"text": text})
        self.assertEqual([c[:2] for c in got["calls"]], [["/portal/config", "GET"], ["/portal/config", "POST"]])
        self.assertEqual(got["sent"], text.replace("alt", "neu"))
        self.assertEqual(got["problems"], [])

    def test_a_save_is_made_on_top_of_one_that_came_first(self):
        theirs = '[identity]\nhostname = "alt"\nfullname = "theirs"\n'
        got = run_node(self.SERVER, {"text": '[identity]\nhostname = "alt"\n', "texts": [theirs]})
        self.assertEqual(got["marks"], ['"0"', '"1"'])
        self.assertEqual((got["problems"], got["sent"]), ([], theirs.replace("alt", "neu")))

    def test_a_save_stops_when_the_same_setting_was_changed_elsewhere(self):
        got = run_node(self.SERVER, {"text": '[identity]\nhostname = "theirs"\n', "refuse": "changed"})
        self.assertEqual((got["problems"], got["marks"]), (["changed"], []))

    def test_signed_out_nothing_is_lost(self):
        got = run_node(self.SERVER, {"text": "", "signed_out": True})
        self.assertIn("signed out", got["problems"][0])
        self.assertEqual((got["marks"], got["href"]), ([], ""), "the page is left and the changes with it")

    def test_a_refused_save_says_why_and_is_not_saved_elsewhere(self):
        text = '[identity]\nhostname = "alt"\n'
        for data, want in (({"status": 422, "body": {"error": "validation failed", "errors": ["[ports].x is out of the valid 1-65535 range."]}}, "65535"),
                           ({"status": 409, "body": {"error": "Reload"}}, "Reload"), ({"status": 500, "body": {}}, "500"), ({"down": True}, "did not answer")):
            with self.subTest(data):
                got = run_node(self.SERVER, {"text": text, **data})
                self.assertIn(want, " ".join(got["problems"]))

    def test_ranges_choices_and_lists_are_checked_before_saving(self):
        got = run_node(r"""
const m = settings.makeModel(shipped, null, null), res = {};
const tryIt = (id, raw) => { const f = settings.fieldOf(m, settings.splitPath(id)); try { const v = settings.readControl(f, raw, toml.valueAt(m.doc.root, f.path)); return settings.checkValue(f, v) || toml.emitValue(v); } catch (e) { return e.message; } };
for (const [id, raw] of input.cases) res[id + "=" + raw] = tryIt(id, raw);
m.edits.set("ai.heavy_engine", { path: ["ai", "heavy_engine"], value: "retired-engine" });
res.engine = settings.fieldOf(m, ["ai", "heavy_engine"]);
out(res);
""", {"cases": [["mons.animation_frame_ms", "39"], ["mons.animation_frame_ms", "40"], ["mons.animation_frame_ms", "4.5"], ["mons.animation_frame_ms", "x"], ["desktop.scaling.max_scale", "2"],
                ["keybindings.global.controller.nav.apps.mon.repeat.LS_UP", "49\n100"], ["keybindings.global.controller.nav.apps.mon.repeat.LS_UP", "60\n100"],
                ["keybindings.global.controller.nav.apps.mon.repeat.LS_UP", "60"], ["desktop.flatpaks", "https://flathub.org/apps/details/org.example.App"],
                ["desktop.flatpaks", "org.example.One, org.example.Two"], ["desktop.flatpaks", "not a program"], ["desktop.hyprland.monitor.scale", "1.5"], ["desktop.hyprland.monitor.scale", "2"],
                ["finetune.learning_rate", "3e-4"], ["desktop.scaling.max_scale", "007"]]})
        self.assertEqual(got["mons.animation_frame_ms=39"], "The smallest value is 40.")
        self.assertEqual(got["mons.animation_frame_ms=40"], "40")
        self.assertIn("whole number", got["mons.animation_frame_ms=4.5"])
        self.assertIn("whole number", got["mons.animation_frame_ms=x"])
        self.assertEqual(got["desktop.scaling.max_scale=2"], "2.0", "a number keeps its type")
        repeat = "keybindings.global.controller.nav.apps.mon.repeat.LS_UP="
        self.assertEqual(got[repeat + "60\n100"], "[60, 100]")
        for bad in ("49\n100", "60"):
            self.assertIn("2 numbers", got[repeat + bad])
        self.assertEqual(got["desktop.flatpaks=https://flathub.org/apps/details/org.example.App"], '["org.example.App"]')
        self.assertEqual(got["desktop.flatpaks=org.example.One, org.example.Two"], '["org.example.One", "org.example.Two"]')
        self.assertIn("no name of a program", got["desktop.flatpaks=not a program"])
        self.assertEqual([got["desktop.hyprland.monitor.scale=" + n] for n in ("1.5", "2")], ["1.5", "2"], "a screen can be enlarged by half")
        self.assertEqual((got["finetune.learning_rate=3e-4"], got["desktop.scaling.max_scale=007"]), ("3e-4", "7.0"))
        self.assertIn("retired-engine", got["engine"]["options"], "a value that is no longer offered is lost without a word")


class ThePageAsAFile(unittest.TestCase):
    STORE = r"""
globalThis.window = {};
const { fileStore } = await import(at + "/usr/lib/mios/ts/portal/editor.ts");
const { readFileSync: read } = await import("node:fs");
const html = read(at + "/usr/share/mios/configurator/mios.html", "utf8");
const seed = html.split('id="ms-seed">\n')[1].split("</script>")[0];
const written = [];
const s = fileStore(seed, input.file || "", async (text, h) => { if (input.refuse) throw new Error("disk full"); written.push(text); return h; });
const about = await s.about();
const problems = await s.write([{ path: ["identity", "hostname"], value: "laptop" }, ...(input.more || [])]);
const shown = toml.valueAt(toml.parseToml(await s.read()).root, ["identity", "hostname"]);
out({ written, problems, shown, own: about.own ? [...about.own.keys()] : null });
"""

    def test_a_new_file_holds_only_the_changes(self):
        got = run_node(self.STORE)
        self.assertEqual(tomllib.loads(got["written"][0]), {"identity": {"hostname": "laptop"}})
        self.assertEqual((got["problems"], got["shown"]), ([], "laptop"))

    def test_a_persons_file_keeps_everything_else(self):
        mine = '# mine\n[identity]\nhostname = "alt" # why\nfullname = "Kim"\n\n[custom.x]\ny = 1.0\n'
        got = run_node(self.STORE, {"file": mine})
        self.assertEqual(got["written"], [mine.replace('"alt"', '"laptop"')])
        self.assertEqual(sorted(got["own"]), ["custom.x.y", "identity.fullname", "identity.hostname"])
        back = run_node(self.STORE, {"file": mine, "more": [{"path": ["identity", "fullname"], "value": ssot()["identity"]["fullname"]}]})
        self.assertEqual(tomllib.loads(back["written"][0])["identity"], {"hostname": "laptop"}, "the shipped value again leaves the person's file")

    def test_the_settings_an_installer_stages_are_changed_as_a_whole(self):
        with open(TOML, encoding="utf-8") as fh:
            text = fh.read()
        got = run_node(self.STORE, {"file": text})
        self.assertEqual(different(tomllib.loads(text), tomllib.loads(got["written"][0])), ["identity.hostname"])

    def test_a_failed_save_is_no_save(self):
        got = run_node(self.STORE, {"refuse": True})
        self.assertIn("disk full", got["problems"][0])
        self.assertNotEqual(got["shown"], "laptop")

    def test_the_launcher_puts_the_settings_in_use_into_the_page(self):
        with open(os.path.join(ROOT, "usr/libexec/mios/mios-configurator-launch"), encoding="utf-8") as fh:
            stage = re.search(r"<<'PY'[^\n]*\n(.*?)\nPY\n", fh.read(), re.S).group(1)
        with tempfile.TemporaryDirectory() as tmp:
            mine, page = os.path.join(tmp, "mios.toml"), os.path.join(tmp, "page.html")
            with open(mine, "w", encoding="utf-8") as fh:
                fh.write('[user]\nname = "a</script>b"\n')
            subprocess.run([sys.executable, "-", HTML, mine, page], input=stage, text=True, check=True)
            with open(page, encoding="utf-8") as fh:
                head = fh.read().split("</head>")[0]
        staged = re.search(r"window\.MIOS_BOOTSTRAP_TOML = (.*);</script>", head).group(1)
        self.assertEqual(json.loads(staged), '[user]\nname = "a</script>b"\n')
        self.assertNotIn("<", staged, "the settings could end the script they are in")

    def test_the_installers_name_the_buttons_the_page_has(self):
        for path in ("build-mios.ps1", "installation/mios-install.sh"):
            with open(os.path.join(ROOT, path), encoding="utf-8") as fh:
                text = fh.read()
            self.assertIn("Open a file", text, path)
            self.assertNotIn("Pick file", text, path)
        with open(HTML, encoding="utf-8") as fh:
            self.assertIn(">Open a file</button>", fh.read())

    def test_the_portal_shows_the_page_itself_and_no_frame(self):
        with open(os.path.join(ROOT, "usr/share/mios/portal/home.js"), encoding="utf-8") as fh:
            js = fh.read()
        self.assertIn("view: mountSettings(box, store, toast)", js)
        self.assertNotIn("/portal/configurator", js)

    def test_the_file_is_built_from_the_same_code_and_holds_no_password(self):
        with open(HTML, encoding="utf-8") as fh:
            html = fh.read()
        self.assertEqual(html.lower().count("</head>"), 1, "the installers put the staged settings before the only </head>")
        self.assertIn("GENERATED", html.split("\n")[1])
        self.assertNotRegex(html, r"(?:src|href)=\"https?://", "the file needs the network")
        seed = tomllib.loads(html.split('id="ms-seed">\n')[1].split("</script>")[0])
        self.assertEqual([p for p in ssot()["security"]["secret_keys"]["paths"] if at(seed, p)], [])
        self.assertEqual(sorted(ssot().keys() - seed.keys()), sorted(ssot()["settings_page"]["not_in_file"]), "a person without a Portal misses settings")
        # 720000: the page it replaced was ~700 KB; the shared SSOT style table ([theme.portal_style]) and the Overview/stream
        # keys in the seeded mios.toml added ~1 KB over that (Portal SSOT glass wave). Keep it near the replaced size.
        self.assertLess(len(html), 720000, "the file is larger than the page it replaces")
        for part in ("settings.ts", "setpage.ts", "styles.ts", "toml.ts"):
            self.assertIn("// ---- " + part, html)
            with open(os.path.join(ROOT, "usr/share/mios/portal/home.js"), encoding="utf-8") as fh:
                self.assertIn("// ---- " + part, fh.read())


LAUNCH = os.path.join(ROOT, "usr/libexec/mios/mios-configurator-launch")
# Each recorder appends its argv (one JSON list per line) and its stdin; curl answers 000 first, then 200.
RECORDER = """#!/usr/bin/env python3
import json, os, sys
log = os.path.join(os.environ["REC_DIR"], os.path.basename(sys.argv[0]) + ".log")
with open(log, "a") as fh:
    fh.write(json.dumps({"argv": sys.argv, "stdin": "" if sys.stdin is None or sys.stdin.isatty() else sys.stdin.read()}) + "\\n")
if sys.argv[0].endswith("curl"):
    print("000" if sum(1 for _ in open(log)) == 1 else "200", end="")
"""


class TheLauncherKeepsTheTokenOffArgv(unittest.TestCase):
    def launch(self, tmp, prepare=None):
        rec, run = os.path.join(tmp, "rec"), os.path.join(tmp, "run")
        os.makedirs(rec)
        os.makedirs(run, mode=0o700)
        for name in ("curl", "miosd", "mios-open-url"):
            with open(os.path.join(rec, name), "w") as fh:
                fh.write(RECORDER)
            os.chmod(os.path.join(rec, name), 0o755)
        if prepare:
            prepare(os.path.join(run, "mios"))
        env = dict(os.environ, PATH=rec + os.pathsep + os.environ["PATH"], HOME=tmp, XDG_RUNTIME_DIR=run,
                   REC_DIR=rec, MIOS_MIOSD_BIN=os.path.join(rec, "miosd"), MIOS_PORTS_AGENT_PIPE="18799")
        done = subprocess.run(["bash", LAUNCH], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        return done, rec, os.path.join(run, "mios", "portal-token")

    def calls(self, rec, name):
        path = os.path.join(rec, name + ".log")
        for _ in range(50):
            if os.path.exists(path):
                break
            subprocess.run(["sleep", "0.1"])
        with open(path) as fh:
            return [json.loads(line) for line in fh]

    def test_the_token_is_on_no_miosd_or_curl_argv(self):
        with tempfile.TemporaryDirectory() as tmp:
            done, rec, token_file = self.launch(tmp)
            self.assertEqual(done.returncode, 0, done.stderr)
            with open(token_file) as fh:
                token = fh.read()
            self.assertRegex(token, r"^[0-9a-f]{64}$")
            self.assertEqual(os.stat(token_file).st_mode & 0o777, 0o600)
            miosd, curl = self.calls(rec, "miosd"), self.calls(rec, "curl")
            self.assertEqual(len(curl), 2, "the launcher probes, starts miosd, probes again")
            for name, got in (("miosd", miosd), ("curl", curl)):
                for call in got:
                    self.assertFalse([a for a in call["argv"] if token in a], f"the token was found in the recorded {name} argv: {call['argv']}")
            argv = miosd[0]["argv"]
            self.assertEqual(argv[argv.index("--token-file") + 1], token_file)
            self.assertNotIn("--token", argv)
            for call in curl:
                self.assertIn(f"X-Portal-Token: {token}", call["stdin"], "curl gets the token as a header from its config")

    def refused(self, prepare):
        with tempfile.TemporaryDirectory() as tmp:
            done, rec, token_file = self.launch(tmp, prepare)
            self.assertNotEqual(done.returncode, 0)
            self.assertIn("refusing", done.stderr)
            self.assertFalse(os.path.exists(token_file), "a token was written into a directory others can reach")
            self.assertFalse(os.path.exists(os.path.join(rec, "curl.log")))

    def test_a_token_directory_others_can_read_is_refused(self):
        self.refused(lambda d: (os.mkdir(d), os.chmod(d, 0o755)))

    @unittest.skipUnless(os.geteuid() == 0, "chown to another uid needs root")
    def test_a_token_directory_someone_else_owns_is_refused(self):
        self.refused(lambda d: (os.mkdir(d, 0o700), os.chown(d, 65534, 65534)))

    def test_there_is_no_weak_random_fallback(self):
        with open(LAUNCH, encoding="utf-8") as fh:
            self.assertNotIn("$RANDOM", fh.read())


class TheSessionListStaysFresh(unittest.TestCase):
    """mios-portal-sessions.timer signs in on every MiOS peer, so it runs as rarely as the Portal's stale limit allows."""

    def units(self):
        return {k: ssot()["user_units"][f"mios-portal-sessions.{k}"] for k in ("timer", "service")}

    def test_the_list_is_replaced_before_it_reads_stale(self):
        units = self.units()
        timer = units["timer"]["Timer"]
        seconds = [int(re.fullmatch(r"(\d+)s?", str(v)).group(1))
                   for v in (timer["OnUnitActiveSec"], timer["AccuracySec"], units["service"]["Service"]["TimeoutStartSec"])]
        self.assertLess(sum(seconds), ssot()["portal"]["status"]["stale_after_s"])

    def test_system_accounts_do_not_run_it(self):
        for name, unit in self.units().items():
            self.assertEqual(unit["Unit"]["ConditionUser"], "!@system", name)


if __name__ == "__main__":
    unittest.main()
