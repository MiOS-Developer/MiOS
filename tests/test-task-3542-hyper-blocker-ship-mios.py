#!/usr/bin/env python3
"""Task 3542: disk.yaml is projected from [bootc_install] (ext4 + verity, CoreOS labels)."""
import re, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DISK = "usr/lib/image-builder/bootc/disk.yaml"


def gen(root, *args):
    return subprocess.run(["mios-unit-gen", "bootc-install", "--root", str(root), *args],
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

    def test_check_and_negative_controls(self):
        # No skip: CI builds the SSOT native catalog onto PATH before this tier, so a
        # missing binary is a broken environment, not a reason to report green.
        self.assertIsNotNone(shutil.which("mios-unit-gen"), "mios-unit-gen is not on PATH")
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
            clean = p.read_text()
            self.assertEqual(clean.count("label: root\n"), 1)
            p.write_text(clean.replace("label: root\n", "label: root\n        mkfs_options:\n          agcount: 2\n"))
            r = gen(tmp, "--check")
            self.assertNotEqual(r.returncode, 0)
            self.assertRegex(r.stdout + r.stderr, r"disk\.yaml")
            p.write_text(clean)
            r = gen(tmp, "--check")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

            # Isolate the unsupported filesystem from disk.yaml drift.
            m = tmp / "usr/share/mios/mios.toml"
            changed, count = re.subn(r'(?m)^root_fs_type[ \t]*=[ \t]*"ext4"',
                                     'root_fs_type = "xfs"', m.read_text())
            self.assertEqual(count, 1)
            m.write_text(changed)
            install = tomllib.loads(m.read_text())["bootc_install"]
            self.assertEqual(install["root_fs_type"], "xfs")
            self.assertIs(install["root_verity"], True)
            r = gen(tmp, "--check")
            self.assertNotEqual(r.returncode, 0)
            diagnostic = " ".join((r.stdout + r.stderr).replace("│", " ").split())
            self.assertIn('[bootc_install].root_verity needs root_fs_type = "ext4", not "xfs"',
                          diagnostic)


if __name__ == "__main__":
    unittest.main()
