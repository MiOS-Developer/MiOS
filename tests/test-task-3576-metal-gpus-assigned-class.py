#!/usr/bin/env python3
# AI-hint: mios-metal-vfio-gen --driverctl resolves [metal.gpu] classes to PCI devices and fails loudly. Nothing but this test uses that mode.
"""mios-metal-vfio-gen --driverctl resolves [metal.gpu] classes to PCI devices and fails loudly. Nothing but this test uses that mode."""
import os, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GEN = os.path.join(ROOT, "usr/libexec/mios/mios-metal-vfio-gen")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def run(toml, *extra, sysfs):
    env = dict(os.environ, MIOS_PCI_SYSFS=sysfs)
    return subprocess.run([GEN, toml, *extra], capture_output=True, text=True, env=env)


def fake_bus(d, devs):
    for addr, cls, boot in devs:
        p = os.path.join(d, addr)
        os.makedirs(p)
        open(os.path.join(p, "class"), "w").write(cls + "\n")
        open(os.path.join(p, "boot_vga"), "w").write(boot + "\n")


class T(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.bus = os.path.join(self.tmp.name, "bus")
        os.makedirs(self.bus)
        self.out = os.path.join(self.tmp.name, "driverctl.d")

    def test_resolves_class_into_driverctl(self):
        fake_bus(self.bus, [("0000:00:02.0", "0x030000", "1"), ("0000:0a:00.0", "0x030200", "0"),
                            ("0000:0a:00.1", "0x040300", "0")])
        r = run(TOML, "--driverctl", self.out, sysfs=self.bus)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(os.listdir(self.out), ["0000:0a:00.0"])
        self.assertEqual(open(os.path.join(self.out, "0000:0a:00.0")).read().strip(), "vfio-pci")

    def test_no_match_fails_naming_class(self):
        fake_bus(self.bus, [("0000:00:02.0", "0x030000", "1")])
        r = run(TOML, "--driverctl", self.out, sysfs=self.bus)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("discrete", r.stderr)

    def test_unwritable_device_fails_naming_device(self):
        fake_bus(self.bus, [("0000:0a:00.0", "0x030200", "0")])
        os.makedirs(self.out)
        os.makedirs(os.path.join(self.out, "0000:0a:00.0"))  # a directory blocks the file write
        r = run(TOML, "--driverctl", self.out, sysfs=self.bus)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("0000:0a:00.0", r.stderr)


if __name__ == "__main__":
    unittest.main()
