#!/usr/bin/env python3
# AI-hint: Guards mios-podman-ps.service's snapshot writer: a unique mktemp file, so a stray
#   directory at the old fixed podman-ps.json.tmp path (seen on b550, Dec 28 2026) can't fail every run.
# AI-related: usr/lib/systemd/system/mios-podman-ps.service, usr/share/mios/mios.toml [units."mios-podman-ps.service"]
"""mios-podman-ps.service writes its snapshot through a unique temp file.

The old ExecStart wrote to the fixed path /var/lib/mios/podman-ps.json.tmp. When an empty
directory appeared at that path, every run failed with "Is a directory" (about 200 failures an
hour) and podman-ps.json stayed five days old. The live test runs the real command with a fake
podman in a scratch directory standing in for /var/lib/mios.
"""

import os
import stat
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNIT = ROOT / "usr/lib/systemd/system/mios-podman-ps.service"
TOML = ROOT / "usr/share/mios/mios.toml"
STATE = "/var/lib/mios"


def unit_exec_start():
    for line in UNIT.read_text().splitlines():
        if line.startswith("ExecStart="):
            return line[len("ExecStart=") :]
    raise AssertionError("no ExecStart in the unit")


def shell_script(exec_start):
    """The /bin/sh -c '...' body, with systemd's $$ turned back into $."""
    prefix = "/bin/sh -c '"
    assert exec_start.startswith(prefix) and exec_start.endswith("'"), exec_start
    return exec_start[len(prefix) : -1].replace("$$", "$")


class Static(unittest.TestCase):
    def test_toml_and_unit_agree(self):
        toml = tomllib.loads(TOML.read_text())["units"]["mios-podman-ps.service"]["Service"]
        self.assertEqual(toml["ExecStart"], unit_exec_start())

    def test_no_fixed_tmp_path(self):
        self.assertNotIn("podman-ps.json.tmp", unit_exec_start())
        self.assertIn("mktemp", unit_exec_start())


class Live(unittest.TestCase):
    def run_writer(self, podman_rc=0, stray_dir=False):
        tmp = Path(tempfile.mkdtemp(prefix="podman-ps-"))
        state, bindir = tmp / "state", tmp / "bin"
        state.mkdir()
        bindir.mkdir()
        fake = bindir / "podman"
        fake.write_text(f'#!/bin/sh\necho \'[{{"Id":"x"}}]\'\nexit {podman_rc}\n')
        fake.chmod(0o755)
        if stray_dir:
            (state / "podman-ps.json.tmp").mkdir()
        script = (
            shell_script(unit_exec_start())
            .replace(STATE, str(state))
            .replace("/usr/bin/podman", str(fake))
        )
        rc = subprocess.run(["/bin/sh", "-c", script]).returncode
        return rc, state

    def test_writes_snapshot_past_a_stray_directory(self):
        rc, state = self.run_writer(stray_dir=True)
        self.assertEqual(rc, 0)
        out = state / "podman-ps.json"
        self.assertEqual(out.read_text().strip(), '[{"Id":"x"}]')
        self.assertEqual(stat.S_IMODE(out.stat().st_mode), 0o644)

    def test_podman_failure_keeps_old_snapshot_and_no_leftover(self):
        rc, state = self.run_writer(podman_rc=1)
        self.assertNotEqual(rc, 0)
        self.assertFalse((state / "podman-ps.json").exists())
        self.assertEqual(sorted(os.listdir(state)), [])


if __name__ == "__main__":
    unittest.main()
