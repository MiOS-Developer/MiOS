#!/usr/bin/env python3
"""task 3601: [field.hypervisor] SSOT table and the field-hypervisor artifact path."""
import os, re, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUSTC = Path("/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin")


class FieldHypervisor(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())

    def table(self):
        t = self.cfg.get("field", {}).get("hypervisor")
        self.assertIsNotNone(t, "[field.hypervisor] missing")
        return t

    def test_ssot_table(self):
        t = self.table()
        for pkg in ("qemu-desktop", "libvirt", "edk2-ovmf", "swtpm", "dnsmasq", "bridge-utils"):
            self.assertIn(pkg, t["packages"])
        self.assertRegex(t["min_release"], r"^\d+\.\d+$")
        self.assertIn("{release}", t["iso_pattern"])
        self.assertTrue({"copytoram", "checksum"} <= set(t["boot_options"]))
        self.assertTrue({"kvm", "vfio", "libvirtd", "checksum"} <= set(t["probes"]))
        # negative: nothing pinned (ADR-0003) -- no sha256 or fixed URL of a release
        self.assertFalse([k for k in t if "sha" in k or k == "url"])

    def test_registration(self):
        lib = (ROOT / "src/mios-rs/mios-build/src/lib.rs").read_text()
        self.assertIn("pub mod field_hypervisor;", lib)
        main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
        self.assertGreaterEqual(main.count("field_hypervisor::NAME"), 2)
        src = (ROOT / "src/mios-rs/mios-build/src/field_hypervisor.rs").read_text()
        for needle in ("sysrescue-customize", "--auto", "--recipe-dir", "sha256", "copytoram"):
            self.assertIn(needle, src)

    def test_unit_tests_pass(self):
        cargo = shutil.which("cargo", path=f"{RUSTC}:{os.environ.get('PATH', '')}")
        if not cargo:
            self.skipTest("no cargo")
        env = dict(os.environ, PATH=f"{RUSTC}:{os.environ.get('PATH', '')}",
                   CARGO_BUILD_JOBS="4",
                   CARGO_TARGET_DIR=os.environ.get("CARGO_TARGET_DIR", tempfile.gettempdir() + "/mios-3601-target"))
        r = subprocess.run([cargo, "test", "-p", "mios-build", "field_hypervisor"],
                           cwd=ROOT / "src/mios-rs", env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout[-1500:] + r.stderr[-1500:])
        self.assertRegex(r.stdout, r"2 passed")


if __name__ == "__main__":
    unittest.main()
