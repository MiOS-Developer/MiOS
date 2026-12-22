#!/usr/bin/env python3
# AI-hint: Tests what scripts do for the people of mios.toml: a refused entry does not stop an installation, the first start adds nobody, and a person's own tier cannot add anyone. The Rust tests check mios-people itself.
# AI-related: automation/13-accounts-db.sh, usr/libexec/mios/mios-ai-firstboot, usr/lib/mios/mios_toml.py, src/mios-rs/mios-runtime/src/port/mios_owui_accounts.rs
import copy
import subprocess
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402


class TestPeople(unittest.TestCase):
    def test_a_refused_entry_does_not_stop_an_overlay_half_way(self):
        """automation/13-accounts-db.sh: status 5 (an entry refused) is reported and the step goes on; 6 stops it."""
        text = (ROOT / "automation/13-accounts-db.sh").read_text(encoding="utf-8")
        snippet = text[text.index("_people_status=0"):text.index("esac", text.index("_people_status=0")) + 4]
        tool = "/usr/libexec/mios/mios-people --validate"
        self.assertIn(tool, snippet)
        for status, want_rc, want_warned in ((0, 0, False), (5, 0, True), (6, 6, False)):
            with self.subTest(status=status):
                script = (f"set -euo pipefail\nmios_people() {{ return {status}; }}\nmios_warn() {{ echo WARNED; }}\n"
                          + snippet.replace(tool, "mios_people") + "\necho AFTER\n")
                done = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30)
                self.assertEqual(done.returncode, want_rc, done.stderr)
                self.assertEqual("WARNED" in done.stdout, want_warned)
                self.assertEqual("AFTER" in done.stdout, want_rc == 0)

    def test_no_other_path_makes_a_person(self):
        """The first start seeds the owner and the agents, never people of [[autounattend.accounts]]: that table is
        editable from a person's own tier and the database, and it gave administrators and the published password."""
        seed = (ROOT / "usr/libexec/mios/mios-ai-firstboot").read_text(encoding="utf-8")
        self.assertNotIn('merged.get("autounattend"', seed)
        self.assertNotIn('"role": "user"', seed, "no person row besides the owner's")

    def test_a_persons_own_tier_adds_nobody(self):
        """People and the account rules are decided by root: a person's own tier or the database cannot add one."""
        vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        own = {"users": {"mallory": {"uid": 2000, "admin": True, "groups": ["wheel"]}},
               "accounts": {"apply": ["logins"], "new_person": {"allowed_verbs": ["powershell_run"]}}}
        merged = copy.deepcopy(vendor)
        mios_toml.deep_merge(merged, copy.deepcopy(own))
        mios_toml.keep_fixed(merged, [own], trusted=vendor)
        self.assertNotIn("mallory", merged.get("users", {}))
        self.assertEqual(merged["accounts"], vendor["accounts"])


if __name__ == "__main__":
    unittest.main()
