#!/usr/bin/env python3
# AI-hint: Unit tests for MiOS Libei synthetic input injector.
# AI-doc: usr/share/doc/mios/manual/tests.md
import unittest
import sys
import os

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "ui"))
from libei_input import LibeiInputInjector, normalize_0_1000_coordinates

class TestLibeiInputInjector(unittest.TestCase):
    def setUp(self):
        self.injector = LibeiInputInjector(display_width=1920, display_height=1080, dry_run=True)

    def test_normalize_normalized_coordinates(self):
        px, py = self.injector.normalize_coordinates(0.5, 0.5)
        self.assertEqual(px, 960)
        self.assertEqual(py, 540)

    def test_normalize_absolute_and_clamped_coordinates(self):
        px, py = self.injector.normalize_coordinates(500, 300)
        self.assertEqual(px, 500)
        self.assertEqual(py, 300)

        # Clamping out-of-bounds
        px, py = self.injector.normalize_coordinates(2500, -100)
        self.assertEqual(px, 1919)
        self.assertEqual(py, 0)

    def test_grid_points_land_on_the_chosen_monitor(self):
        monitors = [
            {"id": 0, "width": 1920, "height": 1080, "x": 0, "y": 0, "scale": 1.0, "focused": False},
            {"id": 1, "width": 2560, "height": 1440, "x": 1920, "y": 0, "scale": 1.25, "focused": True},
        ]
        for x, y, display, rows, want in (
            (500, 500, None, [], (960, 540)),
            (500, 500, 1, monitors, (2944, 576)),
            (0, 0, 0, monitors, (0, 0)),
            (1000, 1000, 0, monitors, (1920, 1080)),
        ):
            self.assertEqual(normalize_0_1000_coordinates(x, y, display_id=display, monitors=rows), want)
        for x, y in ((-100, 1500), (1001, 500), (500, -1), (-50, -50), (1500, 2000)):
            with self.assertRaisesRegex(ValueError, r"Coordinates out of bounds: .*\[0, 1000\]"):
                normalize_0_1000_coordinates(x, y)

    def test_emit_click_dry_run(self):
        res = self.injector.emit_click(0.25, 0.75, button="BTN_RIGHT")
        self.assertEqual(res["status"], "dry_run")
        self.assertEqual(res["button"], "BTN_RIGHT")
        self.assertEqual(res["coordinates"]["x"], 480)
        self.assertEqual(res["coordinates"]["y"], 810)
        self.assertTrue(res["ripple_animated"])

    def test_emit_type_dry_run(self):
        res = self.injector.emit_type("git status")
        self.assertEqual(res["status"], "dry_run")
        self.assertEqual(res["text_length"], 10)

if __name__ == "__main__":
    unittest.main()
