#!/usr/bin/env python3
"""task 3650: a [rust.categories] binary no crate builds must be marked planned.

Runs `mios-gate rust-categories` (MIOS_GATE_BIN, else target/debug/mios-gate
under CARGO_TARGET_DIR) against scratch roots, and checks the real registry.
"""
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"


def crate_exists(root, name):
    return any((root / d / name / "Cargo.toml").is_file()
               for d in ("tools/native", "src/mios-rs"))


def gate_bin():
    cands = [os.environ.get("MIOS_GATE_BIN", "")]
    td = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t3650/target")
    cands += [td + "/debug/mios-gate", str(ROOT / "src/mios-rs/target/debug/mios-gate")]
    return next((c for c in cands if c and os.access(c, os.X_OK)), None)


class RegistryTree(unittest.TestCase):
    def test_every_binary_is_built_or_planned(self):
        cats = tomllib.loads(SSOT.read_text())["rust"]["categories"]
        bad = [n for n, t in cats.items() if isinstance(t, dict) and t.get("binary")
               and not crate_exists(ROOT, t["binary"]) and not str(t.get("planned", "")).strip()]
        self.assertEqual(bad, [], f"binary not built and not marked planned: {bad}")

    def test_planned_names_a_task(self):
        serve = tomllib.loads(SSOT.read_text())["rust"]["categories"]["serve"]
        self.assertRegex(serve.get("planned", ""), r"^task_\d+$")


@unittest.skipUnless(gate_bin(), "mios-gate not built (cargo build -p mios-gate)")
class GateBehaviour(unittest.TestCase):
    def scratch(self, mutate=None):
        d = Path(tempfile.mkdtemp(prefix="t3650-"))
        self.addCleanup(shutil.rmtree, d, True)
        text = SSOT.read_text()
        if mutate:
            text = mutate(text)
        (d / "usr/share/mios").mkdir(parents=True)
        (d / "usr/share/mios/mios.toml").write_text(text)
        for sub in ("tools/native", "src/mios-rs"):
            for c in (ROOT / sub).iterdir():
                if (c / "Cargo.toml").is_file():
                    (d / sub / c.name).mkdir(parents=True)
                    (d / sub / c.name / "Cargo.toml").write_text("[package]\n")
        subprocess.run(["git", "-C", str(d), "init", "-q"], check=True)
        subprocess.run(["git", "-C", str(d), "add", "-A"], check=True)
        return d

    def run_gate(self, d):
        p = subprocess.run([gate_bin(), "rust-categories", "--root", str(d)],
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def test_unbuilt_unmarked_binary_fails(self):
        d = self.scratch(lambda t: re.sub(r'planned = "task_\d+"[^\n]*\n', "", t, count=1)
                         .replace('binary = "mios-serve"', 'binary = "mios-serve"', 1))
        rc, out = self.run_gate(d)
        self.assertNotEqual(rc, 0, out)
        self.assertRegex(out, r"binary|not built|planned")

    def test_nonexistent_binary_unmarked_fails(self):
        def mut(t):
            t = t.replace('"mios-serve", "mios-probe"', '"mios-serve", "mios-nope", "mios-probe"', 1)
            return t.replace('binary = "mios-serve"\n',
                             'binary = "mios-nope"\n', 1).replace(
                'planned = "task_3206"', '', 1)
        rc, out = self.run_gate(self.scratch(mut))
        self.assertNotEqual(rc, 0, out)
        self.assertIn("mios-nope", out)

    def test_planned_entry_passes_that_check(self):
        rc, out = self.run_gate(self.scratch())
        self.assertNotRegex(out, r"no crate builds")


if __name__ == "__main__":
    unittest.main()
