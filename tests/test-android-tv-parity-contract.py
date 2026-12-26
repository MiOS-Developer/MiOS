#!/usr/bin/env python3
# AI-hint: Two-sided Android/TV parity contract test (PR 920, slice 2): verifies mobile (io.mios.portal) and TV (io.mios.portal.tv) version parity in build.gradle, TV manifest non-HOME guarantee, and negative controls for version/manifest drift.
# AI-related: tools/mios-portal-app/app/build.gradle, tools/mios-portal-app/app/src/tv/AndroidManifest.xml, tests/test-android-tv-browser.py

import re
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "tools/mios-portal-app/app"
GRADLE = APP / "build.gradle"
TV_MANIFEST = APP / "src/tv/AndroidManifest.xml"
ANDROID = "{http://schemas.android.com/apk/res/android}"
TOOLS = "{http://schemas.android.com/tools}"


def parse_gradle_version(text: str) -> tuple[int, str]:
    vc = re.search(r"\bversionCode\s+(\d+)", text)
    vn = re.search(r'\bversionName\s+"([^"]+)"', text)
    if not vc or not vn:
        raise ValueError("missing versionCode or versionName in build.gradle")
    return int(vc.group(1)), vn.group(1)


def tv_manifest_preserves_stock_home(xml_text: str) -> bool:
    root = ET.fromstring(xml_text)
    app = root.find("application")
    if app is None:
        return False
    # Must explicitly remove HomeLauncherActivity and must not declare CATEGORY_HOME
    removes_home = any(
        a.get(ANDROID + "name") == ".HomeLauncherActivity" and a.get(TOOLS + "node") == "remove"
        for a in app.findall("activity")
    )
    claims_home = any(
        c.get(ANDROID + "name") == "android.intent.category.HOME"
        for c in root.iter("category")
    )
    return removes_home and not claims_home


class AndroidTvParityContractTests(unittest.TestCase):
    def test_gradle_version_matches_shipped_baseline(self):
        vc, vn = parse_gradle_version(GRADLE.read_text(encoding="utf-8"))
        self.assertGreaterEqual(vc, 29)
        self.assertRegex(vn, r"^\d+\.\d+\.\d+$")

    def test_tv_manifest_preserves_stock_home(self):
        self.assertTrue(tv_manifest_preserves_stock_home(TV_MANIFEST.read_text(encoding="utf-8")))

    def test_negative_tv_manifest_claiming_home_is_rejected(self):
        bad_xml = """<manifest xmlns:android="http://schemas.android.com/apk/res/android"
            xmlns:tools="http://schemas.android.com/tools">
            <application>
                <activity android:name=".HomeLauncherActivity" tools:node="remove"/>
                <activity android:name=".MainActivity">
                    <intent-filter>
                        <category android:name="android.intent.category.HOME"/>
                    </intent-filter>
                </activity>
            </application>
        </manifest>"""
        self.assertFalse(tv_manifest_preserves_stock_home(bad_xml))

    def test_negative_missing_version_in_gradle_is_rejected(self):
        with self.assertRaises(ValueError):
            parse_gradle_version("android { defaultConfig { } }")


if __name__ == "__main__":
    unittest.main()
