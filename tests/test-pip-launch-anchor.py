#!/usr/bin/env python3
# AI-hint: Resolution-aware PiP launch anchor and no-focus rules: 1080p/1440p/4K right-rail placement from logical output size, nested desktop keeps no_initial_focus without opening extra monitor windows, browser PiP does not take desktop focus.
# AI-related: tools/native/mios-pip-gravity/src/gravity.rs, tools/native/mios-pip-gravity/src/window.rs, usr/share/mios/mios.toml [desktop.hyprland].window_rules, usr/share/mios/hyprland/hyprland.lua
"""PiP geometry stays anchored across resolutions and does not steal focus."""

from __future__ import annotations

from pathlib import Path
import tomllib
import unittest

ROOT = Path(__file__).resolve().parent.parent
GRAVITY = ROOT / "tools/native/mios-pip-gravity/src/gravity.rs"
WINDOW = ROOT / "tools/native/mios-pip-gravity/src/window.rs"
LUA = ROOT / "usr/share/mios/hyprland/hyprland.lua"
SSOT = ROOT / "usr/share/mios/mios.toml"


def flank_width(monitor_width: float, opening_width: float, margin: float) -> float:
    return max((monitor_width - opening_width) / 2.0 - 2.0 * margin, 0.0)


def launch_anchor(mw: float, mh: float, width: float, height: float, margin: float) -> tuple[float, float]:
    if mh > mw:
        x, y = margin, margin
    else:
        x, y = mw - margin - width, margin
    x = min(max(x, 0.0), max(mw - width, 0.0))
    y = min(max(y, 0.0), max(mh - height, 0.0))
    return x, y


class TestPipLaunchAnchor(unittest.TestCase):
    def test_source_places_pip_on_enter(self):
        gravity = GRAVITY.read_text(encoding="utf-8")
        window = WINDOW.read_text(encoding="utf-8")
        self.assertIn("pub fn launch_anchor", gravity)
        self.assertIn("launch_anchor_is_resolution_aware_and_stays_on_the_rail", gravity)
        self.assertIn("window::plan", (ROOT / "tools/native/mios-pip-gravity/src/main.rs").read_text(encoding="utf-8"))
        self.assertIn("hl.dsp.window.move", window)
        self.assertIn("x={x},y={y}", window)

    def test_anchor_scales_with_1080p_1440p_and_4k(self):
        margin = 8.0
        for mw, mh in ((1920.0, 1080.0), (2560.0, 1440.0), (3840.0, 2160.0)):
            width = max(flank_width(mw, mw * 0.5, margin), 160.0)
            height = width * 9.0 / 16.0
            x, y = launch_anchor(mw, mh, width, height, margin)
            self.assertAlmostEqual(x + width + margin, mw)
            self.assertAlmostEqual(y, margin)
            self.assertGreaterEqual(x, 0.0)
            self.assertLessEqual(x + width, mw)
            self.assertLessEqual(y + height, mh)
        x, y = launch_anchor(1080.0, 1920.0, 240.0, 426.0, 8.0)
        self.assertEqual((x, y), (8.0, 8.0))

    def test_window_rules_keep_pip_from_taking_focus_at_any_resolution(self):
        data = tomllib.loads(SSOT.read_text(encoding="utf-8"))
        rules = {r["name"]: r for r in data["desktop"]["hyprland"]["window_rules"]}
        nested = rules["mios-nested-desktop"]
        self.assertTrue(nested["no_initial_focus"])
        self.assertFalse(nested["focus_on_activate"])
        self.assertNotIn("no_focus", nested)
        managed = rules["mios-managed-pip-aspect"]
        self.assertTrue(managed["no_initial_focus"])
        for name in ("mios-browser-pip", "mios-chromium-pip"):
            rule = rules[name]
            self.assertTrue(rule["no_focus"])
            self.assertTrue(rule["no_initial_focus"])
            self.assertIn("monitor_w*", rule["size"])
            self.assertIn("monitor_h*", rule["move"])
            self.assertNotIn("1920", rule["move"])
            self.assertNotIn("1080", rule["move"])

    def test_lua_projection_carries_the_same_focus_and_resolution_rules(self):
        lua = LUA.read_text(encoding="utf-8")
        self.assertIn('["name"] = "mios-nested-desktop"', lua)
        self.assertIn('["no_initial_focus"] = true', lua)
        self.assertIn('["name"] = "mios-browser-pip"', lua)
        self.assertIn('["no_focus"] = true', lua)
        self.assertIn("monitor_w*0.75 monitor_h*0.68", lua)
        self.assertNotIn("mios mon", lua)

    def test_does_not_open_duplicate_system_monitor_windows(self):
        nested = (ROOT / "tools/native/mios-gen/src/nested_session.rs").read_text(encoding="utf-8")
        self.assertNotIn("MiOS System Monitor", nested)
        self.assertIn("no_initial_focus", SSOT.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
