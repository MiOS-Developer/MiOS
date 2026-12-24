#!/usr/bin/env python3
# AI-hint: Static manifest/build boundary checks for the optional Google TV browser-only package.
from pathlib import Path
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "tools/mios-portal-app/app"
ANDROID = "{http://schemas.android.com/apk/res/android}"
TOOLS = "{http://schemas.android.com/tools}"


class TvBrowserContract(unittest.TestCase):
    def test_default_mobile_home_and_keyboard_stay(self):
        manifest = ET.parse(APP / "src/main/AndroidManifest.xml").getroot()
        self.assertTrue(any(x.get(ANDROID + "name") == "android.intent.category.HOME"
                            for x in manifest.iter("category")))
        services = list(manifest.iter("service"))
        self.assertTrue(any(x.get(ANDROID + "name") == ".MiOSKeyboardService" for x in services))

    def test_tv_overlay_removes_home_and_ime_only_browser_launches(self):
        tv = ET.parse(APP / "src/tv/AndroidManifest.xml").getroot()
        app = tv.find("application")
        self.assertEqual(app.find("activity").get(TOOLS + "node"), "remove")
        self.assertEqual(app.find("activity").get(ANDROID + "name"), ".HomeLauncherActivity")
        self.assertEqual(app.find("service").get(TOOLS + "node"), "remove")
        alias = app.find("activity-alias")
        self.assertEqual(alias.get(TOOLS + "node"), "replace")
        self.assertEqual(alias.get(ANDROID + "targetActivity"), ".MainActivity")
        self.assertEqual([x.get(ANDROID + "name") for x in alias.iter("category")],
                         ["android.intent.category.LEANBACK_LAUNCHER"])
        features = {x.get(ANDROID + "name"): x.get(ANDROID + "required") for x in tv.findall("uses-feature")}
        self.assertEqual(features["android.hardware.touchscreen"], "false")
        self.assertEqual(features["android.software.leanback"], "false")
        self.assertEqual(app.get(ANDROID + "banner"), "@drawable/mios_portal_tv_banner")
        removed = {x.get(ANDROID + "name") for x in tv.findall("uses-permission") if x.get(TOOLS + "node") == "remove"}
        self.assertEqual(removed, {"android.permission.QUERY_ALL_PACKAGES", "android.permission.SET_WALLPAPER"})

    def test_variant_is_opt_in_and_never_claims_mobile_package(self):
        gradle = (APP / "build.gradle").read_text()
        self.assertIn("gradleProperty('miosTvBrowser')", gradle)
        self.assertIn('getOrElse(false)', gradle)
        self.assertIn('applicationId(tvBrowser ? "io.mios.portal.tv" : "io.mios.portal")', gradle)
        self.assertIn('sourceSets.release.manifest.srcFile "src/tv/AndroidManifest.xml"', gradle)
        self.assertIn('sourceSets.debug.manifest.srcFile "src/tv/AndroidManifest.xml"', gradle)

    def test_browser_handles_leanback_and_uses_tv_focus_only(self):
        java = (APP / "src/main/java/io/mios/portal/MainActivity.java").read_text()
        self.assertIn("Intent.CATEGORY_LEANBACK_LAUNCHER", java)
        self.assertIn("if (BuildConfig.MIOS_TV_BROWSER) toolsLauncherBtn.setVisibility(View.GONE)", java)
        self.assertIn("if (BuildConfig.MIOS_TV_BROWSER) return;", java)
        self.assertIn("styleTvFocus(omniboxPill);", java)
        self.assertIn("styleTvFocus(btn);", java)
        focus = ET.parse(APP / "src/main/res/drawable/mios_tv_focus.xml").getroot()
        self.assertEqual(focus.find("item").get(ANDROID + "state_focused"), "true")


if __name__ == "__main__":
    unittest.main()
