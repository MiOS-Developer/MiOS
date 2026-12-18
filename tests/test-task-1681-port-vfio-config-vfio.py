#!/usr/bin/env python3
"""task_1681: `miosd vfio [config|check|toggle]` native port (stdlib unittest)."""
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MIOSD = ROOT / "src/mios-rs/miosd/src"


def read(p):
    return p.read_text() if p.is_file() else ""


class VfioPort(unittest.TestCase):
    def test_vfio_module_exists_with_three_subcommands(self):
        src = read(MIOSD / "vfio.rs")
        self.assertTrue(src, "src/mios-rs/miosd/src/vfio.rs missing")
        for sub in ("config", "check", "toggle"):
            self.assertRegex(src, rf'"{sub}"', f"vfio subcommand {sub} absent")

    def test_check_report_headers_preserved(self):
        src = read(MIOSD / "vfio.rs")
        for hdr in ("==> IOMMU", "==> VFIO kernel modules",
                    "==> Configured passthrough IDs",
                    "==> Currently bound to vfio-pci"):
            self.assertIn(hdr, src)

    def test_cli_dispatches_vfio_to_native(self):
        cli = read(MIOSD / "cli.rs")
        for verb, sub in (("vfio", "config"), ("vfio-check", "check"), ("vfio-toggle", "toggle")):
            self.assertRegex(cli, rf'\("{verb}",\s*&\["/usr/libexec/mios/miosd",\s*"vfio",\s*"{sub}"')
        self.assertIn("Vfio {", read(MIOSD / "main.rs"))
        self.assertIn("mod vfio;", read(MIOSD / "main.rs"))

    def test_mios_verb_gated_and_scripts_are_shims(self):
        self.assertIn("use_native_vfio", read(ROOT / "usr/bin/mios"))
        for n in ("check", "toggle"):
            sh = read(ROOT / f"usr/libexec/mios/vfio-{n}.sh")
            self.assertIn(f"miosd vfio {n}", sh)
            self.assertLess(len(sh.splitlines()), 10)

    def test_shell_ratchet_decremented(self):
        m = re.search(r"^max_shell_lines\s*=\s*(\d+)", read(ROOT / "usr/share/mios/mios.toml"), re.M)
        self.assertLess(int(m.group(1)), 65887)

    def test_golden_check_on_fixture(self):
        exe = os.path.join(os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1681/target"), "debug/miosd")
        if not os.access(exe, os.X_OK):
            self.skipTest("miosd not built")
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(f"{r}/etc/modprobe.d"); os.makedirs(f"{r}/proc")
            os.makedirs(f"{r}/sys/kernel/iommu_groups/1")
            open(f"{r}/proc/modules", "w").write("vfio 1 0 - Live 0x0\n")
            open(f"{r}/etc/modprobe.d/vfio.conf", "w").write("options vfio-pci ids=10de:1b80,10de:10f0\n")
            out = subprocess.run([exe, "vfio", "--root", r, "check"], capture_output=True, text=True).stdout
            self.assertEqual(out, "==> IOMMU\n    enabled groups)\n\n==> VFIO kernel modules\n    vfio\n\n"
                             "==> Configured passthrough IDs\n    10de:1b80\n    10de:10f0\n\n"
                             "==> Currently bound to vfio-pci\n\n")
            bad = subprocess.run([exe, "vfio", "--root", r, "toggle", "--add", "nonsense"], capture_output=True, text=True)
            self.assertEqual(bad.returncode, 2)

    def test_negative_shell_lib_not_native_marker(self):
        # the legacy script must not be the only implementation
        self.assertNotIn("awk", read(MIOSD / "vfio.rs"))

    def test_migration_toggle_in_toml(self):
        toml = read(ROOT / "usr/share/mios/mios.toml")
        m = re.search(r"^\[migration\]\n(.*?)^\[", toml, re.S | re.M)
        self.assertIsNotNone(m)
        self.assertIn("use_native_vfio", m.group(1))


if __name__ == "__main__":
    unittest.main()
