#!/usr/bin/env python3
"""task_2566: the Wasm hardware host imports read their allowlist from the SSOT.

The imports (mios_sys_gpio_read/_write, mios_sys_i2c_transfer) live in
src/mios-rs/mios-node/src/device.rs; this checks the operator-facing
[nodes.hardware_allowlist] table they are gated by.
"""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
DEVICE = ROOT / "src/mios-rs/mios-node/src/device.rs"


def table():
    data = tomllib.loads(TOML.read_text())
    return data.get("nodes", {}).get("hardware_allowlist")


class HardwareAllowlist(unittest.TestCase):
    def test_table_present_and_shaped(self):
        t = table()
        self.assertIsNotNone(t, "[nodes.hardware_allowlist] missing")
        for k in ("gpio_pins", "gpio_read_only_pins", "i2c_buses", "i2c_addresses"):
            self.assertIsInstance(t[k], list, k)
        self.assertIsInstance(t["max_i2c_transfer_len"], int)
        self.assertGreater(t["max_i2c_transfer_len"], 0)

    def test_read_only_pins_are_allowed_pins(self):
        t = table()
        self.assertTrue(set(t["gpio_read_only_pins"]) <= set(t["gpio_pins"]))

    def test_values_are_in_hardware_range(self):
        t = table()
        self.assertTrue(all(0 <= p < 1024 for p in t["gpio_pins"]))
        self.assertTrue(all(0 <= b < 256 for b in t["i2c_buses"]))
        self.assertTrue(all(0x03 <= a <= 0x77 for a in t["i2c_addresses"]))

    def test_not_an_inference_lane(self):
        # lane loaders treat [nodes.*] with an endpoint as a lane
        self.assertFalse(table().get("endpoint"))

    def test_deny_by_default_unlisted_pin(self):
        t = table()
        self.assertNotIn(0, t["gpio_pins"])
        self.assertNotIn(0x00, t["i2c_addresses"])

    def test_host_imports_gate_and_no_dev_mem(self):
        src = DEVICE.read_text()
        for fn in ("mios_sys_gpio_read", "mios_sys_gpio_write", "mios_sys_i2c_transfer"):
            self.assertRegex(src, r"pub fn %s\(" % fn)
        self.assertNotIn('"/dev/mem"', src)
        self.assertIn("PermissionDenied", src)

    def test_negative_missing_table_detected(self):
        stripped = re.sub(r"\[nodes\.hardware_allowlist\]", "[nodes.other]", TOML.read_text())
        self.assertIsNone(tomllib.loads(stripped).get("nodes", {}).get("hardware_allowlist"))


if __name__ == "__main__":
    unittest.main()
