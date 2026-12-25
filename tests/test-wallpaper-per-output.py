#!/usr/bin/env python3
# AI-hint: Opt-in check (MIOS_LIVE_WALLPAPER_TEST=1) in a running Hyprland session: a headless output added later gets exactly one mios-wallpaper layer. The host files are checked in mios-tests.
# AI-related: usr/share/mios/wallpaper/Host.qml, usr/lib/systemd/user/mios-wallpaper.service, src/mios-rs/mios-tests/src/hyprland_and_3d/bindings.rs
from __future__ import annotations

import json
import os
import subprocess
import time
import unittest


def _hc(*args: str) -> str:
    return subprocess.run(["hyprctl", *args], capture_output=True, text=True, timeout=10).stdout


def _wallpaper_layers() -> dict[str, int]:
    out: dict[str, int] = {}
    for mon, v in json.loads(_hc("-j", "layers")).items():
        for level in v["levels"].values():
            for layer in level:
                if layer["namespace"] == "mios-wallpaper":
                    out[mon] = out.get(mon, 0) + 1
    return out


def _monitors() -> list[str]:
    return [m["name"] for m in json.loads(_hc("-j", "monitors"))]


@unittest.skipUnless(os.environ.get("MIOS_LIVE_WALLPAPER_TEST") == "1", "live session test (MIOS_LIVE_WALLPAPER_TEST=1)")
class LiveSession(unittest.TestCase):
    OUT = "MIOS-WPTEST"

    def test_hot_added_output_gets_exactly_one_layer(self):
        before = _monitors()
        self.assertNotIn(self.OUT, before)
        # Baseline: one layer per existing output, none for the output not yet added.
        self.assertEqual(_wallpaper_layers(), {m: 1 for m in before})
        _hc("output", "create", "headless", self.OUT)
        try:
            for _ in range(40):
                time.sleep(0.25)
                if _wallpaper_layers().get(self.OUT):
                    break
            time.sleep(1)
            self.assertEqual(_wallpaper_layers(), {m: 1 for m in before + [self.OUT]})
        finally:
            _hc("output", "remove", self.OUT)
            for _ in range(40):
                time.sleep(0.25)
                if self.OUT not in _monitors():
                    break
        time.sleep(1)
        self.assertEqual(_wallpaper_layers(), {m: 1 for m in before})


if __name__ == "__main__":
    unittest.main()
