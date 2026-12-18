#!/usr/bin/env python3
"""Task 1989: the [units.*] generator is registered in [laws.projection_registry]."""
import os, re, tempfile, unittest, subprocess, sys, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def surfaces(path=TOML):
    with open(path, "rb") as f:
        return tomllib.load(f)["laws"]["projection_registry"]["surfaces"]


class UnitRegistry(unittest.TestCase):
    def test_unit_generator_and_check_registered(self):
        hits = [s for s in surfaces() if s["check"] == "check_unit_projection"]
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0]["generator"], "tools/native/mios-unit-gen/src/lib.rs")
        for word in ("--check", "--selftest", "[units.*]"):
            self.assertIn(word, hits[0]["output"])

    def test_check_function_exists(self):
        code = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertRegex(code, re.compile(r"^check_unit_projection\s*\(\)", re.M))

    def test_registry_check_green_and_catches_missing(self):
        env = dict(os.environ, MIOS_DRIFT_ROOT=ROOT)
        r = subprocess.run([sys.executable, "tools/drift-checks.py", "projection-registry"],
                           cwd=ROOT, env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        # negative: a scratch root whose registry names a check that does not exist
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(d + "/usr/share/mios"); os.makedirs(d + "/automation")
            open(d + "/automation/98-drift-checks.sh", "w").write("check_other() { :; }\n")
            open(d + "/usr/share/mios/mios.toml", "w").write(
                '[laws.projection_registry]\nsurfaces=[{generator="x",check="check_unit_projection",output="y"}]\n')
            r = subprocess.run([sys.executable, os.path.join(ROOT, "tools/drift-checks.py"), "projection-registry"],
                               env=dict(os.environ, MIOS_DRIFT_ROOT=d), capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
