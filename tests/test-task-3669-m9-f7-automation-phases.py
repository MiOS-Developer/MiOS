#!/usr/bin/env python3
# AI-hint: Task 3669 fold: phases 47 and 53 are native `enable-wants` rows of [build.phases].list, not scripts, and the automation file ceilings dropped with them.
# AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/enable_wants.rs, tools/native/mios-resolver/src/lib.rs
import os, shutil, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
REAL_UNIT_DIR = Path("/usr/lib/systemd/system")
FOLDED = {
    "47-init-service.sh": ["mios-role.service", "mios-podman-gc.timer", "mios-webtools-firstboot.service"],
    "53-enable-log-copy-service.sh": ["mios-copy-build-log.service"],
}
BIN = Path(os.environ.get("MIOSD_BIN", "/var/tmp/mios-lane-x570-t3669/target/debug/miosd"))


def rows():
    doc = tomllib.loads(TOML.read_text())
    return {r["script"]: r for r in doc["build"]["phases"]["list"]}, doc


class FoldedRows(unittest.TestCase):
    def test_rows_are_native_enable_wants_with_the_old_units(self):
        by_script, _ = rows()
        for script, units in FOLDED.items():
            self.assertEqual(by_script[script].get("native"), "enable-wants", script)
            self.assertEqual(by_script[script].get("units"), units, script)

    def test_shell_scripts_are_gone(self):
        for script in FOLDED:  # a native row beside a script is a registry error
            self.assertFalse((ROOT / "automation" / script).exists(), script)

    def test_ceilings_lowered(self):
        _, doc = rows()
        self.assertLessEqual(doc["legibility"]["file_budget"]["domains"]["automation"]["max_files"], 164)
        self.assertLessEqual(doc["legibility"]["max_tracked_files"], 4586)


@unittest.skipUnless(BIN.is_file(), "built miosd not present (set MIOSD_BIN)")
class DriverRun(unittest.TestCase):
    def scratch(self):
        tmp = Path(tempfile.mkdtemp(prefix="mios-3669-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        (tmp / "root/usr/share/mios").mkdir(parents=True)
        (tmp / "root/automation").mkdir()
        shutil.copy(TOML, tmp / "root/usr/share/mios/mios.toml")
        units = tmp / "units"
        units.mkdir()
        return tmp, units

    def run_phase(self, tmp, units, phase):
        self.assertNotEqual(units.resolve(), REAL_UNIT_DIR, "refusing to touch the real system unit dir")
        self.assertTrue(str(units).startswith(tempfile.gettempdir()))
        env = {"PATH": os.environ["PATH"], "SYSTEMD_UNIT_DIR": str(units)}
        return subprocess.run([str(BIN), "build-phase", "--root", str(tmp / "root"), "--phase", phase],
                              env=env, capture_output=True, text=True)

    def test_links_present_units_and_skips_missing(self):
        tmp, units = self.scratch()
        (units / "mios-role.service").write_text("")
        (units / "mios-podman-gc.timer").write_text("")
        r = self.run_phase(tmp, units, "47-init-service.sh")
        self.assertEqual(r.returncode, 0, r.stderr)
        wants = units / "multi-user.target.wants"
        self.assertEqual(os.readlink(wants / "mios-role.service"), "../mios-role.service")
        self.assertEqual(os.readlink(wants / "mios-podman-gc.timer"), "../mios-podman-gc.timer")
        self.assertFalse((wants / "mios-webtools-firstboot.service").exists())  # negative: absent unit
        self.assertIn("not found", r.stderr)

    def test_rerun_replaces_link(self):
        tmp, units = self.scratch()
        (units / "mios-copy-build-log.service").write_text("")
        for _ in range(2):
            self.assertEqual(self.run_phase(tmp, units, "53-enable-log-copy-service.sh").returncode, 0)

    def test_competing_script_is_refused(self):
        tmp, units = self.scratch()
        (tmp / "root/automation/53-enable-log-copy-service.sh").write_text("exit 0\n")
        r = self.run_phase(tmp, units, "53-enable-log-copy-service.sh")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("competing shell implementation", r.stderr)


if __name__ == "__main__":
    unittest.main()
