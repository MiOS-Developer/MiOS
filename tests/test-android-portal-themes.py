#!/usr/bin/env python3
# AI-hint: Tests for the Android MiOS Portal SSOT theme, glass physics, brand, and icon generator.
# AI-related: tools/render-android-portal-themes.py, usr/share/mios/mios.toml, tools/mios-portal-app/
import contextlib
import copy
import io
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
gen = runpy.run_path(str(ROOT / "tools/render-android-portal-themes.py"))
resolver = gen["mios_toml"]
render_all = gen["render_all"]
resolve_palette = gen["resolve_palette"]
resolve_glass = gen["resolve_glass"]
glass_frost = gen["glass_frost"]


def test_application_action_vectors_match_canonical_paths():
    import json
    spec = json.loads((ROOT / "usr/share/mios/theme/application-glyphs.json").read_text(encoding="utf-8"))
    android = "{http://schemas.android.com/apk/res/android}"
    vectors = gen["render_action_glyphs"](ROOT)
    assert len(vectors) == 15
    for path, content in vectors.items():
        name = Path(path).stem.removeprefix("portal_glyph_").replace("_", "-")
        doc = ET.fromstring(content)
        assert doc.attrib[android + "width"] == "24dp"
        assert doc.attrib[android + "height"] == "24dp"
        assert (doc.attrib.get(android + "autoMirrored") == "true") == (name in {"back", "forward"})
        assert [entry.attrib[android + "pathData"] for entry in doc] == spec["glyphs"][name]
        assert all(entry.attrib[android + "strokeWidth"] == str(spec["strokeWidth"]) for entry in doc)


class AndroidPortalThemes(unittest.TestCase):
    def test_application_action_vectors_are_a_lossless_projection(self):
        test_application_action_vectors_match_canonical_paths()

    @classmethod
    def setUpClass(cls):
        cls.data = resolver.vendor_tree(str(ROOT))

    def test_launcher_layout_projects_desktop_preferences_in_order(self):
        data = copy.deepcopy(self.data)
        top = data["desktop"]["topbar"]
        shell = data["theme"]["shell"]
        top["visibility"]["network"] = True
        top["visibility"]["date"] = False
        top["clock_24h"] = False
        shell["dock_pinned"] = ["mios-ai", "mios-portal", "mios-terminal"]
        xml = ET.fromstring(render_all(data, include_icons=False)["values/mios_launcher_layout_generated.xml"])
        self.assertEqual(xml.find("bool[@name='mios_launcher_show_network']").text, "true")
        self.assertEqual(xml.find("bool[@name='mios_launcher_show_date']").text, "false")
        self.assertEqual(xml.find("bool[@name='mios_launcher_clock_24h']").text, "false")
        self.assertEqual([x.text for x in xml.findall("string-array/item")], shell["dock_pinned"])

    def test_keyboard_uses_shell_fill_and_selection_in_both_modes(self):
        data = copy.deepcopy(self.data)
        shell = data["theme"]["shell"]
        shell["fill_opacity_pct"] = 31
        shell["selection_opacity_pct"] = 47
        shell["glass_states"]["focused_pct"] = 80
        data["theme"]["acrylic"] = False
        files = render_all(data, include_icons=False)
        for mode, qualifier in (("light", "values"), ("dark", "values-night")):
            glass = ET.fromstring(files[f"{qualifier}/mios_glass_generated.xml"])
            colors = ET.fromstring(files[f"{qualifier}/mios_theme_generated.xml"])
            self.assertEqual(glass.find("integer[@name='mios_keyboard_panel_pct']").text, "31")
            self.assertEqual(glass.find("integer[@name='mios_keyboard_selection_pct']").text, "47")
            self.assertEqual(glass.find("item[@name='mios_glass_fill_pct']").text, "80")
            self.assertEqual(glass.find("bool[@name='mios_keyboard_acrylic']").text, "false")
            self.assertEqual(colors.find("color[@name='mios_keyboard_bg']").text,
                             resolve_palette(data, mode)["bg"])

    def test_frost_formula_matches_desktop_portal(self):
        # 4 * 0.25 * sqrt(2) == 1.4142 (matches portal_home.glass_frost)
        self.assertEqual(glass_frost(0.25, 2.0), 1.4142)
        self.assertEqual(glass_frost(0.0, 3.0), 0.0)
        # Iterations clamped to [1, 5]
        self.assertEqual(glass_frost(1.0, 0.2), 4.0)
        self.assertEqual(glass_frost(1.0, 99.0), round(4.0 * (5.0 ** 0.5), 4))

    def test_generated_xml_schema_and_brand(self):
        files = render_all(self.data, root=ROOT, include_icons=False)
        self.assertIn("values/mios_theme_generated.xml", files)
        self.assertIn("values-night/mios_theme_generated.xml", files)
        self.assertIn("values/mios_glass_generated.xml", files)
        self.assertIn("values-night/mios_glass_generated.xml", files)
        self.assertIn("values/mios_brand_generated.xml", files)

        brand = ET.fromstring(files["values/mios_brand_generated.xml"])
        strings = {el.attrib["name"]: el.text for el in brand.findall("string")}
        self.assertEqual(strings["app_name"], self.data["desktop"]["portal"]["gecko"]["name"])
        self.assertEqual(strings["app_short_name"], self.data["desktop"]["portal"]["gecko"]["short_name"])

        light_glass = ET.fromstring(files["values/mios_glass_generated.xml"])
        dark_glass = ET.fromstring(files["values-night/mios_glass_generated.xml"])
        light_dimens = {el.attrib["name"]: el.text for el in light_glass.findall("dimen")}
        light_integers = {el.attrib["name"]: el.text for el in light_glass.findall("integer")}
        light_bools = {el.attrib["name"]: el.text for el in light_glass.findall("bool")}
        light_items = {el.attrib["name"]: el.text for el in light_glass.findall("item")}
        dark_items = {el.attrib["name"]: el.text for el in dark_glass.findall("item")}
        self.assertEqual(light_dimens["mios_corner_radius"], "28dp")
        self.assertEqual(light_dimens["mios_corner_radius_sm"], "22dp")
        self.assertEqual(light_dimens["mios_portal_radius"], "20dp")
        self.assertEqual(light_dimens["mios_dock_height"], "56dp")
        self.assertEqual(light_dimens["mios_top_height"], "28dp")
        self.assertEqual(light_dimens["mios_top_width"], "640dp")
        self.assertEqual(light_dimens["mios_app_icon_size"], "32dp")
        self.assertEqual(light_dimens["mios_app_tile_size"], "88dp")
        self.assertEqual(light_dimens["mios_drawer_pane_margin"], "48dp")
        self.assertEqual(light_dimens["mios_hero_size"], "48dp")
        self.assertEqual(light_dimens["mios_panel_pinned_gap"], "2dp")
        self.assertEqual(light_dimens["mios_panel_min_height"], "224dp")
        self.assertEqual(light_dimens["mios_agent_glow_bloom"], "0dp")
        self.assertEqual(light_integers["mios_panel_transition_ms"], "220")
        self.assertEqual(light_integers["mios_agent_glow_paused_alpha_pct"], "45")
        self.assertEqual(light_bools["mios_agent_glow_enabled"], "true")
        self.assertEqual(light_dimens["mios_edge_pass_width"], "8dp")
        self.assertEqual(light_items["mios_blur_vibrancy_darkness"], "0.08")
        self.assertEqual(light_items["mios_inactive_opacity"], "0.93")
        self.assertEqual(light_items["mios_dim_strength"], "0.05")
        self.assertEqual(light_items["mios_shell_scrim_pct"], "60")
        self.assertEqual(light_items["mios_edge_pass"], "1")
        self.assertEqual(light_items["mios_refraction_flow"], "0.6")
        self.assertEqual(light_items["mios_glass_frost_sigma"], "1.4142")
        self.assertEqual(light_items["mios_blur_contrast"], "1.08")
        self.assertEqual(light_items["mios_blur_brightness"], "0.88")
        self.assertEqual(light_items["mios_adaptive_dim"], "0")
        self.assertEqual(dark_items["mios_adaptive_dim"], "0.1")
        self.assertEqual(light_items["mios_tint_alpha"], "0")
        self.assertEqual(dark_items["mios_tint_alpha"], "0.08")
        self.assertEqual(light_items["mios_glass_brightness"], "1.12")
        self.assertEqual(dark_items["mios_glass_brightness"], "1")
        self.assertEqual(light_items["mios_glass_contrast"], "0.92")
        self.assertEqual(dark_items["mios_glass_contrast"], "1")

        light_root = ET.fromstring(files["values/mios_theme_generated.xml"])
        dark_root = ET.fromstring(files["values-night/mios_theme_generated.xml"])
        light_colors = {el.attrib["name"]: el.text for el in light_root.findall("color")}
        dark_colors = {el.attrib["name"]: el.text for el in dark_root.findall("color")}
        self.assertNotEqual(light_colors["mios_page_bg"], dark_colors["mios_page_bg"])
        self.assertNotEqual(light_colors["mios_text_primary"], dark_colors["mios_text_primary"])
        for name in ("mios_glass_fill", "mios_glass_tint", "mios_glass_outline",
                     "mios_glass_specular", "mios_glass_bevel_light", "mios_glass_bevel_shadow",
                     "mios_glass_fresnel", "mios_glass_chroma_top", "mios_glass_elevation_shadow",
                     "mios_backdrop_glow_panel", "mios_backdrop_glow_ok",
                     "mios_agent_glow_0", "mios_agent_glow_1", "mios_agent_glow_2"):
            self.assertIn(name, light_colors)
            self.assertIn(name, dark_colors)
            self.assertRegex(light_colors[name], r"^#([0-9A-F]{6}|[0-9A-F]{8})$")
            self.assertRegex(dark_colors[name], r"^#([0-9A-F]{6}|[0-9A-F]{8})$")

    def test_named_palette_and_corner_power_flow_through(self):
        data = copy.deepcopy(self.data)
        data["theme"]["palette_name"] = "custom"
        data["theme"]["palettes"] = {
            "custom": {
                "bg": "#111827",
                "fg": "#F9FAFB",
                "canvas": "#111827",
                "accent": "#1F2937",
                "cursor": "#F59E0B",
                "success": "#10B981",
                "warning": "#F59E0B",
                "error": "#EF4444",
                "info": "#3B82F6",
                "muted": "#6B7280",
                "subtle": "#9CA3AF",
                "silver": "#F3F4F6",
                "light": {"bg": "colors.silver", "fg": "colors.bg", "canvas": "colors.silver"},
            }
        }
        resolver.apply_named_palette(data)
        data["theme"]["shell"]["corner_power"] = 3.2
        dark_pal = resolve_palette(data, "dark")
        light_pal = resolve_palette(data, "light")
        self.assertEqual(dark_pal["bg"], "#111827")
        self.assertEqual(light_pal["bg"], "#F3F4F6")
        glass = resolve_glass(data, "dark", dark_pal)
        self.assertEqual(glass["corner_power"], 3.2)

    def test_invalid_inputs_rejected_without_partial_write(self):
        with self.assertRaises(ValueError):
            resolve_palette(self.data, "sepia")
        bad = copy.deepcopy(self.data)
        bad["theme"]["palette"]["dark"]["bg"] = "not-a-color"
        with self.assertRaises(ValueError):
            resolve_palette(bad, "dark")
        same = copy.deepcopy(self.data)
        same["theme"]["palette"]["dark"]["fg"] = same["colors"]["bg"]
        with self.assertRaises(ValueError):
            resolve_palette(same, "dark")

        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            main = gen["main"]
            self.assertEqual(main(["--out", folder, "--no-icons"]), 0)
            self.assertEqual(main(["--out", folder, "--no-icons", "--check"]), 0)
            target = Path(folder) / "values/mios_theme_generated.xml"
            target.write_text("<broken/>")
            self.assertEqual(main(["--out", folder, "--no-icons", "--check"]), 1)
            with patch.object(resolver, "vendor_tree", return_value=bad):
                self.assertEqual(main(["--out", folder, "--no-icons"]), 1)
            self.assertEqual(target.read_text(), "<broken/>")

    def test_committed_portal_app_res_matches_ssot(self):
        res_dir = ROOT / "tools/mios-portal-app/app/src/main/res"
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(gen["main"](["--out", str(res_dir), "--check"]), 0)

    def test_launcher_and_browser_first_paint_defer_heavy_work(self):
        launcher = (ROOT / "tools/mios-portal-app/app/src/main/java/io/mios/portal/HomeLauncherActivity.java").read_text(encoding="utf-8")
        create = launcher[launcher.index("protected void onCreate("):launcher.index("protected void onResume(")]
        self.assertNotIn("rebuildDockPinnedApps();", create)
        self.assertNotIn("new LauncherPortalPanel", create)
        self.assertNotIn("scheduleBackdropCapture(", create)
        self.assertIn("attachPortalPanel();", launcher)
        self.assertIn("android.intent.category.HOME", (ROOT / "tools/mios-portal-app/app/src/main/AndroidManifest.xml").read_text(encoding="utf-8"))
        main = (ROOT / "tools/mios-portal-app/app/src/main/java/io/mios/portal/MainActivity.java").read_text(encoding="utf-8")
        cold = main[main.index("protected void onCreate("):main.index("protected void onResume(")]
        self.assertNotIn("scheduleBackdropCapture(", cold)
        self.assertIn("if (!firstFrameDrawn || !resumed", main)
        self.assertIn("Choreographer.getInstance().postFrameCallback", main)


if __name__ == "__main__":
    unittest.main()
