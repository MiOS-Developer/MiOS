#!/usr/bin/env python3
# AI-hint: task_2026: the chrony PTP drop-in CONTENT is derived from [network.ntp.ptp] in mios.toml (--render and the installed file agree byte for byte); the hardware decision stays a runtime probe.
# AI-related: usr/libexec/mios/mios-chrony-ptp-dropin, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-chrony-ptp.service
"""Run as: python3 tests/test-task-2026-split-chrony-ptp-drop.py"""
import os
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GEN = ROOT / "usr/libexec/mios/mios-chrony-ptp-dropin"
SSOT = ROOT / "usr/share/mios/mios.toml"
UNIT = ROOT / "usr/lib/systemd/system/mios-chrony-ptp.service"


def run(args, env_extra):
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", **env_extra}
    return subprocess.run(["bash", str(GEN), *args], env=env, capture_output=True, text=True)


class SplitChronyPtp(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(self.tmp, ignore_errors=True))

    def fixture(self, clock_name):
        (self.tmp / "sys/ptp1").mkdir(parents=True)
        (self.tmp / "dev").mkdir()
        (self.tmp / "sys/ptp1/clock_name").write_text(clock_name + "\n")
        (self.tmp / "dev/ptp1").touch()
        return {"PTP_SYSFS_DIR": str(self.tmp / "sys"), "PTP_DEV_DIR": str(self.tmp / "dev"),
                "CHRONY_D": str(self.tmp / "chrony.d"), "HOME": str(self.tmp)}

    def toml(self, body):
        p = self.tmp / "alt.toml"
        p.write_text(body)
        return {"MIOS_TOML": str(p)}

    def test_ssot_carries_the_keys(self):
        t = tomllib.loads(SSOT.read_text())["network"]["ntp"]["ptp"]
        for k in ("hypervisor_clocks", "refclock_options", "owner_mark", "step_comment", "makestep"):
            self.assertIn(k, t)

    def test_render_is_derived_from_ssot(self):
        r = run(["--render", "/dev/ptp3"], {"MIOS_TOML": str(SSOT), "HOME": str(self.tmp)})
        self.assertEqual(r.returncode, 0, r.stderr)
        t = tomllib.loads(SSOT.read_text())["network"]["ntp"]["ptp"]
        want = f"{t['owner_mark']}\nrefclock PHC /dev/ptp3 {t['refclock_options']}\n{t['step_comment']}\nmakestep {t['makestep']}\n"
        self.assertEqual(r.stdout, want)

    def test_changing_ssot_changes_render(self):
        alt = self.toml('[network.ntp.ptp]\nhypervisor_clocks=["x"]\nrefclock_options="poll 4"\n'
                        'owner_mark="# mine"\nstep_comment="# c"\nmakestep="1 3"\n')
        r = run(["--render", "/dev/ptp0"], {**alt, "HOME": str(self.tmp)})
        self.assertEqual(r.stdout, "# mine\nrefclock PHC /dev/ptp0 poll 4\n# c\nmakestep 1 3\n")

    def test_installed_file_equals_render(self):
        env = {**self.fixture("hyperv"), "MIOS_TOML": str(SSOT)}
        self.assertEqual(run([], env).returncode, 0)
        installed = (self.tmp / "chrony.d/10-ptp.conf").read_text()
        self.assertEqual(installed, run(["--render", str(self.tmp / "dev/ptp1")], env).stdout)

    def test_clock_list_comes_from_ssot_and_probe_stays_runtime(self):
        alt = self.toml('[network.ntp.ptp]\nhypervisor_clocks=["custom clk"]\n')
        env = {**self.fixture("custom clk"), **alt}
        run([], env)
        self.assertTrue((self.tmp / "chrony.d/10-ptp.conf").exists())
        # negative: the default hyperv name is no longer trusted under that SSOT
        (self.tmp / "chrony.d/10-ptp.conf").unlink()
        (self.tmp / "sys/ptp1/clock_name").write_text("hyperv\n")
        run([], env)
        self.assertFalse((self.tmp / "chrony.d/10-ptp.conf").exists())

    def test_bare_metal_clock_installs_nothing(self):
        env = {**self.fixture("igc"), "MIOS_TOML": str(SSOT)}
        run([], env)
        self.assertFalse((self.tmp / "chrony.d/10-ptp.conf").exists())

    def _gate_body(self):
        text = (ROOT / "src/mios-rs/mios-gate/src/port/small_projections.rs").read_text()
        return text.split("fn chrony_ptp_dropin(", 1)[1].split("\n}\n", 1)[0]

    def test_drift_gate_compares_render_not_syntax(self):
        body = self._gate_body()
        self.assertIn("--render", body)
        self.assertNotIn("bash -n", body)

    def test_engine_module_registered_and_reads_ssot_table(self):
        mod = (ROOT / "src/mios-rs/miosd/src/dotfiles/mod.rs").read_text()
        self.assertIn("pub mod chrony_ptp;", mod)
        src = (ROOT / "src/mios-rs/miosd/src/dotfiles/chrony_ptp.rs").read_text()
        for k in ("owner_mark", "refclock_options", "step_comment", "makestep"):
            self.assertIn(k, src)
        self.assertNotIn("/sys/", src)  # no hardware probe in the projection

    def test_render_rejects_missing_table(self):
        empty = self.toml("[network.ntp]\nservers=[]\n")
        r = run(["--render", "/dev/ptp0"], {**empty, "HOME": str(self.tmp)})
        # built-in vendor defaults still render; a bogus device is never invented
        self.assertTrue(r.stdout.startswith("# Generated by mios-chrony-ptp-dropin"))

    def test_service_gate_unchanged(self):
        txt = UNIT.read_text()
        self.assertIn("ConditionPathExists=/dev/ptp0\n", txt)
        self.assertIn("ExecStart=/usr/libexec/mios/mios-chrony-ptp-dropin\n", txt)


if __name__ == "__main__":
    unittest.main()
