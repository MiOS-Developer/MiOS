#!/usr/bin/env python3
# AI-hint: Opt-in check of a built hyprbars plugin (MIOS_HYPRBARS_SO=<hyprbars.so>): it registers the phone controls' rule and settings. The patch and settings are checked in mios-tests.
# AI-related: usr/share/mios/hyprland/patches/hyprbars-overlay.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/bindings.rs
import os
import unittest
from pathlib import Path


@unittest.skipUnless(os.environ.get("MIOS_HYPRBARS_SO"), "built plugin check (MIOS_HYPRBARS_SO=<hyprbars.so>)")
class BuiltPlugin(unittest.TestCase):
    def test_built_plugin_exports_mobile(self):
        blob = Path(os.environ["MIOS_HYPRBARS_SO"]).read_bytes()
        for s in (b"hyprbars:mobile", b"plugin:hyprbars:mobile_touch_target", b"plugin:hyprbars:mobile_menu_action"):
            self.assertIn(s, blob)
        self.assertNotIn(b"hyprbars:phone", blob)  # negative control: an unregistered name is absent


if __name__ == "__main__":
    unittest.main()
