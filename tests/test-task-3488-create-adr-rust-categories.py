#!/usr/bin/env python3
"""task_3488: [build.native.categories] is a projection of [rust.categories].

Runs the real `mios-gate rust-categories` (built from this tree) against the
real SSOT and against planted copies of it. Only the projection findings are
asserted; the script-ownership ceiling is a separate, older check.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t3488/target")
PROJECTION = re.compile(r"build\.native\.categories|native_outside")


def gate_bin():
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS="4")
    subprocess.run(["cargo", "build", "-q", "-p", "mios-gate"],
                   cwd=ROOT / "src/mios-rs", env=env, check=True)
    return Path(TARGET) / "debug/mios-gate"


class RustCategoriesProjection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gate = gate_bin()
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-3488-"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def findings(self, ssot_text=None):
        root = ROOT
        if ssot_text is not None:
            root = self.tmp / "root"
            shutil.rmtree(root, ignore_errors=True)
            (root / "usr/share/mios").mkdir(parents=True)
            (root / "tools").symlink_to(ROOT / "tools")
            (root / "src").symlink_to(ROOT / "src")
            (root / "usr/share/mios/mios.toml").write_text(ssot_text)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
        out = subprocess.run([str(self.gate), "rust-categories", "--root", str(root)],
                             capture_output=True, text=True)
        return [l for l in (out.stdout + out.stderr).splitlines() if PROJECTION.search(l)]

    def test_real_ssot_projection_is_clean(self):
        self.assertEqual(self.findings(), [])

    def test_planted_native_binary_is_named(self):
        s = SSOT.read_text().replace('"mios-controls", "mios-displays", "mios-shot",\n]',
                                     '"mios-controls", "mios-displays", "mios-shot", "mios-planted",\n]', 1)
        f = self.findings(s)
        self.assertTrue(any("mios-planted" in l for l in f), f)

    def test_dropped_native_binary_is_named(self):
        s = SSOT.read_text().replace('"mios-gate", "mios-probe", "miosd",', '"mios-probe", "miosd",', 1)
        f = self.findings(s)
        self.assertTrue(any("'mios-gate'" in l and "not in" in l for l in f), f)

    def test_stale_native_outside_entry_is_named(self):
        s = SSOT.read_text().replace('native_outside = [', 'native_outside = ["mios-gate", ', 1)
        f = self.findings(s)
        self.assertTrue(any("native_outside" in l and "mios-gate" in l for l in f), f)

    def test_projection_registered_as_law_surface(self):
        self.assertIn('check = "check_rust_categories", output = "[build.native.categories',
                      SSOT.read_text())


if __name__ == "__main__":
    unittest.main()
