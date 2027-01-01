#!/usr/bin/env python3
# AI-hint: Offline contract of the shell/HUD lane: the [desktop.topbar] scroll-volume keys and the pinned
# on_focus_under_fullscreen are valid SSOT (with mutated negative controls) and projected into hyprland.lua and the
# configurator; the island carries the wheel handler, the percentage chip and the volumeWheel IPC; drawer, search and
# keymap use the shared Glass corner rule and fill without a hand-drawn outline (main's versions are the negative
# control); battery rows show a device glyph and a level glyph; the carried Quickshell patches are well-formed, the
# bake step applies the event-socket reconnect, and (with MIOS_QUICKSHELL_SRC, an upstream checkout) the patch applies
# and the update-group gate passes. Nothing here touches the live desktop.
# AI-related: usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/AppMenu.qml,
# usr/share/mios/quickshell/Search.qml, usr/share/mios/quickshell/Keymap.qml, usr/share/mios/mios.toml [desktop.topbar],
# src/quickshell/patches/hyprland-event-socket-reconnect.patch, automation/66-bake-quickshell.sh,
# tests/test-shell-hud-live.py, tests/test-quickshell-candidate-live.py
# AI-functions: topbar_errors, misc_errors, glass_surface_errors, TestSsot, TestQml, TestQuickshellPatches
"""Shell/HUD lane contract tests (offline)."""
from __future__ import annotations

import copy
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SSOT = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
QS = os.path.join(ROOT, "usr", "share", "mios", "quickshell")
LUA = os.path.join(ROOT, "usr", "share", "mios", "hyprland", "hyprland.lua")
PATCH = os.path.join(ROOT, "src", "quickshell", "patches", "hyprland-event-socket-reconnect.patch")
BAKE = os.path.join(ROOT, "automation", "66-bake-quickshell.sh")
GATE = os.path.join(ROOT, "src", "quickshell", "check-update-groups.py")


def read(p: str) -> str:
    with open(p, encoding="utf-8") as f:
        return f.read()


def ssot() -> dict:
    with open(SSOT, "rb") as f:
        return tomllib.load(f)


def topbar_errors(d: dict) -> list[str]:
    t = d.get("desktop", {}).get("topbar", {})
    e = []
    if not isinstance(t.get("volume_scroll"), bool):
        e.append("volume_scroll must be a boolean")
    s = t.get("volume_scroll_step_pct")
    if not isinstance(s, int) or isinstance(s, bool) or not 1 <= s <= 25:
        e.append("volume_scroll_step_pct must be an integer 1..25")
    m = t.get("volume_max_pct")
    if not isinstance(m, int) or isinstance(m, bool) or not 1 <= m <= 150:
        e.append("volume_max_pct must be an integer 1..150")
    o = t.get("volume_osd_ms")
    if not isinstance(o, int) or isinstance(o, bool) or o < 0:
        e.append("volume_osd_ms must be an integer >= 0")
    return e


def misc_errors(d: dict) -> list[str]:
    misc = d.get("desktop", {}).get("hyprland", {}).get("config", {}).get("misc", {})
    e = []
    if misc.get("on_focus_under_fullscreen") != 2:
        e.append("on_focus_under_fullscreen must be 2 (a focused window comes to the front over fullscreen content)")
    bars = d.get("desktop", {}).get("hyprland", {}).get("hyprbars", {}).get("config", {})
    r = bars.get("reveal_radius")
    if not isinstance(r, int) or not 0 <= r <= 12:
        e.append("hyprbars reveal_radius must be a narrow integer 0..12 (less sensitive controls proximity)")
    return e


SURFACES = {  # file -> the main surface's id (or None: the first glass surface filling its window)
    "Search.qml": None,
    "Keymap.qml": "card",
    "SecretPrompt.qml": "modalBox",
}


def surface_block(text: str, ident: str | None) -> str:
    if ident:
        m = re.search(r"(?:Rectangle|GlassSurface)\s*\{\s*id:\s*%s\b" % re.escape(ident), text)
    else:
        m = re.search(r"(?:Rectangle|GlassSurface)\s*\{\s*(?:id:\s*\w+\s*)?anchors\.fill:\s*parent", text)
    if not m:
        return ""
    return text[m.start():m.start() + 700]


def glass_surface_errors(name: str, text: str) -> list[str]:
    b = surface_block(text, SURFACES[name])
    e = []
    if not b:
        return [f"{name}: main surface not found"]
    # the design language: the one glass component (GlassSurface: Glass.corner of its size), the Glass corner rule, or
    # the search's one-row capsule
    glass_shape = b.startswith("GlassSurface") and not re.search(r"^\s*radius:", b, re.M)
    if not (glass_shape or "radius: Glass.cornerFor(height)" in b
            or (name == "Search.qml" and "radius: Glass.capsule(" in b)):
        e.append(f"{name}: surface radius must be the design language's (GlassSurface / Glass.cornerFor(height))")
    # GlassSurface's default colour is Glass.fill
    if not re.search(r"color:.*Glass\.(fill|fillHex)", b) and not (b.startswith("GlassSurface") and not re.search(r"^\s*color:", b, re.M)):
        e.append(f"{name}: surface fill must be the shared Glass fill colour")
    if "outlineColor" in b:
        e.append(f"{name}: no hand-drawn outline (the rim is hyprglass' fresnel)")
    return e


class TestSsot(unittest.TestCase):
    def test_topbar_volume_keys(self):
        self.assertEqual(topbar_errors(ssot()), [])

    def test_topbar_negative_controls(self):
        d = ssot()
        for key, bad in (("volume_scroll", "yes"), ("volume_scroll_step_pct", 0), ("volume_max_pct", 400),
                         ("volume_osd_ms", -1)):
            m = copy.deepcopy(d)
            m["desktop"]["topbar"][key] = bad
            self.assertTrue(topbar_errors(m), key)

    def test_window_misc(self):
        self.assertEqual(misc_errors(ssot()), [])
        m = copy.deepcopy(ssot())
        m["desktop"]["hyprland"]["config"]["misc"]["on_focus_under_fullscreen"] = 0
        self.assertTrue(misc_errors(m))
        m = copy.deepcopy(ssot())
        m["desktop"]["hyprland"]["hyprbars"]["config"]["reveal_radius"] = 48
        self.assertTrue(misc_errors(m))

    def test_projections(self):
        lua = read(LUA)
        d = ssot()
        self.assertIn('["on_focus_under_fullscreen"] = 2', lua)
        r = d["desktop"]["hyprland"]["hyprbars"]["config"]["reveal_radius"]
        self.assertIn(f'["reveal_radius"] = {r}', lua)
        keys = {f"desktop.topbar.{k}" for k in ("volume_scroll", "volume_scroll_step_pct", "volume_max_pct", "volume_osd_ms")}
        self.assertEqual(set(fields(*keys)), keys)


QML_TOOL = os.environ.get("MIOS_QML_TOOL", "/usr/lib64/qt6/bin/qml")
# The commit before the wheel-up clamp fix: its volumeWheel lowers a sink that sits above volume_max_pct.
PRE_CLAMP_FIX = "5b24d4716"
# Negative controls: main as it was before this lane merged (main now contains the fix itself).
PRE_SHELL_MAIN = "c2c7d0f90"
WHEEL_CASES = [  # (label, volume, muted, max, deltas) -> expected (volume, muted, last return)
    ("step up", 0.30, False, 1.0, [120], (0.35, False, 35)),
    ("step down", 0.30, False, 1.0, [-120], (0.25, False, 25)),
    ("clamp at max", 0.98, False, 1.0, [120], (1.0, False, 100)),
    ("floor at zero", 0.02, False, 1.0, [-120], (0.0, False, 0)),
    ("above max: wheel-up keeps the level", 1.30, False, 1.0, [120], (1.30, False, 130)),
    ("above max: wheel-down steps from it", 1.30, False, 1.0, [-120], (1.25, False, 125)),
    ("muted: wheel-up unmutes and steps", 0.30, True, 1.0, [120], (0.35, False, 35)),
    ("muted: wheel-down stays muted", 0.30, True, 1.0, [-120], (0.25, True, 25)),
    ("half notches accumulate", 0.30, False, 1.0, [60, 60], (0.35, False, 35)),
]


def function_text(qml: str, name: str) -> str:
    """The source of `function <name>(...) { ... }` (brace-matched) from a QML file."""
    start = re.search(r"\n\s*function " + re.escape(name) + r"\([^()]*\)\s*\{", qml)
    if not start:
        raise AssertionError(f"function {name} not found")
    i = qml.index("{", start.start())
    depth = 0
    for j in range(i, len(qml)):
        depth += {"{": 1, "}": -1}.get(qml[j], 0)
        if depth == 0:
            return qml[start.start():j + 1].strip()
    raise AssertionError("unbalanced braces")


def run_wheel_cases(qml_source: str) -> dict:
    """Run the island's real volumeWheel() in Qt's own QML engine (offscreen) against a mock sink."""
    fn = function_text(qml_source, "volumeWheel")
    cases = ",".join("[%s,%s,%s,%s,[%s]]" % (json_num(v), str(m).lower(), json_num(mx), json_num(0), ",".join(map(str, d)))
                     for _, v, m, mx, d, _ in WHEEL_CASES)
    doc = """import QtQuick
Item {
    id: pill
    property bool volumeScroll: true
    property real volumeStepPct: 5
    property real volumeMax: 1.0
    property real volumeWheelAcc: 0
    property int osd: 0
    QtObject { id: sinkObj; property int id: 1; property QtObject audio: QtObject { property real volume: 0; property bool muted: false } }
    property var sink: sinkObj
    function showVolumeOsd() { osd++ }
    %s
    Component.onCompleted: {
        const out = []
        for (const c of [%s]) {
            sinkObj.audio.volume = c[0]; sinkObj.audio.muted = c[1]; volumeMax = c[2]; volumeWheelAcc = 0
            let r = -1
            for (const d of c[4]) r = volumeWheel(d)
            out.push([Math.round(sinkObj.audio.volume * 100) / 100, sinkObj.audio.muted, r])
        }
        console.log("RESULT " + JSON.stringify(out))
        Qt.quit()
    }
}
""" % (fn, cases)
    with tempfile.TemporaryDirectory(prefix="mios-wheel-") as d:
        path = os.path.join(d, "wheel.qml")
        with open(path, "w") as f:
            f.write(doc)
        r = subprocess.run([QML_TOOL, path], capture_output=True, text=True, timeout=60,
                           env=dict(os.environ, QT_QPA_PLATFORM="offscreen", QT_FORCE_STDERR_LOGGING="1",
                                    QT_LOGGING_RULES="qml=true;js=true;default.debug=true"))
    line = next((l for l in (r.stdout + r.stderr).splitlines() if "RESULT " in l), None)
    if line is None:
        raise AssertionError("qml run failed: " + (r.stdout + r.stderr)[-800:])
    import json
    got = json.loads(line.split("RESULT ", 1)[1])
    return {label: tuple(g) for (label, *_), g in zip(WHEEL_CASES, got)}


def json_num(x: float) -> str:
    return repr(float(x))


class TestQml(unittest.TestCase):
    @unittest.skipUnless(os.access(QML_TOOL, os.X_OK), "needs Qt's qml tool")
    def test_volume_wheel_behaviour(self):
        """The real volumeWheel() in Qt's QML engine: steps, clamps, floors, mute, accumulation, and wheel-up never
        lowers a sink that another app set above volume_max_pct."""
        got = run_wheel_cases(read(os.path.join(QS, "PanelWindow.qml")))
        for label, *_, want in WHEEL_CASES:
            self.assertEqual(got[label], (want[0], want[1], want[2]), label)

    @unittest.skipUnless(os.access(QML_TOOL, os.X_OK), "needs Qt's qml tool")
    def test_volume_wheel_negative_control_pre_fix(self):
        """The volumeWheel() before the clamp fix drops a 130 % sink to 100 % on wheel-up (the defect)."""
        r = subprocess.run(["git", "-C", ROOT, "show", f"{PRE_CLAMP_FIX}:usr/share/mios/quickshell/PanelWindow.qml"],
                           capture_output=True, text=True)
        if r.returncode != 0:
            self.skipTest("pre-fix commit not reachable from this checkout")
        got = run_wheel_cases(r.stdout)
        self.assertEqual(got["above max: wheel-up keeps the level"], (1.0, False, 100))
        self.assertEqual(got["step up"], (0.35, False, 35))   # the rest of the harness agrees with the old code

    def test_island_scroll_volume(self):
        t = read(os.path.join(QS, "PanelWindow.qml"))
        wheel = t[t.index("WheelHandler {"):t.index("id: row", t.index("WheelHandler {"))]
        self.assertIn("brightnessGlyph.contains(brightnessGlyph.mapFromItem(island, event.x, event.y))", wheel)
        self.assertIn("pill.brightnessWheel(event.angleDelta.y)", wheel)
        self.assertIn("pill.volumeScroll && (pill.volumeWheel(event.angleDelta.y)", wheel)
        self.assertIn("id: levelShade", t)
        self.assertIn("function volumeWheel(deltaY: int): int", t)  # IPC
        for k in ("volume_scroll", "volume_scroll_step_pct", "volume_max_pct", "volume_osd_ms"):
            self.assertIn("bar." + k, t)
        # Feedback is a passive shade below the island and independent of persistent item visibility.
        self.assertRegex(t, r'open: pill\.levelOsdKind !== ""')

    def test_battery_glyphs(self):
        t = read(os.path.join(QS, "PanelWindow.qml"))
        self.assertIn("function batteryLevelIcon(d)", t)
        self.assertIn("function batteryGlyphs(d)", t)
        self.assertIn("glyph: level ? batteryGlyphs(d)", t)
        self.assertIn("text: deviceCard.modelData.glyph", t)
        self.assertIn("batteryPlugged(d)", t[t.index("function batteryGlyphs(d)"):t.index("function batteryColor(d)")])
        colors = t[t.index("function batteryColor(d)"):t.index("function batteryLabel(d)")]
        self.assertIn("theme.warning", colors)
        self.assertIn("theme.success", colors)
        cells = t[t.index("id: deviceButton"):t.index("id: sysmonItems")]
        self.assertIn(r"modelData.glyph.trim().split(/\s+/)", cells)
        for fragment in ("width: deviceButton.cellWidth", "width + deviceButton.gutter", "inkBox.tightBoundingRect",
                         "pill.deviceSummary(modelData)", "clip: true"):
            self.assertIn(fragment, cells)

    def test_device_capabilities_and_identity(self):
        """Exercise the shipped parsers using capability records without hardware identifiers."""
        import shutil
        if not shutil.which("node"):
            self.skipTest("node is needed to run the QML helpers")
        q = read(os.path.join(QS, "PanelWindow.qml"))
        functions = q[q.index("function cleanName("):q.index("    FolderListModel {\n        id: usbFiles")]
        js = r"""
const assert = require("node:assert/strict");
const UPowerDeviceType = new Proxy({}, {get:(_,name)=>name});
const qsTr=s=>s, theme={fg:"fg",warning:"low"}, lowCharge=0.1;
const batteryKind=d=>d.type, batteryIcon=d=>d.type, batteryLevelIcon=d=>"charge";
""" + functions + r"""
for(const icon of ["phone","smartphone","phone-symbolic","cellphone"])
    assert.equal(companionType(icon),"Phone");
assert.equal(companionType("audio-headphones"),"Headphones");
assert.notEqual(companionType("audio-input-microphone"),"Phone");
const rows=peripheralRows([],[
    {connected:true,icon:"input-gaming",batteryAvailable:true,battery:0.06},
    {connected:true,icon:"audio-headphones",batteryAvailable:false},
    {connected:false,icon:"phone"}],[]);
assert.equal(rows.length,2);
assert.equal(rows[0].ink,"low");
assert.equal(rows[1].level,-1);
assert.equal(rows[1].phone,false);
const adapter=usbRow("E:ID_USB_INTERFACES=:020d00:");
assert.equal(adapter.phone,false);
assert.equal(adapter.files,false);
assert.equal(adapter.kind,"USB network");
assert.equal(usbRow("E:ID_USB_INTERFACES=:090000:"),null);
const mtp=usbRow("E:ID_MTP_DEVICE=1\nE:ID_USB_INTERFACES=:060101:e00103:");
assert.equal(mtp.files,true);
assert.equal(mtp.connection,"USB · MTP + RNDIS");
assert.equal(usbRow("E:ID_GPHOTO2=1").connection,"USB · PTP");
const handset=usbRow("E:ID_USBMUX_SUPPORTED=1");
assert.equal(handset.phone,true);
assert.equal(handset.files,true);
"""
        subprocess.run(["node", "-"], input=js, text=True, check=True, timeout=10)

    def test_layout_and_popup_fallbacks_match_vendor_defaults(self):
        import json
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            dock = tomllib.load(f)["desktop"]["dock"]
        q = read(os.path.join(QS, "DockLamp.qml"))
        default_layout = q.split("readonly property var layoutSchema: ({", 1)[1].split("})", 1)[0]
        for name in ("hud", "dock"):
            rows = re.search(r"\b" + name + r":\s*(\[\[.*?\]\])", default_layout, re.S)
            self.assertIsNotNone(rows)
            self.assertEqual(json.loads(rows[1]), dock["layout"][name])
        pop = read(os.path.join(QS, "DockPopup.qml"))
        step = re.search(r'DockConfig.num\(DockConfig.table, "popup_max_step_ms", (\d+)\)', pop)
        curve = re.search(r'DockConfig.spline\(DockConfig.table, "popup_curve", (\[.*?\])\)', pop)
        self.assertEqual(int(step[1]), dock["popup_max_step_ms"])
        self.assertEqual(json.loads(curve[1]), sum(dock["popup_curve"], []) + [1, 1])
        self.assertEqual(pop.count("motionSpline: popups.tileSpline"), 2)
        self.assertEqual(pop.count("maxStepMs: popups.popupStepMs"), 2)
        self.assertIn("duration: DockConfig.motionDuration(mp.duration)", read(os.path.join(QS, "MeltPopup.qml")))

    def test_compact_clock_and_date_stay_centered_during_volume_reveal(self):
        """Use the real QML admission and placement code for narrow and wide HUDs."""
        import json
        import shutil
        if not shutil.which("node"):
            self.skipTest("node is needed to run the QML helpers")
        q = read(os.path.join(QS, "PanelWindow.qml"))
        plan = q.split("readonly property var plan: {", 1)[1].split("function pos(key)", 1)[0].rstrip()
        self.assertTrue(plan.endswith("}"))
        mobile = ssot()["desktop"]["mobile"]
        self.assertEqual(mobile["status_area"]["hide"], [])
        self.assertNotIn("statusCfg.hide", q)
        self.assertIn("headerOn ? statusInset", q)
        self.assertIn("Mobile.statusInset(screen.name)", q)
        self.assertNotIn("Sysmon.mobileItems", q)
        self.assertIn("text: pill.displayMode", q)
        self.assertIn("readonly property bool compactHud: true", q)
        self.assertIn("model: morePanel.entries", q)
        js = function_text(q, "fitHud") + "\nconst priority=" + json.dumps(mobile["island_yield"]) + r"""
const assert = require("node:assert/strict");
const Glass = {hairline:1, gap:8, bar:28}, spacing=2;
const elements={}, soundGlyph={visible:true, width:28, fullWidth:57};
const pill={hudGroups:[["fps","brightness","sound","network","workspaces","sysmon"],
    ["clock","date"],["batteries","remote","settings","power","notifications"]]};
function planRow(){
""" + plan + r"""
function verify(sizes, room, groups=pill.hudGroups) {
    pill.hudRoom=room;
    pill.fittedHud=fitHud(groups,sizes,room,spacing,Glass.bar,Glass.hairline,soundGlyph.fullWidth,priority);
    const {groups:visible,overflow}=pill.fittedHud;
    const active=visible.flat(), keys=groups.flat().filter(k=>sizes[k]>0);
    assert.deepEqual(active.filter(k=>k!=="more").concat(overflow).sort(),keys.slice().sort());
    assert.equal(active.includes("more"),overflow.length>0);
    assert.deepEqual(overflow,keys.filter(k=>!active.includes(k)));
    for (let i=0;i<3;i++) assert.deepEqual(visible[i].filter(k=>k!=="more"),
        groups[i].filter(k=>active.includes(k)));
    pill.sharingMeter=visible.some(b=>b.includes("fps") && b.includes("sound"));
    for (const k of active) elements[k]={visible:true,width:k==="more"?Glass.bar:sizes[k]};
    let stable;
    for(let width=28;width<=57;width++){
        if(active.includes("sound")) elements.sound.width=width;
        if(active.includes("fps")) elements.fps.width=sizes.fps-(pill.sharingMeter?width-28:0);
        const p=planRow(), x=p.x;
        if(stable===undefined) stable=p.width;
        assert.equal(p.width,stable);
        assert.ok(p.width<=room,JSON.stringify({p,room,sizes,visible}));
        if (visible[1].length===2 && visible[1][0]==="clock" && visible[1][1]==="date")
            assert.ok(Math.abs((x.clock+x.date+elements.date.width)/2-p.width/2)<=1);
        let end=0;
        for(const key of active){
            assert.ok(elements[key].width>=Glass.bar);
            assert.ok(x[key]>=end,JSON.stringify({p,visible,end,key}));
            end=x[key]+elements[key].width;
        }
        assert.ok(end<=p.width+0.5);
    }
    return pill.fittedHud;
}
const saved={sysmon:28,clock:39,date:47,remote:28,settings:28,power:28,notifications:28};
for (const room of [366-16-12,393-16-12,1174,2528]) {
    const p=verify(saved,room);
    assert.deepEqual(p.overflow,[]);
    assert.deepEqual(p.groups,[["sysmon"],["clock","date"],["remote","settings","power","notifications"]]);
}
for(const fps of [0,57]) for(const batteries of [0,28]) for(const remote of [0,28]) {
    const sizes={fps,brightness:28,sound:28,network:28,clock:65,date:47,
                 batteries,remote,settings:28,power:28,notifications:28};
    for (const room of [28,60,95,140,180,206,238,282,338,365,490,2528]) {
        const p=verify(sizes,room);
        if (room>=180) assert.deepEqual(p.groups[1],["clock","date"]);
        if (room>=490) assert.deepEqual(p.overflow,[]);
    }
}
const custom=[["notifications","network"],["date","clock"],["power","remote","settings","sysmon"]];
for(const room of [64,192,338,600])verify(saved,room,custom);
"""
        subprocess.run(["node", "-"], input=js, text=True, check=True, timeout=10)

    def test_remote_output_rate_is_scoped_to_its_source(self):
        import shutil
        if not shutil.which("node"):
            self.skipTest("node is needed to run the QML helpers")
        q = read(os.path.join(QS, "Config.qml"))
        js = "\n".join(function_text(q, n) for n in ("isRemoteOutput", "reportsDelivery", "fpsFor"))
        js += r"""
const assert = require("node:assert/strict");
const rdpOutput="rdp", MiOS={Mobile:{outputs:{desk:{origin:"local"},phone:{origin:"remote"}}}};
let remoteAttached=false, rdpStats={output:"rdp",fps:59.94};
const frameOutputs=[{name:"desk",rendered_fps:144},{name:"phone",rendered_fps:28.6},
                    {name:"rdp",rendered_fps:120},{name:"bad",rendered_fps:null}];
assert.equal(fpsFor("desk"),144);
assert.equal(fpsFor("phone"),29);
assert.equal(fpsFor("rdp"),-1);
assert.equal(fpsFor("unknown"),-1);
assert.equal(fpsFor("bad"),-1);
remoteAttached=true;
assert.equal(fpsFor("rdp"),59.94);
assert.equal(fpsFor("rdp-other"),-1);
assert.equal(fpsFor("phone"),29);
rdpStats.output="phone";
assert.equal(fpsFor("phone"),59.94);
assert.equal(fpsFor("desk"),144);
for(const rate of [null,-1,Infinity,"",undefined]){
    rdpStats.fps=rate;
    assert.equal(fpsFor("phone"),-1);
}
rdpStats.fps=0;
assert.equal(fpsFor("phone"),0);
remoteAttached=false;
assert.equal(fpsFor("phone"),29);
"""
        subprocess.run(["node", "-"], input=js, text=True, check=True, timeout=10)

    def test_glass_surfaces(self):
        for name in SURFACES:
            self.assertEqual(glass_surface_errors(name, read(os.path.join(QS, name))), [], name)

    def test_glass_surfaces_negative_control_main(self):
        """main's drawer/search/keymap (theme radius, bg fill, outline) fail the same rule."""
        failing = 0
        for name in SURFACES:
            r = subprocess.run(["git", "-C", ROOT, "show", f"{PRE_SHELL_MAIN}:usr/share/mios/quickshell/{name}"],
                               capture_output=True, text=True)
            if r.returncode != 0:
                self.skipTest("main not reachable from this checkout")
            if glass_surface_errors(name, r.stdout):
                failing += 1
        self.assertEqual(failing, len(SURFACES))

    def test_nested_items_override(self):
        t = read(os.path.join(QS, "Nested.qml"))
        self.assertIn('MIOS_NESTED_TOPBAR_ITEMS', t)
        self.assertIn('"clock,fps,workspaces"', t)  # default unchanged

    def test_nested_app_menu(self):
        """The nested shell carries the desktop's app-menu pills (Config.qml parity), gated by topbarShown."""
        t = read(os.path.join(QS, "Nested.qml"))
        self.assertRegex(t, r"MiOS\.AppMenu \{ screen: modelData; shellState: state; reveal: reveal \}")
        a = read(os.path.join(QS, "AppMenu.qml"))
        self.assertIn('shellState.topbarShown("app_menu")', a)  # hidden unless the item is listed
        self.assertIn("component Pill: GlassSurface", a)      # the pills are the island's glass blobs (one component)
        r = subprocess.run(["git", "-C", ROOT, "show", f"{PRE_SHELL_MAIN}:usr/share/mios/quickshell/Nested.qml"],
                           capture_output=True, text=True)
        if r.returncode == 0:  # negative control: main's nested shell has no app menus
            self.assertNotIn("MiOS.AppMenu", r.stdout)

    def test_secret_prompt_reads_caller_text(self):
        """miosd passes the prompt title/message in the environment; Process (Quickshell.Io) has no env table."""
        t = read(os.path.join(QS, "SecretPrompt.qml"))
        self.assertIn('Quickshell.env("MIOS_SECRET_PROMPT_TITLE")', t)
        self.assertIn('Quickshell.env("MIOS_SECRET_PROMPT_MSG")', t)
        self.assertNotIn("Process.env", t)
        r = subprocess.run(["git", "-C", ROOT, "show", f"{PRE_SHELL_MAIN}:usr/share/mios/quickshell/SecretPrompt.qml"],
                           capture_output=True, text=True)
        if r.returncode == 0:  # negative control: main reads a non-existent Process.env and shows no title
            self.assertIn("Process.env", r.stdout)


class TestQuickshellPatches(unittest.TestCase):
    def test_patch_shape(self):
        p = read(PATCH)
        self.assertIn("src/wayland/hyprland/ipc/connection.cpp", p)
        self.assertIn("scheduleEventReconnect", p)
        self.assertIn("QLocalSocket::ClosingState", p)  # a peer close passes Closing before Unconnected
        self.assertIn("refreshToplevels", p)            # resync after the reconnect

    def test_bake_carries_patch(self):
        b = read(BAKE)
        self.assertIn("hyprland-event-socket-reconnect.patch", b)
        self.assertRegex(b, r"git -C \"\$BUILD_DIR\" apply --verbose \"\$reconnect_patch\"")

    def test_bake_carries_refresh_fix(self):
        b = open(os.path.join(ROOT, "automation", "66-bake-quickshell.sh")).read()
        self.assertRegex(b, r"git -C \"\$BUILD_DIR\" apply --verbose \"\$refresh_patch\"")
        p = open(os.path.join(os.path.dirname(PATCH), "hyprland-refresh-use-after-free.patch")).read()
        self.assertIn("-\t\t\tdelete requestSocket;", p)
        self.assertIn("-\tthis->bLastIpcObject = object;", p)

    def test_patch_applies_upstream(self):
        src = os.environ.get("MIOS_QUICKSHELL_SRC")
        if not src:
            self.skipTest("MIOS_QUICKSHELL_SRC (an upstream Quickshell checkout) not given")
        with tempfile.TemporaryDirectory() as tmp:
            wt = os.path.join(tmp, "src")
            subprocess.run(["git", "-C", src, "worktree", "add", "-q", "--detach", wt, "HEAD"], check=True)
            try:
                r = subprocess.run(["git", "-C", wt, "apply", "--check", PATCH], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
                g = subprocess.run(["python3", "-I", GATE, os.path.join(wt, "src")], capture_output=True, text=True)
                self.assertEqual(g.returncode, 0, g.stdout + g.stderr)
            finally:
                subprocess.run(["git", "-C", src, "worktree", "remove", "--force", wt], check=False)


if __name__ == "__main__":
    unittest.main()
