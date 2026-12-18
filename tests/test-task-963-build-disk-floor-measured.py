#!/usr/bin/env python3
# AI-hint: task_963 -- the build-disk floor must truncate free space, never round it up.
# AI-related: src/mios-rs/mios-probe/src/main.rs, usr/share/mios/mios.toml
"""Runs the real mios-probe against a stub `df` whose free space sits just under a
whole-gigabyte boundary. Builds only the one crate, into a scratch target dir."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "src/mios-rs/mios-probe"
GIB_KIB = 1024 * 1024
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t963/target")

TOML = """[preflight]
min_windows_build = 1
min_disk_free_gb = 1
min_ram_gb = 1
require_virt = true
require_admin = true

[preflight.build]
required_tools = ["sh"]
min_disk_free_gb = {floor}

[build.images]
order = ["os"]

[build.images.os]
containerfile = "Containerfile"
"""

# Mimics df: -BG rounds up to whole G, -Pk reports exact KiB.
DF = """#!/bin/sh
case "$*" in
  *-BG*) echo "Filesystem 1G-blocks Used Available Use% Mounted on"
         echo "/dev/x 100G 70G {up}G 70% /" ;;
  *) echo "Filesystem 1024-blocks Used Available Capacity Mounted on"
     echo "/dev/x 104857600 1 {kib} 70% /" ;;
esac
"""


def build_binary():
    env = dict(os.environ, CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=TARGET,
               PATH=TOOLCHAIN + ":" + os.environ["PATH"])
    subprocess.run(["cargo", "build", "-q", "-p", "mios-probe"], cwd=CRATE,
                   env=env, check=True)
    return Path(TARGET) / "debug/mios-probe"


class BuildDiskFloor(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = build_binary()

    def probe(self, floor, kib):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            (d / "usr/share/mios").mkdir(parents=True)
            (d / "usr/share/mios/mios.toml").write_text(TOML.format(floor=floor))
            (d / "VERSION").write_text("9.9.9\n")
            (d / "Containerfile").write_text("FROM scratch\n")
            stub = d / "stub"
            stub.mkdir()
            up = -(-kib // GIB_KIB)
            (stub / "df").write_text(DF.format(up=up, kib=kib))
            (stub / "df").chmod(0o755)
            env = dict(os.environ, PATH=f"{stub}:/usr/bin:/bin",
                       MIOS_USER_TOML=str(d / "none.toml"))
            for k in ("MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_TOML",
                      "MIOS_TOML_ROOT", "MIOS_VENDOR_TOML_D"):
                env.pop(k, None)
            out = subprocess.run([str(self.bin), "build", "--root", str(d), "--no-color"],
                                 env=env, capture_output=True, text=True)
            return out.stdout + out.stderr

    def disk_line(self, text):
        return [l for l in text.splitlines() if "Disk space" in l]

    def test_just_under_boundary_is_not_ok(self):
        # 26.99 GiB free, floor 27: must not report OK.
        line = self.disk_line(self.probe(27, 27 * GIB_KIB - 1))
        self.assertTrue(line, "no disk line")
        self.assertNotIn("OK", line[0])
        self.assertIn("26G", line[0])

    def test_exactly_at_floor_is_ok(self):
        line = self.disk_line(self.probe(27, 27 * GIB_KIB))
        self.assertIn("OK", line[0])
        self.assertIn("27G", line[0])

    def test_above_floor_is_ok(self):
        line = self.disk_line(self.probe(27, 27 * GIB_KIB + GIB_KIB // 2))
        self.assertIn("OK", line[0])

    def test_one_kib_short_of_low_floor(self):
        line = self.disk_line(self.probe(1, GIB_KIB - 1))
        self.assertNotIn("OK", line[0])


if __name__ == "__main__":
    unittest.main()
