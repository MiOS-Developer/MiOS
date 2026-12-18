#!/usr/bin/env python3
"""Task 1905: the conformance grandfather list can only shrink.

Runs check_grandfather_ceiling from automation/98-drift-checks.sh against a
scratch copy of the two inputs. Appending an entry must fail; removing passes.
"""
import os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIST = "usr/share/mios/templates/conformance-grandfathered.list"
TOML = "usr/share/mios/mios.toml"


class GrandfatherCeiling(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-gf-")
        for rel in (LIST, TOML):
            os.makedirs(os.path.dirname(os.path.join(self.d, rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(self.d, rel))

    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def gate(self):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=self.d, MIOS_DRIFT_ROOT=self.d,
                   MIOS_TOML_ROOT=self.d, MIOS_THEME_ROOT=self.d, MIOS_DRIFT_REQUIRE_TOOLS="0")
        return subprocess.run(["bash", os.path.join(ROOT, "automation/98-drift-checks.sh"),
                               "check_grandfather_ceiling"], env=env, capture_output=True, text=True)

    def lst(self):
        return os.path.join(self.d, LIST)

    def test_unmodified_passes(self):
        r = self.gate()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("ceiling", r.stdout)

    def test_append_fails(self):
        with open(self.lst(), "a") as f:
            f.write("usr/share/mios/new-nonconforming-file.txt\n")
        r = self.gate()
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("check_grandfather_ceiling", r.stdout + r.stderr)

    def test_comment_and_blank_do_not_count(self):
        with open(self.lst(), "a") as f:
            f.write("\n# a comment\n")
        self.assertEqual(self.gate().returncode, 0)

    def test_remove_passes(self):
        lines = open(self.lst()).read().splitlines(True)
        open(self.lst(), "w").writelines(lines[:-3])
        self.assertEqual(self.gate().returncode, 0)

    def test_missing_ceiling_fails(self):
        p = os.path.join(self.d, TOML)
        t = "".join(l for l in open(p) if not l.startswith("grandfather_ceiling"))
        open(p, "w").write(t)
        self.assertNotEqual(self.gate().returncode, 0)


if __name__ == "__main__":
    unittest.main()
