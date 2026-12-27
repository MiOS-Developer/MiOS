#!/usr/bin/env python3
# AI-hint: Static manifest/build/source boundary checks for the optional mobile app-only Portal browser package (no HOME role, no IME, preserves full MiOS launcher and TV variants).
from pathlib import Path
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "tools/mios-portal-app/app"
ANDROID = "{http://schemas.android.com/apk/res/android}"
TOOLS = "{http://schemas.android.com/tools}"


class AppOnlyBrowserContract(unittest.TestCase):
    def test_default_mobile_launcher_and_tv_variants_stay_intact(self):
        base = ET.parse(APP / "src/main/AndroidManifest.xml").getroot()
        self.assertTrue(any(x.get(ANDROID + "name") == "android.intent.category.HOME"
                            for x in base.iter("category")))
        self.assertTrue(any(x.get(ANDROID + "name") == ".HomeLauncherActivity"
                            for x in base.iter("activity")))
        self.assertTrue(any(x.get(ANDROID + "name") == ".MiOSKeyboardService"
                            for x in base.iter("service")))
        tv = ET.parse(APP / "src/tv/AndroidManifest.xml").getroot()
        self.assertTrue(any(x.get(ANDROID + "name") == "android.intent.category.LEANBACK_LAUNCHER"
                            for x in tv.iter("category")))

    def test_app_only_overlay_removes_home_ime_and_launcher_permissions(self):
        overlay = ET.parse(APP / "src/appOnly/AndroidManifest.xml").getroot()
        app = overlay.find("application")
        self.assertIsNotNone(app)
        activities = list(app.findall("activity"))
        self.assertCountEqual([item.get(ANDROID + "name") for item in activities],
                              [".HomeLauncherActivity", ".TerminalPortalActivity"])
        for item in activities:
            self.assertEqual(item.get(TOOLS + "node"), "remove")
        services = list(app.findall("service"))
        self.assertEqual(len(services), 1)
        self.assertEqual(services[0].get(ANDROID + "name"), ".MiOSKeyboardService")
        self.assertEqual(services[0].get(TOOLS + "node"), "remove")
        removed = {
            x.get(ANDROID + "name")
            for x in overlay.findall("uses-permission")
            if x.get(TOOLS + "node") == "remove"
        }
        self.assertEqual(
            removed,
            {"android.permission.QUERY_ALL_PACKAGES", "android.permission.SET_WALLPAPER"},
        )
        categories = {x.get(ANDROID + "name") for x in overlay.iter("category")}
        self.assertNotIn("android.intent.category.HOME", categories)
        self.assertNotIn("android.intent.category.LEANBACK_LAUNCHER", categories)
        self.assertIsNone(app.find("activity-alias"))

        base = ET.parse(APP / "src/main/AndroidManifest.xml").getroot()
        alias = base.find("application/activity-alias")
        self.assertEqual(alias.get(ANDROID + "name"), ".PortalBrowserLauncher")
        self.assertEqual(alias.get(ANDROID + "targetActivity"), ".MainActivity")
        alias_cats = [x.get(ANDROID + "name") for x in alias.iter("category")]
        self.assertEqual(alias_cats, ["android.intent.category.LAUNCHER"])
        self.assertNotIn("android.intent.category.HOME", alias_cats)

    def test_app_only_variant_is_opt_in_distinct_and_mutually_exclusive_with_tv(self):
        gradle = (APP / "build.gradle").read_text(encoding="utf-8")
        self.assertIn("gradleProperty('miosAppOnly')", gradle)
        self.assertIn("def appOnly = providers.gradleProperty('miosAppOnly').map { it == 'true' }.getOrElse(false)", gradle)
        self.assertIn("if (tvBrowser && appOnly)", gradle)
        self.assertIn("GradleException", gradle)
        self.assertIn('applicationId(tvBrowser ? "io.mios.portal.tv" : "io.mios.portal")', gradle)
        self.assertIn('applicationId "io.mios.portal.app"', gradle)
        self.assertIn('buildConfigField "boolean", "MIOS_APP_ONLY", appOnly.toString()', gradle)
        self.assertIn('sourceSets.debug.manifest.srcFile "src/appOnly/AndroidManifest.xml"', gradle)
        self.assertIn('sourceSets.release.manifest.srcFile "src/appOnly/AndroidManifest.xml"', gradle)

    def test_main_activity_hides_and_guards_home_launcher_button_in_app_only(self):
        java = (APP / "src/main/java/io/mios/portal/MainActivity.java").read_text(encoding="utf-8")
        self.assertIn("if (BuildConfig.MIOS_APP_ONLY) return;", java)
        self.assertIn("if (BuildConfig.MIOS_APP_ONLY) toolsLauncherBtn.setVisibility(View.GONE);", java)
        focus_fn = java.split("private void styleTvFocus(View control)", 1)[1].split("}", 1)[0]
        self.assertNotIn("MIOS_APP_ONLY", focus_fn)

    def test_instrumented_app_only_test_asserts_no_home_or_ime_roles(self):
        test_java = (
            APP / "src/androidTest/java/io/mios/portal/AppOnlyBrowserInstrumentedTest.java"
        ).read_text(encoding="utf-8")
        self.assertIn("assumeTrue(BuildConfig.MIOS_APP_ONLY);", test_java)
        self.assertIn("assertFalse(BuildConfig.MIOS_TV_BROWSER);", test_java)
        self.assertIn('assertEquals("io.mios.portal.app", pkg);', test_java)
        self.assertIn("Intent.CATEGORY_HOME", test_java)
        self.assertIn("Intent.CATEGORY_LEANBACK_LAUNCHER", test_java)
        self.assertIn("Intent.CATEGORY_LAUNCHER", test_java)
        self.assertIn('"android.view.InputMethod"', test_java)
        self.assertIn("R.string.action_mios_home", test_java)


if __name__ == "__main__":
    unittest.main()
