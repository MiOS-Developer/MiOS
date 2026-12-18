#!/usr/bin/env python3
"""Task 2438: tools/sync-generated.sh refuses to capture with stray MIOS_* set."""
import os, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "sync-generated.sh"


class Capture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        gen = Path(self.tmp.name) / "mios-gen"
        gen.write_text('#!/bin/sh\necho GEN-RAN "$@"\n')
        gen.chmod(gen.stat().st_mode | stat.S_IXUSR)
        self.gen = str(gen)

    def tearDown(self):
        self.tmp.cleanup()

    def run_sync(self, **extra):
        env = {"PATH": os.environ["PATH"], "HOME": self.tmp.name,
               "MIOS_GEN_BIN": self.gen, "MIOS_ROOT": str(ROOT)}
        env.update(extra)
        return subprocess.run(["bash", str(SCRIPT)], env=env,
                              capture_output=True, text=True)

    def test_clean_env_captures(self):
        r = self.run_sync()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("GEN-RAN", r.stdout)

    def test_stray_variable_refuses_and_names_it(self):
        r = self.run_sync(MIOS_AI_MODEL="x")
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("GEN-RAN", r.stdout)
        self.assertIn("MIOS_AI_MODEL", r.stderr)

    def test_every_stray_is_named_not_filtered(self):
        r = self.run_sync(MIOS_A_ONE="1", MIOS_B_TWO="2")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_A_ONE", r.stderr)
        self.assertIn("MIOS_B_TWO", r.stderr)

    def test_explicit_override_is_loud(self):
        r = self.run_sync(MIOS_AI_MODEL="x", MIOS_SYNC_ALLOW_ENV="1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("MIOS_AI_MODEL", r.stderr)


if __name__ == "__main__":
    unittest.main()
