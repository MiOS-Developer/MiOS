#!/usr/bin/env python3
"""task 3554: tools/ci-suites.py --matrix emits the [ci.tier_matrix] job matrix."""
import importlib.util, json, os, subprocess, sys, tempfile, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "ci-suites.py")


def run(root=None):
    env = dict(os.environ)
    if root:
        env["MIOS_ROOT"] = root
    return subprocess.run([sys.executable, TOOL, "--matrix"], cwd=ROOT,
                          capture_output=True, text=True, env=env)


def load_module():
    sys.path.insert(0, os.path.join(ROOT, "tools"))
    spec = importlib.util.spec_from_file_location("ci_suites", TOOL)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


class Matrix(unittest.TestCase):
    def test_emits_json_with_lint_first_and_timeouts(self):
        r = run()
        self.assertEqual(r.returncode, 0, r.stderr)
        inc = json.loads(r.stdout)["include"]
        self.assertEqual(inc[0]["tier"], "lint")
        self.assertTrue(all(isinstance(i["timeout_minutes"], int) and i["timeout_minutes"] > 0 for i in inc))

    def test_covers_exactly_the_ssot_tiers(self):
        m = load_module()
        ci = m._load(ROOT)
        self.assertEqual(m.matrix_violations(ci), [])
        self.assertEqual({i["tier"] for i in json.loads(run().stdout)["include"]}, set(ci["tiers"]))

    def test_negative_missing_tier_and_timeout(self):
        m = load_module()
        ci = json.loads(json.dumps(m._load(ROOT)))
        ci["tier_matrix"]["order"] = ["lint", "unit"]
        self.assertTrue(any("once" in v for v in m.matrix_violations(ci)))
        ci = json.loads(json.dumps(m._load(ROOT)))
        del ci["tier_matrix"]["timeout_minutes"]["gate"]
        self.assertTrue(any("timeout" in v for v in m.matrix_violations(ci)))
        ci["tier_matrix"] = {}
        self.assertTrue(m.matrix_violations(ci))


if __name__ == "__main__":
    unittest.main()
