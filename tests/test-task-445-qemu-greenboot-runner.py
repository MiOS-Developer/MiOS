#!/usr/bin/env python3
# AI-hint: Two-sided tests for task_445 QEMU/Greenboot runner.
import importlib.util
import os
import subprocess
import shutil
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location("qgr", os.path.join(ROOT, "tools/lib/qemu_greenboot_runner.py"))
qgr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qgr)

GREEN = "boot...\nBoot Status is GREEN - Health Check SUCCESS\nmios login: \n"
RED = "Boot Status is RED - Health Check FAILURE\nmios login: \n"


class FakeProc:
    def __init__(self, out, timeout=False):
        self.out, self.timeout, self.killed = out, timeout, False

    def communicate(self, timeout=None):
        if self.timeout and not self.killed:
            raise subprocess.TimeoutExpired("q", timeout)
        return self.out, None

    def kill(self):
        self.killed = True


class T(unittest.TestCase):
    def setUp(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        self.img = os.path.join(d, "a.qcow2")
        self.krn = os.path.join(d, "vmlinuz")
        for p in (self.img, self.krn):
            open(p, "w").close()

    def test_accel_kvm_positive(self):
        self.assertEqual(qgr.select_accel(self.img), "kvm")

    def test_accel_tcg_fallback(self):
        self.assertEqual(qgr.select_accel("/nonexistent/kvm"), "tcg")

    def test_command_positive(self):
        c = qgr.build_command(self.img, self.krn, accel="tcg")
        self.assertIn("-nodisplay", c)
        self.assertIn("q35,accel=tcg", c)
        self.assertIn("console=ttyS0", c)

    def test_missing_image(self):
        with self.assertRaises(qgr.RunnerError):
            qgr.build_command("/no/such.qcow2")

    def test_missing_kernel(self):
        with self.assertRaises(qgr.RunnerError):
            qgr.build_command(self.img, "/no/vmlinuz")

    def test_unsafe_args(self):
        for bad in ("a;rm -rf /", "$(id)", "x y", "a`b`"):
            with self.assertRaises(qgr.RunnerError):
                qgr.safe_arg(bad)

    def test_unsafe_image_path(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        p = os.path.join(d, "a;b.qcow2")
        open(p, "w").close()
        with self.assertRaises(qgr.RunnerError):
            qgr.build_command(p)

    def test_bad_accel(self):
        with self.assertRaises(qgr.RunnerError):
            qgr.build_command(self.img, accel="whpx")

    def test_serial_ready(self):
        self.assertTrue(qgr.console_ready(GREEN))
        self.assertFalse(qgr.console_ready("booting..."))

    def test_green_ok(self):
        self.assertTrue(qgr.verify_serial(GREEN)["ok"])

    def test_red_fails(self):
        r = qgr.verify_serial(RED)
        self.assertFalse(r["ok"])
        self.assertEqual(r["reason"], "greenboot-red")

    def test_red_beats_green(self):
        self.assertEqual(qgr.parse_greenboot(GREEN + RED), "red")

    def test_green_without_console_fails(self):
        self.assertFalse(qgr.verify_serial("Boot Status is GREEN")["ok"])

    def test_run_boot_green(self):
        r = qgr.run_boot(["q"], popen=lambda *a, **k: FakeProc(GREEN))
        self.assertTrue(r["ok"])

    def test_run_boot_timeout(self):
        p = FakeProc("kernel panic?", timeout=True)
        r = qgr.run_boot(["q"], timeout_s=1, popen=lambda *a, **k: p)
        self.assertFalse(r["ok"])
        self.assertEqual(r["reason"], "boot-timeout")
        self.assertTrue(p.killed)

    def test_run_boot_red(self):
        r = qgr.run_boot(["q"], popen=lambda *a, **k: FakeProc(RED))
        self.assertEqual(r["reason"], "greenboot-red")


if __name__ == "__main__":
    unittest.main()
