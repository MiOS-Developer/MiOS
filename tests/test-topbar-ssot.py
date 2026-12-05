#!/usr/bin/env python3
# AI-hint: The ONE top bar of every output ([desktop.topbar.layout], PanelWindow.qml), after the owner's decisions of
# 5 December 2026 14:50 and 14:55: each window carries its own controls again (its hyprbars tab; the hyprbars mobile tabs
# on a phone, [desktop.mobile] hyprbars_tab = "mobile"; no hide-all hyprbars:no_bar rule) and the bar carries none; the
# bar is as wide as its content and one bar row tall, and grows with no window only where grow_when_empty allows it
# ("narrow" = a small output, the [desktop.mobile] verdict; "always"; "never") -- a desktop monitor keeps the thin bar;
# modules that do not fit drop out in drop_order and are otherwise the same on every output; the frames per second show
# on every output and read clearly (an icon for the source of each rate, never hidden for lack of a remote client); the
# remote connection is an icon module; the desktop target upholds the session resume so an install into a running
# desktop starts it. The optional bar-held controls (window_controls = true) keep their checks. Static and
# node-evaluated checks of the tree's SSOT and QML; MIOS_TOPBAR_TREE points them at another tree (the base 4324b6ea must
# FAIL them).
# Live pictures: tests/test-topbar-ssot-live.py.
# AI-related: usr/share/mios/mios.toml [desktop.topbar.layout] [desktop.topbar.visibility] [desktop.mobile],
# usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Nested.qml, usr/share/mios/quickshell/Config.qml,
# tools/native/mios-gen/src/render.rs (topbar_owns_window_controls), usr/share/mios/hyprland/hyprland.lua,
# usr/lib/systemd/user/mios-desktop.target, usr/lib/systemd/user/mios-session-resume.service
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


def fps_text(pw: str) -> str | None:
    """fpsText as one block: its parts (fpsOutputText, fpsWindowText, fpsWindowShown) bound before it, as QML does."""
    parts = [(n, binding(pw, n)) for n in ("fpsOutputText", "fpsWindowText", "fpsWindowShown", "fpsText")]
    if any(b is None for _, b in parts):
        return None
    return "{ " + " ".join(f"const {n} = ({b});" for n, b in parts) + " return fpsText }"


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
        # owner 14:50: the window controls are on each window again, not in the bar
        self.assertIs(lay["window_controls"], False, "the bar carries the focused window's controls")
        self.assertIs(lay["window_tabs"], True, "windows have no controls tab of their own")
        self.assertIn(lay["controls_collapse"], ("narrow", "always", "never"))
        # owner 14:50: the bar "only grows on small displays/mobile"
        self.assertIn(lay["grow_when_empty"], ("narrow", "always", "never"), "grow_when_empty is no mode")
        self.assertEqual(lay["grow_when_empty"], "narrow")
        # the golden ratio (memory: layouts split 61.8 / 38.2): the grown bar is 0.618 of the row and phi times as tall
        self.assertAlmostEqual(lay["grown_width_ratio"], 1 / PHI, places=3)
        self.assertAlmostEqual(lay["grown_height_ratio"], PHI, places=3)
        self.assertLessEqual(lay["grown_width_ratio_portrait"], 1.0)
        motions = {a["leaf"] for a in self.d["desktop"]["hyprland"]["animations"]}
        self.assertIn(lay["motion"], motions)
        for leaf in lay["motion_hold"]:
            self.assertIn(leaf, motions)
        # window_fps: the focused window's part of the fps item (the item itself stays)
        modules = set(self.top["visibility"]) | {"settings", "window_fps"}
        for key in lay["drop_order"] + lay["grown_items"]:
            self.assertIn(key, modules, f"{key} is not a bar module")
        # the controls, the clock, the settings item and the frames per second (owner 14:55) never drop out
        for key in ("controls", "clock", "settings", "fps"):
            self.assertNotIn(key, lay["drop_order"])
        # on a short row (a phone between its windows' tabs) the window's rate gives way before the remote icon (owner
        # 03:50) and the power menu
        order = lay["drop_order"]
        self.assertIn("window_fps", order, "the fps item cannot give up its window part: it pushes the remote icon out")
        self.assertLess(order.index("window_fps"), order.index("remote"))
        self.assertLess(order.index("window_fps"), order.index("power"))

    def test_fps_shows_on_every_desktop(self):
        # owner 14:55: "FPS shows on all desktops" -- on from the vendor SSOT, for every output
        self.assertIs(self.top["visibility"]["fps"], True, "the frames per second are off by default")

    def test_remote_is_a_module(self):
        self.assertIn("remote", self.top["visibility"], "the remote connection is no switchable module of the bar")

    def test_one_set_of_controls(self):
        lay = self.top.get("layout", {})
        if lay.get("window_controls") and not lay.get("window_tabs", True):
            self.assertIs(self.d["desktop"]["mobile"]["hyprbars_tab"], False,
                          "phones would show the window's own tabs beside the bar's controls")
        else:
            # each window carries its controls: on a phone the hyprbars mobile tabs (update 8)
            self.assertEqual(self.d["desktop"]["mobile"]["hyprbars_tab"], "mobile", "phone windows have no controls tabs")

    def test_projection_keeps_every_window_tab(self):
        lua = (ROOT / "usr/share/mios/hyprland/hyprland.lua").read_text()
        self.assertNotIn('"mios-topbar-controls"', lua, "a rule hides every window's own controls tab")
        self.assertNotRegex(lua, r'\["match"\] = \{\["class"\] = "\.\*"\}, \["hyprbars:no_bar"\] = true',
                            "every window's hyprbars tab is switched off")
        self.assertIn('hyprbars_tab = "mobile"}', lua, "phone windows get no hyprbars mobile tabs")
        self.assertIn("hl.plugin.hyprbars.add_button(", lua)
        rs = (ROOT / "tools/native/mios-gen/src/render.rs").read_text()
        self.assertIn("fn topbar_owns_window_controls", rs)


class Resume(unittest.TestCase):
    """The desktop resume runs in the desktop that is up when it is installed, not only after the next login."""

    def test_desktop_target_upholds_the_resume(self):
        units = tomllib.loads(SSOT.read_text())["user_units"]
        target = units["mios-desktop.target"]["Unit"]
        self.assertIn("mios-session-resume.service", str(target.get("Upholds", "")).split(),
                      "an install into a running desktop leaves the resume stopped until the next login")
        self.assertIn("mios-session-resume.service", target["Wants"].split())
        svc = units["mios-session-resume.service"]["Service"]
        # upheld: a clean exit ([desktop.resume] enabled = false, the compositor ended) must not be started again and again
        self.assertIs(svc.get("RemainAfterExit"), True, "an upheld service that exits would be started in a loop")
        rendered = (ROOT / "usr/lib/systemd/user/mios-desktop.target").read_text()
        self.assertIn("\nUpholds=mios-session-resume.service\n", rendered, "the shipped target is not rendered from the SSOT")
        self.assertIn("\nRemainAfterExit=yes\n", (ROOT / "usr/lib/systemd/user/mios-session-resume.service").read_text())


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
        # a module is hidden only by visibility or by not fitting -- never because the output is a phone (also not
        # through the bar-held controls: with the controls back on the windows that would hide them on every phone)
        self.assertFalse(re.search(r"visible: !pill\.mobile && pill\.(shown|fits)\(", self.pw), "a module is hidden on phones")
        self.assertFalse(re.search(r"visible: \(pill\.controlsInBar \|\| !pill\.mobile\) && pill\.fits\(", self.pw),
                         "a module is hidden on phones unless the bar carries the controls")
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
        base = {"islandMargin": 8, "rowHeight": 28, "ui": 1, "contentWidth": 300, "tabsInRow": False, "tabsGoal": {"x": 0, "w": 0}}
        cases = [
            dict(base, outputWidth=1920, grown=False, grownWidthRatio=0.618, grownHeightRatio=1.618),  # a window: content
            dict(base, outputWidth=1920, grown=True, grownWidthRatio=0.618, grownHeightRatio=1.618),   # "always": 0.618 row
            dict(base, outputWidth=440, grown=True, grownWidthRatio=1, grownHeightRatio=1.618, rowHeight=44),  # phone
            dict(base, outputWidth=440, grown=False, grownWidthRatio=1, grownHeightRatio=1.618, rowHeight=44,
                 contentWidth=900),                                                                         # capped
            # a phone with a window: the bar collapses to its content inside the room the window's tabs leave
            dict(base, outputWidth=440, grown=False, grownWidthRatio=1, grownHeightRatio=1.618, tabsInRow=True,
                 tabsGoal={"x": 80, "w": 280}, contentWidth=200),
            dict(base, outputWidth=440, grown=False, grownWidthRatio=1, grownHeightRatio=1.618, tabsInRow=True,
                 tabsGoal={"x": 150, "w": 250}, contentWidth=200),                                          # off-centre room
            dict(base, outputWidth=440, grown=False, grownWidthRatio=1, grownHeightRatio=1.618, tabsInRow=True,
                 tabsGoal={"x": 220, "w": 0}),                                                              # no room
        ]
        out = evaluate(goal, cases)
        self.assertEqual(out[0], {"x": 810, "w": 300, "h": 28})
        self.assertEqual(out[1]["w"], round((1920 - 16) * 0.618))
        self.assertEqual(out[1]["h"], round(28 * 1.618))
        self.assertEqual(out[2], {"x": 8, "w": 424, "h": round(44 * 1.618)})
        self.assertEqual(out[3], {"x": 8, "w": 424, "h": 44})
        self.assertEqual(out[4], {"x": 120, "w": 200, "h": 28})
        self.assertEqual(out[5], {"x": 175, "w": 200, "h": 28})
        self.assertEqual(out[6], {"x": 220, "w": 0, "h": 28})

    def test_grows_only_on_small_outputs(self):
        # owner 14:50: the bar "only grows on small displays/mobile"; a desktop monitor keeps the thin bar with or
        # without windows. grow_when_empty: "narrow" (small = the [desktop.mobile] verdict) | "always" | "never".
        mode, here = binding(self.pw, "growMode"), binding(self.pw, "growsHere")
        grown, span = binding(self.pw, "grown"), binding(self.pw, "spanRow")
        self.assertIsNotNone(mode, "grow_when_empty is no mode")
        self.assertIn("layout.grow_when_empty", mode)
        modes = evaluate(mode, [{"layout": {}}, {"layout": {"grow_when_empty": "narrow"}}, {"layout": {"grow_when_empty": "always"}},
                                {"layout": {"grow_when_empty": "never"}}, {"layout": {"grow_when_empty": True}},
                                {"layout": {"grow_when_empty": False}}, {"layout": {"grow_when_empty": "bogus"}}])
        self.assertEqual(modes, ["narrow", "narrow", "always", "never", "always", "never", "narrow"])
        self.assertEqual(evaluate(here, [{"growMode": "narrow", "mobile": False}, {"growMode": "narrow", "mobile": True},
                                         {"growMode": "always", "mobile": False}, {"growMode": "never", "mobile": True}]),
                         [False, True, True, False])
        self.assertEqual(evaluate(span, [{"mobile": False, "controlsInBar": False, "growsHere": False},
                                         {"mobile": True, "controlsInBar": False, "growsHere": True},
                                         {"mobile": False, "controlsInBar": False, "growsHere": True}]), [False, True, True])
        scope = {"growsHere": False, "spanRow": False, "hasWindow": False, "overFullscreen": False,
                 "controlsInBar": False, "layout": {"grow_when_empty": "narrow"}}
        self.assertEqual(evaluate(grown, [scope,                                                  # monitor, no window
                                          dict(scope, growsHere=True, spanRow=True),               # phone, no window
                                          dict(scope, growsHere=True, spanRow=True, hasWindow=True)]),
                         [False, True, False])

    def test_desktop_bar_is_one_row_tall(self):
        # owner 14:50: "the bar is too thick" -- on a monitor the surface is the bar row (the SSOT bar height), not the
        # grown 1.618 rows; only an output the bar may grow on is that tall
        m = re.search(r"^\s*implicitHeight: (.*)$", self.pw, re.M)
        self.assertIsNotNone(m)
        scopes = [{"rowHeight": 28, "ui": 1, "grownHeightRatio": 1.618, "growsHere": False, "controlsInBar": False,
                   "layout": {"grow_when_empty": "narrow"}},
                  {"rowHeight": 28, "ui": 1, "grownHeightRatio": 1.618, "growsHere": True, "controlsInBar": False,
                   "layout": {"grow_when_empty": "narrow"}}]
        self.assertEqual(evaluate(m.group(1), scopes), [28, round(28 * 1.618)])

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
        self.assertEqual(out[2], out[0])   # the same fitting on a monitor's centred bar
        # The fps item's window part (window_fps) is part of the fps item: no gap of its own. On the phone's row between
        # the tabs (228 of room, measured live: settings 46, clock 36, fps 65 + 57, remote 8, power 28) it gives way and
        # the remote icon and the power menu stay.
        phone = {"settings": 46, "clock": 36, "fps": 65, "window_fps": 57, "remote": 8, "power": 28, "notifications": 28}
        order = ["date", "workspaces", "network", "sound", "notifications", "batteries", "sysmon", "window_fps", "remote", "power"]
        out = evaluate(src, [dict(scope, rowMaxWidth=228, dropOrder=order, __w=phone),
                             dict(scope, rowMaxWidth=1864, dropOrder=order, __w=phone),
                             dict(scope, rowMaxWidth=308, dropOrder=order, __w=phone)])
        self.assertEqual(out[0], ["notifications", "window_fps"])
        self.assertEqual(out[1], [])
        self.assertEqual(out[2], [])   # 268 of items + 5 gaps = 308: a gap of the window part's own would drop one
        # the room: the row between the edge margins, or on a phone the room the windows' tabs leave
        room = binding(self.pw, "rowMaxWidth")
        self.assertEqual(evaluate(room, [{"tabsInRow": False, "tabsGoal": {"w": 100}, "outputWidth": 1920, "islandMargin": 8, "ui": 1, "Glass": {"bar": 28}},
                                         {"tabsInRow": True, "tabsGoal": {"w": 300}, "outputWidth": 440, "islandMargin": 8, "ui": 1, "Glass": {"bar": 28}}]),
                         [1920 - 16 - 28, 300 - 28])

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

    def test_fps_reads_clearly_on_every_output(self):
        # owner 14:55: "FPS shows on all desktops". The item is shown by its switch alone (never for want of a remote
        # client, never on a phone only, never dropped), and each rate names its source by an icon: the display (monitor),
        # the frames a remote client gets (remote desktop), the focused window (window) -- "60 FPS/0 FPS" read as a
        # missing remote client.
        fps = self.pw.split("text: pill.fpsText", 1)[0].rsplit("visible:", 1)[1].splitlines()[0].strip()
        self.assertEqual(fps, 'pill.fits("fps")')
        text = fps_text(self.pw)
        self.assertIsNotNone(text)
        out = evaluate(text, [{"remoteFrames": False, "outputFps": 60, "windowFps": 0, "dropped": []},
                              {"remoteFrames": False, "outputFps": 144, "windowFps": -1, "dropped": []},
                              {"remoteFrames": False, "outputFps": -1, "windowFps": 30, "dropped": []},
                              {"remoteFrames": True, "outputFps": 59.94, "windowFps": 30, "dropped": []},
                              {"remoteFrames": False, "outputFps": 60, "windowFps": 0, "dropped": ["window_fps"]},
                              {"remoteFrames": True, "outputFps": 24, "windowFps": 60, "dropped": ["sysmon", "window_fps"]}])
        self.assertEqual(out, ["\U000f0379 60 FPS  \U000f08c6 0 FPS", "\U000f0379 144 FPS", "\U000f0379 — FPS  \U000f08c6 30 FPS",
                               "\U000f08b9 59.9 FPS  \U000f08c6 30 FPS", "\U000f0379 60 FPS", "\U000f08b9 24.0 FPS"])
        for s in out:
            self.assertNotIn("/", s)
            self.assertNotIn("RDP", s)
        # the fit measures the two parts from their texts (the glyph's own width follows the fit: no binding loop)
        widths = function(self.pw, "moduleWidths")
        self.assertIn("fps: fpsOutputMetrics.advanceWidth", widths)
        self.assertIn("out.window_fps = fpsWindowMetrics.advanceWidth", widths)
        glyph = self.pw.split("id: fpsGlyph", 1)[1].split("Glyph {", 1)[0]
        self.assertIn("text: pill.fpsOutputText", glyph)
        self.assertIn("text: pill.fpsWindowText", glyph)
        self.assertIn("Accessible.name: pill.fpsName", self.pw.split("id: fpsGlyph", 1)[1].split("Glyph {", 1)[0])

    def test_remote_output_without_client_shows_its_own_rate(self):
        cfg = (QS / "Config.qml").read_text()
        fps_for, delivered = function(cfg, "fpsFor"), function(cfg, "fpsDelivered")
        self.assertIsNotNone(delivered, "the shell cannot tell delivered frames from the display's")
        js = f"""
const out = [];
const frames = [{{name: "DP-1", rendered_fps: 59.9}}, {{name: "HEADLESS-MIOS-RDP", rendered_fps: 30.2}}];
for (const c of [{{name: "DP-1", s: {{}}}},
                 {{name: "HEADLESS-MIOS-RDP", s: {{}}}},
                 {{name: "HEADLESS-MIOS-RDP", s: {{attached: true, output: "HEADLESS-MIOS-RDP", time: 100, fps: 24.5}}}},
                 {{name: "HEADLESS-MIOS-RDP", s: {{attached: true, output: "HEADLESS-MIOS-RDP", time: 100, fps: null}}}},
                 {{name: "HEADLESS-MIOS-RDP", s: {{attached: true, output: "HEADLESS-MIOS-RDP", time: 50, fps: 24.5}}}}]) {{
  const self = {{ rdpStats: c.s, frameSampleTime: 101, frameOutputs: frames, rdpOutput: "HEADLESS-MIOS-RDP",
                 isRemoteOutput(n) {{ return n === "HEADLESS-MIOS-RDP" || n.startsWith("HEADLESS-MIOS-RDP-") }} }};
  const f = new Function("self", "name", "with (self) {{ " + {json.dumps(delivered)} + " " + {json.dumps(fps_for)} + " return [fpsFor(name), fpsDelivered(name)] }}");
  out.push(f(self, c.name));
}}
console.log(JSON.stringify(out));
"""
        self.assertEqual(node(js), [[60, False], [30, False], [24.5, True], [30, False], [30, False]])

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
        for key in ("grow: pill.growMode", "grows_here: pill.growsHere", "tabs_in_row: pill.tabsInRow"):
            self.assertIn(key, self.pw)


class Shells(unittest.TestCase):
    def test_nested_session_shows_the_ssot_modules(self):
        n = (QS / "Nested.qml").read_text()
        self.assertNotIn('"clock,fps,workspaces"', n, "the nested session's bar has its own module list")
        self.assertIn("(theme.topbar || {}).visibility", n)

    def test_settings_menu_offers_the_remote_module(self):
        self.assertIn('{key: "remote"', (QS / "Config.qml").read_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
