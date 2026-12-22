#!/usr/bin/env python3
"""task 2140: firstboot producer bootstraps on-disk signature-policy enforcement.

Runs the producer against a scratch root with a logging `bootc` stub."""
import os
import pathlib
import stat
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PRODUCER = [str(ROOT / "tools/lib/miosd.sh"), "mios-sigpolicy-firstboot"]
INSTALLED = ROOT / "usr/libexec/mios/mios-sigpolicy-firstboot"
UNIT = ROOT / "usr/lib/systemd/system/mios-sigpolicy-firstboot.service"
SSOT = ROOT / "usr/share/mios/mios.toml"

STATUS = '{"status":{"booted":{"image":{"image":{"image":"ghcr.io/mios-dev/mios:latest","transport":"registry"}}}}}'


class Producer(unittest.TestCase):
    def run_producer(self, toml_body, bootc_rc=0, status=STATUS):
        d = pathlib.Path(tempfile.mkdtemp(prefix="mios-sigpol-"))
        (d / "usr/share/mios").mkdir(parents=True)
        (d / "usr/share/mios/mios.toml").write_text(toml_body)
        stub = d / "bootc"
        stub.write_text(f"#!/bin/sh\necho \"$@\" >> {d}/calls\n"
                        f"[ \"$1\" = status ] && {{ echo '{status}'; exit 0; }}\nexit {bootc_rc}\n")
        stub.chmod(stub.stat().st_mode | stat.S_IEXEC)
        env = dict(os.environ, MIOS_TOML_ROOT=str(d),
                   MIOS_VENDOR_TOML=str(d / "usr/share/mios/mios.toml"), MIOS_VENDOR_TOML_D=str(d / "none.d"),
                   MIOS_HOST_TOML=str(d / "none-host.toml"), MIOS_USER_TOML=str(d / "none-user.toml"),
                   MIOS_SIGPOLICY_BOOTC=str(stub),
                   MIOS_SIGPOLICY_STATE_DIR=str(d / "state"))
        r = subprocess.run(PRODUCER, env=env, capture_output=True, text=True)
        if r.returncode == 127:
            self.skipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
        calls = (d / "calls").read_text() if (d / "calls").exists() else ""
        sentinel = (d / "state/.sigpolicy-enforce-firstboot-done").exists()
        return r, calls, sentinel

    def test_disabled_is_clean_noop(self):
        r, calls, sentinel = self.run_producer('[security.sigstore]\npolicy_mode = "insecureAcceptAnything"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(calls, "")
        self.assertFalse(sentinel)

    def test_sigstore_signed_mode_switches_once(self):
        r, calls, sentinel = self.run_producer('[security.sigstore]\npolicy_mode = "sigstoreSigned"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("switch --enforce-container-sigpolicy --transport registry ghcr.io/mios-dev/mios:latest", calls)
        self.assertTrue(sentinel)

    def test_flag_enables(self):
        r, calls, sentinel = self.run_producer('[security.sigstore]\nenforce_on_disk = true\n')
        self.assertIn("--enforce-container-sigpolicy", calls)
        self.assertTrue(sentinel)

    def test_switch_failure_degrades_open(self):
        r, calls, sentinel = self.run_producer('[security.sigstore]\nenforce_on_disk = true\n', bootc_rc=1,
                                               status=STATUS)
        # the stub fails `switch` only through exit code of non-status calls
        self.assertEqual(r.returncode, 0)
        self.assertFalse(sentinel)

    def test_bad_status_and_bad_flag_degrade_open(self):
        r, calls, sentinel = self.run_producer('[security.sigstore]\nenforce_on_disk = true\n', status="{}")
        self.assertEqual(r.returncode, 0)
        self.assertNotIn("switch", calls)
        self.assertFalse(sentinel)
        r, calls, sentinel = self.run_producer('[security.sigstore]\nenforce_on_disk = "yes"\n')
        self.assertEqual(r.returncode, 0)
        self.assertEqual(calls, "")


class Wiring(unittest.TestCase):
    def test_ssot_flag_present_and_off(self):
        sec = tomllib.loads(SSOT.read_text())["security"]["sigstore"]
        self.assertIs(sec.get("enforce_on_disk"), False)

    def test_unit_degrade_open_and_sentinel_guarded(self):
        u = UNIT.read_text()
        self.assertIn("ExecStart=/usr/libexec/mios/mios-sigpolicy-firstboot", u)
        self.assertIn("ConditionPathExists=!/var/lib/mios/.sigpolicy-enforce-firstboot-done", u)
        self.assertIn("Type=oneshot", u)
        self.assertEqual((INSTALLED.parent / os.readlink(INSTALLED)).resolve(), ROOT / "usr/bin/miosd")

    def test_preset_enables_unit(self):
        p = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text()
        self.assertIn("enable mios-sigpolicy-firstboot.service", p)


if __name__ == "__main__":
    unittest.main()
