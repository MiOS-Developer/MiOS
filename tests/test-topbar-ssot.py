#!/usr/bin/env python3
# AI-hint: The ONE top bar of every output ([desktop.topbar.layout], PanelWindow.qml): the focused window's controls ride in
# the bar (the hyprbars buttons and the window menu, collapsed to close + menu on mobile or narrow outputs) and every
# window's own tab is off (mios-gen's hyprbars:no_bar rule, [desktop.mobile] hyprbars_tab = false); the bar collapses to
# its content with a window on the output and grows (golden ratio of the row, of its height) with none; modules that do
# not fit drop out in drop_order and are otherwise the same on every output (the monitor, a phone or remote display, a
# nested session); on a mobile output the row is the hyprbars touch target tall; the remote connection is a module
# ("remote": the client's address and the frames per second it gets), never a bar of its own. Static and node-evaluated
# checks of the tree's SSOT and QML; MIOS_TOPBAR_TREE points them at another tree (the base must FAIL them).
# Live pictures: tests/test-topbar-ssot-live.py.
# AI-related: usr/share/mios/mios.toml [desktop.topbar.layout] [desktop.topbar.visibility] [desktop.mobile],
# usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Nested.qml, usr/share/mios/quickshell/Config.qml,
# tools/native/mios-gen/src/render.rs (topbar_owns_window_controls), usr/share/mios/hyprland/hyprland.lua
"""Usage: python3 tests/test-topbar-ssot.py   (MIOS_TOPBAR_TREE=<another tree> to check that one)"""
from __future__ import annotations

import json
import os
import re
import subprocess
import tomllib
import unittest
from pathlib import Path

ROOT = Path(os.environ.get("MIOS_TOPBAR_TREE") or Path(__file__).resolve().parents[1])
QS = ROOT / "usr/share/mios/quickshell"
SSOT = ROOT / "usr/share/mios/mios.toml"
PHI = (1 + 5 ** 0.5) / 2


def binding(text: str, name: str) -> str | None:
    """The JS of `readonly property <type> name: <expr>`: a `{...}` block (balanced) or the rest of the line plus its
    deeper-indented continuation lines."""
    m = re.search(rf"^(\s*)readonly property \w+ {name}:\s*(.*)$", text, re.M)
    if not m:
        return None
    if m.group(2).startswith("{"):
        i, depth = m.start(2), 0
        while i < len(text):
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            if depth == 0:
                return text[m.start(2):i + 1]
            i += 1
        return None
    lines, indent = [m.group(2)], len(m.group(1))
    for line in text[m.end() + 1:].splitlines():
        if not line.strip() or len(line) - len(line.lstrip()) <= indent:
            break
        lines.append(line)
    return "\n".join(lines)


def function(text: str, name: str) -> str | None:
    m = re.search(rf"function {name}\([^)]*\)\s*\{{", text)
    if not m:
        return None
    depth, i = 0, m.end() - 1
    while i < len(text):
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        if depth == 0:
            return text[m.start():i + 1]
        i += 1
    return None


def node(script: str):
    r = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=30)
    if r.returncode != 0:
        raise AssertionError(r.stderr)
    return json.loads(r.stdout)


def evaluate(expr: str, scopes: list[dict]) -> list:
    """Evaluate a QML binding expression (a block or an expression) once per scope dict, `with (scope)`."""
    body = expr if expr.lstrip().startswith("{") else "{ return (" + expr + ") }"
    js = f"""
const out = [];
for (const s of {json.dumps(scopes)}) {{
  const f = new Function("s", "with (s) {{ return (function () " + {json.dumps(body)} + ")() }}");
  out.push(f(s));
}}
console.log(JSON.stringify(out));
"""
    return node(js)


class Ssot(unittest.TestCase):
    """[desktop.topbar.layout]: one bar, its window controls, collapse and growth, all in the SSOT."""

    @classmethod
    def setUpClass(cls):
        cls.d = tomllib.loads(SSOT.read_text())
        cls.top = cls.d["desktop"]["topbar"]

    def test_layout_table(self):
        self.assertIn("layout", self.top, "[desktop.topbar.layout] missing: the bar's controls, collapse and growth are not in the SSOT")
        lay = self.top["layout"]
        self.assertIs(lay["window_controls"], True)
        self.assertIs(lay["window_tabs"], False)
        self.assertIn(lay["controls_collapse"], ("narrow", "always", "never"))
        self.assertIs(lay["grow_when_empty"], True)
        # the golden ratio (memory: layouts split 61.8 / 38.2): the grown bar is 0.618 of the row and phi times as tall
        self.assertAlmostEqual(lay["grown_width_ratio"], 1 / PHI, places=3)
        self.assertAlmostEqual(lay["grown_height_ratio"], PHI, places=3)
        self.assertLessEqual(lay["grown_width_ratio_portrait"], 1.0)
        motions = {a["leaf"] for a in self.d["desktop"]["hyprland"]["animations"]}
        self.assertIn(lay["motion"], motions)
        for leaf in lay["motion_hold"]:
            self.assertIn(leaf, motions)
        modules = set(self.top["visibility"]) | {"settings"}
        for key in lay["drop_order"] + lay["grown_items"]:
            self.assertIn(key, modules, f"{key} is not a bar module")
        # the controls, the clock and the settings item never drop out
        for key in ("controls", "clock", "settings"):
            self.assertNotIn(key, lay["drop_order"])

    def test_remote_is_a_module(self):
        self.assertIn("remote", self.top["visibility"], "the remote connection is no switchable module of the bar")

    def test_one_set_of_controls(self):
        lay = self.top.get("layout", {})
        if lay.get("window_controls") and not lay.get("window_tabs", True):
            self.assertIs(self.d["desktop"]["mobile"]["hyprbars_tab"], False,
                          "phones would show the window's own tabs beside the bar's controls")

    def test_projection_hides_every_window_tab(self):
        lua = (ROOT / "usr/share/mios/hyprland/hyprland.lua").read_text()
        self.assertIn('["name"] = "mios-topbar-controls", ["match"] = {["class"] = ".*"}, ["hyprbars:no_bar"] = true', lua,
                      "windows keep their own controls tab beside the bar's")
        self.assertIn("hyprbars_tab = false}", lua)
        rs = (ROOT / "tools/native/mios-gen/src/render.rs").read_text()
        self.assertIn("fn topbar_owns_window_controls", rs)


class Qml(unittest.TestCase):
    """PanelWindow.qml runs the one bar from those keys on every output."""

    @classmethod
    def setUpClass(cls):
        cls.pw = (QS / "PanelWindow.qml").read_text()

    def test_reads_every_layout_key(self):
        for key in ("window_controls", "grow_when_empty", "grown_width_ratio", "grown_width_ratio_portrait",
                    "grown_height_ratio", "grown_items", "controls_collapse", "drop_order", "motion", "motion_hold"):
            self.assertTrue(re.search(rf"layout\.{key}\b", self.pw), f"PanelWindow.qml ignores [desktop.topbar.layout] {key}")

    def test_controls_are_the_hyprbars_buttons(self):
        # the window controls are the SSOT's buttons (Glass.buttons = [[desktop.hyprland.hyprbars.buttons]]) and its
        # window-menu button, drawn by ControlDot, never hand-made shapes or colours
        goal = binding(self.pw, "controlButtons")
        self.assertIsNotNone(goal, "no window controls in the bar")
        self.assertIn("Glass.buttons", goal)
        self.assertIn("Glass.menuButton", goal)
        self.assertIn("Glass.closeButton", goal)
        self.assertTrue(re.search(r"id: controlsGroup[\s\S]{0,1200}ControlDot", self.pw), "the bar draws no window buttons")

    def test_same_modules_on_every_output(self):
        # a module is hidden only by visibility or by not fitting -- never because the output is a phone
        self.assertFalse(re.search(r"visible: !pill\.mobile && pill\.(shown|fits)\(", self.pw), "a module is hidden on phones")
        for key in ("workspaces", "network", "remote", "sound", "sysmon", "fps", "date", "notifications", "power"):
            self.assertIn(f'pill.fits("{key}")', self.pw, f"{key} does not take part in fitting")

    def test_touch_rows_on_mobile(self):
        row = binding(self.pw, "rowHeight")
        self.assertIsNotNone(row)
        js_scopes = [{"controlsInBar": True, "mobile": True, "Glass": {"bar": 28, "touchTarget": 44}},
                     {"controlsInBar": True, "mobile": False, "Glass": {"bar": 28, "touchTarget": 44}}]
        self.assertEqual(evaluate(row, js_scopes), [44, 28])
        self.assertTrue(re.search(r"Glyph: Text \{[\s\S]{0,300}height: pill\.rowHeight", self.pw), "items are not a row tall")

    def test_bar_collapses_and_grows(self):
        goal = binding(self.pw, "barGoal")
        self.assertIsNotNone(goal, "no reactive bar size")
        base = {"islandMargin": 8, "rowHeight": 28, "ui": 1, "contentWidth": 300}
        cases = [
            dict(base, outputWidth=1920, grown=False, grownWidthRatio=0.618, grownHeightRatio=1.618),  # a window: content
            dict(base, outputWidth=1920, grown=True, grownWidthRatio=0.618, grownHeightRatio=1.618),   # none: 0.618 row
            dict(base, outputWidth=440, grown=True, grownWidthRatio=1, grownHeightRatio=1.618, rowHeight=44),  # phone
            dict(base, outputWidth=440, grown=False, grownWidthRatio=1, grownHeightRatio=1.618, rowHeight=44,
                 contentWidth=900),                                                                         # capped
        ]
        out = evaluate(goal, cases)
        self.assertEqual(out[0], {"x": 810, "w": 300, "h": 28})
        self.assertEqual(out[1]["w"], round((1920 - 16) * 0.618))
        self.assertEqual(out[1]["h"], round(28 * 1.618))
        self.assertEqual(out[2], {"x": 8, "w": 424, "h": round(44 * 1.618)})
        self.assertEqual(out[3], {"x": 8, "w": 424, "h": 44})

    def test_modules_drop_in_order(self):
        dropped = binding(self.pw, "dropped")
        self.assertIsNotNone(dropped)
        widths = {"settings": 60, "controls": 88, "clock": 50, "date": 90, "remote": 160, "power": 44, "notifications": 44}
        scope = {"spanRow": True, "rowMaxWidth": 400, "dropOrder": ["date", "notifications", "remote", "power"],
                 "Glass": {"gap": 8}, "__w": widths}
        src = dropped.replace("moduleWidths()", "__w")
        out = evaluate(src, [scope, dict(scope, rowMaxWidth=2000), dict(scope, spanRow=False)])
        self.assertEqual(out[0], ["date", "notifications", "remote"])   # 536 + 6 gaps of 8: drop in order until it fits 400
        self.assertEqual(out[1], [])
        self.assertEqual(out[2], [])

    def test_remote_module(self):
        host = binding(self.pw, "remoteHost")
        self.assertIsNotNone(host, "no remote module")
        out = evaluate(host, [{"rdp": {"client": {"peer": "[::ffff:192.0.2.7]:61257"}}},
                              {"rdp": {"client": {"peer": "192.0.2.8:3389"}}},
                              {"rdp": {"client": {"peer": "[2001:db8::1]:3389"}}}, {"rdp": {}}])
        self.assertEqual(out, ["192.0.2.7", "192.0.2.8", "2001:db8::1", ""])
        # The owner's decision of 5 December 03:50: the connected device is an icon, never its address; the address
        # is the accessible name, the frames are the fps module's (it is not hidden while the remote icon shows).
        self.assertIn("text: pill.remoteText", self.pw)
        text = binding(self.pw, "remoteText")
        out = evaluate(text, [{"remoteHost": "192.0.2.7"}, {"remoteHost": ""}])
        self.assertEqual(out, ["\U000f011c", "\U000f011c"])
        glyph = self.pw.split("id: remoteGlyph", 1)[1].split("Glyph {", 1)[0]
        self.assertIn("Accessible.name: \"Remote device connected: \" + pill.remoteHost", glyph)
        fps = self.pw.split("text: pill.fpsText", 1)[0].rsplit("visible:", 1)[1].splitlines()[0]
        self.assertNotIn("remoteGlyph", fps)

    def test_controls_act_on_this_outputs_window(self):
        # the bar's controls belong to a window of ITS output: the focused one there, else the one last focused there
        # (not merely the last in the list), never a window of another output
        tgt = binding(self.pw, "target")
        self.assertIsNotNone(tgt)
        a, b = {"address": "0xa", "activated": False}, {"address": "0xb", "activated": False}
        c = dict(b, activated=True)
        out = evaluate(tgt, [{"shownWindows": [a, b], "lastFocused": "0xa"},
                             {"shownWindows": [a, c], "lastFocused": "0xa"},
                             {"shownWindows": [a, b], "lastFocused": "0xgone"},
                             {"shownWindows": [], "lastFocused": "0xa"}])
        self.assertEqual([o["address"] if o else None for o in out], ["0xa", "0xb", "0xb", None])
        remember = function(self.pw, "rememberFocus")
        self.assertIsNotNone(remember)
        self.assertIn("shownWindows.indexOf(a) >= 0", remember, "a window of another output is remembered")
        # a special workspace shown over the output counts as shown there (the bar never grows over its windows)
        self.assertIn(".concat(specialWindows)", binding(self.pw, "shownWindows") or "")

    def test_no_hand_typed_shares(self):
        # growth and the controls' collapse come from the SSOT and the items' own sizes: no ratio typed in the shell
        for name in ("grownWidthRatio", "grownHeightRatio", "controlsOverflow"):
            src = binding(self.pw, name) or ""
            self.assertFalse(re.search(r"0\.618|1\.618|/\s*3\b", src), f"{name} types its own share: {src}")
        ratio = function(self.pw, "ratio")
        w = binding(self.pw, "grownWidthRatio")
        h = binding(self.pw, "grownHeightRatio")
        unset = {"layout": {}, "mobile": False, "portrait": False}
        self.assertEqual(evaluate("{ " + ratio + "\n return (" + w + ") }", [unset]), [0])
        self.assertEqual(evaluate("{ " + ratio + "\n return (" + h + ") }", [unset]), [1])
        over = binding(self.pw, "controlsOverflow")
        scope = {"controlsInBar": True, "Glass": {"buttons": [1, 2, 3]}, "fullControlsWidth": 90, "keptWidth": 100}
        self.assertEqual(evaluate(over, [dict(scope, rowMaxWidth=400), dict(scope, rowMaxWidth=180)]), [False, True])

    def test_buttons_are_glass_orbs(self):
        # [desktop.hyprland.hyprbars.config] button_glass: the bar's buttons are the hyprbars glass orbs (colour over the
        # glass at that strength), not opaque dots
        g = tomllib.loads(SSOT.read_text())["desktop"]["hyprland"]["hyprbars"]["config"].get("button_glass")
        self.assertIsInstance(g, (int, float))
        self.assertIn("barsCfg.button_glass", (QS / "Glass.qml").read_text())
        self.assertRegex((QS / "ControlDot.qml").read_text(), r'objectName: "dotFill"[\s\S]{0,400}opacity: Glass\.buttonGlass')

    def test_bar_state_is_scriptable(self):
        self.assertIn('target: "bar-" +', self.pw)


class Shells(unittest.TestCase):
    def test_nested_session_shows_the_ssot_modules(self):
        n = (QS / "Nested.qml").read_text()
        self.assertNotIn('"clock,fps,workspaces"', n, "the nested session's bar has its own module list")
        self.assertIn("(theme.topbar || {}).visibility", n)

    def test_settings_menu_offers_the_remote_module(self):
        self.assertIn('{key: "remote"', (QS / "Config.qml").read_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
