#!/usr/bin/env python3
# AI-hint: Checks that the systemd unit of mios-account-sync keeps the confinement mios.toml declares and stays off until the owner turns it on. The tool's own tests are in its Rust module.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_account_sync.rs, usr/lib/systemd/system/mios-account-sync.service, usr/share/mios/mios.toml
"""python3 test_mios_account_sync.py"""

import os
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
UNIT_PATH = os.path.join(ROOT, "usr", "lib", "systemd", "system", "mios-account-sync.service")
TOML_PATH = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


class AccountSyncUnitTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(TOML_PATH, "rb") as fh:
            cls.ssot = tomllib.load(fh)

    def test_unit_matches_ssot_protect_system_full_and_is_preset_held(self):
        with open(UNIT_PATH, encoding="utf-8") as fh:
            unit_text = fh.read()
        svc = self.ssot["units"]["mios-account-sync.service"]["Service"]
        self.assertEqual(svc.get("ProtectSystem"), "full")
        self.assertEqual(svc.get("ProtectHome"), "read-only")
        self.assertEqual(svc.get("NoNewPrivileges"), "yes")
        self.assertEqual(svc.get("PrivateTmp"), "yes")
        self.assertIn("ProtectSystem=full", unit_text)
        self.assertIn("ProtectHome=read-only", unit_text)
        self.assertIn("NoNewPrivileges=yes", unit_text)
        self.assertIn("PrivateTmp=yes", unit_text)
        self.assertIn("mios-account-sync.service", self.ssot["security"]["preset_hold"]["units"])
        self.assertNotIn("logins", self.ssot["accounts"]["apply"])


if __name__ == "__main__":
    unittest.main()
