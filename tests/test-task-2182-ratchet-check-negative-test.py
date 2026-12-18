#!/usr/bin/env python3
"""task_2182: check_negative_test_coverage derives its required set from defined checks."""
import os, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PY = os.path.join(ROOT, "tools", "drift-checks.py")

TOML = '[testing.negative_coverage_exempt]\nmax_exempt = {cap}\nexempt = [{ex}]\n'


def run(checks, negatives, ex=(), cap=1):
    with tempfile.TemporaryDirectory() as d:
        for rel, body in (("automation/98-drift-checks.sh", checks),
                          ("tests/drift-gate-negatives.sh", negatives),
                          ("usr/share/mios/mios.toml",
                           TOML.format(cap=cap, ex=",".join(f'"{e}"' for e in ex)))):
            path = os.path.join(d, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(body)
        env = dict(os.environ, MIOS_DRIFT_ROOT=d)
        return subprocess.run([sys.executable, PY, "negative-test-coverage"],
                              env=env, capture_output=True, text=True)


DEFS = "check_alpha() {\n  :\n}\ncheck_beta() {\n  :\n}\n"


class NegativeCoverageDerived(unittest.TestCase):
    def test_all_defined_covered_passes(self):
        r = run(DEFS, "test_a() {\n check_alpha\n check_beta\n}\n")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_new_check_without_negative_fails(self):
        r = run(DEFS, "test_a() {\n check_alpha\n}\n")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check_beta", r.stderr)

    def test_exempt_check_passes(self):
        r = run(DEFS, "test_a() {\n check_alpha\n}\n", ex=["check_beta"])
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_roster_above_ceiling_fails(self):
        r = run(DEFS, "", ex=["check_alpha", "check_beta"], cap=1)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("ceiling", r.stderr)

    def test_exempt_entry_not_defined_fails(self):
        r = run(DEFS, "check_alpha\ncheck_beta\n", ex=["check_gone"])
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check_gone", r.stderr)

    def test_no_definitions_fails(self):
        r = run("echo nothing\n", "check_alpha\n")
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
