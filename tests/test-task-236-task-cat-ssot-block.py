#!/usr/bin/env python3
"""task_236: the [cat] SSOT block exists and check_cat_ssot fails when a key goes missing."""
import os, re, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
DRIFT = os.path.join(ROOT, "automation/98-drift-checks.sh")


def drift(toml_path):
    env = dict(os.environ, MIOS_CAT_TOML=toml_path, MIOS_DRIFT_ROOT=ROOT)
    return subprocess.run(["bash", DRIFT, "check_cat_ssot"], cwd=ROOT, env=env,
                          capture_output=True, text=True, timeout=120)


class CatSsot(unittest.TestCase):
    def setUp(self):
        self.d = tomllib.load(open(TOML, "rb"))
        self.text = open(TOML).read()

    def test_block_values(self):
        c = self.d["cat"]
        for k in ("drivepath", "medicatver", "cache_path"):
            self.assertTrue(c[k])
        self.assertEqual(c["repo_partition"]["label"], "MiOS-Repo")
        self.assertEqual(c["data_partition"]["label"], "MiOS-Data")
        self.assertEqual(c["data_partition"]["min_disk_gb"], 512)
        self.assertEqual(c["models"], "ai.bake_models")

    def test_real_ssot_passes(self):
        r = drift(TOML)
        self.assertEqual(r.returncode, 0, r.stderr + r.stdout)

    def _mutated(self, old, new):
        self.assertIn(old, self.text)
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
            f.write(self.text.replace(old, new, 1))
        self.addCleanup(os.unlink, f.name)
        return drift(f.name)

    def test_missing_key_fails(self):
        r = self._mutated('[cat]\n', '[catx]\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("[cat]", r.stderr)

    def test_missing_subkey_fails(self):
        r = self._mutated('[cat.data_partition]\nlabel             = "MiOS-Data"\nmin_disk_gb       = 512',
                          '[cat.data_partition]\nlabel             = "MiOS-Data"')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("min_disk_gb", r.stderr)

    def test_divergence_from_field_fails(self):
        r = self._mutated('medicatver        = "21.12"\ncache_path        = "M:\\\\MediCat',
                          'medicatver        = "99.9"\ncache_path        = "M:\\\\MediCat')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("medicatver", r.stderr)


if __name__ == "__main__":
    unittest.main()
