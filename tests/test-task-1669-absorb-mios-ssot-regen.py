#!/usr/bin/env python3
"""task_1669: mios-ssot-regen hands every run to `miosd ssot-regen` and returns its exit status.

The generators, their order and the failure report are tested in src/mios-rs/miosd/src/ssot_regen.rs.
"""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "usr/libexec/mios/mios-ssot-regen"
STUB = '#!/bin/sh\necho "$@"\nexit "${STUB_EXIT:-0}"\n'


def _exe(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)


class SsotRegenShim(unittest.TestCase):
    def setUp(self):
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        self.root = Path(td.name) / "root"
        self.bin = Path(td.name) / "bin"

    def run_regen(self, status="0", **env):
        env = dict(os.environ, MIOS_ROOT=str(self.root), STUB_EXIT=status, PATH=f"{self.bin}:/usr/bin:/bin", **env)
        return subprocess.run(["bash", str(SCRIPT), "extra"], env=env, capture_output=True, text=True)

    def test_named_miosd_wins(self):
        _exe(self.bin / "other", STUB)
        r = self.run_regen(MIOS_MIOSD=str(self.bin / "other"))
        self.assertEqual((r.returncode, r.stdout), (0, f"ssot-regen --root {self.root} extra\n"))

    def test_installed_miosd_and_its_failure(self):
        _exe(self.bin / "miosd", STUB)
        r = self.run_regen("5", MIOS_MIOSD="")
        self.assertEqual((r.returncode, r.stdout), (5, f"ssot-regen --root {self.root} extra\n"))

    @unittest.skipIf(Path("/usr/bin/miosd").exists(), "an installed miosd is found first")
    def test_checkout_build_is_the_last_resort(self):
        _exe(self.root / "tools/lib/native.sh", STUB)
        r = self.run_regen(MIOS_MIOSD="")
        self.assertEqual((r.returncode, r.stdout), (0, f"miosd ssot-regen --root {self.root} extra\n"))

    @unittest.skipIf(Path("/usr/bin/miosd").exists(), "an installed miosd is found first")
    def test_no_miosd_is_a_failure(self):
        self.assertNotEqual(self.run_regen(MIOS_MIOSD="").returncode, 0)


if __name__ == "__main__":
    unittest.main()
