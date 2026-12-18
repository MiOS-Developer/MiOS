#!/usr/bin/env python3
# AI-hint: Task 3555: the CI tag plan comes from [image.streams] (testing, stable, dated).
import os, re, shutil, subprocess, sys, tempfile, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = "usr/share/mios/mios.toml"

def plan(root, *extra):
    env = dict(os.environ, MIOS_ROOT=root)
    env.pop("MIOS_DRIFT_ROOT", None)
    return subprocess.run([sys.executable, os.path.join(ROOT, "tools/ci-suites.py"), "--tag-plan", *extra],
                          capture_output=True, text=True, env=env)

class TagPlan(unittest.TestCase):
    def scratch(self, edit=lambda s: s):
        d = tempfile.mkdtemp(); self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        s = open(os.path.join(ROOT, TOML)).read()
        open(os.path.join(d, TOML), "w").write(edit(s))
        return d

    def test_plan_has_testing_stable_dated(self):
        r = plan(ROOT, "20261217")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.split(), ["testing", "stable", "20261217"])

    def test_default_date_is_dated(self):
        r = plan(ROOT)
        self.assertRegex(r.stdout.split()[2], r"^\d{8}$")

    def test_dropped_streams_fail(self):
        for key in ("testing", "stable", "dated"):
            d = self.scratch(lambda s: re.sub(rf"(?m)^{key}\s+= \{{.*\n", "", s, 1))
            r = plan(d)
            self.assertEqual(r.returncode, 1, key)
            self.assertRegex(r.stderr, r"streams|testing|stable")
            self.assertIn(key, r.stderr)

    def test_update_command(self):
        s = open(os.path.join(ROOT, TOML)).read()
        self.assertIn('update_command  = "bootc upgrade --apply --soft-reboot=auto"', s)

if __name__ == "__main__":
    unittest.main()
