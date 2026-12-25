#!/usr/bin/env python3
# AI-hint: Hypr3D stills mode (hypr3d-mios-stills.patch). render.stills = true gives a clean frame for screenshots and
# photography: the crosshair is hidden, and the room draws at RENDER_LAST_MOMENT over the top and overlay layers (bars,
# dock, notifications) instead of under them. Every frame of the 2026-10-22 photo shoot failed critique with the
# crosshair at the frame centre and the dock/island stamped over the 3D scene; this switch removes both.
# Opt-in: MIOS_H3D_STILLS_ON + MIOS_H3D_STILLS_OFF are two grim frames of the same 3D scene on a 1920x1080 output, taken
# with stills on and off. The stills-on frame has no crosshair at the centre and no dock or island band; the stills-off
# frame (negative control) shows both. The settings and the patch: src/mios-rs/mios-tests/src/hyprland_and_3d/room.rs.
# AI-related: usr/share/mios/hyprland/patches/hypr3d-mios-stills.patch, usr/share/mios/mios.toml
# [desktop.hyprland.hypr3d], src/mios-rs/mios-tests/src/hyprland_and_3d/room.rs
"""Hypr3D stills-mode tests."""

from __future__ import annotations

import os
import unittest

ON = os.environ.get("MIOS_H3D_STILLS_ON", "")
OFF = os.environ.get("MIOS_H3D_STILLS_OFF", "")


def luma(path):
    from PIL import Image

    return Image.open(path).convert("L")


def peak(im, box):
    return max(im.crop(box).tobytes())


@unittest.skipUnless(ON and OFF, "MIOS_H3D_STILLS_ON / MIOS_H3D_STILLS_OFF evidence frames not provided")
class Evidence(unittest.TestCase):
    def regions(self, im):
        w, h = im.size
        return {
            "crosshair": (w // 2 - 14, h // 2 - 14, w // 2 + 14, h // 2 + 14),
            "dock": (w // 2 - 300, h - 70, w // 2 + 300, h - 20),
            "island": (w // 2 - 330, 8, w // 2 + 330, 34),
        }

    def test_stills_frame_is_clean(self):
        im = luma(ON)
        r = self.regions(im)
        self.assertLess(peak(im, r["crosshair"]), 200, "no white crosshair at the centre")
        self.assertLess(peak(im, r["dock"]), 200, "no dock icons over the scene")
        self.assertLess(peak(im, r["island"]), 200, "no status-island text over the scene")

    def test_negative_normal_frame_shows_crosshair_and_bars(self):
        im = luma(OFF)
        r = self.regions(im)
        self.assertGreaterEqual(peak(im, r["crosshair"]), 240, "the crosshair is drawn without stills")
        self.assertGreaterEqual(peak(im, r["dock"]), 200, "the dock draws over the room without stills")


if __name__ == "__main__":
    unittest.main(verbosity=2)
