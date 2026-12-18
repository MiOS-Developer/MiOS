#!/usr/bin/env python3
"""Task 1694: ExecStart-resolves gate (tools/check-runtime.py exec-start-resolves)."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-runtime.py")
UNIT_DIR = "usr/lib/systemd/system"


def run_gate(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, GATE, "exec-start-resolves"], cwd=root,
                          env=env, capture_output=True, text=True)


class Scratch(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mios-t1694-")
        os.makedirs(os.path.join(self.root, UNIT_DIR))
        os.makedirs(os.path.join(self.root, "usr/libexec/mios"))
        os.makedirs(os.path.join(self.root, "usr/share/mios"))
        self.toml('["built_libexec" = []]')

    def tearDown(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def toml(self, _unused=None, built='[]'):
        with open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w") as f:
            f.write("[unit_projection]\nbuilt_libexec = %s\n" % built)

    def tool(self, name, mode=0o755):
        p = os.path.join(self.root, "usr/libexec/mios", name)
        open(p, "w").write("#!/bin/sh\n")
        os.chmod(p, mode)

    def unit(self, name, line):
        with open(os.path.join(self.root, UNIT_DIR, name), "w") as f:
            f.write("[Service]\n%s\n" % line)


class GateBehaviour(Scratch):
    def setUp(self):
        super().setUp()
        self.toml(built='[]')

    def test_resolving_prefixed_units_pass(self):
        self.tool("a")
        self.tool("b")
        self.unit("a.service", "ExecStart=-/usr/libexec/mios/a --x")
        self.unit("b.service", "ExecStartPre=+/usr/libexec/mios/b")
        r = run_gate(self.root)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_dangling_target_fails_even_with_dash_prefix(self):
        self.unit("a.service", "ExecStart=-/usr/libexec/mios/gone")
        r = run_gate(self.root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("dangling", r.stdout)

    def test_non_executable_target_fails(self):
        self.tool("a", mode=0o644)
        self.unit("a.service", "ExecStart=/usr/libexec/mios/a")
        r = run_gate(self.root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("not an executable", r.stdout)

    def test_dropin_is_scanned(self):
        d = os.path.join(self.root, UNIT_DIR, "a.service.d")
        os.makedirs(d)
        open(os.path.join(d, "x.conf"), "w").write("[Service]\nExecStartPost=@/usr/libexec/mios/nope\n")
        r = run_gate(self.root)
        self.assertEqual(r.returncode, 1)

    def test_declared_built_binary_resolves_but_undeclared_does_not(self):
        self.unit("a.service", "ExecStart=/usr/libexec/mios/built")
        self.toml(built='["built"]')
        self.assertEqual(run_gate(self.root).returncode, 0)
        self.toml(built='[]')
        self.assertEqual(run_gate(self.root).returncode, 1)

    def test_missing_built_list_and_empty_subject_fail(self):
        self.tool("a")
        self.unit("a.service", "ExecStart=/usr/libexec/mios/a")
        open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w").write("[unit_projection]\n")
        self.assertEqual(run_gate(self.root).returncode, 1)
        self.toml(built='[]')
        os.remove(os.path.join(self.root, UNIT_DIR, "a.service"))
        self.assertEqual(run_gate(self.root).returncode, 1)


class RealTree(unittest.TestCase):
    def test_real_tree_resolves(self):
        r = run_gate(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_gate_wired_into_drift_checks(self):
        src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertIn("check_exec_start_resolves\n", src)
        self.assertIn("exec-start-resolves", src)


if __name__ == "__main__":
    unittest.main()
