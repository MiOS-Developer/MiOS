#!/usr/bin/env python3
"""task_3524: every disk format the boot test can run on declares its VM shape.
Run: python3 tests/test-task-3524-build-test-mios-image.py"""
import os, re, sys, unittest, tomllib

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
    CFG = tomllib.load(f)
FORMATS = CFG["deploy"]["formats"]
DISKS = ("vhdx", "qcow2", "raw")


def mib(v):
    m = re.fullmatch(r"(\d+)(MB|GB|TB)", v)
    return int(m[1]) * {"MB": 1, "GB": 1024, "TB": 1048576}[m[2]] if m else None


def shape_error(cfg, name):
    """Mirror of mios-build artifacts::vm_shape's refusals."""
    vm = cfg["deploy"]["formats"].get(name, {}).get("vm")
    if not isinstance(vm, dict):
        return "no VM"
    if vm.get("generation") != 2:
        return "generation"
    if not isinstance(vm.get("processors"), int) or vm["processors"] < 1:
        return "processors"
    m = mib(str(vm.get("memory", "")))
    if m is None or m < cfg["preflight"]["min_ram_gb"] * 1024:
        return "memory"
    if not vm.get("switch"):
        return "switch"
    return None


class T(unittest.TestCase):
    def test_every_disk_format_has_a_bootable_vm_shape(self):
        for n in DISKS:
            self.assertIsNone(shape_error(CFG, n), n)

    def test_planted_defects_are_refused(self):
        import copy
        for field, bad in (("generation", 1), ("processors", 0), ("memory", "1MB"), ("switch", "")):
            c = copy.deepcopy(CFG)
            c["deploy"]["formats"]["qcow2"]["vm"][field] = bad
            self.assertIsNotNone(shape_error(c, "qcow2"), field)
        c = copy.deepcopy(CFG)
        del c["deploy"]["formats"]["raw"]["vm"]
        self.assertEqual(shape_error(c, "raw"), "no VM")


if __name__ == "__main__":
    unittest.main()
