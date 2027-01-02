#!/usr/bin/env python3
# AI-hint: Checks the library patch that lets a nested session draw the pixels its host asks for: registration, the two protocols it needs, unchanged behaviour without them, and the size rules compiled on their own.
# AI-related: usr/share/mios/hyprland/patches/aquamarine-mios-density.patch, usr/share/mios/mios.toml [desktop.hyprland.compositor].library_patches, tools/native/mios-gen/src/hyprland_build.rs, tools/native/mios-gen/src/nested_session.rs
"""A nested session's pixels and its place in the host's window."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "usr/share/mios/hyprland/patches/aquamarine-mios-density.patch"
PATCH = (ROOT / NAME).read_text(encoding="utf-8")
ADDED = "\n".join(l[1:] for l in PATCH.splitlines() if l.startswith("+") and not l.startswith("+++"))
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["desktop"]


def function(name):
    return re.search(rf"^\S+ Aquamarine::CWaylandOutput::{name}\(.*?^}}", ADDED, re.S | re.M).group(0).replace("Aquamarine::CWaylandOutput::", "")


class Density(unittest.TestCase):
    def test_registered_for_the_library_the_compositor_carries(self):
        compositor = SSOT["hyprland"]["compositor"]
        self.assertEqual(compositor["library_patches"], {"aquamarine": [NAME]})
        self.assertGreaterEqual(int(compositor["release_tag"].removeprefix("mios")), 18)
        # a stored build must not outlive a changed patch
        from_ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["build"]["bake_cache"]["units"]["hyprland"]["inputs_from"]
        self.assertIn("desktop.hyprland.compositor.library_patches.aquamarine", from_ssot)

    def test_both_protocols_are_generated_and_needed(self):
        for protocol in ('"stable/viewporter" "viewporter"', '"staging/fractional-scale" "fractional-scale-v1"'):
            self.assertIn(f"protocolnew({protocol} false)", ADDED)
        self.assertIn("if (backend->waylandState.viewporter && backend->waylandState.fractionalScale) {", ADDED)

    def test_consumers_need_no_new_generated_header(self):
        header = PATCH.split("diff --git a/include/aquamarine/backend/Wayland.hpp", 1)[1].split("diff --git", 1)[0]
        self.assertNotIn("+#include", header)
        self.assertIn("+class CCWpViewport;", header)

    def test_nested_sessions_have_a_canvas_above_one(self):
        canvas = next(c for c in SSOT["hyprland"]["resample"]["canvases"] if c["match"]["class"] == "^aquamarine$")
        self.assertGreater(canvas["scale"], 1)

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_sizes(self):
        code = """
#include <algorithm>
#include <cassert>
#include <cmath>
#include <cstdint>
#include <initializer_list>
struct Vector2D {
    double x = 0, y = 0;
    bool operator==(const Vector2D& o) const = default;
    Vector2D operator*(double f) const { return {x * f, y * f}; }
    Vector2D operator/(double f) const { return {x / f, y / f}; }
    Vector2D round() const { return {std::round(x), std::round(y)}; }
};
struct Mode { Vector2D pixelSize; };
struct Modes { Mode m; Mode* front() { return &m; } } modes;
Vector2D physicalSize;
struct {
    bool viewport = false;
    Vector2D pendingSize;
    uint32_t scale120 = 120;
    struct { Vector2D pixels, logical; } mode, lastMode;
} waylandState;
""" + "\n".join(function(f).replace(") const {", ") {") for f in ("density", "logicalSize", "updateMode")) + """
int main() {
    // without the protocols a pixel is a logical pixel, whatever the host's scale
    waylandState.pendingSize = {1281, 801};
    waylandState.scale120    = 180;
    updateMode();
    assert((modes.m.pixelSize == Vector2D{1281, 801}) && physicalSize == Vector2D{});
    assert((logicalSize({1281, 801}) == Vector2D{1281, 801}) && (logicalSize({640, 480}) == Vector2D{640, 480}));

    waylandState.viewport = true;
    for (uint32_t k : {40, 80, 120, 121, 150, 181, 240, 360, 480}) {
        for (Vector2D window : {Vector2D{1281, 801}, Vector2D{640, 480}, Vector2D{2559, 1439}, Vector2D{1, 1}}) {
            const Vector2D before = modes.m.pixelSize, place = waylandState.mode.logical;
            waylandState.scale120 = k, waylandState.pendingSize = window;
            updateMode();
            const Vector2D now = modes.m.pixelSize;
            assert(now.x >= 1 && now.y >= 1 && std::abs(now.x - std::max(1.0, window.x * k / 120)) <= 0.5);
            assert(logicalSize(now) == window); // the window exactly, never a pixel less
            if (!(before == now))
                assert(logicalSize(before) == place); // a frame drawn before the change keeps its place
        }
    }
    // a mode the session chose itself
    waylandState.scale120 = 180, waylandState.pendingSize = {1280, 800};
    updateMode();
    assert((logicalSize({960, 600}) == Vector2D{640, 400}));
    assert(std::abs(physicalSize.x - 338.67) < 0.01);
}
"""
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "t.cpp"
            src.write_text(code)
            subprocess.run(["g++", "-std=c++20", "-o", f"{tmp}/t", str(src)], check=True)
            subprocess.run([f"{tmp}/t"], check=True)


if __name__ == "__main__":
    unittest.main()
