#!/usr/bin/env python3
"""task_1992: mios-unit-gen --emit-preset generates the system and user
90-mios.preset rosters from [units.<name>].enable/.scope/.comment/.external.

Contract under test:
  mios-unit-gen --emit-preset --root R --out D   writes D/system/90-mios.preset
                                                 and D/user/90-mios.preset
  mios-unit-gen --emit-preset --root R --check   exit 0 when R's committed
                                                 presets are byte-identical to
                                                 the generated ones, else != 0

Binary: $MIOS_UNIT_GEN if set, else built from this worktree into
$CARGO_TARGET_DIR (default /var/tmp/mios-lane-x570-t1992/target).
Run: python3 tests/test-task-1992-generate-system-user-preset.py
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SYS = "usr/lib/systemd/system-preset/90-mios.preset"
USR = "usr/lib/systemd/user-preset/90-mios.preset"
TOML = "usr/share/mios/mios.toml"
LINE = re.compile(r"^(enable|disable)\s+(\S+)\s*$")


def binary():
    env = os.environ.get("MIOS_UNIT_GEN")
    if env:
        return env
    target = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1992/target")
    tc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
    e = dict(os.environ, CARGO_TARGET_DIR=target, CARGO_BUILD_JOBS="4",
             PATH=tc + os.pathsep + os.environ["PATH"])
    r = subprocess.run(["cargo", "build", "-q", "--manifest-path",
                        str(ROOT / "tools/native/mios-unit-gen/Cargo.toml")],
                       env=e, capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError("cargo build failed:\n" + r.stderr[-2000:])
    return str(Path(target) / "debug/mios-unit-gen")


def decisions(path):
    return [m.groups() for l in Path(path).read_text().splitlines()
            if (m := LINE.match(l))]


class EmitPreset(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = binary()

    def run_gen(self, *args, root=ROOT):
        return subprocess.run([self.bin, "--emit-preset", "--root", str(root), *args],
                              capture_output=True, text=True)

    def scratch_root(self):
        d = Path(tempfile.mkdtemp(prefix="t1992-"))
        self.addCleanup(shutil.rmtree, d, ignore_errors=True)
        for rel in (SYS, USR, TOML):
            (d / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / rel, d / rel)
        return d

    def test_byte_parity_with_committed(self):
        out = Path(tempfile.mkdtemp(prefix="t1992-out-"))
        self.addCleanup(shutil.rmtree, out, ignore_errors=True)
        r = self.run_gen("--out", str(out))
        self.assertEqual(r.returncode, 0, r.stderr)
        for rel, sub in ((SYS, "system"), (USR, "user")):
            self.assertEqual((out / sub / "90-mios.preset").read_bytes(),
                             (ROOT / rel).read_bytes(), rel)

    def test_check_passes_on_committed_tree(self):
        r = self.run_gen("--check")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_check_fails_when_system_preset_drifts(self):
        d = self.scratch_root()
        p = d / SYS
        p.write_text(re.sub(r"^enable (\S+)$", r"disable \1", p.read_text(), count=1, flags=re.M))
        self.assertNotEqual(self.run_gen("--check", root=d).returncode, 0)

    def test_check_fails_when_user_preset_drops_a_line(self):
        d = self.scratch_root()
        p = d / USR
        lines = p.read_text().splitlines(True)
        i = next(i for i, l in enumerate(lines) if l.startswith("enable "))
        del lines[i]
        p.write_text("".join(lines))
        self.assertNotEqual(self.run_gen("--check", root=d).returncode, 0)

    def test_ssot_enable_false_flips_generated_decision(self):
        d = self.scratch_root()
        t = d / TOML
        m = re.search(r'^\[units\."([^"]+)"\]\s*\n(?:(?!\[).*\n)*?enable\s*=\s*true', t.read_text(), re.M)
        self.assertIsNotNone(m, "no [units.<name>] table with enable = true in mios.toml")
        name = m.group(1)
        t.write_text(t.read_text().replace(m.group(0), m.group(0)[:-4] + "false", 1))
        out = d / "out"
        self.assertEqual(self.run_gen("--out", str(out), root=d).returncode, 0)
        gen = decisions(out / "system" / "90-mios.preset") + decisions(out / "user" / "90-mios.preset")
        self.assertIn(("disable", name), gen)
        self.assertNotIn(("enable", name), gen)

    def test_no_enable_dropped_in_generated_roster(self):
        # the mios-ai-firstboot incident: every committed enable must survive
        out = Path(tempfile.mkdtemp(prefix="t1992-out-"))
        self.addCleanup(shutil.rmtree, out, ignore_errors=True)
        self.assertEqual(self.run_gen("--out", str(out)).returncode, 0)
        want = {d for d in decisions(ROOT / SYS) if d[0] == "enable"}
        got = set(decisions(out / "system" / "90-mios.preset"))
        self.assertEqual(want - got, set())
        self.assertIn(("enable", "mios-ai-firstboot.service"), got)

    def test_bad_scope_rejected(self):
        d = self.scratch_root()
        t = d / TOML
        t.write_text(t.read_text() + '\n[units."bogus-1992.service"]\nenable = true\nscope = "galaxy"\n')
        r = self.run_gen("--check", root=d)
        self.assertNotEqual(r.returncode, 0)

    def test_enable_without_placement_rejected(self):
        d = self.scratch_root()
        t = d / TOML
        t.write_text(t.read_text() + '\n[units."orphan-1992.service"]\nenable = true\n')
        r = self.run_gen("--check", root=d)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("orphan-1992.service", r.stderr)

    def test_external_units_author_no_unit_file(self):
        r = subprocess.run([self.bin, "--list", "--root", str(ROOT)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        listed = r.stdout.split()
        for ext in ("sshd.service", "podman.socket"):
            self.assertIn('[units."%s"]' % ext, TOML_TEXT, ext)
            self.assertNotIn(ext, listed)
        self.assertIn("mios-ai-firstboot.service", listed)


TOML_TEXT = (ROOT / TOML).read_text()

if __name__ == "__main__":
    unittest.main()
