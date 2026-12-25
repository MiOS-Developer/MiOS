#!/usr/bin/env python3
"""Task 2177: lint-python.sh runs ruff with the curated [ci.python.ruff] set."""
import os, shutil, stat, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "lint-python.sh"


def make_tree(tmp, ruff_exit=None):
    tree = Path(tmp) / "tree"
    (tree / "automation").mkdir(parents=True)
    shutil.copy(SCRIPT, tree / "automation" / "lint-python.sh")
    (tree / "usr/share/mios").mkdir(parents=True)
    shutil.copy(ROOT / "usr/share/mios/mios.toml", tree / "usr/share/mios/mios.toml")
    native = tree / "tools/lib/native.sh"
    native.parent.mkdir(parents=True)
    native.write_text('#!/bin/sh\nexec "%s/tools/lib/native.sh" "$@"\n' % ROOT)
    native.chmod(0o755)
    (tree / "a.py").write_text("import os\n")
    env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null")
    subprocess.run(["git", "init", "-q", str(tree)], check=True, env=env)
    subprocess.run(["git", "-C", str(tree), "add", "-A"], check=True, env=env)
    bindir = Path(tmp) / "bin"
    bindir.mkdir()
    for tool in ("python3", "git", "bash", "head", "tail", "tr", "grep", "dirname", "cat"):
        p = shutil.which(tool)
        if p:
            (bindir / tool).symlink_to(p)
    if ruff_exit is not None:
        stub = bindir / "ruff"
        stub.write_text('#!/bin/sh\necho "$@" > "%s/args"\nexit %d\n' % (tmp, ruff_exit))
        stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
    return tree, bindir


def run(tree, bindir, **extra):
    env = {"PATH": str(bindir), "HOME": str(tree), **extra}
    if "MIOS_NATIVE_BIN_DIR" in os.environ:
        env["MIOS_NATIVE_BIN_DIR"] = os.environ["MIOS_NATIVE_BIN_DIR"]
    return subprocess.run(["bash", str(tree / "automation/lint-python.sh")],
                          capture_output=True, text=True, env=env)


class RuffGate(unittest.TestCase):
    def test_ssot_declares_curated_rules(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        r = cfg["ci"]["python"]["ruff"]
        self.assertTrue({"F", "B", "S", "E"} <= set(r["select"]))
        self.assertNotIn("S307", r["ignore"])
        self.assertNotIn("S602", r["ignore"])

    def test_violations_turn_gate_red(self):
        with tempfile.TemporaryDirectory() as t:
            tree, b = make_tree(t, ruff_exit=1)
            p = run(tree, b)
            self.assertEqual(p.returncode, 1, p.stderr)
            self.assertIn("ruff check reported violations", p.stderr)

    def test_clean_ruff_passes_with_curated_config(self):
        with tempfile.TemporaryDirectory() as t:
            tree, b = make_tree(t, ruff_exit=0)
            p = run(tree, b)
            self.assertEqual(p.returncode, 0, p.stderr)
            args = (Path(t) / "args").read_text()
            self.assertIn('lint.select=["F","B","S","E"]', args)
            self.assertIn('lint.per-file-ignores={"tests/**"=["S","B"]', args)

    def test_absent_ruff_degrades_open(self):
        with tempfile.TemporaryDirectory() as t:
            tree, b = make_tree(t)
            p = run(tree, b)
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertIn("ruff absent", p.stdout)

    def test_absent_ruff_fails_closed_when_required(self):
        with tempfile.TemporaryDirectory() as t:
            tree, b = make_tree(t)
            p = run(tree, b, MIOS_DRIFT_REQUIRE_TOOLS="1")
            self.assertEqual(p.returncode, 1)
            self.assertIn("ruff absent", p.stderr)


if __name__ == "__main__":
    unittest.main()
