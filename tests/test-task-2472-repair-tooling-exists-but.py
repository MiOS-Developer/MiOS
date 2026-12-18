#!/usr/bin/env python3
# AI-hint: Failure fixtures for the boot-failure rollback engine: a panic on each of several boots, a half-written state file, a stale pstore dump. Runs the real script with a logging bootc stub on PATH.
# AI-related: usr/libexec/mios/sec/panic_rollback.py, tests/test-sec.py
import json, os, stat, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "usr/libexec/mios/sec/panic_rollback.py"
PANIC = "Kernel panic - not syncing: VFS: Unable to mount root fs\n"


class PanicRollbackFixtures(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(prefix="mios-panic-fixture-")
        self.addCleanup(t.cleanup)
        self.d = Path(t.name)
        (self.d / "bin").mkdir()
        (self.d / "pstore").mkdir()
        self.log = self.d / "bootc.log"
        stub = self.d / "bin/bootc"
        stub.write_text(f'#!/bin/sh\necho "$@" >> {self.log}\n')
        stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
        self.state = self.d / "boot_fails.json"

    def boot_with_panic(self, name, mtime):
        """One failed boot: pstore holds exactly that boot's dump."""
        for f in (self.d / "pstore").iterdir():
            f.unlink()
        p = self.d / "pstore" / name
        p.write_text(PANIC)
        os.utime(p, (mtime, mtime))

    def evaluate(self):
        env = dict(os.environ, PATH=f"{self.d / 'bin'}:{os.environ['PATH']}")
        out = subprocess.run(
            [sys.executable, str(SCRIPT), "--evaluate-rollback", "--json",
             "--pstore-dir", str(self.d / "pstore"), "--state-file", str(self.state)],
            env=env, capture_output=True, text=True, check=True).stdout
        return json.loads(out)

    def rollbacks(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_one_panic_per_boot_reaches_rollback(self):
        for i in (1, 2):
            self.boot_with_panic("dmesg-ramoops-0", 1000 + i)
            r = self.evaluate()
            self.assertEqual((r["failure_count"], r["status"]), (i, "healthy"))
            self.assertEqual(self.rollbacks(), [])
        self.boot_with_panic("dmesg-ramoops-0", 1003)
        r = self.evaluate()
        self.assertEqual(r["status"], "rollback_triggered")
        self.assertEqual(self.rollbacks(), ["rollback"])

    def test_same_dump_is_not_counted_twice(self):
        self.boot_with_panic("dmesg-ramoops-0", 2000)
        for _ in range(5):
            r = self.evaluate()
        self.assertEqual(r["failure_count"], 1)
        self.assertEqual(self.rollbacks(), [])

    def test_no_panic_no_rollback(self):
        self.assertEqual(self.evaluate()["status"], "healthy")
        self.assertEqual(self.rollbacks(), [])

    def test_half_written_state_is_kept_aside_and_engine_recovers(self):
        self.state.write_text('{"failure_count": 2, "histo')
        self.boot_with_panic("dmesg-ramoops-0", 3000)
        r = self.evaluate()
        self.assertEqual(r["failure_count"], 1)
        self.assertTrue(Path(str(self.state) + ".corrupt").exists())
        self.assertEqual(json.loads(self.state.read_text())["failure_count"], 1)

    def test_state_write_leaves_no_temp_file(self):
        self.boot_with_panic("dmesg-ramoops-0", 4000)
        self.evaluate()
        self.assertEqual(sorted(p.name for p in self.d.glob("boot_fails*")), ["boot_fails.json"])


if __name__ == "__main__":
    unittest.main()
