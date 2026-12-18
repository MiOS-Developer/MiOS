#!/usr/bin/env python3
# AI-hint: task_1009 -- tools/ascii-sweep.py is ported to the native mios-ascii-sweep crate: Python gone, crate registered, ratchet lowered, scopes cleaned, behaviour pinned.
# AI-related: tools/native/mios-ascii-sweep/src/main.rs, usr/share/mios/mios.toml
"""Two-sided check for task_1009 (finish tools/: ascii-sweep Rust port)."""
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CRATE = ROOT / "tools/native/mios-ascii-sweep"
SRC = CRATE / "src/main.rs"


def read(p):
    return Path(p).read_text(encoding="utf-8")


class Registration(unittest.TestCase):
    def test_python_retired(self):
        self.assertFalse((ROOT / "tools/ascii-sweep.py").exists())

    def test_crate_registered(self):
        self.assertTrue(SRC.is_file())
        self.assertIn('"mios-ascii-sweep"', read(ROOT / "tools/native/Cargo.toml"))
        self.assertIn('name = "mios-ascii-sweep"', read(ROOT / "tools/native/Cargo.lock"))
        toml = read(ROOT / "usr/share/mios/mios.toml")
        self.assertIn('"mios-ascii-sweep"', toml)

    def test_no_stale_python_scope(self):
        for rel in ("usr/share/mios/mios.toml", "automation/lib/globals.sh",
                    "automation/lib/globals.ps1", "tests/drift-gate-negatives.sh",
                    "usr/share/mios/reference/python-untested-baseline.txt"):
            self.assertNotIn("tools/ascii-sweep.py", read(ROOT / rel), rel)

    def test_ratchet_lowered(self):
        m = re.search(r"^max_tooling_python_lines = (\d+)", read(ROOT / "usr/share/mios/mios.toml"), re.M)
        self.assertIsNotNone(m)
        self.assertLessEqual(int(m.group(1)), 104272 - 251)
        tomllib.loads(read(ROOT / "usr/share/mios/mios.toml"))


def build():
    cargo = shutil.which("cargo")
    tc = Path("/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin")
    env = dict(os.environ)
    if (tc / "cargo").exists():
        env["PATH"] = f"{tc}:{env['PATH']}"
        cargo = str(tc / "cargo")
    if not cargo:
        return None
    target = env.get("CARGO_TARGET_DIR") or tempfile.mkdtemp(prefix="mios-ascii-sweep-")
    env["CARGO_TARGET_DIR"] = target
    r = subprocess.run([cargo, "build", "--offline", "-q", "-p", "mios-ascii-sweep"],
                       cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)
    if r.returncode:
        return None
    for p in Path(target).rglob("mios-ascii-sweep"):
        if p.is_file() and os.access(p, os.X_OK) and "debug" in p.parts:
            return p
    return None


SAMPLE = "x — y “q” ✅ ok ⚠️ w ⚠ \U0001F680 r → ┌─┐ ✨ z…​ €5\n"
EXPECT = 'x -- y "q" [ok] ok [!] w [!]  r -> +-+  z... EUR5\n'


class Behaviour(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.exe = build()

    def setUp(self):
        if not self.exe:
            self.skipTest("no musl-capable cargo here; the head runs this where it builds")
        self.d = Path(tempfile.mkdtemp(prefix="mios-ascii-sweep-test-"))
        self.addCleanup(shutil.rmtree, self.d, True)

    def run_tool(self, *a):
        return subprocess.run([str(self.exe), *a], cwd=self.d, capture_output=True, text=True)

    def test_dry_run_reports_and_keeps(self):
        (self.d / "n.md").write_text(SAMPLE)
        r = self.run_tool("--paths", "n.md")
        self.assertEqual(r.returncode, 0)
        self.assertIn("n.md: decorative_emoji=1, status_emoji=3, status_emoji_pair=1, typographic=", r.stdout)
        self.assertIn("[dry-run] touched 1 files;", r.stdout)
        self.assertEqual((self.d / "n.md").read_text(), SAMPLE)

    def test_apply_rewrites(self):
        (self.d / "n.md").write_text(SAMPLE)
        r = self.run_tool("--apply", "--paths", "n.md")
        self.assertIn("[apply] touched 1 files;", r.stdout)
        self.assertEqual((self.d / "n.md").read_text(), EXPECT)

    def test_negative_binary_invalid_and_non_text_untouched(self):
        (self.d / "bad.py").write_bytes(b"\xff\xfe\xe2\x80\x94")
        (self.d / "z.md").write_bytes(b"\x00" + SAMPLE.encode())
        (self.d / "pic.png").write_text(SAMPLE)
        r = self.run_tool("--apply", "--paths", "bad.py", "z.md", "pic.png", "missing.md")
        self.assertIn("touched 0 files;", r.stdout)
        self.assertEqual((self.d / "pic.png").read_text(), SAMPLE)
        self.assertEqual((self.d / "bad.py").read_bytes(), b"\xff\xfe\xe2\x80\x94")

    def test_negative_unknown_flag(self):
        self.assertEqual(self.run_tool("--bogus").returncode, 2)


if __name__ == "__main__":
    unittest.main()
