#!/usr/bin/env python3
# AI-hint: Source regression for the verified Forza Horizon 6 fullscreen companion: same-size untitled stack is lowered without focus steal; dialogs, transients, size mismatches, freeze/crash recovery, zram reclaim, and controller capture stay separate.
# AI-related: src/mios-rs/miosd/src/placement.rs, usr/libexec/mios/mios-gamemode-helper, usr/libexec/mios/mios-gamemode-watch
"""Forza companion covering is a stacking bug, not a freeze, memory, or input bug."""

from __future__ import annotations

from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
PLACEMENT = ROOT / "src/mios-rs/miosd/src/placement.rs"
HELPER = ROOT / "usr/libexec/mios/mios-gamemode-helper"
WATCH = ROOT / "usr/libexec/mios/mios-gamemode-watch"


class TestForzaCompanionStack(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.placement = PLACEMENT.read_text(encoding="utf-8")
        cls.helper = HELPER.read_text(encoding="utf-8")
        cls.watch = WATCH.read_text(encoding="utf-8")

    def test_lowers_only_the_verified_same_size_fullscreen_companion(self):
        self.assertIn("fn forza_pair", self.placement)
        self.assertIn("geom_of(companion)? != g", self.placement)
        self.assertIn('fullscreen").and_then(Json::as_i64) != Some(mode)', self.placement)
        self.assertIn('(companion, "", 0)', self.placement)
        self.assertIn("lowered verified Forza companion", self.placement)
        self.assertIn("alter_zorder({mode='bottom'", self.placement)

    def test_dialogs_and_transients_are_not_companions(self):
        self.assertIn("WM_TRANSIENT_FOR", self.placement)
        self.assertIn("_NET_WM_STATE_MODAL", self.placement)
        self.assertIn("forza_x11_role", self.placement)
        self.assertIn('title", serde_json::json!("Sign in")', self.placement)
        self.assertIn("must block lowering", self.placement)

    def test_lowering_does_not_steal_focus(self):
        lua = re.search(r"fn forza_lower_lua\(address: &str\) -> String \{(.+?)\n\}", self.placement, re.S)
        self.assertIsNotNone(lua)
        body = lua.group(1)
        self.assertIn("alter_zorder", body)
        self.assertNotIn("focus", body)
        self.assertNotIn("dsp.focus", body)

    def test_companion_covering_is_not_freeze_or_crash_recovery(self):
        tick = re.search(r"fn tick\(&mut self\) -> Result<\(\), String> \{(.+?)fn ", self.placement, re.S)
        self.assertIsNotNone(tick)
        body = tick.group(1)
        self.assertIn("lower_forza_companion", body)
        self.assertNotIn("drop_caches", body)
        self.assertNotIn("compact_memory", body)
        self.assertNotIn("reboot", body.lower())

    def test_companion_path_does_not_touch_zram_or_controllers(self):
        forza = self.placement[self.placement.index("const FORZA_CLASS"): self.placement.index("fn geom_of")]
        for needle in ("zram", "drop_caches", "/dev/input", "EVIOCGRAB", "controller"):
            self.assertNotIn(needle, forza)

    def test_source_guard_keeps_strict_identity_checks(self):
        self.assertIn("Strict, uncached identity check for the Forza stack fix", self.placement)
        self.assertIn('b"steam_app_2483190\\0steam_app_2483190\\0"', self.placement)
        self.assertIn("pair.pid", self.placement)
        self.assertIn("forza_windows", self.placement)

    def test_gamemode_source_does_not_capture_controllers(self):
        for text in (self.helper, self.watch):
            self.assertNotIn("EVIOCGRAB", text)
            self.assertNotIn("/dev/input/event", text)
            self.assertNotIn("uinput", text)


if __name__ == "__main__":
    unittest.main()
