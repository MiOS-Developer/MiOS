#!/usr/bin/env python3
# AI-hint: Task 1907 -- templates-parity gate: divergence fails, absent sibling SOFT-skips, declared subsets pass.
"""Run: python3 tests/test-task-1907-cross-repo-parity-gate.py"""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TOOL = os.path.join(ROOT, "tools", "templates-parity.py")


def run(root, sibling=None, extra_env=None):
    env = {k: v for k, v in os.environ.items() if k != "MIOS_BOOTSTRAP_ROOT"}
    cmd = [sys.executable, TOOL, "--root", root]
    if sibling:
        cmd += ["--sibling", sibling]
    return subprocess.run(cmd, capture_output=True, text=True, env=env)


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)


class Parity(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="t1907-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.a, self.b = os.path.join(self.tmp, "mios"), os.path.join(self.tmp, "bs")
        for r in (self.a, self.b):
            write(os.path.join(r, "usr/share/mios/mios.toml"), self.toml())
            write(os.path.join(r, "usr/share/mios/templates/x"), "one\n")

    @staticmethod
    def toml(extra="", keys=("x",)):
        return "".join("[templates.%s]\nmatch='a'\n" % k for k in keys) + extra

    def set_toml(self, repo, **kw):
        write(os.path.join(repo, "usr/share/mios/mios.toml"), self.toml(**kw))

    def test_identical_passes(self):
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_absent_sibling_soft_skips(self):
        r = run(self.a, os.path.join(self.tmp, "nope"))
        self.assertEqual(r.returncode, 0)
        self.assertIn("SOFT skip", r.stdout)

    def test_file_byte_divergence_fails(self):
        write(os.path.join(self.b, "usr/share/mios/templates/x"), "two\n")
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("bytes differ", r.stderr)

    def test_missing_file_fails(self):
        write(os.path.join(self.a, "usr/share/mios/templates/y"), "y\n")
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("missing in mios-bootstrap", r.stderr)

    def test_key_divergence_fails(self):
        self.set_toml(self.a, keys=("x", "z"))
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("[templates.z]", r.stderr)

    def test_declared_subset_passes(self):
        self.set_toml(self.a, keys=("x", "z"),
                      extra='[templates_parity]\nmios_only_keys=["z"]\ndiverged_files=["x"]\nreason="test"\n')
        write(os.path.join(self.b, "usr/share/mios/templates/x"), "two\n")
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_declared_without_reason_fails(self):
        self.set_toml(self.a, keys=("x", "z"), extra='[templates_parity]\nmios_only_keys=["z"]\n')
        r = run(self.a, self.b)
        self.assertEqual(r.returncode, 1)
        self.assertIn("reason", r.stderr)

    def test_repo_ssot_declares_table_and_gate_is_wired(self):
        import tomllib
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            self.assertIn("templates_parity", tomllib.load(f))
        with open(os.path.join(ROOT, "automation/98-drift-checks.sh")) as f:
            self.assertIn("    check_templates_parity\n", f.read())


if __name__ == "__main__":
    unittest.main()
