#!/usr/bin/env python3
# AI-hint: task_1644 - phase 77 is a toggle shim over `miosd seal-composefs` (+ --check).
"""Shim contract test; run as `python3 tests/test-task-1644-port-composefs-verity-miosd.py`."""
import os, pathlib, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "77-composefs-verity.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"


class Shim(unittest.TestCase):
    def run_phase(self, native, args=(), stub=True, rc=0):
        d = pathlib.Path(tempfile.mkdtemp())
        log = d / "calls.log"
        toml = d / "mios.toml"
        # Real SSOT (the prepare-root bytes come from [dotfiles.registry.prepare-root]) with the toggle pinned.
        import re
        toml.write_text(re.sub(r'(?m)^composefs_native\s*=.*$', 'composefs_native = %s' % native, TOML.read_text(), count=1))
        env = dict(os.environ, MIOS_TOML=str(toml), COMPOSEFS_CONF=str(d / "prepare-root.conf"),
                   HOME=str(d), SYSTEMD_ETC_DIR=str(d / "sd"))
        env.pop("MIOS_COMPOSEFS_NATIVE", None)
        if stub:
            m = d / "miosd"
            m.write_text('#!/bin/sh\necho "$@" >> %s\nexit %d\n' % (log, rc))
            m.chmod(0o755)
            env["MIOS_MIOSD_BIN"] = str(m)
        else:
            env["MIOS_MIOSD_BIN"] = str(d / "absent")
        p = subprocess.run(["bash", str(SCRIPT), *args], env=env, capture_output=True, text=True)
        return p, log, d

    def test_toml_declares_toggle(self):
        self.assertRegex(TOML.read_text(), r"(?m)^composefs_native\s*=\s*(true|false)")

    def test_native_delegates(self):
        p, log, d = self.run_phase("true")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(log.read_text().strip(), "seal-composefs")
        self.assertFalse((d / "prepare-root.conf").exists())

    def test_check_flag_delegates_and_propagates_failure(self):
        p, log, _ = self.run_phase("true", ["--check"], rc=3)
        self.assertEqual(p.returncode, 3)
        self.assertEqual(log.read_text().strip(), "seal-composefs --check")

    def test_toggle_off_runs_legacy(self):
        p, log, d = self.run_phase("false")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertFalse(log.exists())
        self.assertIn("enabled = verity", (d / "prepare-root.conf").read_text())

    def test_native_without_miosd_fails(self):
        p, _, d = self.run_phase("true", stub=False)
        self.assertNotEqual(p.returncode, 0)
        self.assertFalse((d / "prepare-root.conf").exists())


MIOSD = pathlib.Path(os.environ.get("MIOSD_BIN", "/var/tmp/mios-lane-x570-t1644/target/debug/miosd"))
MODULE = ROOT / "src/mios-rs/miosd/src/seal_composefs.rs"


class Native(unittest.TestCase):
    def test_module_and_registration_exist(self):
        self.assertTrue(MODULE.is_file(), "seal_composefs.rs missing")
        main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
        self.assertIn("SealComposefs", main)
        self.assertIn("composefs_native = true", TOML.read_text())

    def setUp(self):
        if not MIOSD.is_file():
            self.skipTest("miosd not built (set MIOSD_BIN)")
        self.d = pathlib.Path(tempfile.mkdtemp())
        (self.d / "mios.toml").write_text('[security]\ncomposefs_mode = "verity"\nmask_systemd_remount_fs = true\n')
        self.conf = self.d / "prepare-root.conf"
        self.sd = self.d / "sd"

    def miosd(self, *a):
        env = {k: v for k, v in os.environ.items() if k not in ("COMPOSEFS_CONF", "SYSTEMD_ETC_DIR")}
        return subprocess.run([str(MIOSD), "seal-composefs", "--toml", str(self.d / "mios.toml"),
                               "--conf", str(self.conf), "--etc-systemd", str(self.sd), *a],
                              env=env, capture_output=True, text=True)

    def test_seal_matches_golden_and_check_passes(self):
        self.assertEqual(self.miosd().returncode, 0)
        golden = ROOT / "usr/lib/ostree/prepare-root.conf"
        self.assertEqual(self.conf.read_text(), golden.read_text())
        self.assertEqual(self.miosd("--check").returncode, 0)

    def test_check_fails_on_each_regression(self):
        self.assertEqual(self.miosd("--check").returncode, 1)
        self.assertIn("ConfMissing", self.miosd("--check").stderr)
        self.conf.write_text("[composefs]\nenabled = off\n[root]\ntransient = true\n[etc]\ntransient = false\n")
        err = self.miosd("--check").stderr
        self.assertIn("ModeMismatch", err)
        self.assertIn("TransientSet: [root]", err)
        self.assertNotIn("TransientSet: [etc]", err)

    def test_check_detects_missing_mask(self):
        self.miosd()
        link = self.sd / "systemd-remount-fs.service"
        self.assertEqual(os.readlink(link), "/dev/null")
        link.unlink()
        p = self.miosd("--check")
        self.assertEqual(p.returncode, 1)
        self.assertIn("MaskMissing", p.stderr)


if __name__ == "__main__":
    unittest.main()
