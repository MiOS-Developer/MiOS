#!/usr/bin/env python3
"""task_2004: generated User=/Group= come only from [services.*].

Runs mios-unit-gen (MIOS_UNIT_GEN, else the lane target dir, else target/ dirs
under tools/native) against a scratch root. Fails on a tree without
`service_account` support.
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def flat(text):
    """The miette report wraps at 80 columns ("re-\\n  │ declares"); compare without it."""
    return re.sub(r"[\s│]+", "", text)
SERVICES = """
[services.pgvector]
user = "mios-pgvector"
uid  = 826
gid  = 826
"""


def find_bin():
    cands = [os.environ.get("MIOS_UNIT_GEN", ""),
             "/var/tmp/mios-lane-x570-t2004/target/x86_64-unknown-linux-musl/debug/mios-unit-gen",
             str(ROOT / "tools/native/target/debug/mios-unit-gen")]
    for c in cands:
        if c and Path(c).is_file():
            return c
    return None


def render(service_body, extra=""):
    toml = SERVICES + extra + '\n[units."mios-x.service".Unit]\nDescription = "x"\n' \
        '\n[units."mios-x.service".Service]\n' + service_body
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "usr/share/mios"
        p.mkdir(parents=True)
        (p / "mios.toml").write_text(toml)
        return subprocess.run([find_bin(), "--root", d, "--render", "mios-x.service"],
                              capture_output=True, text=True)


class BindServiceAccount(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not find_bin():
            raise unittest.SkipTest("mios-unit-gen not built (set MIOS_UNIT_GEN)")

    def test_source_has_module(self):
        self.assertTrue((ROOT / "tools/native/mios-unit-gen/src/service_account.rs").is_file())

    def test_user_group_derived_from_services(self):
        r = render('service_account = "pgvector"\nExecStart = "/bin/true"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("User=mios-pgvector\n", r.stdout)
        self.assertIn("Group=mios-pgvector\n", r.stdout)
        self.assertNotIn("service_account", r.stdout)

    def test_unknown_account_fails(self):
        r = render('service_account = "nope"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(flat("not in [services"), flat(r.stderr))

    def test_redeclared_user_fails(self):
        r = render('service_account = "pgvector"\nUser = "mios-pgvector"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(flat("identity comes from"), flat(r.stderr))

    def test_placeholder_default_mismatch_fails(self):
        r = render('User = "${MIOS_SERVICES_PGVECTOR_UID:-999}"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(flat("disagrees"), flat(r.stderr))

    def test_matching_placeholder_and_literal_uid(self):
        self.assertEqual(render('User = "${MIOS_SERVICES_PGVECTOR_UID:-826}"\n').returncode, 0)
        r = render('User = "826"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(flat("re-declares"), flat(r.stderr))

    def test_real_ssot_still_renders(self):
        r = subprocess.run([find_bin(), "--root", str(ROOT), "--render", "mios-storage-link.service"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
