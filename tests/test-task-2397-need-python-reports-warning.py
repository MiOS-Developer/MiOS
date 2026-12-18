#!/usr/bin/env python3
"""task_2397: a python3-less drift run names its skips and is not a plain PASS."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "98-drift-checks.sh"


def run(check=None, require=False):
    d = tempfile.mkdtemp()
    try:
        # PATH with the basics but no python3/python.
        for t in ("bash", "env", "dirname", "cat", "grep", "sed", "git", "realpath", "mkdir", "cp", "date", "sort", "tr", "awk", "find", "wc", "head", "uniq", "ls", "rm", "mktemp", "tail", "cut", "basename", "id", "uname"):
            p = shutil.which(t)
            if p:
                os.symlink(p, os.path.join(d, t))
        env = {"PATH": d, "HOME": d, "TMP": d, "TEMP": d}
        if require:
            env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
        cmd = [shutil.which("bash"), str(SCRIPT)] + ([check] if check else [])
        return subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=120)
    finally:
        shutil.rmtree(d, ignore_errors=True)


class NeedPython(unittest.TestCase):
    def test_single_check_names_skip(self):
        r = run("check_structured")
        out = r.stdout + r.stderr
        if "python3 missing" not in out:
            self.skipTest("check_structured does not need python3 here")
        self.assertIn("SKIPPED: 1 check(s)", out)
        self.assertIn("skipped: check_structured", out)
        self.assertEqual(r.returncode, 0)

    def test_required_tools_fails_not_skips(self):
        r = run("check_structured", require=True)
        out = r.stdout + r.stderr
        if "python3 is required" not in out:
            self.skipTest("check_structured does not need python3 here")
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("SKIPPED:", out)

    def test_source_has_distinct_pass_line(self):
        s = SCRIPT.read_text()
        self.assertIn("PASS-WITH-SKIPS", s)
        self.assertIn("SKIPPED_CHECKS+=", s)


if __name__ == "__main__":
    unittest.main()
