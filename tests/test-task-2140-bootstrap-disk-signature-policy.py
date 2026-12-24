#!/usr/bin/env python3
"""The unit, preset and default setting of the first-boot signature-policy producer.

What the producer does is tested in its Rust module."""
import os
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
INSTALLED = ROOT / "usr/libexec/mios/mios-sigpolicy-firstboot"
UNIT = ROOT / "usr/lib/systemd/system/mios-sigpolicy-firstboot.service"
SSOT = ROOT / "usr/share/mios/mios.toml"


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
