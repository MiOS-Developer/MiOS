#!/usr/bin/env python3
"""Task 2363: installation/mios-install.sh must not point at root entry scripts that do not exist."""
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INSTALLER = ROOT / "installation" / "mios-install.sh"
DEAD = ("build-mios.sh", "install.sh")


def dangling(text, root):
    """Names from DEAD that the text cites while no such file is at the repo root."""
    out = []
    for name in DEAD:
        if re.search(r"(?<![\w.-])" + re.escape(name), text) and not (root / name).exists():
            out.append(name)
    return out


class RootRedirector(unittest.TestCase):
    def test_installer_cites_no_missing_root_script(self):
        self.assertEqual(dangling(INSTALLER.read_text(), ROOT), [])

    def test_installer_help_resolves(self):
        with tempfile.TemporaryDirectory() as home:
            r = subprocess.run(["bash", str(INSTALLER), "--help"], capture_output=True,
                               text=True, env={"HOME": home, "PATH": "/usr/bin:/bin"})
        self.assertEqual(r.returncode, 0)
        self.assertIn("unified MiOS provisioning dispatcher", r.stdout)

    def test_negative_detector_catches_dangling(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(dangling("see build-mios.sh", Path(d)), ["build-mios.sh"])
            (Path(d) / "build-mios.sh").write_text("")
            self.assertEqual(dangling("see build-mios.sh", Path(d)), [])


if __name__ == "__main__":
    unittest.main()
