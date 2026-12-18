#!/usr/bin/env python3
"""task_2401: deleting any ratchet ceiling from the SSOT fails a check that names the key."""
import os, re, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
CHECK = os.path.join(ROOT, "tools/drift-checks.py")

# (key, section header it sits under)
KEYS = [("max_automation_phases", "legibility"), ("max_tree_depth", "legibility"),
        ("max_retired_code_exemptions", "docs"), ("max_stale_refs", "docs"),
        ("max_key_divergence", "resolver"), ("max_exempt", "testing.negative_coverage_exempt"),
        ("libexec_bash_ceiling", "langx")]


def run(text):
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "usr/share/mios"))
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
            fh.write(text)
        p = subprocess.run([sys.executable, CHECK, "ratchet-ceilings-present"], text=True,
                           capture_output=True, env=dict(os.environ, MIOS_DRIFT_ROOT=d))
    return p.returncode, p.stdout + p.stderr


def drop(text, section, key):
    """Remove the first `key = ...` line that follows the [section] header."""
    start = text.index("\n[%s]\n" % section)
    m = re.compile(r"^%s\s*=.*\n" % re.escape(key), re.M).search(text, start + 1)
    assert m, (section, key)
    return text[:m.start()] + text[m.end():]


class RatchetCeilings(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(TOML, encoding="utf-8") as fh:
            cls.text = fh.read()

    def test_real_ssot_has_every_ceiling(self):
        rc, out = run(self.text)
        self.assertEqual(rc, 0, out)

    def test_each_deleted_ceiling_is_named(self):
        for key, section in KEYS:
            with self.subTest(key=key):
                rc, out = run(drop(self.text, section, key))
                self.assertEqual(rc, 1, out)
                self.assertIn("[%s].%s" % (section, key), out)

    def test_nonnumeric_ceiling_rejected(self):
        bad = re.sub(r"^max_tree_depth\s*=.*$", 'max_tree_depth = "9"', self.text, count=1, flags=re.M)
        rc, out = run(bad)
        self.assertEqual(rc, 1)
        self.assertIn("max_tree_depth", out)

    def test_empty_ssot_fails_not_defaults(self):
        rc, out = run("")
        self.assertEqual(rc, 1)
        self.assertIn("[legibility].max_tracked_files", out)


if __name__ == "__main__":
    unittest.main()
