#!/usr/bin/env python3
"""Task 3654: every system and user unit is rendered from SSOT, byte-identical.

Runs `mios-unit-gen --check` (system and --user) against a scratch copy of the
SSOT and the tracked unit trees; removing a row must fail naming the unit.
"""
import os, re, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CANDIDATES = [
    os.environ.get("MIOS_UNIT_GEN", ""),
    "/var/tmp/mios-lane-x570-t3654/target/release/mios-unit-gen",
    shutil.which("mios-unit-gen") or "",
]
BIN = next((c for c in CANDIDATES if c and os.access(c, os.X_OK)), None)


def scratch():
    d = Path(tempfile.mkdtemp(prefix="mios-3654-"))
    (d / "usr/share/mios").mkdir(parents=True)
    shutil.copy(ROOT / "usr/share/mios/mios.toml", d / "usr/share/mios/mios.toml")
    shutil.copytree(ROOT / "usr/lib/systemd", d / "usr/lib/systemd", symlinks=True)
    return d


def check(root, user=False):
    cmd = [BIN, "--check"] + (["--user"] if user else []) + ["--root", str(root)]
    p = subprocess.run(cmd, capture_output=True, text=True)
    return p.returncode, p.stdout + p.stderr


@unittest.skipIf(BIN is None, "mios-unit-gen binary not found")
class UnitProjection(unittest.TestCase):
    def setUp(self):
        self.d = scratch()
        self.addCleanup(shutil.rmtree, self.d, True)

    def test_system_units_faithful(self):
        rc, out = check(self.d)
        self.assertEqual(rc, 0, out)
        self.assertRegex(out, r"0 drifted .*0 missing on disk, 0 undeclared")

    def test_user_units_faithful(self):
        rc, out = check(self.d, user=True)
        self.assertEqual(rc, 0, out)
        self.assertRegex(out, r"0 drifted .*0 missing on disk, 0 undeclared")

    def test_removed_system_row_fails_naming_unit(self):
        t = self.d / "usr/share/mios/mios.toml"
        s = t.read_text()
        name = "mios-podman-gc.timer"
        s2 = re.sub(r'(?ms)^\[units\."%s"\.\w+\]\n.*?(?=^\[)' % re.escape(name), "", s)
        self.assertNotEqual(s, s2)
        t.write_text(s2)
        rc, out = check(self.d)
        self.assertNotEqual(rc, 0, out)
        self.assertIn(name, out)

    def test_removed_user_row_fails_naming_unit(self):
        t = self.d / "usr/share/mios/mios.toml"
        s = t.read_text()
        name = "mios-head-feed.service"
        s2 = re.sub(r'(?ms)^\[user_units\."%s"\.\w+\]\n.*?(?=^\[)' % re.escape(name), "", s)
        self.assertNotEqual(s, s2)
        t.write_text(s2)
        rc, out = check(self.d, user=True)
        self.assertNotEqual(rc, 0, out)
        self.assertIn(name, out)


if __name__ == "__main__":
    unittest.main()
