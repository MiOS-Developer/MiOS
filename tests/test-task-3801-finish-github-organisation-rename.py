#!/usr/bin/env python3
"""task 3801: the SSOT (usr/share/mios/mios.toml) must not name the retired
github.com/mios-dev organisation. Registry namespaces (ghcr.io/...) are decided
separately and are out of scope here."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
OLD = re.compile(r"(?:github\.com|githubusercontent\.com|repos)/mios-dev(?![\w-])")


def old_refs(text):
    return [m.group(0) for m in OLD.finditer(text)]


class RenameTest(unittest.TestCase):
    def test_no_old_org_in_ssot(self):
        self.assertEqual(old_refs(TOML.read_text()), [])

    def test_repo_tables_point_at_new_org(self):
        d = tomllib.loads(TOML.read_text())
        s = TOML.read_text()
        self.assertIn("https://github.com/mios-developer/mios-bootstrap.git", s)
        self.assertIn("https://github.com/mios-developer/MiOS.git", s)
        self.assertTrue(d)

    def test_negative_planted_url_is_detected(self):
        self.assertEqual(len(old_refs("x https://github.com/mios-dev/MiOS y")), 1)
        self.assertEqual(len(old_refs("https://raw.githubusercontent.com/mios-dev/x")), 1)

    def test_negative_new_org_and_registry_not_flagged(self):
        self.assertEqual(old_refs("https://github.com/mios-developer/MiOS"), [])
        self.assertEqual(old_refs("ghcr.io/mios-dev/mios-micro:latest"), [])


if __name__ == "__main__":
    unittest.main()
