#!/usr/bin/env python3
# AI-hint: task_1639: host-tool record/replay seam (mios_hostshim_install in automation/lib/common.sh).
"""task_1639: host-tool record/replay seam (mios_hostshim_install in automation/lib/common.sh)."""
import os, subprocess, tempfile, unittest, stat, shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMMON = ROOT / "automation/lib/common.sh"
TOML = ROOT / "usr/share/mios/mios.toml"


def bash(script, env=None, cwd=None):
    e = dict(os.environ, **(env or {}))
    return subprocess.run(["bash", "-c", script], capture_output=True, text=True, env=e, cwd=cwd, stdin=subprocess.DEVNULL)


class HostShim(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="hostshim-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.real = self.tmp / "real"; self.real.mkdir()
        tool = self.real / "semanage"
        tool.write_text('#!/bin/bash\necho "out:$*:$(cat)"; echo err >&2; exit 3\n')
        tool.chmod(tool.stat().st_mode | stat.S_IXUSR)
        self.shim, self.fx = self.tmp / "shim", self.tmp / "fx"

    def run_phase(self, mode, path, cmd):
        s = (f'source "{COMMON}" >/dev/null 2>&1; '
             f'mios_hostshim_install "{self.shim}" {mode} "{self.fx}" || exit 90; '
             f'export PATH="{self.shim}:{path}"; {cmd}')
        return bash(s)

    def test_toml_declares_hostshim(self):
        t = TOML.read_text()
        self.assertIn("\n[hostshim]\n", t)
        for tool in ("podman", "semanage", "nvidia-ctk", "systemd-analyze"):
            self.assertIn(tool, t.split("[hostshim]")[1].split("\n[")[0])

    def test_record_then_replay_without_real_tool(self):
        cmd = 'printf "port x\\n" | semanage import; echo rc=$?'
        rec = self.run_phase("record", f"{self.real}:/usr/bin:/bin", cmd)
        self.assertIn("out:import:port x", rec.stdout)
        self.assertIn("rc=3", rec.stdout)
        self.assertTrue(list((self.fx / "semanage").glob("*.rc")))
        # replay: real tool absent from PATH entirely
        rep = self.run_phase("replay", "/usr/bin:/bin", cmd)
        self.assertEqual(rep.stdout, rec.stdout)
        self.assertIn("err", rep.stderr)
        self.assertFalse((self.fx / "MISSES").exists())

    def test_replay_mismatch_fails(self):
        self.run_phase("record", f"{self.real}:/usr/bin:/bin", "semanage import </dev/null")
        for cmd in ("semanage export </dev/null",          # different argv
                    "echo extra | semanage import"):        # different stdin
            r = self.run_phase("replay", "/usr/bin:/bin", cmd)
            self.assertEqual(r.returncode, 97, cmd)
            self.assertIn("no recorded fixture", r.stderr)
        self.assertTrue((self.fx / "MISSES").exists())

    def test_bad_mode_and_missing_fixtures_rejected(self):
        r = bash(f'source "{COMMON}" >/dev/null 2>&1; mios_hostshim_install "{self.shim}" bogus "{self.fx}"')
        self.assertNotEqual(r.returncode, 0)
        r = bash(f'source "{COMMON}" >/dev/null 2>&1; unset MIOS_HOSTSHIM_FIXTURES; mios_hostshim_install "{self.shim}" replay')
        self.assertNotEqual(r.returncode, 0)

    def test_record_without_real_tool_fails(self):
        os.environ["MIOS_HOSTSHIM_TOOLS"] = "mios-no-such-host-tool"
        self.addCleanup(os.environ.pop, "MIOS_HOSTSHIM_TOOLS", None)
        r = self.run_phase("record", "/usr/bin:/bin", "mios-no-such-host-tool x")
        self.assertEqual(r.returncode, 127)


if __name__ == "__main__":
    unittest.main()
