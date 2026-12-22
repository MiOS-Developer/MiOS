#!/usr/bin/env python3
# AI-hint: Task 2346 -- a rewrite that drops a gate registration is refused at commit time, naming the check.
# AI-related: tools/check-registrations.py, automation/98-drift-checks.sh
"""Run: python3 tests/test-task-2346-stop-concurrent-writers-silently.py"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FILES = ["tools/check-registrations.py", ".githooks/pre-commit", "automation/98-drift-checks.sh",
         "tests/drift-gate-negatives.sh", "usr/share/mios/mios.toml", "Justfile",
         "tools/check-docs.py", "tools/check-testhygiene.py"]
GATE = "automation/98-drift-checks.sh"


def sh(cwd, *cmd, env=None):
    e = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
    e.pop("MIOS_ALLOW_UNREGISTER", None)
    e.update(env or {})
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=e)


class Registrations(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-t2346-")
        self.addCleanup(shutil.rmtree, self.d, True)
        for f in FILES:
            src = os.path.join(ROOT, f)
            self.assertTrue(os.path.exists(src), f + " missing")
            os.makedirs(os.path.dirname(os.path.join(self.d, f)), exist_ok=True)
            shutil.copy2(src, os.path.join(self.d, f))
        sh(self.d, "git", "init", "-q")
        sh(self.d, "git", "add", "-A")
        r = sh(self.d, "git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "base")
        self.assertEqual(r.returncode, 0, r.stderr)

    def hook(self, **env):
        return sh(self.d, "bash", ".githooks/pre-commit", env=env)

    def edit(self, rel, fn):
        p = os.path.join(self.d, rel)
        t = open(p).read()
        n = fn(t)
        self.assertNotEqual(t, n)
        open(p, "w").write(n)
        sh(self.d, "git", "add", rel)

    def test_clean_index_passes(self):
        r = self.hook()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_dropped_dispatch_is_refused_by_name(self):
        self.edit(GATE, lambda t: t.replace("    _run_check check_negatives_registered\n", "", 1))
        r = self.hook()
        self.assertEqual(r.returncode, 1)
        self.assertIn("check_negatives_registered", r.stdout)

    def test_dropped_function_and_dispatch_still_refused_vs_head(self):
        def drop(t):
            t = t.replace("    _run_check check_negatives_registered\n", "", 1)
            return re.sub(r"^check_negatives_registered\(\) \{.*?^\}\n", "", t, count=1, flags=re.S | re.M)
        self.edit(GATE, drop)
        r = self.hook()
        self.assertEqual(r.returncode, 1)
        self.assertIn("was dispatched at HEAD", r.stdout)

    def test_deliberate_removal_can_be_named(self):
        self.edit(GATE, lambda t: t.replace("    _run_check check_negatives_registered\n", "", 1))
        self.assertEqual(self.hook(MIOS_ALLOW_UNREGISTER="check_negatives_registered").returncode, 0)

    def test_orphan_tool_file_is_refused(self):
        open(os.path.join(self.d, "tools/check-zzz-orphan.py"), "w").write("print('x')\n")
        sh(self.d, "git", "add", "tools/check-zzz-orphan.py")
        r = self.hook()
        self.assertEqual(r.returncode, 1)
        self.assertIn("tools/check-zzz-orphan.py", r.stdout)

    def test_deleted_tool_file_is_refused(self):
        sh(self.d, "git", "rm", "-qf", "tools/check-docs.py")
        r = self.hook()
        self.assertEqual(r.returncode, 1)
        self.assertIn("check-docs.py", r.stdout)

    def test_hook_refuses_when_the_checker_itself_is_gone(self):
        sh(self.d, "git", "rm", "-qf", "tools/check-registrations.py")
        r = self.hook()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check-registrations.py", r.stderr)

    def test_gate_registers_itself(self):
        g = open(os.path.join(ROOT, GATE)).read()
        self.assertIn("\ncheck_registrations() {", g)
        self.assertIn("\n    _run_check check_registrations\n", g)
        self.assertIn("test_registrations", open(os.path.join(ROOT, "tests/drift-gate-negatives.sh")).read())


if __name__ == "__main__":
    unittest.main()
