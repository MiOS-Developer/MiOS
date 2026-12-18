#!/usr/bin/env python3
# AI-hint: Task 2187: the Forgejo workflow carries the same gate steps as the GitHub one, and the parity checker fails a mutated copy.
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "tools/check-ci-workflow-parity.py"
FILES = ["usr/share/mios/mios.toml", ".github/workflows/mios-ci.yml", ".forgejo/workflows/build-mios.yml"]


def run(root):
    return subprocess.run([sys.executable, str(TOOL), str(root)], capture_output=True, text=True)


class Parity(unittest.TestCase):
    def scratch(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        for f in FILES:
            (d / f).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / f, d / f)
        return d

    def test_real_pair_passes(self):
        r = run(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_removed_step_fails(self):
        d = self.scratch()
        p = d / FILES[2]
        p.write_text(p.read_text().replace("- name: Rust format, lint and tests", "- name: renamed"))
        r = run(d)
        self.assertEqual(r.returncode, 1)
        self.assertIn("Rust format, lint and tests", r.stdout)

    def test_hollowed_step_fails(self):
        d = self.scratch()
        p = d / FILES[1]
        p.write_text(p.read_text().replace("cargo clippy", "true"))
        self.assertEqual(run(d).returncode, 1)

    def test_wired_into_drift_gate(self):
        src = (ROOT / "automation/98-drift-checks.sh").read_text()
        self.assertIn("\n    check_ci_workflow_parity\n", src)
        neg = (ROOT / "tests/drift-gate-negatives.sh").read_text()
        self.assertIn("_run_test test_ci_workflow_parity", neg)


if __name__ == "__main__":
    unittest.main()
