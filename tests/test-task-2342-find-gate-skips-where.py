#!/usr/bin/env python3
"""Task 2342: gate guards that skip on a missing prerequisite must fail under
MIOS_DRIFT_REQUIRE_TOOLS=1 and only warn without it."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GATE = REPO / "automation" / "98-drift-checks.sh"


def run(check, root, require, path=None):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(root))
    env.pop("MIOS_DRIFT_REQUIRE_TOOLS", None)
    env.pop("BOOTSTRAP_DIR", None)
    if require:
        env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
    if path:
        env["PATH"] = path
    p = subprocess.run(["bash", str(GATE), check], env=env, cwd=root,
                       capture_output=True, text=True, timeout=300)
    return p.returncode, p.stdout + p.stderr


class GateSkips(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-2342-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_deploy_plane_missing_deploy_files(self):
        rc, out = run("check_deploy_plane", self.tmp, True)
        self.assertNotEqual(rc, 0, out)
        self.assertIn("mios-kickstart.cfg not found", out)
        self.assertIn("ventoy.json not found", out)
        self.assertIn("MIOS_DRIFT_REQUIRE_TOOLS=1", out)

    def test_deploy_plane_warns_without_require(self):
        rc, out = run("check_deploy_plane", self.tmp, False)
        self.assertIn("WARNING: mios-kickstart.cfg not found", out)
        self.assertNotIn("never asserted", out)

    def _path_without_pwsh(self):
        d = self.tmp / "bin"
        d.mkdir()
        for entry in ("/usr/bin", "/bin"):
            for f in os.listdir(entry):
                if f in ("pwsh", "powershell", "powershell.exe") or (d / f).exists():
                    continue
                os.symlink(os.path.join(entry, f), d / f)
        return str(d)

    def _ps_root(self):
        for c in ("/mnt/c", "/c", "C:"):
            if os.path.isfile(c + "/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"):
                self.skipTest("host has an absolute-path powershell the gate always finds")
        root = self.tmp / "root"
        (root / "automation").mkdir(parents=True)
        (root / "automation" / "verify-ps-signatures.ps1").write_text("")
        return root

    def test_ps_signatures_absent_powershell_fails_closed(self):
        rc, out = run("check_ps_signatures", self._ps_root(), True, self._path_without_pwsh())
        self.assertNotEqual(rc, 0, out)
        self.assertIn("powershell absent under MIOS_DRIFT_REQUIRE_TOOLS=1", out)

    def test_ps_signatures_absent_powershell_warns_otherwise(self):
        rc, out = run("check_ps_signatures", self._ps_root(), False, self._path_without_pwsh())
        self.assertEqual(rc, 0, out)
        self.assertIn("WARNING: powershell absent", out)


if __name__ == "__main__":
    unittest.main()
