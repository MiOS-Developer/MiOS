#!/usr/bin/env python3
"""task_2195: drift checks fail closed under MIOS_DRIFT_REQUIRE_TOOLS=1.

Run: python3 tests/test-task-2195-no-silent-tool-skips.py
"""
import os
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
TOOLS = "bash sh grep sed awk dirname basename cat head tail tr sort uniq find mkdir rm cp mktemp git wc cut env readlink date".split()
PYLESS_CHECKS = ["check_unit_security", "check_preset_roster_complete", "check_unit_dependency_closure"]


def run(check, strict, path=None, root=None):
    env = dict(os.environ)
    env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1" if strict else "0"
    if path is not None:
        env["PATH"] = path
    if root:
        env["MIOS_DRIFT_ROOT"] = env["MIOS_DRIFT_CHECK_ROOT"] = root
    r = subprocess.run(["bash", GATE, check], cwd=ROOT, env=env,
                       capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


class SilentSkips(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mios-2195-")
        cls.bin = os.path.join(cls.tmp, "bin")
        os.mkdir(cls.bin)
        for t in TOOLS:  # a PATH with no python3, no cargo
            p = shutil.which(t)
            if p:
                os.symlink(p, os.path.join(cls.bin, t))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_python_absent_fails_closed_under_strict(self):
        for c in PYLESS_CHECKS:
            rc, out = run(c, True, self.bin)
            self.assertNotEqual(rc, 0, f"{c} skipped silently without python3: {out}")

    def test_python_absent_still_warns_when_not_strict(self):  # negative
        for c in PYLESS_CHECKS:
            rc, out = run(c, False, self.bin)
            self.assertEqual(rc, 0, f"{c}: {out}")

    def test_scanner_flags_block_form_skip(self):
        root = os.path.join(self.tmp, "root")
        os.makedirs(os.path.join(root, "automation"))
        with open(os.path.join(root, "automation", "lint-plant.sh"), "w") as f:
            f.write('if ! command -v shellcheck >/dev/null 2>&1; then\n'
                    '    echo skipping\n    exit 0\nfi\n')
        rc, out = run("check_no_silent_tool_skips", True, root=root)
        self.assertNotEqual(rc, 0, out)

    def test_scanner_accepts_guarded_skip_and_clean_tree(self):  # negative
        root = os.path.join(self.tmp, "root2")
        os.makedirs(os.path.join(root, "automation"))
        with open(os.path.join(root, "automation", "lint-ok.sh"), "w") as f:
            f.write('if ! command -v shellcheck >/dev/null 2>&1; then\n'
                    '    [ "$MIOS_DRIFT_REQUIRE_TOOLS" = 1 ] && exit 1\n    exit 0\nfi\n')
        rc, out = run("check_no_silent_tool_skips", True, root=root)
        self.assertEqual(rc, 0, out)
        rc, out = run("check_no_silent_tool_skips", True)
        self.assertEqual(rc, 0, out)


if __name__ == "__main__":
    unittest.main()
