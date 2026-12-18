#!/usr/bin/env python3
"""task_1757: check_rust_quality runs fmt --check, clippy -D warnings and test per workspace.

Runs the real automation/98-drift-checks.sh in single-check mode against a scratch
root with a stub `cargo`; nothing is compiled.
"""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
STUB = """#!/bin/sh
echo "$PWD :: $*" >> "$STUB_LOG"
case "$1" in
  fmt)    [ -e "$PWD/.bad-fmt" ] && { echo "Diff in x.rs"; exit 1; } ;;
  clippy) [ -e "$PWD/.planted-warning" ] && { echo "error: planted"; exit 101; } ;;
  test)   [ -e "$PWD/.bad-test" ] && { echo "test result: FAILED"; exit 101; } ;;
esac
exit 0
"""


class RustQuality(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-rq-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        root = self.tmp / "root"
        (root / "usr/share/mios").mkdir(parents=True)
        shutil.copy(REPO / "usr/share/mios/mios.toml", root / "usr/share/mios/mios.toml")
        for ws in ("tools/native", "src/mios-rs"):
            (root / ws).mkdir(parents=True)
            (root / ws / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
        self.root = root
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        self.log = self.tmp / "cargo.log"
        (self.bin / "cargo").write_text(STUB)
        (self.bin / "cargo").chmod(0o755)

    def run_gate(self, path=None):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(self.root), STUB_LOG=str(self.log),
                   PATH=path or f"{self.bin}:{os.environ['PATH']}")
        return subprocess.run(["bash", str(REPO / "automation/98-drift-checks.sh"),
                               "check_rust_quality"], env=env, capture_output=True, text=True)

    def calls(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_green_runs_all_three_in_both_workspaces(self):
        r = self.run_gate()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        c = self.calls()
        for ws in ("tools/native", "src/mios-rs"):
            for verb in ("fmt --all -- --check", "clippy --workspace", "test --workspace"):
                self.assertTrue(any(ws in x and f":: {verb}" in x for x in c), (ws, verb, c))
        self.assertTrue(all("-D warnings" in x for x in c if ":: clippy" in x))

    def test_restriction_lints_only_in_system_crates(self):
        self.run_gate()
        clippy = [x for x in self.calls() if ":: clippy" in x]
        sysc = [x for x in clippy if "src/mios-rs" in x][0]
        other = [x for x in clippy if "tools/native" in x][0]
        for lint in ("unwrap_used", "panic", "todo"):
            self.assertIn(f"-D clippy::{lint}", sysc)
            self.assertNotIn(f"clippy::{lint}", other)

    def test_planted_warning_goes_red(self):
        (self.root / "tools/native/.planted-warning").write_text("")
        r = self.run_gate()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("clippy -D warnings failed", r.stdout + r.stderr)

    def test_fmt_and_test_failures_go_red(self):
        (self.root / "src/mios-rs/.bad-fmt").write_text("")
        self.assertNotEqual(self.run_gate().returncode, 0)
        (self.root / "src/mios-rs/.bad-fmt").unlink()
        (self.root / "src/mios-rs/.bad-test").write_text("")
        self.assertNotEqual(self.run_gate().returncode, 0)

    def test_missing_workspace_goes_red(self):
        (self.root / "src/mios-rs/Cargo.toml").unlink()
        self.assertNotEqual(self.run_gate().returncode, 0)

    def test_degrades_open_without_cargo(self):
        shim = self.tmp / "nocargo"
        shim.mkdir()
        for t in ("bash", "sh", "python3", "sed", "grep", "git", "dirname", "env", "cat", "head", "tr", "sort", "uname", "mkdir"):
            p = shutil.which(t)
            if p:
                (shim / t).symlink_to(p)
        r = self.run_gate(path=str(shim))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.calls(), [])

    def test_registered_in_main_after_negatives(self):
        src = (REPO / "automation/98-drift-checks.sh").read_text()
        body = src[src.index("\nmain() {"):]
        self.assertLess(body.index("    check_negatives_registered\n"), body.index("    check_rust_quality\n"))


if __name__ == "__main__":
    unittest.main()
