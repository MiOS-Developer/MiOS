#!/usr/bin/env python3
# AI-hint: System dock folders come from provenance and categories; user-installed apps stay loose; hardcoded app lists fail.
"""Generative desktop inventory from source/RPM/Flatpak provenance."""

from __future__ import annotations

import os
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import desktop_inventory as inv  # noqa: E402

MERGED = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def desktop(path: Path, name, categories, extra=""):
    path.write_text("[Desktop Entry]\nType=Application\nName=%s\nCategories=%s\n%s" % (name, categories, extra),
                    encoding="utf-8")


class Inventory(unittest.TestCase):
    def test_groups_have_no_hardcoded_app_ids(self):
        groups = inv.load_groups(MERGED)
        self.assertTrue(groups)
        self.assertTrue(all("ids" not in g for g in groups))

    def test_user_apps_stay_loose_and_system_apps_use_categories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            user = root / "home.desktop"
            system = root / "mios-term.desktop"
            rpm = root / "vendor.desktop"
            desktop(user, "User App", "Utility;")
            desktop(system, "Terminal", "TerminalEmulator;")
            desktop(rpm, "Browser", "WebBrowser;")
            result = inv.inventory(
                [("user-app.desktop", user), ("mios-term.desktop", system), ("vendor.desktop", rpm)],
                MERGED, source_ids={"mios-term.desktop"},
                origins={"user-app.desktop": "user", "mios-term.desktop": "source", "vendor.desktop": "rpm"})
            self.assertEqual([row["id"] for row in result["loose"]], ["user-app.desktop"])
            development = [row["id"] for row in result["folders"]["development"]]
            network = [row["id"] for row in result["folders"]["network"]]
            self.assertIn("mios-term.desktop", development)
            self.assertIn("vendor.desktop", network)

    def test_retroarch_is_a_full_gaming_system_app_not_core(self):
        self.assertIn("retroarch", MERGED["packages"]["gaming"]["pkgs"])
        self.assertTrue(MERGED["packages"]["gaming"]["enable"])
        self.assertTrue(MERGED["profiles"]["full"]["all"])
        self.assertNotIn("gaming", MERGED["profiles"]["core"]["package_sections"])
        self.assertNotIn("gaming", MERGED["profiles"]["dev"]["package_sections"])
        with tempfile.TemporaryDirectory() as tmp:
            entry = Path(tmp) / "org.libretro.RetroArch.desktop"
            desktop(entry, "RetroArch", "Game;Emulator;")
            result = inv.inventory([(entry.name, entry)], MERGED,
                                   origins={entry.name: "rpm"})
            self.assertEqual([row["id"] for row in result["folders"]["games"]], [entry.name])
            self.assertFalse(result["loose"])

    def test_negative_hardcoded_ids_are_rejected(self):
        broken = {"desktop": {"dock": {"app_inventory": {"groups": [
            {"id": "system", "name": "System", "ids": ["mios-terminal"], "categories": ["System"]}
        ]}}}}
        with self.assertRaises(ValueError):
            inv.load_groups(broken)


if __name__ == "__main__":
    unittest.main()
