#!/usr/bin/env python3
# AI-hint: Automated unit test suite for declarative Flatpak permission lockdown profiles (task_433).
# AI-doc: usr/share/doc/mios/manual/ch31-desktop-applications-and-flatpaks.md
from __future__ import annotations

import configparser
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_CLI = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-flatpak-lockdown")
_INIT = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-flatpak-init")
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

    def test_init_idempotent_and_operator_ownership(self):
        with tempfile.TemporaryDirectory(prefix="mios-fp-init-") as td:
            bin_dir = os.path.join(td, "bin")
            os.makedirs(bin_dir)
            calls_log = os.path.join(td, "flatpak_calls.log")
            override = os.path.join(td, "var", "lib", "flatpak", "overrides", "global")
            fake_flatpak = os.path.join(bin_dir, "flatpak")
            with open(fake_flatpak, "w", encoding="utf-8") as fh:
                fh.write(
                    "#!/bin/bash\n"
                    f"echo \"$*\" >> {calls_log!r}\n"
                    "if [[ \"$*\" == *\"--env=XCURSOR_PATH=\"* ]]; then\n"
                    f"  printf '\\nXCURSOR_PATH=~/.icons\\n' >> {override!r}\n"
                    "fi\n"
                )
            os.chmod(fake_flatpak, 0o755)
            fake_toml_get = os.path.join(bin_dir, "mios-toml-get")
            with open(fake_toml_get, "w", encoding="utf-8") as fh:
                fh.write("#!/bin/bash\necho \"$3\"\n")
            os.chmod(fake_toml_get, 0o755)

            env = dict(
                os.environ,
                PATH=f"{bin_dir}:{os.environ.get('PATH', '')}",
                FLATPAK_OVERRIDE_FILE=override,
                FLATPAK_PROFILE_FILE=_PROFILE,
                FLATPAK_TOML_GET=fake_toml_get,
                FLATPAK_EXPORTS_DIR=os.path.join(td, "no-exports"),
                FLATPAK_SYS_APPS_DIR=os.path.join(td, "no-apps"),
            )
            # Run 1: seeds from SSOT profile, applies overrides, and stamps marker.
            subprocess.run([_INIT], env=env, check=True, capture_output=True, text=True)
            with open(override, encoding="utf-8") as fh:
                run1 = fh.read()
            self.assertIn("# MiOS-managed: applied by /usr/libexec/mios/mios-flatpak-init", run1)
            self.assertIn("XCURSOR_PATH=~/.icons", run1)
            with open(calls_log, encoding="utf-8") as fh:
                calls_after_1 = fh.read().splitlines()
            self.assertGreater(len(calls_after_1), 0)

            # Simulate operator tweak via `sudo flatpak override` while keeping marker.
            with open(override, "a", encoding="utf-8") as fh:
                fh.write("# operator-kept-with-marker\n")
            # Run 2: idempotent -- does not overwrite or re-run `flatpak override`.
            subprocess.run([_INIT], env=env, check=True, capture_output=True, text=True)
            with open(override, encoding="utf-8") as fh:
                run2 = fh.read()
            self.assertIn("# operator-kept-with-marker", run2)
            with open(calls_log, encoding="utf-8") as fh:
                self.assertEqual(fh.read().splitlines(), calls_after_1)

            # Operator deletes the marker line to take full ownership.
            owned = "\n".join(
                line for line in run2.splitlines()
                if not line.startswith("# MiOS-managed:")
            ) + "\n# custom-operator-override=1\n"
            with open(override, "w", encoding="utf-8") as fh:
                fh.write(owned)
            # Run 3: preserves operator-owned file untouched (no clobber, no re-stamp).
            subprocess.run([_INIT], env=env, check=True, capture_output=True, text=True)
            with open(override, encoding="utf-8") as fh:
                run3 = fh.read()
            self.assertEqual(run3, owned)
            with open(calls_log, encoding="utf-8") as fh:
                self.assertEqual(fh.read().splitlines(), calls_after_1)


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestFlatpakOverrides)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
