#!/usr/bin/env python3
# AI-hint: Pure-math regression for Hypr3D buildEnterMorph (fresh-window branch): the room placement of
#   tiled 2D windows must project back to the same on-screen rectangles. Models the pinhole mapping in
#   src/main.cpp (dir = FWD + RIGHT*xRatio + UP*yRatio, dist = baseDist + layer*STEP_Z, 1:1 at baseDist).
# AI-related: usr/share/mios/hyprland/patches/hypr3d-mios-enter-morph-scale.patch, tests/test-hyprbars-overlay.py
import unittest
from pathlib import Path

MON_W, MON_H = 2560.0, 1440.0
BASE_DIST, STEP_Z = 0.55, 0.02


def tiles():
    # three tiled windows that tile the monitor edge to edge: x, y, w, h
    return [(0, 0, 1280, 1440), (1280, 0, 1280, 720), (1280, 720, 1280, 720)]


def project(box, layer, compensate):
    """On-screen rect (px, monitor-centred) of a window placed by the enter morph at stacking layer
    `layer`; the near-distance floor and stacking must not shrink the client."""
    x, y, w, h = box
    cx, cy = (x + w / 2 - MON_W / 2), (y + h / 2 - MON_H / 2)
    dist = max(0.6, BASE_DIST) + layer * STEP_Z
    m = dist / BASE_DIST if compensate else 1.0
    k = BASE_DIST / dist  # apparent px per world unit falls as 1/dist; 1:1 at BASE_DIST
    ow, oh = w * m * k, h * m * k
    return (cx - ow / 2, cy - oh / 2, ow, oh)


def max_error(compensate):
    """Max deviation of the projection from the 2D layout about the centre."""
    err = 0.0
    for layer, box in enumerate(tiles()):
        x, y, w, h = box
        want = ((x - MON_W / 2), (y - MON_H / 2), w, h)
        # new behaviour: tiles never overlap, so the group is coplanar (stack depth 0); the old
        # per-window radial stagger (layer = tile index) is the negative control
        got = project(box, 0 if compensate else layer, compensate)
        err = max(err, *(abs(a - b) for a, b in zip(want, got)))
    return err


class EnterMorphScale(unittest.TestCase):
    def test_uncompensated_breaks_tiling(self):  # negative control: old behaviour
        self.assertGreater(max_error(False), 5.0)

    def test_compensated_preserves_tiling(self):  # fixed behaviour
        self.assertLess(max_error(True), 0.01)

    def test_existing_layout_ignores_spawn_limits_and_stale_room_extents(self):
        patch = (Path(__file__).resolve().parents[1] / "usr/share/mios/hyprland/patches" /
                 "hypr3d-mios-glass-snapshot-scope.patch").read_text()
        live = patch.split("+            const bool liveClient =", 1)[1].split(";", 1)[0]
        self.assertNotIn("floating", live)
        self.assertIn("!info.isLayer && !info.attached", live)
        self.assertIn("+                MW.roomPose.box = MW.boxRoom;", patch)
        self.assertIn("+    constexpr float groupS = 1.0f;", patch)
        self.assertIn("+            const float m      = (D1 + delta) / reference;", patch)
        for box in tiles() + [(800, 360, 960, 690), (0, 0, 480, 600)]:
            for layer in (0, 1, 4):
                _, _, w, h = project(box, layer, True)
                self.assertAlmostEqual(w, box[2])
                self.assertAlmostEqual(h, box[3])


if __name__ == "__main__":
    unittest.main()
