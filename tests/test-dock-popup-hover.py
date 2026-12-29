#!/usr/bin/env python3
"""Dock and top bar popups: no show/hide loop under a still pointer, touch-sized controls, grouped by feature.

A popup that grows out of its trigger (Emerge.qml) used to take the pointer over the trigger: the trigger lost its
hover, the popup closed, the trigger got the pointer back and opened it again. Each such popup's input mask now
subtracts the trigger's rectangle. Static controls, each with a planted negative.
"""
import pathlib
import shutil
import subprocess
import re
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
QS = ROOT / "usr/share/mios/quickshell"


def strip(text):
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"(?<!:)//[^\n]*", "", text)


def masks(src):
    """Each `mask: QS.Region { ... }` block (brace-balanced)."""
    out = []
    for m in re.finditer(r"mask:\s*QS\.Region\s*\{", src):
        depth, i = 1, m.end()
        while depth and i < len(src):
            depth += {"{": 1, "}": -1}.get(src[i], 0)
            i += 1
        out.append(src[m.start():i])
    return out


def leaves_trigger(block):
    return "item:" in block and re.search(r"intersection:\s*QS\.Intersection\.Subtract", block) is not None


class PopupMasks(unittest.TestCase):
    def test_every_grow_out_popup_leaves_its_trigger_the_pointer(self):
        melt = masks(strip((QS / "MeltPopup.qml").read_text(encoding="utf-8")))
        dock = masks(strip((QS / "DockPopup.qml").read_text(encoding="utf-8")))
        self.assertEqual(len(melt), 1)
        self.assertEqual(len(dock), 0, "the two dock popups inherit one shared mask")
        shared = strip((QS / "DockPopup.qml").read_text(encoding="utf-8"))
        self.assertEqual(re.findall(r"MeltPopup\s*\{\s*id:\s*(\w+)", shared), ["previewWin", "menuWin"])
        self.assertEqual(shared.count("sourceRect: popups.originFor("), 2)
        self.assertEqual(shared.count("toScreenRect: popups.place("), 2)
        self.assertTrue(leaves_trigger(melt[0]))
        for field in ("x", "y", "width", "height"):
            self.assertIn("mp.sourceRect." + field, melt[0])
        self.assertIn("item: mp.passive ? null : emerge.glass", melt[0])

    def test_planted_whole_glass_mask_is_detected(self):
        self.assertFalse(leaves_trigger("mask: QS.Region { item: emerge.glass }"))

    def test_same_app_hover_keeps_the_open_preview(self):
        src = strip((QS / "DockPopup.qml").read_text(encoding="utf-8"))
        show = src[src.index("function showPreview"):src.index("function scheduleHidePreview")]
        guard = show.index("previewEntry === opts.entry")
        self.assertLess(guard, show.index("previewOpen = true"))
        self.assertLess(show.index("if (menuOpen && !opts.pinned) return"), show.index("menuOpen = false"))
        self.assertLess(guard, show.index("previewSettingsColumn.forceLayout()"))
        self.assertIn("if ((previewOpen || previewWin.shown) && same)", show)
        self.assertIn("nextPreview = opts", show)


class TouchAndGroups(unittest.TestCase):
    def setUp(self):
        self.src = strip((QS / "DockPopup.qml").read_text(encoding="utf-8"))

    def test_buttons_and_rows_are_touch_sized(self):
        self.assertRegex(self.src, r"readonly property real touch:\s*Glass\.touchTarget")
        card = self.src[self.src.index("component CardButton"):self.src.index("component SectionLabel")]
        self.assertRegex(card, r"width:\s*popups\.touch")
        self.assertRegex(card, r"height:\s*popups\.touch")
        action = self.src[self.src.index("component PreviewAction"):]
        self.assertRegex(action[:400], r"height:\s*popups\.touch")
        self.assertRegex(self.src, r"height:\s*visibleItem \? popups\.touch : 0")
        # negative: the old control-sized title bar buttons are gone
        self.assertNotRegex(self.src, r"width:\s*Glass\.control;\s*height:\s*Glass\.control")

    def test_controls_are_grouped_by_feature(self):
        for label in ('"Window"', '"Effects"', '"Device"', '"Dock"', '"Windows"'):
            self.assertRegex(self.src, r"SectionLabel\s*\{[^}]*text:\s*" + re.escape(label))

    def test_sizes_come_from_the_ssot(self):
        cfg = (QS / "DockConfig.qml").read_text(encoding="utf-8")
        toml = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
        section = toml[toml.index("[desktop.dock.previews]"):toml.index("[desktop.dock.osk]")]
        for key in ("card_width_px", "dismiss_ms"):
            self.assertRegex(section, rf"(?m)^{key}\s*=")
            self.assertIn(f'"{key}"', cfg)
        self.assertRegex(self.src, r"cardWidth:[^\n]*Math\.min\(DockConfig\.previewCardWidth, availableWidth - 2 \* Glass\.panelPad\)")
        self.assertRegex(self.src, r"interval:\s*DockConfig\.previewDismissMs")
        self.assertNotRegex(self.src, r"cardWidth:\s*\d")


class StableTiles(unittest.TestCase):
    def setUp(self):
        self.src = strip((QS / "Sidebar.qml").read_text(encoding="utf-8"))

    def test_hover_grows_the_icon_not_the_tile_or_its_lamp_rect(self):
        for repeater, mouse in (("id: appTile", "tileMouse"), ("id: minTile", "minMouse")):
            start = self.src.index(repeater)
            head = self.src[start:self.src.index("GlassSurface", start)]
            self.assertNotRegex(head, r"\bscale:", f"{repeater}: the tile itself must not scale")
            self.assertRegex(self.src[start:start + 4000], rf"Image \{{[^}}]*scale:\s*{mouse}\.containsMouse")
        start = self.src.index("function buildTileDescriptors")
        lamp = self.src[start:self.src.index("property var lampGeometry", start)]
        self.assertNotIn("hoverMagScale", lamp, "the published lamp rects must not follow hover")
        self.assertRegex(self.src, r"hoverMagScale:\s*DockConfig\.hoverScale")

    def test_planted_tile_scale_is_detected(self):
        planted = "id: appTile\n width: 1\n scale: tileMouse.containsMouse ? 1.15 : 1\n GlassSurface {"
        head = planted[:planted.index("GlassSurface")]
        self.assertRegex(head, r"\bscale:")


class LampMatchesDrawnRow(unittest.TestCase):
    """Every published lamp rect must belong to a tile the dock draws, or popups open beside their icon."""

    def setUp(self):
        self.src = strip((QS / "Sidebar.qml").read_text(encoding="utf-8"))
        start = self.src.index("function buildTileDescriptors")
        self.lamp = self.src[start:self.src.index("property var lampGeometry", start)]

    @staticmethod
    def kinds(body):
        return re.findall(r'kind:\s*"(\w+)"', body)

    def test_descriptors_are_the_drawn_tiles_in_order(self):
        self.assertEqual(self.kinds(self.lamp), ["drawer", "keyboard", "provision", "icon", "minimized"])
        self.assertIn("return dock.rowPlan.order.map(key => descriptors[key])", self.lamp)
        self.assertIn("rowPlan: dock.rowPlan", self.src)
        self.assertIn("DockLamp.arrangeTiles(DockLamp.activeLayout.dock", self.src)
        self.assertEqual(self.src.count("x: dock.tileX(slotKey)"), 5)
        self.assertIn("enabled: !dock.reordering", self.src)

    def test_planted_phantom_tile_is_detected(self):
        planted = self.lamp + 'list.push({kind: "phone", scale: 1})\n'
        self.assertNotEqual(self.kinds(planted), ["drawer", "keyboard", "provision", "icon", "minimized"])

    def test_phone_preview_falls_back_to_the_free_slot(self):
        self.assertRegex(self.src, r"phoneRect:\s*dock\.lampGeometry\.phone_rect \|\| dock\.lampGeometry\.minimized_slot")


class WindowlessTileReleasesPreview(unittest.TestCase):
    def setUp(self):
        src = strip((QS / "Sidebar.qml").read_text(encoding="utf-8"))
        start = src.index("dock.hoveredAppIndex = appTile.index")
        self.enter = src[start:start + 700]

    def test_hold_only_when_the_tile_has_windows(self):
        self.assertRegex(self.enter, r"root\.tilePreviewHold = appTile\.allWindows\.length > 0")
        self.assertIn("dockPopups.scheduleHidePreview()", self.enter)

    def test_planted_unconditional_hold_is_detected(self):
        planted = self.enter.replace("appTile.allWindows.length > 0\n", "true\n", 1)
        self.assertNotRegex(planted, r"root\.tilePreviewHold = appTile\.allWindows\.length > 0")


class SysmonLabelsFit(unittest.TestCase):
    def setUp(self):
        self.src = strip((QS / "SysmonDetails.qml").read_text(encoding="utf-8"))

    def test_label_column_fits_the_longest_label_with_a_gap(self):
        body = self.src[self.src.index("property real labelWidth"):self.src.index("TextMetrics { id: cell")]
        self.assertIn("for (const r of rows)", body)
        self.assertNotIn("labelCell", self.src, "measuring inside the binding is a binding loop")
        self.assertIn("+ Glass.inset", body)
        self.assertIn("rightPadding: Glass.inset", self.src)

    def test_planted_fixed_column_is_detected(self):
        self.assertNotIn("for (const r of rows)", "readonly property real labelWidth: 12 * cell.advanceWidth / 10")



class LayoutEditing(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "node required to run the QML helpers")
    def test_menu_easing_is_bounded_symmetric_and_monotone(self):
        """A late tick advances toward the existing target and reversing never resets phase."""
        q = (QS / "Emerge.qml").read_text()
        lib = q[q.index("function cubic("):q.index("FrameAnimation {")]
        tick = q.split("onTriggered: {", 1)[1].split("\n        }", 1)[0]
        js = r"""
const assert = require("node:assert/strict");
const motionSpline=[0.37,0,0.63,1,1,1];
""" + lib + r"""
const em={phase:0,progress:0,duration:200,maxStepMs:18,valueAt};
let running=true;
function stop(){running=false}
function advance(origin,goal,elapsedTime){
""" + tick + r"""
}
let previous=0;
for(let i=0;i<=200;++i){
    const p=valueAt(i/200);
    assert.ok(p>=previous && p<=1);
    assert.ok(Math.abs(1-p-valueAt(1-i/200))<0.0001);
    previous=p;
}
for(let start=0;start<=1;start+=0.125){
    for(const goal of [0,1]){
        em.phase=start;
        running=true;
        for(let frame=0;frame<22 && running;frame++){
            const was=em.phase;
            advance(start,goal,0.055+frame*0.012);
            assert.ok(Math.abs(em.phase-was)<=0.090001);
            assert.ok(Math.abs(em.phase-goal)<=Math.abs(was-goal));
        }
        assert.equal(em.progress,goal);
        assert.ok(!running);
    }
}
const halfway=valueAt(0.5);
em.phase=0.5;
advance(0.5,0,0);
assert.equal(em.progress,halfway);
advance(0.5,0,0.5);
assert.equal(em.progress,0);
"""
        subprocess.run(["node", "-"], input=js, text=True, check=True, timeout=10)

    def test_reorder_has_one_owner_and_preserves_input_bounds(self):
        sidebar = strip((QS / "Sidebar.qml").read_text())
        row = sidebar[sidebar.index("function tileX("):sidebar.index("readonly property real tileWidth:")]
        self.assertEqual(row.count('property: "rowProgress"'), 1)
        self.assertIn("dock.longSlide ? Easing.InOutSine : Easing.BezierSpline", row)
        self.assertIn("const start = tileX(key)", row)
        self.assertIn("depths[key] = tileDepth(key)", row)
        self.assertIn("DockConfig.motionDuration(DockConfig.expandMs)", row)
        self.assertNotIn("Process", row)
        self.assertNotIn("implicitWidth:", row)
        self.assertEqual(sidebar.count("z: depth > 0 ? -1 : 0"), 5)
        self.assertIn("mask: QS.Region { item: visualRect }", sidebar)

    @unittest.skipUnless(shutil.which("node"), "node required to run the QML helpers")
    def test_layout_validation_pin_identity_and_screen_coordinates(self):
        lamp = (QS / "DockLamp.qml").read_text()
        sidebar = (QS / "Sidebar.qml").read_text()

        def routine(source, name):
            start = source.index("function " + name + "(")
            indent = source[source.rfind("\n", 0, start) + 1:start]
            line = source[start:source.index("\n", start)]
            if line.endswith("}"):
                return line
            end = source.index("\n" + indent + "}", start)
            return source[start:end + len(indent) + 2]

        schema = lamp.split("readonly property var layoutSchema: ", 1)[1].split("function checkBands", 1)[0]
        js = 'const assert = require("node:assert/strict");\nconst layoutSchema = ' + schema + ";\n"
        js += "\n".join(routine(lamp, name) for name in (
            "checkBands", "checkedLayout", "samePins", "previewLayout", "endLayout", "displayedPins",
            "effectivePinned", "stripDesktop", "canonAppId", "applyLayout", "finishLayoutWrite",
            "prefsPayload", "arrangeTiles", "computeOutputGeometry", "normAddress"))
        js += "\n" + routine(sidebar, "crossingTiles") + "\n"
        js += r"""
const layoutDefaults = {version: 1, ...layoutSchema}, savedLayout = layoutDefaults;
const pins = ["alpha", "beta", "gamma"], owner = {}, other = {};
const layoutBusy=false, pinsTimer={running:false}, prefsWriter={}, lamp={
    starredApps:["alpha"], pinsRevision:7, pinsBeforeSync:["local"], pinsUnsent:false,
    get customPinned() { return customPinned }
};
let layoutOwner=null, trialLayout=null, userLayout=null, pendingLayout=null, result=null;
let customPinned=pins.slice(), pinsUnsent=false;
function layoutSaved(who, ok){assert.equal(who, owner);result=ok}
const invalid=[null,{}, {...layoutDefaults,version:2}, {...layoutDefaults,dock:[["pins"],[],[]]},
    {...layoutDefaults,hud:[["date","date"],[],[]]}, {...layoutDefaults,dock:[null,{},[]]}];
for(const bad of invalid)assert.equal(checkedLayout(bad),null);
const changed={...layoutDefaults,dock:[layoutDefaults.dock[1],layoutDefaults.dock[0],layoutDefaults.dock[2]]};
assert.equal(previewLayout(owner,changed,["alpha","beta","beta"],pins),false);
assert.ok(previewLayout(owner,changed,pins.slice().reverse(),pins));
assert.equal(previewLayout(other,changed,pins,pins),false);
assert.deepEqual(displayedPins([]),pins.slice().reverse());
assert.equal(prefsWriter.running,undefined);
customPinned=["other"];assert.equal(applyLayout(owner,[]),false);assert.equal(prefsWriter.running,undefined);
customPinned=pins.slice();assert.ok(applyLayout(owner,[]));finishLayoutWrite(false);
assert.equal(result,false);assert.equal(layoutOwner,owner);assert.equal(userLayout,null);assert.deepEqual(customPinned,pins);
assert.ok(applyLayout(owner,[]));const record=JSON.parse(prefsWriter.payload);finishLayoutWrite(true);
assert.deepEqual(record.layout,changed);assert.deepEqual(record.starred,["alpha"]);assert.deepEqual(record.before_sync,["local"]);
assert.deepEqual(record.sync,{revision:7,unsent:true});assert.deepEqual(customPinned,pins.slice().reverse());
assert.equal(result,true);assert.equal(layoutOwner,null);
const DockLamp={activeLayout:{move:{pin:"alpha"}},canonAppId}, dockApps=pins.map(id=>({id}));
const target=arrangeTiles(layoutDefaults.dock,[true,true,true],0,false,0,48,8,2000,{app0:1,app1:0,app2:2});
const initial={drawer:0,app0:56,app1:112,app2:168};
assert.deepEqual(crossingTiles(target,initial,"app1"),{app0:true});
DockLamp.activeLayout.move={sections:["pins"]};
assert.deepEqual(crossingTiles(target,initial,"app1"),{app1:true,app0:true});
for(const width of [360,800,1920,2560]) for(const ui of [1,1.25,1.5,2])
for(const order of [layoutDefaults.dock,changed.dock]) for(const widget of [0,72])
for(const keyboard of [true,false]) for(const minimized of [0,1,3]) {
 const plan=arrangeTiles(order,[true,true,false],minimized,keyboard,widget,48,8,width/ui-32,{app0:1,app1:0});
 assert.ok(plan.row<=width/ui-32);assert.equal(new Set(plan.order).size,plan.order.length);
 assert.ok(plan.x.app1<plan.x.app0);assert.equal(plan.order.includes("keyboard"),keyboard);
 assert.equal(plan.order.includes("provision"),widget>0);
 const tiles=plan.order.map(k=>k.startsWith("app")?{kind:"icon",app_id:k}:
    k.startsWith("min")?{kind:"minimized",address:"0x"+(Number(k.slice(3))+1)}:{kind:k});
 const geo=computeOutputGeometry({ui,monX:-width,monY:35,screenLogicalW:width,screenLogicalH:768,
            edgeMargin:8,dockHeight:56,rowPlan:plan,tiles});
 assert.equal(geo.minimized.length,minimized);
 for(const icon of geo.icons)assert.ok(Math.abs(icon.rect[0]-(geo.dock_rect[0]+(8+plan.x[icon.app_id])*ui))<=1);
}
"""
        subprocess.run(["node", "-"], input=js, text=True, check=True, timeout=10)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
