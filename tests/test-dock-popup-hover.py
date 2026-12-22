#!/usr/bin/env python3
"""Dock and top bar popups: no show/hide loop under a still pointer, touch-sized controls, grouped by feature.

A popup that grows out of its trigger (Emerge.qml) used to take the pointer over the trigger: the trigger lost its
hover, the popup closed, the trigger got the pointer back and opened it again. Each such popup's input mask now
subtracts the trigger's rectangle. Static controls, each with a planted negative.
"""
import pathlib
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
        self.assertEqual(len(dock), 2, "the hover preview and the right-click menu")
        for block in melt + dock:
            self.assertTrue(leaves_trigger(block), block)

    def test_planted_whole_glass_mask_is_detected(self):
        self.assertFalse(leaves_trigger("mask: QS.Region { item: emerge.glass }"))

    def test_same_app_hover_keeps_the_open_preview(self):
        src = strip((QS / "DockPopup.qml").read_text(encoding="utf-8"))
        show = src[src.index("function showPreview"):src.index("function scheduleHidePreview")]
        guard = show.index("previewEntry === opts.entry")
        self.assertLess(guard, show.index("previewOpen = true"))
        self.assertLess(guard, show.index("menuOpen = false"))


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
        self.assertRegex(self.src, r"cardWidth:\s*DockConfig\.previewCardWidth")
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
        lamp = self.src[self.src.index("kind: \"icon\""):self.src.index("kind: \"phone\"")]
        self.assertNotIn("hoverMagScale", lamp, "the published lamp rects must not follow hover")
        self.assertRegex(self.src, r"hoverMagScale:\s*DockConfig\.hoverScale")

    def test_planted_tile_scale_is_detected(self):
        planted = "id: appTile\n width: 1\n scale: tileMouse.containsMouse ? 1.15 : 1\n GlassSurface {"
        head = planted[:planted.index("GlassSurface")]
        self.assertRegex(head, r"\bscale:")


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
