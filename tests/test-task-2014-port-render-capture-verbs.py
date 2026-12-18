#!/usr/bin/env python3
# AI-hint: task 2014 -- native `miosd dotfiles render|capture` (byte fidelity, lossy-round-trip refusal, guards).
# AI-related: src/mios-rs/miosd/src/dotfiles/project.rs, usr/libexec/mios/mios-dotfiles-render
"""Run: python3 tests/test-task-2014-port-render-capture-verbs.py
Uses $MIOSD_BIN when set, else builds the miosd binary with cargo (honours CARGO_TARGET_DIR)."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEMPLATES = "usr/share/mios/theme/templates"
BTOP_T = f"{TEMPLATES}/btop-mios.theme.tmpl"
BTOP_A = "etc/btop/themes/mios.theme"


def miosd_bin():
    env = os.environ.get("MIOSD_BIN")
    if env:
        return env
    tc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
    e = dict(os.environ, PATH=tc + os.pathsep + os.environ["PATH"])
    subprocess.run(["cargo", "build", "-p", "miosd", "--bin", "miosd"], cwd=ROOT / "src/mios-rs", env=e, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    target = os.environ.get("CARGO_TARGET_DIR") or str(ROOT / "src/mios-rs/target")
    return os.path.join(target, "debug", "miosd")


class RenderCaptureTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = miosd_bin()

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="mios-task2014-")
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.root = Path(self.dir)
        (self.root / "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", self.root / "usr/share/mios/mios.toml")
        shutil.copytree(ROOT / "usr/share/mios/theme", self.root / "usr/share/mios/theme")

    def run_verb(self, *args):
        p = subprocess.run([self.bin, "dotfiles", *args, "--root", str(self.root)], capture_output=True, text=True)
        return p.returncode, p.stdout, p.stderr

    def test_render_writes_bytes_and_capture_round_trips(self):
        rc, out, err = self.run_verb("render", "btop")
        self.assertEqual(rc, 0, err)
        art = (self.root / BTOP_A).read_bytes()
        self.assertTrue(art and b"@MIOS:" not in art)
        self.assertEqual(self.run_verb("capture", "btop")[0], 0)
        # Equal palette values alias to one token, so compare the re-render, not the template text.
        self.assertEqual(self.run_verb("render", "btop")[0], 0)
        self.assertEqual((self.root / BTOP_A).read_bytes(), art)

    def test_render_preserves_crlf(self):
        t = self.root / BTOP_T
        t.write_bytes(t.read_bytes() + b"# line @MIOS:bg@\r\n")
        self.assertEqual(self.run_verb("render", "btop")[0], 0)
        self.assertTrue((self.root / BTOP_A).read_bytes().endswith(b"\r\n"))
        self.assertNotIn(b"\r\r", (self.root / BTOP_A).read_bytes())

    def test_capture_refuses_lossy_round_trip(self):
        self.assertEqual(self.run_verb("render", "btop")[0], 0)
        a = self.root / BTOP_A
        text = a.read_text()
        import re
        lowered = re.sub(r"#(?=[0-9A-F]*[A-F])[0-9A-F]{6}", lambda m: m.group(0).lower(), text, count=1)
        self.assertNotEqual(lowered, text)
        a.write_text(lowered)
        before = (self.root / BTOP_T).read_bytes()
        rc, out, err = self.run_verb("capture", "btop")
        self.assertEqual(rc, 1)
        self.assertIn("LOSSY round-trip", err)
        self.assertEqual((self.root / BTOP_T).read_bytes(), before)

    def test_capture_guards_and_usage(self):
        rc, out, err = self.run_verb("capture", "btop-conf")
        self.assertIn("settings surface", err)
        self.assertIn("hand-authored", err)
        self.assertIn("skipping", err)
        rc, out, err = self.run_verb("capture", "vscode-colors")
        self.assertIn("kind=json-merge", err)
        self.assertIn("skipping", err)
        self.assertEqual(self.run_verb("capture")[0], 2)
        self.assertEqual(self.run_verb("capture", "nope")[0], 2)


if __name__ == "__main__":
    unittest.main()
