#!/usr/bin/env python3
# AI-hint: Runs mios-flatpak-lockdown, the checker of the baked Flatpak permissions, on the shipped profile.
# AI-doc: usr/share/doc/mios/manual/ch31-desktop-applications-and-flatpaks.md
from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_CLI = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-flatpak-lockdown")
_PROFILE = os.path.join(_ROOT, "usr", "share", "flatpak", "overrides", "global")


class TestFlatpakOverrides(unittest.TestCase):
    """Validates baked Flatpak permission lockdown profiles."""

    def test_cli_validator(self):
        cmd = [sys.executable, _CLI] if sys.platform == "win32" or not os.access(_CLI, os.X_OK) else [_CLI]
        res = subprocess.run(
            cmd + ["--profile", _PROFILE, "--check", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        data = json.loads(res.stdout)
        self.assertEqual(data.get("status"), "valid")
        self.assertTrue(data.get("x11_disabled"))
        self.assertTrue(data.get("wayland_enabled"))
        self.assertTrue(data.get("host_fs_denied"))
        self.assertTrue(data.get("valid"))


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestFlatpakOverrides)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
