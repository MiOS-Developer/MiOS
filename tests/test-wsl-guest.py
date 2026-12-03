#!/usr/bin/env python3
# AI-hint: Regression tests for a WSL guest: mios-wsl-keepalive.service applies [wsl2].keep_alive to the Windows host as the operator on every boot.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/windows/mios-wsl-keepalive.ps1, usr/lib/systemd/system-preset/90-mios.preset
from pathlib import Path
import shlex
import subprocess
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class KeepAlive(unittest.TestCase):
    def setUp(self):
        self.ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.unit = self.ssot["units"]["mios-wsl-keepalive.service"]

    def run_unit(self, keep_alive, powershell="/usr/bin/echo"):
        # Windows PowerShell is a host program (echo shows its arguments); the WSL-only commands are shell functions.
        shell, flag, code = shlex.split(self.unit["Service"]["ExecStart"])
        stubs = (f"mios-toml-get() {{ case $* in 'paths powershell_exe') echo {powershell};; 'wsl2 keep_alive true') echo {keep_alive};; esac; }}\n"
                 "wslpath() { case $1 in -m) printf '//wsl.localhost/podman-Guest%s' \"$2\";; *) printf '%s' \"W:$2\";; esac; }\n")
        return subprocess.run([shell, flag, stubs + code], capture_output=True, text=True, timeout=30)

    def test_the_guest_installs_or_removes_the_windows_keep_alive(self):
        script = "usr/share/mios/windows/mios-wsl-keepalive.ps1"
        self.assertTrue((ROOT / script).is_file())
        for keep_alive, action in (("true", "-Install"), ("false", "-Uninstall")):
            done = self.run_unit(keep_alive)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertTrue(done.stdout.strip().endswith(f"-ExecutionPolicy Bypass -File W:/{script} {action} -FromConfig -Distro podman-Guest"), done.stdout)

    def test_a_windows_failure_fails_the_unit(self):
        self.assertNotEqual(self.run_unit("true", powershell="/usr/bin/false").returncode, 0)

    def test_every_wsl_boot_runs_it_as_the_operator(self):
        self.assertIs(self.ssot["wsl2"]["keep_alive"], True)
        self.assertEqual(self.unit["Unit"]["ConditionVirtualization"], "wsl")
        self.assertIn("mios-wsl-interop-priority.service", self.unit["Unit"]["After"])
        # operator-identity writes the host's own login name into every unit with this User.
        self.assertEqual(self.unit["Service"]["User"], "${MIOS_IDENTITY_USERNAME}")
        # systemd itself expands ${...} in a command line, before the shell sees it.
        self.assertNotIn("${", self.unit["Service"]["ExecStart"])
        preset = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text()
        self.assertIn("\nenable mios-wsl-keepalive.service\n", preset)
        # A guest that is updated with git never replays the presets: a unit it has enabled already starts this one.
        self.assertIn("mios-wsl-keepalive.service", self.ssot["units"]["mios-wsl-interop-priority.service"]["Unit"]["Wants"].split())


if __name__ == "__main__":
    unittest.main()
