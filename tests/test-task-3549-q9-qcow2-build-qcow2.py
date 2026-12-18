#!/usr/bin/env python3
"""task 3549: the qcow2 format names the VM `miosd artifact-boot-test qcow2` boots.

The Rust vm_shape() (mios-build/src/artifacts.rs) refuses a format with no
[deploy.formats.<f>.vm]; this mirrors its rules against the vendor SSOT."""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def mib(value):
    m = re.fullmatch(r"(\d+)(MB|GB|TB)", value.strip().upper())
    if not m:
        raise ValueError(value)
    return int(m[1]) * {"MB": 1, "GB": 1024, "TB": 1024 * 1024}[m[2]]


def vm_shape(config, name):
    """Python mirror of artifacts::vm_shape."""
    vm = config.get("deploy", {}).get("formats", {}).get(name, {}).get("vm")
    if not isinstance(vm, dict):
        raise ValueError("no VM declared")
    if vm.get("generation") != 2:
        raise ValueError("generation must be 2")
    if not isinstance(vm.get("processors"), int) or vm["processors"] < 1:
        raise ValueError("processors")
    if mib(vm["memory"]) < config["preflight"]["min_ram_gb"] * 1024:
        raise ValueError("memory under floor")
    if not vm.get("switch"):
        raise ValueError("switch")
    return vm


class Qcow2Vm(unittest.TestCase):
    def test_qcow2_declares_a_bootable_vm(self):
        vm = vm_shape(SSOT, "qcow2")
        self.assertEqual(vm["generation"], 2)

    def test_qcow2_is_a_enabled_bib_disk(self):
        self.assertIs(SSOT["deployment"]["target_qcow2"], True)
        self.assertNotIn("bib_type", SSOT["deploy"]["formats"]["qcow2"])

    def test_boot_probes_exist(self):
        self.assertTrue(SSOT["testing"]["boot"]["probes"])

    def test_negative_missing_vm_fails(self):
        with self.assertRaises(ValueError):
            vm_shape(SSOT, "raw")

    def test_negative_small_memory_or_gen1_fails(self):
        for key, val in (("memory", "1GB"), ("generation", 1)):
            cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
            cfg["deploy"]["formats"]["qcow2"]["vm"][key] = val
            with self.assertRaises(ValueError):
                vm_shape(cfg, "qcow2")


if __name__ == "__main__":
    sys.exit(unittest.main())
