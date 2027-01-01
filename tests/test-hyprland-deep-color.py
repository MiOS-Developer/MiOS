#!/usr/bin/env python3
# AI-hint: Checks the compositor patch that lets a monitor rule ask for 12 or 16 bits per channel: depth parsing, the fallback order and an unchanged plugin layout.
# AI-related: usr/share/mios/hyprland/patches/hyprland-deep-color.patch, usr/share/mios/mios.toml [desktop.hyprland.compositor]
"""A 12-bit output rule: depth parsing, fallback order and plugin layout."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "usr/share/mios/hyprland/patches/hyprland-deep-color.patch"
PATCH = (ROOT / NAME).read_text(encoding="utf-8")
ADDED = "\n".join(l[1:] for l in PATCH.splitlines() if l.startswith("+") and not l.startswith("+++"))


class DeepColor(unittest.TestCase):
    def test_registered_in_the_compositor_series(self):
        toml = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.assertIn(NAME, toml["desktop"]["hyprland"]["compositor"]["patches"])

    def test_falls_back_to_ten_then_eight_bits(self):
        order = [ADDED.index(s) for s in ("trySetFormat(formats16bit)", "setMaxBpc(10)", "trySetFormat(formats10bit)", "setMaxBpc(8)")]
        self.assertEqual(order, sorted(order))

    def test_new_field_sits_after_the_one_byte_fields(self):
        # Hyprland plugins are built against this struct; the field must use padding, not move its neighbours.
        hunk = PATCH.split("MonitorRule.hpp\n", 1)[1].split("diff --git", 1)[0]
        self.assertRegex(hunk, r"m_sdrEotf[^\n]*\n\+\s+uint8_t\s+m_maxBpc")

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_hyprctl_names_the_formats_mios_displays_reads(self):
        # an unnamed format prints as "Invalid", which reads back as 8 bits and undoes the choice
        table = PATCH.split("diff --git a/src/ipc/s1/Commands.cpp", 1)[1].split("diff --git", 1)[0]
        reader = (ROOT / "tools/native/mios-displays/src/model.rs").read_text(encoding="utf-8")
        for name in ("XBGR16161616", "XRGB16161616"):
            self.assertIn(f'+        case DRM_FORMAT_{name}: return "{name}";', table)
            self.assertIn(f'"{name}"', reader)

    def test_only_real_depths_are_accepted(self):
        body = re.search(r"void CMonitorRule::setBitdepth.*?\n\}", ADDED, re.S).group(0).replace("CMonitorRule::", "")
        code = "#include <cassert>\n#include <cstdint>\n#include <initializer_list>\nint m_maxBpc; bool m_enable10bit;\n" + body + """
int main() {
    for (int64_t d : {10, 12, 16}) { setBitdepth(d); assert(m_maxBpc == d && m_enable10bit); }
    for (int64_t d : {-1, 0, 8, 11, 14, 268}) { setBitdepth(d); assert(m_maxBpc == 8 && !m_enable10bit); }
}
"""
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "t.cpp"
            src.write_text(code)
            subprocess.run(["g++", "-std=c++20", "-o", f"{tmp}/t", str(src)], check=True)
            subprocess.run([f"{tmp}/t"], check=True)


if __name__ == "__main__":
    unittest.main()
