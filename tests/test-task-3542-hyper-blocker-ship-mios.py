#!/usr/bin/env python3
"""Task 3542: disk.yaml is projected from [bootc_install] (ext4 + verity, CoreOS labels)."""
import re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DISK = "usr/lib/image-builder/bootc/disk.yaml"
BIN = Path("/var/tmp/mios-lane-x570-t3542/target/x86_64-unknown-linux-musl/debug/mios-unit-gen")


def gen(root, *args):
    return subprocess.run([str(BIN), "bootc-install", "--root", str(root), *args],
                          capture_output=True, text=True)


class DiskYaml(unittest.TestCase):
    def test_static_contract(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertRegex(toml, r'(?m)^root_verity\s*=\s*true')
        self.assertRegex(toml, r'(?m)^root_label\s*=\s*"root"')
        self.assertIn("usr/lib/image-builder/bootc/disk.yaml", toml)
        self.assertIn("!/usr/lib/image-builder/**", (ROOT / ".gitignore").read_text())

    def test_tracked_file_shape(self):
        y = (ROOT / DISK).read_text()
        for label in ("EFI-SYSTEM", "label: boot", "label: root"):
            self.assertIn(label, y)
        self.assertIn("type: ext4\n        mountpoint: /\n", y)
        self.assertIn("features: [verity]", y)
        self.assertNotIn("mkfs_options", y)
        self.assertNotIn("agcount", y)
        self.assertNotIn("xfs", y)

    @unittest.skipUnless(BIN.exists(), "mios-unit-gen not built")
    def test_check_and_negative_controls(self):
        self.assertEqual(gen(ROOT, "--check").returncode, 0)
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            shutil.copytree(ROOT / "usr/lib/image-builder", tmp / "usr/lib/image-builder")
            shutil.copytree(ROOT / "usr/lib/bootc", tmp / "usr/lib/bootc")
            shutil.copytree(ROOT / "usr/lib/repart.d", tmp / "usr/lib/repart.d")
            (tmp / "usr/share/mios").mkdir(parents=True)
            shutil.copy(ROOT / "usr/share/mios/mios.toml", tmp / "usr/share/mios/mios.toml")
            self.assertEqual(gen(tmp, "--check").returncode, 0)
            p = tmp / DISK
            p.write_text(p.read_text().replace("label: root\n", "label: root\n        mkfs_options:\n          agcount: 2\n"))
            r = gen(tmp, "--check")
            self.assertNotEqual(r.returncode, 0)
            self.assertRegex(r.stdout + r.stderr, r"disk\.yaml")
            # root_verity on xfs is refused
            m = tmp / "usr/share/mios/mios.toml"
            m.write_text(m.read_text().replace('root_fs_type    = "ext4"', 'root_fs_type    = "xfs"'))
            self.assertNotEqual(gen(tmp, "--check").returncode, 0)


if __name__ == "__main__":
    unittest.main()
