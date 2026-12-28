#!/usr/bin/env python3
# AI-hint: Automated unit test suite for declarative Flatpak permission lockdown profiles (task_433).
# AI-doc: usr/share/doc/mios/manual/ch31-desktop-applications-and-flatpaks.md
from __future__ import annotations

import configparser
import json
import os
import subprocess
import sys
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_CLI = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-flatpak-lockdown")
_PROFILE = os.path.join(_ROOT, "etc", "flatpak", "overrides", "global")


class TestFlatpakOverrides(unittest.TestCase):
    """Validates baked Flatpak permission lockdown profiles."""

    def test_files_exist(self):
        self.assertTrue(os.path.isfile(_PROFILE), f"Missing {_PROFILE}")
        self.assertTrue(os.path.isfile(_CLI), f"Missing {_CLI}")
        self.assertTrue(os.access(_CLI, os.X_OK), f"Not executable {_CLI}")

    def test_profile_contents(self):
        cfg = configparser.ConfigParser()
        cfg.read(_PROFILE)

        sockets = cfg.get("Context", "sockets", fallback="")
        filesystems = cfg.get("Context", "filesystems", fallback="")
        devices = cfg.get("Context", "devices", fallback="")

        self.assertIn("!x11", sockets, "X11 socket must be disabled")
        self.assertIn("wayland", sockets, "Wayland socket must be enabled")
        self.assertIn("!host", filesystems, "Host filesystem access must be denied")
        fs_entries = {entry.strip() for entry in filesystems.split(";") if entry.strip()}
        self.assertNotIn("home", fs_entries, "Home filesystem access must not be granted")
        self.assertFalse(any(entry.startswith("/home") for entry in fs_entries))
        self.assertIn("!home", fs_entries, "Home filesystem access must be denied")
        self.assertIn("!all", devices, "Device access must be denied globally")
        self.assertIn("!host", filesystems)
        self.assertEqual(cfg.get("Session Bus Policy", "org.freedesktop.Flatpak"), "none")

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
        self.assertTrue(data.get("host_not_granted"))
        self.assertTrue(data.get("home_not_granted"))
        self.assertTrue(data.get("home_denied"))
        self.assertTrue(data.get("devices_denied"))
        self.assertTrue(data.get("portal_mediated"))
        self.assertTrue(data.get("flatpak_control_denied"))
        self.assertTrue(data.get("valid"))


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestFlatpakOverrides)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
