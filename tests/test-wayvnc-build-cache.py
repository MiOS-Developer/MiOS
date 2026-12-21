#!/usr/bin/env python3
# AI-hint: A WayVNC cache hit must match source, patch, executable bytes and the build machine's ELF architecture.
# AI-related: automation/70-bake-wayvnc-upstream.sh
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
STAGE = "70-bake-wayvnc-upstream.sh"
REBUILD = 42


@unittest.skipUnless(sys.platform.startswith("linux"), "uses the Linux image builder ELF and bash")
class WayVncReuse(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        lib = self.root / "automation/lib"
        lib.mkdir(parents=True)
        shutil.copyfile(ROOT / "automation" / STAGE, self.root / "automation" / STAGE)
        logger = self.root / "usr/lib/mios/log.sh"
        logger.parent.mkdir(parents=True)
        logger.write_text("mios_ok(){ :; }\nmios_skip(){ :; }\nmios_log(){ :; }\ndie(){ exit 2; }\n")
        (lib / "common.sh").write_text("")
        # Stop at the first post-cache action. No clone, package change, or compiler needed.
        (lib / "packages.sh").write_text(f"install_packages(){{ exit {REBUILD}; }}\n")
        patch_path = self.root / "usr/share/mios/wayvnc/detached-size.patch"
        patch_path.parent.mkdir(parents=True)
        patch_path.write_text("fixture\n")
        git = self.root / "git"
        git.write_text('#!/bin/sh\n[ "$1" = ls-remote ] || exit 2\necho "' + 'a' * 40 + ' HEAD"\n')
        git.chmod(0o755)
        self.out = self.root / "out/usr/libexec/mios/wayvnc"
        self.out.mkdir(parents=True)
        self.binary = self.out / "wayvnc"
        self.native = Path(sys.executable).read_bytes()
        self.binary.write_bytes(self.native)
        self.binary.chmod(0o755)
        self.receipt = {
            **{name: {"commit": "a" * 40} for name in ("wayvnc", "neatvnc", "aml")},
            "patch": hashlib.sha256(patch_path.read_bytes()).hexdigest(),
            "arch": platform.machine(),
            "sha256": hashlib.sha256(self.native).hexdigest(),
        }

    def run_cache(self, receipt=None):
        data = json.dumps(self.receipt) if receipt is None else receipt
        (self.out / "build.json").write_text(data)
        env = {"HOME": str(self.root), "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
               "WAYVNC_DESTDIR": str(self.root / "out"), "WAYVNC_BUILD_DIR": str(self.root / "work")}
        proc = subprocess.run(["bash", self.root / "automation" / STAGE], env=env,
                              text=True, capture_output=True, timeout=15)
        self.assertIn(proc.returncode, (0, REBUILD), proc.stderr)
        return proc.returncode

    def test_matching_native_receipt_reuses_build(self):
        self.assertEqual(self.run_cache(), 0)

    def test_foreign_elf_misses_even_with_matching_receipt_and_digest(self):
        for offset, value in ((18, 183 if self.native[18] != 183 else 62),
                              (4, 3 - self.native[4]), (5, 3 - self.native[5])):
            with self.subTest(offset=offset):
                image = bytearray(self.native)
                image[offset] = value
                self.binary.write_bytes(image)
                self.receipt["sha256"] = hashlib.sha256(image).hexdigest()
                self.assertEqual(self.run_cache(), REBUILD)

    def test_invalid_binary_and_stale_receipt_miss(self):
        self.binary.write_bytes(self.native + b"changed")
        self.assertEqual(self.run_cache(), REBUILD)
        for image in (self.native[:24], b"not an executable" * 5):
            self.binary.write_bytes(image)
            self.receipt["sha256"] = hashlib.sha256(image).hexdigest()
            self.assertEqual(self.run_cache(), REBUILD)

    def test_missing_compiler_does_not_leave_a_foreign_build_admitted(self):
        libs = self.root / "automation/lib/packages.sh"
        libs.write_text("install_packages(){ :; }\n")
        for program in ("bash", "dirname", "sha256sum", "cut", "awk", "python3"):
            (self.root / program).symlink_to(shutil.which(program))
        self.receipt["arch"] = "foreign"
        (self.out / "build.json").write_text(json.dumps(self.receipt))
        env = {"HOME": str(self.root), "PATH": str(self.root),
               "WAYVNC_DESTDIR": str(self.root / "out"), "WAYVNC_BUILD_DIR": str(self.root / "work")}
        proc = subprocess.run(["bash", self.root / "automation" / STAGE], env=env,
                              text=True, capture_output=True, timeout=15)
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.binary.unlink()
        self.assertEqual(subprocess.run(proc.args, env=env, timeout=15).returncode, 0)

    def test_old_unreadable_or_mismatched_receipt_misses(self):
        self.assertEqual(self.run_cache("malformed"), REBUILD)
        for key in ("patch", "arch", "sha256", "wayvnc", "neatvnc", "aml"):
            with self.subTest(key=key):
                stale = dict(self.receipt)
                stale[key] = {"commit": "b" * 40} if key in ("wayvnc", "neatvnc", "aml") else "stale"
                self.assertEqual(self.run_cache(json.dumps(stale)), REBUILD)
        del self.receipt["arch"]
        del self.receipt["sha256"]
        self.assertEqual(self.run_cache(), REBUILD)


if __name__ == "__main__":
    unittest.main()
