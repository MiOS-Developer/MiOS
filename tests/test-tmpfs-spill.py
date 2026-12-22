#!/usr/bin/env python3
# AI-hint: Tests of mios-tmpfs-spill as a program: which files leave tmpfs under memory pressure, the links left behind, the quota, the restore and the [memory.tmpfs_spill] policy.
# AI-related: usr/libexec/mios/mem/mios-tmpfs-spill, usr/lib/systemd/system/mios-tmpfs-spill.service, src/mios-rs/mios-runtime/src/port/mios_tmpfs_spill.rs
"""mios-tmpfs-spill moves idle files to disk, keeps their paths readable and never touches secrets or files in use."""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
import tomllib
import unittest
from pathlib import Path

_ROOT = Path(__file__).resolve().parent.parent
_SSOT = _ROOT / "usr/share/mios/mios.toml"
IDLE_SHIPPED = tomllib.loads(_SSOT.read_text(encoding="utf-8"))["memory"]["tmpfs_spill"]["min_idle_seconds"]


class TestTmpfsSpill(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mios-spill-")
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.src, self.target = self.dir / "src", self.dir / "out"
        self.src.mkdir()
        self.vendor = _SSOT

    def tool(self, *args) -> subprocess.CompletedProcess:
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_MOCK_")}
        env |= {"MIOS_VENDOR_TOML": str(self.vendor), "MIOS_HOST_TOML": os.devnull, "MIOS_USER_TOML": os.devnull}
        run = subprocess.run([_ROOT / "tools/lib/miosd.sh", "mios-tmpfs-spill", "--source-dir", self.src,
                              "--target-dir", self.target, "--json", *map(str, args)],
                             capture_output=True, text=True, env=env)
        if run.returncode == 127:
            self.skipTest(run.stderr.strip())
        return run

    def report(self, *args) -> dict:
        run = self.tool(*args)
        self.assertEqual(run.returncode, 0, run.stderr)
        return json.loads(run.stdout)

    def spill(self, *args) -> dict:
        """One pass under high pressure, with the shipped idle window unless `args` override it."""
        return self.report("--mock-psi", 75, "--mock-ram-ratio", 0.5, "--min-file-size", 1000, *args)

    def file(self, name: str, data: bytes = b"X" * 4096, age: float = 0) -> Path:
        path = self.src / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        os.utime(path, (time.time() - age,) * 2)
        return path

    def policy(self, text: str) -> None:
        self.vendor = self.dir / "mios.toml"
        self.vendor.write_text(text)

    def test_pressure_and_ram_ratio_are_reported(self):
        status = self.report("--status", "--mock-psi", 75.5, "--mock-ram-ratio", 0.08)
        self.assertEqual((status["psi_some_avg10"], status["ram_available_ratio"]), (75.5, 0.08))

    def test_security_sensitive_files_stay(self):
        secret = [self.file(name) for name in ("id_rsa", "token.jwt", "agent.key", "db_password.txt", "daemon.sock")]
        plain = [self.file(name) for name in ("model_weights.bin", "libtorch.so.tmp", "rustc_build_artifact.o")]
        self.assertEqual(self.spill("--min-idle-seconds", 0)["files_spilled"], len(plain))
        self.assertEqual([p.name for p in secret if p.is_symlink()], [])
        self.assertEqual([p.name for p in plain if not p.is_symlink()], [])

    def test_oldest_access_goes_first_and_small_files_stay(self):
        self.file("build_new.o", b"N" * 6000, age=10)
        old = self.file("build_old.o", b"O" * 5000, age=500)
        self.file("small.txt", b"S" * 100)
        self.file("auth_token.secret", b"SECRET_KEY_DATA" * 500)
        res = self.spill("--min-idle-seconds", 0)
        self.assertEqual(res["files_scanned"], 2)
        self.assertEqual([Path(d["source"]).name for d in res["spilled_details"]], [old.name, "build_new.o"])

    def test_a_spilled_file_reads_the_same_and_can_be_restored(self):
        content = b"TENSOR_ARRAY_DATA_PAYLOAD_12345" * 100
        path = self.file("tensor_cache.bin", content)
        res = self.spill("--min-idle-seconds", 0)
        self.assertEqual(res["bytes_spilled"], len(content))
        moved = Path(res["spilled_details"][0]["target"])
        self.assertTrue(moved.is_file() and moved.parent == self.target)
        self.assertTrue(path.is_symlink())
        self.assertEqual(path.read_bytes(), content)

        self.assertEqual(self.report("--unspill"), {"unspill_count": 1, "unspill_bytes": len(content)})
        self.assertFalse(path.is_symlink())
        self.assertEqual(path.read_bytes(), content)

    def test_over_quota_linked_copies_are_kept(self):
        paths = [self.file(f"file_{i}.bin", b"DATA" * 1000) for i in range(3)]
        self.assertEqual(self.spill("--min-idle-seconds", 0)["files_spilled"], 3)
        late = self.file("late.bin")
        res = self.spill("--min-idle-seconds", 0, "--max-spill-bytes", 9000)
        self.assertEqual((res["files_scanned"], res["files_spilled"], res["evicted_files"]), (1, 0, 0))
        self.assertFalse(late.is_symlink())
        for path in paths:
            self.assertEqual(path.read_bytes(), b"DATA" * 1000)

    def test_only_pressure_over_the_threshold_moves_an_idle_file(self):
        path = self.file("rust_codegen.o", b"BYTECODE" * (256 * 1024), age=2 * IDLE_SHIPPED)
        res = self.spill("--psi-threshold", 80)
        self.assertFalse(res["is_under_pressure"] or res["spill_action_taken"] or path.is_symlink())
        res = self.spill("--psi-threshold", 60)
        self.assertTrue(res["is_under_pressure"] and res["spill_action_taken"])
        self.assertEqual(res["files_spilled"], 1)
        self.assertTrue(path.is_symlink())

    def test_files_in_use_are_never_moved(self):
        paths = [self.file("fresh.o"), self.file("open.o", age=2 * IDLE_SHIPPED),
                 self.file("BUILDROOT/packaged.so", age=2 * IDLE_SHIPPED)]
        with open(paths[1], "rb"):
            self.assertEqual(self.spill()["files_scanned"], 0)
        self.assertEqual([p for p in paths if p.is_symlink()], [])

    def test_the_ssot_decides_what_counts_as_in_use(self):
        self.file("operator-tree/a.bin", age=60)
        self.assertEqual(self.spill()["files_spilled"], 0, "60 s idle is inside the shipped window")
        for trees, spilled in (('["operator-*"]', 0), ("[]", 1)):
            self.policy(f"[memory.tmpfs_spill]\nmin_idle_seconds = 30\nactive_tree_exclusions = {trees}\n")
            self.assertEqual(self.spill()["files_spilled"], spilled, trees)

    def test_unreadable_policy_moves_nothing(self):
        path = self.file("a.bin", age=2 * IDLE_SHIPPED)
        self.policy("[mios]\nname = 'x'\n")
        run = self.tool("--mock-psi", 75, "--min-file-size", 1)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("memory", run.stderr)
        self.assertFalse(path.is_symlink())


if __name__ == "__main__":
    unittest.main(verbosity=2)
