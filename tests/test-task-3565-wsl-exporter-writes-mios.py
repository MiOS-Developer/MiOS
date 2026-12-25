#!/usr/bin/env python3
"""Task 3565: one WSL exporter writes mios.wsl; the gate fails on a kernel, resolv.conf or missing [oobe]."""
import importlib.machinery, importlib.util, io, os, shutil, subprocess, sys, tarfile, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXP = os.path.join(ROOT, "usr/libexec/mios/mios-wsl-export")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")

def mod():
    ld = importlib.machinery.SourceFileLoader("wslexp", EXP)
    sp = importlib.util.spec_from_loader("wslexp", ld); m = importlib.util.module_from_spec(sp); ld.exec_module(m); return m

def mktar(path, files, mode="w"):
    with tarfile.open(path, mode) as t:
        for n, b in files.items():
            ti = tarfile.TarInfo(n); ti.size = len(b); t.addfile(ti, io.BytesIO(b))

class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d, True)
        self.rootfs = os.path.join(self.d, "rootfs.tar")
        self.out = os.path.join(self.d, "mios.wsl")

    def build(self, extra=None):
        files = {"etc/os-release": b"x", "usr/bin/true": b"x"}
        files.update(extra or {})
        mktar(self.rootfs, files)
        r = subprocess.run([sys.executable, EXP, "export", self.rootfs, self.out, "--toml", TOML], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def gate(self, archive=None):
        return subprocess.run([sys.executable, EXP, "gate", archive or self.out, "--toml", TOML], capture_output=True, text=True)

    def test_ssot_has_oobe_and_shortcut(self):
        d = tomllib.load(open(TOML, "rb"))["wsl2"]["distribution"]
        self.assertEqual(d["archive"], "mios.wsl")
        self.assertIn("command", d["oobe"]); self.assertIn("enabled", d["shortcut"])
        self.assertTrue(os.access(os.path.join(ROOT, "usr/libexec/mios/wsl-setup"), os.X_OK))

    def test_export_renders_conf_and_passes_gate(self):
        self.build()
        with tarfile.open(self.out, "r:gz") as t:
            conf = t.extractfile("etc/wsl-distribution.conf").read().decode()
        self.assertIn("[oobe]", conf); self.assertIn("[shortcut]", conf); self.assertIn("wsl-setup", conf)
        self.assertEqual(self.gate().returncode, 0)

    def test_export_strips_kernel_and_resolv(self):
        self.build({"etc/resolv.conf": b"n", "boot/vmlinuz-6.1": b"k"})
        self.assertEqual(self.gate().returncode, 0)
        with tarfile.open(self.out, "r:gz") as t:
            self.assertNotIn("etc/resolv.conf", t.getnames()); self.assertNotIn("boot/vmlinuz-6.1", t.getnames())

    def test_gate_fails_resolv_conf(self):
        a = os.path.join(self.d, "bad.wsl")
        mktar(a, {"etc/wsl-distribution.conf": b"[oobe]\n", "etc/resolv.conf": b"n"}, "w:gz")
        r = self.gate(a); self.assertNotEqual(r.returncode, 0); self.assertRegex(r.stderr, r"resolv\.conf")

    def test_gate_fails_kernel(self):
        a = os.path.join(self.d, "bad.wsl")
        mktar(a, {"etc/wsl-distribution.conf": b"[oobe]\n", "boot/vmlinuz-6.1": b"k"}, "w:gz")
        self.assertNotEqual(self.gate(a).returncode, 0)

    def test_gate_fails_missing_oobe(self):
        a = os.path.join(self.d, "bad.wsl")
        mktar(a, {"etc/wsl-distribution.conf": b"[shortcut]\n"}, "w:gz")
        r = self.gate(a); self.assertNotEqual(r.returncode, 0); self.assertRegex(r.stderr, r"oobe")

    def test_gate_fails_non_gzip(self):
        a = os.path.join(self.d, "plain.wsl"); mktar(a, {"etc/wsl-distribution.conf": b"[oobe]\n"})
        self.assertNotEqual(self.gate(a).returncode, 0)

if __name__ == "__main__":
    unittest.main()
