#!/usr/bin/env python3
# AI-hint: Tests for iOS MiOS Portal SSOT theme/asset drift gate, Android parity, Metal shader contract, single-dock layout invariants, and ATS/WebKit security invariants.
# AI-related: tools/render-ios-portal-themes.py, tools/render-android-portal-themes.py, tools/mios-portal-ios/, tests/test-android-portal-themes.py, tests/test-portal-glass-ssot-parity.py
import contextlib
import copy
import io
import json
from pathlib import Path
import plistlib
import re
import runpy
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
IOS_ROOT = ROOT / "tools/mios-portal-ios"
ios_gen = runpy.run_path(str(ROOT / "tools/render-ios-portal-themes.py"))
android_gen = runpy.run_path(str(ROOT / "tools/render-android-portal-themes.py"))
resolver = ios_gen["mios_toml"]
render_all = ios_gen["render_all"]
resolve_palette = ios_gen["resolve_palette"]
resolve_glass = ios_gen["resolve_glass"]
glass_frost = ios_gen["glass_frost"]


def _read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def _parse_android_colors(xml_bytes: bytes) -> dict[str, str]:
    root = ET.fromstring(xml_bytes)
    return {el.attrib["name"]: el.text.upper() for el in root.findall("color")}


def _parse_android_glass(xml_bytes: bytes) -> dict[str, str]:
    root = ET.fromstring(xml_bytes)
    out: dict[str, str] = {}
    for el in root:
        if "name" in el.attrib and el.text is not None:
            out[el.attrib["name"]] = el.text
    return out


class TestIosPortalThemesAndParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = resolver.vendor_tree(str(ROOT))

    def test_committed_ios_outputs_match_ssot(self):
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ios_gen["main"](["--out", str(IOS_ROOT), "--check"]), 0)

    def test_app_icon_is_opaque_1024_png(self):
        from PIL import Image

        icon_path = IOS_ROOT / "Resources/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"
        self.assertTrue(icon_path.is_file())
        with Image.open(icon_path) as img:
            self.assertEqual(img.size, (1024, 1024))
            self.assertEqual(img.mode, "RGB")

        contents_path = icon_path.with_name("Contents.json")
        contents = json.loads(contents_path.read_text(encoding="utf-8"))
        self.assertEqual(contents["images"][0]["size"], "1024x1024")
        self.assertEqual(contents["images"][0]["platform"], "ios")

    def test_exact_cross_platform_token_parity_with_android_and_mios_toml(self):
        ios_files = render_all(self.data, root=ROOT, include_icons=False)
        android_files = android_gen["render_all"](self.data, root=ROOT, include_icons=False)

        swift_tokens = ios_files["Sources/MiOSPortalCore/Generated/MiOSThemeTokensGenerated.swift"].decode("utf-8")

        # Verify brand strings match [desktop.portal.gecko] and Android
        gecko = self.data["desktop"]["portal"]["gecko"]
        self.assertIn(f'appName = "{gecko["name"]}"', swift_tokens)
        self.assertIn(f'appShortName = "{gecko["short_name"]}"', swift_tokens)
        self.assertIn('defaultPortalURL = "https://mios.your-tailnet.ts.net/"', swift_tokens)
        self.assertIn('"https://portal.taildd86d0.ts.net/"', swift_tokens)

        # Verify EVERY color token matches Android XML bit-for-bit across light & dark
        for mode, qual, label in (("light", "values", "light"), ("dark", "values-night", "dark")):
            a_colors = _parse_android_colors(android_files[f"{qual}/mios_theme_generated.xml"])
            match = re.search(
                rf"public static let {label} = MiOSThemePaletteGenerated\((.*?)\n    \)",
                swift_tokens,
                re.S,
            )
            self.assertIsNotNone(match, f"missing {label} palette in generated Swift")
            block = match.group(1)
            for swift_key, xml_key in ios_gen["_SWIFT_COLOR_KEYS"]:
                expected = a_colors[xml_key].lstrip("#")
                if len(expected) == 6:
                    expected = "FF" + expected
                self.assertIn(
                    f"{swift_key}: MiOSColorRGBA(argb: 0x{expected})",
                    block,
                    f"{mode} mismatch for {swift_key} ({xml_key})",
                )
                # Verify Asset Catalog colorset exists with valid light/dark sRGB entries
                asset = ios_gen["_asset_name"](xml_key)
                cs_key = f"Resources/Assets.xcassets/{asset}.colorset/Contents.json"
                self.assertIn(cs_key, ios_files)
                cs = json.loads(ios_files[cs_key].decode("utf-8"))
                self.assertEqual(len(cs["colors"]), 2)

        # Verify layout tokens match Android dimensions
        light_g = _parse_android_glass(android_files["values/mios_glass_generated.xml"])
        dark_g = _parse_android_glass(android_files["values-night/mios_glass_generated.xml"])

        def num(raw: str) -> float:
            return float(re.sub(r"(dp|sp)$", "", raw))

        for swift_name, xml_name in (
            ("cornerRadiusPt", "mios_corner_radius"),
            ("cornerRadiusSmPt", "mios_corner_radius_sm"),
            ("portalRadiusPt", "mios_portal_radius"),
            ("insetPt", "mios_inset"),
            ("edgeMarginPt", "mios_edge_margin"),
            ("focusWidthPt", "mios_focus_width"),
            ("touchTargetPt", "mios_touch_target"),
            ("fieldHeightPt", "mios_field_height"),
            ("controlHeightPt", "mios_control_height"),
            ("rowHeightPt", "mios_row_height"),
            ("compactHeightPt", "mios_compact_height"),
            ("heroSizePt", "mios_hero_size"),
            ("shadowYPt", "mios_shadow_y"),
            ("shadowBlurPt", "mios_shadow_blur"),
            ("gapPt", "mios_gap"),
            ("dockHeightPt", "mios_dock_height"),
            ("topHeightPt", "mios_top_height"),
            ("topWidthPt", "mios_top_width"),
            ("appIconSizePt", "mios_app_icon_size"),
            ("appTileSizePt", "mios_app_tile_size"),
            ("drawerPaneMarginPt", "mios_drawer_pane_margin"),
            ("panelPinnedGapPt", "mios_panel_pinned_gap"),
            ("panelMinHeightPt", "mios_panel_min_height"),
            ("agentGlowBloomPt", "mios_agent_glow_bloom"),
            ("cornerPower", "mios_corner_power"),
        ):
            m = re.search(rf"public static let {swift_name}: Double = ([0-9.]+)", swift_tokens)
            self.assertIsNotNone(m, f"missing {swift_name}")
            self.assertAlmostEqual(float(m.group(1)), num(light_g[xml_name]), places=4)

        self.assertIn(f'panelTransitionMs: Int = {light_g["mios_panel_transition_ms"]}', swift_tokens)
        self.assertIn(f'motionMs: Int = {light_g["mios_motion_ms"]}', swift_tokens)
        self.assertIn(f'agentGlowPausedAlphaPct: Int = {light_g["mios_agent_glow_paused_alpha_pct"]}', swift_tokens)
        self.assertIn(f'agentGlowEnabled: Bool = {light_g["mios_agent_glow_enabled"]}', swift_tokens)

        # Verify optical uniforms match Android across light and dark
        for label, gxml in (("light", light_g), ("dark", dark_g)):
            block = re.search(
                rf"public static let {label} = MiOSGlassOpticsGenerated\((.*?)\n    \)",
                swift_tokens,
                re.S,
            ).group(1)
            for swift_name, xml_name in (
                ("frostSigmaPt", "mios_glass_frost_sigma"),
                ("saturation", "mios_glass_saturation"),
                ("brightness", "mios_glass_brightness"),
                ("contrast", "mios_glass_contrast"),
                ("adaptiveDim", "mios_adaptive_dim"),
                ("tintAlpha", "mios_tint_alpha"),
            ):
                m = re.search(rf"{swift_name}: ([0-9.]+)", block)
                self.assertIsNotNone(m, f"missing {label}.{swift_name}")
                self.assertAlmostEqual(float(m.group(1)), float(gxml[xml_name]), places=4)
            for swift_name, xml_name in (
                ("edgePass", "mios_edge_pass"),
                ("edgePassWidthPt", "mios_edge_pass_width"),
                ("refractionFlow", "mios_refraction_flow"),
                ("refractionSpread", "mios_refraction_spread"),
                ("lensDistortion", "mios_lens_distortion"),
                ("chromaticAberration", "mios_chromatic_aberration"),
                ("blurNoise", "mios_blur_noise"),
                ("blurVibrancy", "mios_blur_vibrancy"),
                ("blurVibrancyDarkness", "mios_blur_vibrancy_darkness"),
                ("blurContrast", "mios_blur_contrast"),
                ("blurBrightness", "mios_blur_brightness"),
            ):
                m = re.search(rf"{swift_name}: ([0-9.]+)", block)
                self.assertIsNotNone(m, f"missing {label}.{swift_name}")
                self.assertAlmostEqual(float(m.group(1)), num(light_g[xml_name]), places=4)

        self.assertAlmostEqual(glass_frost(0.25, 2.0), 1.4142, places=4)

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
        self.assertEqual(resolve_glass(data, "dark", dark_pal)["corner_power"], 3.2)

    def test_invalid_inputs_rejected_without_partial_write(self):
        bad = copy.deepcopy(self.data)
        bad["theme"]["palette"]["dark"]["bg"] = "not-a-color"
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(ios_gen["main"](["--out", folder, "--no-icons"]), 0)
            self.assertEqual(ios_gen["main"](["--out", folder, "--no-icons", "--check"]), 0)
            target = Path(folder) / "Sources/MiOSPortalCore/Generated/MiOSThemeTokensGenerated.swift"
            target.write_text("// broken\n", encoding="utf-8")
            self.assertEqual(ios_gen["main"](["--out", folder, "--no-icons", "--check"]), 1)
            with patch.object(resolver, "vendor_tree", return_value=bad):
                self.assertEqual(ios_gen["main"](["--out", folder, "--no-icons"]), 1)
            self.assertEqual(target.read_text(encoding="utf-8"), "// broken\n")

    def test_zero_hardcoded_hex_outside_generated_swift(self):
        hex_re = re.compile(r"(#[0-9a-fA-F]{6,8}\b|0x[0-9a-fA-F]{6,8}\b)")
        for p in sorted(IOS_ROOT.rglob("*.swift")):
            if "Generated" in p.parts:
                continue
            text = p.read_text(encoding="utf-8")
            self.assertIsNone(hex_re.search(text), f"hardcoded hex token found in {p}")

    def test_single_bottom_dock_zero_top_bar_and_no_third_party_deps(self):
        root_view = _read("tools/mios-portal-ios/Sources/MiOSPortalApp/Views/PortalRootView.swift")
        sheets = _read("tools/mios-portal-ios/Sources/MiOSPortalApp/Views/PortalSheets.swift")
        layout_spec = _read("tools/mios-portal-ios/Sources/MiOSPortalCore/PortalLayoutSpec.swift")
        pkg = _read("tools/mios-portal-ios/Package.swift")
        proj = _read("tools/mios-portal-ios/project.yml")

        self.assertIn("hasTopBar: Bool = false", layout_spec)
        self.assertIn("singleBottomDock: Bool = true", layout_spec)
        for forbidden in ("topBar", "NavigationStack", "NavigationView", ".navigationTitle", "dockAddressRow", "dockNavRow"):
            self.assertNotIn(forbidden, root_view)
        self.assertIn("tokens.dockHeightPt", root_view)
        self.assertIn("tokens.edgeMarginPt", root_view)
        self.assertIn("tokens.insetPt", root_view)
        self.assertIn("MiOSGlassGeometry.dockCapsuleRadius(heightPt: tokens.dockHeightPt)", root_view)
        self.assertIn("MiOSAgentGlowRing", root_view)
        self.assertIn("PortalLayoutSpec.panelTransitionSeconds", sheets)
        self.assertIn("OmniboxSheet", sheets)
        self.assertIn("TabsSheet", sheets)
        self.assertIn("ToolsSheet", sheets)
        self.assertIn("SettingsSheet", sheets)
        self.assertIn("PortalLayoutSpec.presetPortalURLs", sheets)

        # Zero third-party dependencies
        self.assertNotIn(".package(", pkg)
        self.assertNotIn("url:", proj)

    def test_metal_shader_two_pass_desktop_contract(self):
        metal = _read("tools/mios-portal-ios/Sources/MiOSPortalApp/Shaders/MiOSHyprGlass.metal")
        uniforms_swift = _read("tools/mios-portal-ios/Sources/MiOSPortalCore/MiOSGlassUniforms.swift")
        surface_swift = _read("tools/mios-portal-ios/Sources/MiOSPortalApp/Glass/MiOSGlassSurface.swift")

        for field in (
            "uEdgePassWidth",
            "uRefractionFlow",
            "uAdaptiveDim",
            "uNoise",
            "uContrast",
            "uBrightness",
            "uVibrancy",
            "uVibrancyDarkness",
            "uTintAlpha",
            "uEdgeGain",
            "uFrostRadius",
        ):
            self.assertIn(field, metal, f"MiOSHyprGlass.metal missing {field}")
            self.assertIn(field, surface_swift, f"MiOSGlassSurface.swift missing {field}")

        self.assertIn("edgePassWidth", uniforms_swift)
        self.assertIn("refractionFlow", uniforms_swift)
        self.assertIn("adaptiveDim", uniforms_swift)
        self.assertIn("vibrancyDarkness", uniforms_swift)
        self.assertIn("getBevelSDF", metal)
        self.assertIn("sampleFrost", metal)
        self.assertIn("paneBezelWidth", metal)
        self.assertIn("edgePassBezelWidth", metal)
        self.assertRegex(
            metal,
            r"min\(\s*u\.uBevelSize\s*,\s*\(\s*u\.uBevelSize\s*/\s*max\(\s*28\.0\s*\*\s*u\.uDensity",
        )
        for const in ("0.15", "0.08", "0.06"):
            self.assertIn(const, metal)
        for drifted in ("0.96", "* 0.32", "* 0.22", "* 0.09"):
            self.assertNotIn(drifted, metal)
        self.assertNotRegex(uniforms_swift, r"frostSigmaPx\s*\*\s*safeDensity\s*\*\s*[46]")

    def test_ats_and_webkit_security_invariants(self):
        info_path = IOS_ROOT / "Sources/MiOSPortalApp/Info.plist"
        with info_path.open("rb") as fh:
            plist = plistlib.load(fh)
        ats = plist["NSAppTransportSecurity"]
        self.assertIs(ats["NSAllowsArbitraryLoads"], False)
        self.assertIs(ats["NSAllowsArbitraryLoadsInWebContent"], False)
        self.assertIs(ats["NSAllowsLocalNetworking"], False)
        self.assertNotIn("NSExceptionDomains", ats)

        for p in sorted((IOS_ROOT / "Sources").rglob("*.swift")):
            src = p.read_text(encoding="utf-8")
            for forbidden in (
                "WKScriptMessageHandler",
                "addScriptMessageHandler",
                "evaluateJavaScript",
                ".useCredential",
                "URLCredential(trust:",
                "NSAllowsArbitraryLoads",
                "http://",
            ):
                self.assertNotIn(forbidden, src, f"forbidden security pattern {forbidden!r} in {p}")

        wv = _read("tools/mios-portal-ios/Sources/MiOSPortalApp/Web/PortalWebView.swift")
        self.assertIn("javaScriptCanOpenWindowsAutomatically = false", wv)
        self.assertIn("allowsLinkPreview = false", wv)
        self.assertIn("allowsPictureInPictureMediaPlayback = true", wv)
        self.assertIn("cancelAuthenticationChallenge", wv)
        self.assertIn("PortalUriPolicy.evaluate", wv)
        self.assertIn("webViewWebContentProcessDidTerminate", wv)

    def test_cross_platform_history_auth_param_redaction_parity(self):
        java_uri = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/PortalUriPolicy.java")
        swift_uri = _read("tools/mios-portal-ios/Sources/MiOSPortalCore/PortalUriPolicy.swift")
        java_prefs = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/PortalPreferences.java")
        swift_prefs = _read("tools/mios-portal-ios/Sources/MiOSPortalCore/PortalPreferences.swift")
        main_java = _read("tools/mios-portal-app/app/src/main/java/io/mios/portal/MainActivity.java")

        jm = re.search(r"SENSITIVE_PARAMS\s*=.*?Arrays\.asList\((.*?)\)\)\);", java_uri, re.S)
        sm = re.search(r"sensitiveParams:\s*Set<String>\s*=\s*\[(.*?)\]", swift_uri, re.S)
        self.assertIsNotNone(jm, "missing Java SENSITIVE_PARAMS")
        self.assertIsNotNone(sm, "missing Swift sensitiveParams")
        java_keys = re.findall(r'"([^"]+)"', jm.group(1))
        swift_keys = re.findall(r'"([^"]+)"', sm.group(1))
        self.assertEqual(len(java_keys), len(set(java_keys)))
        self.assertEqual(java_keys, swift_keys)
        self.assertGreaterEqual(len(java_keys), 25)
        for required in ("access_token", "id_token", "refresh_token", "code", "state", "authorization", "api_key"):
            self.assertIn(required, java_keys)

        self.assertGreaterEqual(java_prefs.count("PortalUriPolicy.redactSensitiveParams("), 2)
        self.assertGreaterEqual(swift_prefs.count("PortalUriPolicy.redactSensitiveParams("), 2)
        self.assertIn("PortalUriPolicy.redactSensitiveParams(item.getUrl())", main_java)
        self.assertIn("func resolveDefaultHome(", swift_uri)
        # SPA hash-route query splitting parity (#/callback?code=123 -> #/callback)
        self.assertIn("fragment.indexOf('?')", java_uri)
        self.assertIn('fragment.firstIndex(of: "?")', swift_uri)


if __name__ == "__main__":
    unittest.main()
