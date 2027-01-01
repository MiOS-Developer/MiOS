#!/usr/bin/env python3
# AI-hint: The repo's own tests leave no more temporary directories behind on failure than [tests].max_failure_path_leaks.
"""The repo's own tests leave no more temporary directories behind on failure than [tests].max_failure_path_leaks."""
import os, subprocess, sys, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


class FailurePath(unittest.TestCase):
    def test_gate_runs_clean_on_tree(self):
        r = subprocess.run([sys.executable, "tools/drift-checks.py", "failure-path-cleanup"], cwd=ROOT,
                           env=dict(os.environ, MIOS_DRIFT_ROOT=ROOT), capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
