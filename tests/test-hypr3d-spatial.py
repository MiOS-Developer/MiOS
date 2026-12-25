#!/usr/bin/env python3
# AI-hint: LIVE: the running 3D room's own status file reports the thin glass slabs and at most four glass snapshots.
# AI-related: usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch, usr/share/mios/hyprland/patches/hypr3d-mios-frame-rate.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/room.rs
"""Live Hypr3D status: slab depth and glass snapshot count."""

import os
import re
import unittest

STATUS_FILE = "/tmp/hypr3d-status.txt"


@unittest.skipUnless(os.path.exists(STATUS_FILE), f"{STATUS_FILE} not found (no 3D room has run)")
class LiveStatus(unittest.TestCase):
    def test_live_telemetry_status(self):
        with open(STATUS_FILE, encoding="utf-8", errors="replace") as f:
            status = f.read()
        depths = re.findall(r" depth=([0-9.]+)", status)
        slots = re.findall(r"glassSlots=([0-9]+)", status)
        if not depths and not slots:
            self.skipTest("no window has been drawn in the room yet")
        if depths:  # a slab grows from nothing while its window opens
            self.assertAlmostEqual(max(map(float, depths)), 0.008, places=3)
        if slots:
            self.assertLessEqual(int(slots[-1]), 4)


if __name__ == "__main__":
    unittest.main()
