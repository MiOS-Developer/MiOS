#!/usr/bin/env python3
# AI-hint: WBRAND-02 -- [theme.matugen] derives the Linux palette from the same SSOT accent/wallpaper as Windows.
# AI-related: usr/share/mios/mios.toml [theme.matugen], [colors].accent, [branding].wallpaper
import re, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def resolve(ssot, dotted):
    node = ssot
    for part in dotted.split("."):
        node = node[part]
    return node


def render_config(ssot):
    """The matugen config the section describes (stdlib reference renderer)."""
    m = ssot["theme"]["matugen"]
    return {
        "source_color": resolve(ssot, m["source_color_ref"]),
        "source_image": resolve(ssot, m["source_image_ref"]),
        "openrgb_color": resolve(ssot, m["openrgb_color_ref"]),
        "outputs": m["outputs"],
    }


class MatugenPalette(unittest.TestCase):
    def setUp(self):
        self.m = SSOT["theme"].get("matugen")
        self.assertIsNotNone(self.m, "[theme.matugen] missing")

    def test_refs_resolve_to_ssot(self):
        for k in ("source_color_ref", "source_image_ref", "openrgb_color_ref", "mode_ref"):
            resolve(SSOT, self.m[k])

    def test_single_accent_source(self):
        cfg = render_config(SSOT)
        self.assertEqual(cfg["source_color"], SSOT["colors"]["accent"])
        self.assertEqual(cfg["openrgb_color"], cfg["source_color"])
        self.assertRegex(cfg["source_color"], r"^#[0-9A-Fa-f]{6}$")
        for key, val in self.m.items():
            if isinstance(val, str) and key not in ("source_color_ref", "openrgb_color_ref"):
                self.assertNotRegex(val, r"#[0-9A-Fa-f]{6}", f"{key} carries a second colour literal")

    def test_accent_edit_reflows_every_output(self):
        edited = {**SSOT, "colors": {**SSOT["colors"], "accent": "#123456"}}
        cfg = render_config(edited)
        self.assertEqual((cfg["source_color"], cfg["openrgb_color"]), ("#123456", "#123456"))
        self.assertEqual(set(self.m["regenerate_on"]), {"colors.accent", "branding.wallpaper"})

    def test_outputs_cover_gtk_qt_base16(self):
        self.assertTrue({"gtk3", "gtk4", "qt", "base16"} <= set(self.m["outputs"]))

    def test_flatpak_and_fonts_cursor(self):
        self.assertTrue(self.m["gtk_theme_flatpak"].startswith("org.gtk.Gtk3theme."))
        self.assertTrue(any(o.startswith("--filesystem=") for o in self.m["flatpak_overrides"]))
        self.assertIn("Geist", self.m["fonts_system"])
        self.assertEqual(self.m["cursor_system"], SSOT["theme"]["cursor_linux"]["theme"])

    def test_negative_dangling_ref_detected(self):
        with self.assertRaises(KeyError):
            resolve(SSOT, "colors.no_such_accent")
        bad = {**SSOT, "theme": {**SSOT["theme"], "matugen": {**self.m, "source_color_ref": "colors.nope"}}}
        with self.assertRaises(KeyError):
            render_config(bad)


if __name__ == "__main__":
    unittest.main()
