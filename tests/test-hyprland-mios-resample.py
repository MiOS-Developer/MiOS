#!/usr/bin/env python3
# AI-hint: Checks the compositor patch that filters windows drawn at another size than their picture: registration, the packaged shader it loads, its uniforms, the guarded configuration, and the size rules on their own.
# AI-related: usr/share/mios/hyprland/patches/hyprland-mios-resample.patch, usr/share/mios/hyprland/resampler/resample.glsl, usr/share/mios/mios.toml [desktop.hyprland.resample]
"""The MiOS resampler in the compositor: one shader file, one setting, one window rule."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
NAME = "usr/share/mios/hyprland/patches/hyprland-mios-resample.patch"
PATCH = (ROOT / NAME).read_text(encoding="utf-8")
ADDED = "\n".join(l[1:] for l in PATCH.splitlines() if l.startswith("+") and not l.startswith("+++"))
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["desktop"]["hyprland"]
LUA = (ROOT / "usr/share/mios/hyprland/hyprland.lua").read_text(encoding="utf-8")


def function(name):
    return re.search(rf"^    inline \S+ +{name}\(.*?^    \}}", ADDED, re.S | re.M).group(0)


class Resample(unittest.TestCase):
    def test_comes_after_the_patches_it_builds_on(self):
        patches = SSOT["compositor"]["patches"]
        self.assertGreater(patches.index(NAME), patches.index("usr/share/mios/hyprland/patches/hyprland-shaderglass.patch"))
        self.assertGreaterEqual(int(SSOT["compositor"]["release_tag"].removeprefix("mios")), 17)

    def test_loads_the_packaged_shader(self):
        asset = re.search(r'ASSET\s*= "/([^"]+)"', ADDED).group(1)
        shader = ROOT / asset
        entry = re.search(r'contains\("([^"]+)"\)', ADDED).group(1)
        self.assertIn(entry, shader.read_text(encoding="utf-8"))
        self.assertLess(shader.stat().st_size, int(re.search(r"resampleStat\.st_size <= (\d+)", ADDED).group(1)))
        include = re.search(r'INCLUDE\s*= "([^"]+)"', ADDED).group(1)
        self.assertIn(f'#include "{include}"', ADDED)

    def test_every_uniform_of_the_shader_is_set(self):
        declared = re.findall(r"^uniform \w+\s+(\w+);", ADDED, re.M)
        self.assertEqual(len(declared), 2)
        for name in declared:
            self.assertIn(f'uniform("{name}")', ADDED)

    def test_the_new_shader_flag_fits_its_type(self):
        # the sixteen bits of the original type are all taken
        self.assertIn("SH_FEAT_MIOS_RESAMPLE     = (1u << 16)", ADDED)
        self.assertIn("using ShaderFeatureFlags = uint32_t;", ADDED)
        self.assertIn("enum ePreparedFragmentShaderFeature : uint32_t {", ADDED)

    def test_an_older_compositor_gets_neither_the_setting_nor_the_rules(self):
        block = re.search(r"mios_state\.resample = pcall\(hl\.config, .*?\nif mios_state\.resample then\n(.*?)\nend\n", LUA, re.S)
        self.assertIn('["render"] = {["mios_resample"] = 2}', block.group(0))
        self.assertEqual(block.group(1).count("render_scale"), len(SSOT["resample"]["canvases"]))
        self.assertEqual(LUA.count("render_scale"), block.group(1).count("render_scale"))
        self.assertIn('"render:mios_resample"', ADDED)
        self.assertIn('registerEffect("render_scale")', ADDED)

    def test_full_screen_windows_keep_the_outputs_resolution(self):
        for canvas in SSOT["resample"]["canvases"]:
            self.assertIs(canvas["match"].get("fullscreen"), False, canvas["name"])

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_every_scale_covers_the_screen(self):
        self.assertEqual(len(re.findall(r"m_size            = coveringSize\(xfmd / m_scale\);", ADDED)), 2)
        rule = re.search(r"^static Vector2D coveringSize\(.*?^}", ADDED, re.S | re.M).group(0)
        code = """#include <cassert>
#include <initializer_list>
#include <cmath>
struct Vector2D { double x, y; };
""" + rule + """
int main() {
    for (double px : {224, 240, 320, 480, 576, 640, 720, 768, 1024, 1080, 1200, 1440, 1920, 2160, 2560, 3440, 3840, 4320, 7680})
        for (int k = 40; k <= 480; ++k) {
            const float scale = k / 120.0; // as CMonitor::m_scale
            const double n = coveringSize({px / scale, 1}).x;
            assert(n == std::floor(n) && n * scale > px - 0.05 && (n - 1) * scale < px);
            if (int(px) * 120 % k == 0)
                assert(n == px * 120 / k); // a whole logical size stays what it was
        }
}
"""
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "t.cpp"
            src.write_text(code)
            subprocess.run(["g++", "-std=c++20", "-o", f"{tmp}/t", str(src)], check=True)
            subprocess.run([f"{tmp}/t"], check=True)

    @unittest.skipUnless(shutil.which("g++"), "needs g++")
    def test_size_rules(self):
        code = "#include <algorithm>\n#include <cassert>\n#include <cmath>\nstruct Vector2D { double x, y; };\n" + function("differs") + "\n" + function("reach") + """
int main() {
    assert(!differs({2560, 1440}, {2560, 1440}));
    assert(!differs({1706.6, 960}, {1707, 960}));
    assert(differs({1707, 960}, {2560, 1440}));
    assert(differs({3840, 2160}, {2560, 1440}));
    assert(!differs({0, 0}, {100, 100}));
    assert(!differs({1, 400}, {1, 200}));
    // four texels across, and the whole area once the picture shrinks
    assert(reach({1, 1}) == 2 && reach({1.5, 1.5}) == 3 && reach({0.5, 0.5}) == 2);
    assert(reach({1, 3}) == 4 && reach({400, 1}) == 16);
}
"""
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / "t.cpp"
            src.write_text(code)
            subprocess.run(["g++", "-std=c++20", "-o", f"{tmp}/t", str(src)], check=True)
            subprocess.run([f"{tmp}/t"], check=True)


if __name__ == "__main__":
    unittest.main()
