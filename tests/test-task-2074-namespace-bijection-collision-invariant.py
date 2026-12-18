#!/usr/bin/env python3
"""Task 2074: namespace bijection gate (tools/namespace-bijection.py)."""
import os, subprocess, sys, tempfile, tomllib, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
TOOL = os.path.join(ROOT, "tools", "namespace-bijection.py")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def run(toml):
    return subprocess.run([sys.executable, TOOL, ROOT, toml], capture_output=True, text=True)


class T(unittest.TestCase):
    def test_current_tree_green(self):
        self.assertTrue(os.path.exists(TOOL))
        r = run(TOML)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_registered_in_drift_checks(self):
        s = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertIn("check_namespace_bijection() {", s)
        self.assertRegex(s, r"\n    check_namespace_bijection\n")

    def _with(self, extra=None, drop=None):
        text = open(TOML).read()
        if drop:
            text = text.replace(f'"{drop}", ', "", 1)
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
            f.write(text + (extra or ""))
        self.addCleanup(os.unlink, f.name)
        return run(f.name)

    def test_planted_collision_fails(self):
        # ports.ssh and a new path both derive MIOS_SSH_PORT? use a fresh pair instead:
        r = self._with('\n[ports_x]\nzz = 1\n[mios_ports_x]\nzz = 2\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_PORTS_X_ZZ", r.stderr)

    def test_removed_allowlist_entry_fails(self):
        r = self._with(drop="MIOS_SSH_PORT")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_SSH_PORT", r.stderr)

    def test_stale_allowlist_entry_fails(self):
        r = self._with(extra='\n[namespace_bijection_x]\n')  # unrelated table stays green
        self.assertEqual(r.returncode, 0, r.stderr)
        text = open(TOML).read().replace('"MIOS_SSH_PORT"', '"MIOS_SSH_PORT", "MIOS_NEVER_COLLIDES"', 1)
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
            f.write(text)
        self.addCleanup(os.unlink, f.name)
        r = run(f.name)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_NEVER_COLLIDES", r.stderr)


if __name__ == "__main__":
    unittest.main()
