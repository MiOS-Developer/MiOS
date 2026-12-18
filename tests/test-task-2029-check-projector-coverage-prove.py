#!/usr/bin/env python3
"""task_2029: check_projector_coverage -- registry claims + producer handoff."""
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
TOOL = os.path.join(ROOT, "tools", "check-projector-coverage.py")
TOML = "usr/share/mios/mios.toml"


def run(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, TOOL], env=env, capture_output=True, text=True)


class T(unittest.TestCase):
    def scratch(self, toml_edit=None, files=None):
        d = tempfile.mkdtemp(prefix="pc2029-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        s = open(os.path.join(ROOT, TOML), encoding="utf-8").read()
        if toml_edit:
            new = toml_edit(s)
            self.assertNotEqual(new, s, "mutation did not apply")
            s = new
        open(os.path.join(d, TOML), "w", encoding="utf-8").write(s)
        for rel, body in (files or {}).items():
            p = os.path.join(d, rel); os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(body)
        return d

    def test_check_registered_in_gate(self):
        g = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertIn("check_projector_coverage()", g)
        self.assertIn("\n    check_projector_coverage\n", g)

    def test_real_tree_green(self):
        r = run(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_unclaimed_artifact_fails(self):
        d = self.scratch(lambda s: s.replace('"etc/btop", "etc/cockpit"', '"etc/btop-neg", "etc/cockpit"', 1))
        r = run(d)
        self.assertEqual(r.returncode, 1)
        self.assertIn("etc/btop-neg", r.stdout)

    def test_standalone_producer_fails(self):
        d = self.scratch(lambda s: s.replace('"automation/77-composefs-verity.sh" = "task_2025"\n', "", 1),
                         {"automation/77-composefs-verity.sh": "#!/bin/bash\ncat > conf <<EOF\nEOF\n"})
        r = run(d)
        self.assertEqual(r.returncode, 1)
        self.assertIn("77-composefs-verity.sh", r.stdout)

    def test_handoff_producer_passes_and_stale_pending_fails(self):
        files = {"automation/77-composefs-verity.sh": "miosd dotfiles apply prepare-root\n"}
        r = run(self.scratch(lambda s: s.replace('"automation/77-composefs-verity.sh" = "task_2025"\n', "", 1), files))
        self.assertEqual(r.returncode, 0, r.stdout)
        r = run(self.scratch(None, files))  # still pending although migrated
        self.assertEqual(r.returncode, 1)
        self.assertIn("drop it from", r.stdout)


if __name__ == "__main__":
    unittest.main()
