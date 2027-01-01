#!/usr/bin/env python3
# AI-hint: Checks the compositor patch that tells X11 apps the text size of a scaled screen: registration, when it runs, and the rewriting of the X resources compiled on its own.
# AI-related: usr/share/mios/hyprland/patches/hyprland-xwayland-text-size.patch, usr/share/mios/mios.toml [desktop.hyprland.config.xwayland].force_zero_scaling, src/mios-rs/miosd/src/placement.rs
"""X11 apps on a scaled screen: Xft.dpi follows the largest scale, other resources stay."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "usr/share/mios/hyprland/patches/hyprland-xwayland-text-size.patch"
PATCH = (ROOT / NAME).read_text(encoding="utf-8")
ADDED = "\n".join(l[1:] for l in PATCH.splitlines() if l.startswith("+") and not l.startswith("+++"))
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["desktop"]["hyprland"]


class TextSize(unittest.TestCase):
    def test_registered_with_the_compositor_patches(self):
        self.assertIn(NAME, SSOT["compositor"]["patches"])
        self.assertIsInstance(SSOT["config"]["xwayland"]["force_zero_scaling"], bool)

    def test_runs_when_xwayland_starts_and_when_outputs_change(self):
        self.assertEqual(ADDED.count("updateTextSize();"), 3, "declaration, start, layout")
        self.assertIn("g_pXWayland->m_wm->updateTextSize();", ADDED)

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_only_the_text_size_changes(self):
        body = re.search(r"^    std::string      resources;\n.*?^        resources \+= std::format\(.*?\n", ADDED, re.S | re.M).group(0)
        code = """#include <algorithm>
#include <cassert>
#include <format>
#include <string>
#include <string_view>
std::string rewrite(std::string_view old, int DPI) {
""" + body + """
    return resources;
}
int main() {
    assert(rewrite("", 144) == "Xft.dpi:\\t144\\n");
    assert(rewrite("", 0) == "");
    assert(rewrite("Xft.dpi:\\t96\\nXTerm*faceSize:\\t11\\n", 192) == "XTerm*faceSize:\\t11\\nXft.dpi:\\t192\\n");
    assert(rewrite("Xft.antialias:\\t1\\nXft.dpi: 120", 128) == "Xft.antialias:\\t1\\nXft.dpi:\\t128\\n");
    assert(rewrite("Xcursor.size: 24", 97) == "Xcursor.size: 24\\nXft.dpi:\\t97\\n");
    assert(rewrite("Xft.dpi:\\t144\\na: b\\n", 0) == "a: b\\n");
}
"""
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "t.cpp"
            src.write_text(code)
            subprocess.run(["g++", "-std=c++20", "-o", f"{tmp}/t", str(src)], check=True)
            subprocess.run([f"{tmp}/t"], check=True)


if __name__ == "__main__":
    unittest.main()
