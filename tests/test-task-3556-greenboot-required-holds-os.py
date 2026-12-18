#!/usr/bin/env python3
"""Task 3556: greenboot required.d is OS level only; app-plane probes live in wanted.d."""
import os, shutil, subprocess, sys, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GB = "usr/lib/greenboot/check"
TOML = "usr/share/mios/mios.toml"
APP = ("40-mios-ai-plane.sh", "55-mios-db-check.sh")


def drift(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    env.pop("MIOS_DRIFT_GB_DIR", None)
    return subprocess.run([sys.executable, "-I", os.path.join(ROOT, "tools/drift-checks.py"), "greenboot"],
                          cwd=root, env=env, capture_output=True, text=True)


class GreenbootSplit(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-gb3556-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        os.makedirs(os.path.join(self.tmp, "usr/share/mios"))
        shutil.copy(os.path.join(ROOT, TOML), os.path.join(self.tmp, TOML))
        shutil.copytree(os.path.join(ROOT, GB), os.path.join(self.tmp, GB))
        shutil.copytree(os.path.join(ROOT, "usr/lib/systemd/system"), os.path.join(self.tmp, "usr/lib/systemd/system"))

    def test_toml_declares_split(self):
        with open(os.path.join(ROOT, TOML), "rb") as f:
            gb = tomllib.load(f)["greenboot"]
        self.assertTrue(gb["required"]["scripts"])
        self.assertTrue(gb["required"]["forbidden_markers"])
        for n in APP:
            self.assertIn(n, gb["wanted"]["scripts"])
            self.assertNotIn(n, gb["required"]["scripts"])

    def test_tree_has_no_app_plane_in_required(self):
        for n in APP:
            self.assertFalse(os.path.exists(os.path.join(ROOT, GB, "required.d", n)), n)
            self.assertTrue(os.path.exists(os.path.join(ROOT, GB, "wanted.d", n)), n)

    def test_gate_passes_on_real_tree(self):
        r = drift(self.tmp)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_negative_probe_in_required_fails(self):
        shutil.copy(os.path.join(self.tmp, GB, "wanted.d", APP[0]), os.path.join(self.tmp, GB, "required.d", APP[0]))
        r = drift(self.tmp)
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stdout, r"greenboot.*required")

    def test_negative_unlisted_script_in_required_fails(self):
        with open(os.path.join(self.tmp, GB, "required.d", "90-new.sh"), "w") as f:
            f.write("#!/usr/bin/bash\nexit 0\n")
        r = drift(self.tmp)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("90-new.sh", r.stdout)


if __name__ == "__main__":
    unittest.main()
