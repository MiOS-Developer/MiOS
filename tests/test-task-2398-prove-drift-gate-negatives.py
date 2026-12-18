#!/usr/bin/env python3
"""Task 2398: each drift-gate negative case proves its own tree restore.

Extracts _tree_fingerprint/_run_test from tests/drift-gate-negatives.sh and runs
them against a scratch git repo with well- and badly-behaved cases.
"""
import re, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SUITE = ROOT / "tests" / "drift-gate-negatives.sh"
AFTER = "case_after() { :; }\n"


def funcs():
    t = SUITE.read_text()
    out = []
    for name in ("_tree_fingerprint", "_run_test"):
        m = re.search(r"^%s\(\) \{\n.*?^\}\n" % name, t, re.S | re.M)
        out.append(m.group(0) if m else "%s() { :; }\n" % name)
    return "".join(out)


class RestoreProof(unittest.TestCase):
    def run_cases(self, dirty, cases):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            g = lambda *a: subprocess.run(["git", "-C", str(d), *a], check=True, capture_output=True)
            g("init", "-q"); g("config", "user.email", "t@t"); g("config", "user.name", "t")
            (d / "a.txt").write_text("a\n")
            g("add", "."); g("commit", "-qm", "x")
            if dirty:
                (d / "a.txt").write_text("dirty\n")
            script = "ROOT=%s\n_FAILED=()\n%s\n%s\n_run_test case_x\n_run_test case_after\nprintf '%%s\\n' \"${_FAILED[@]}\"\n" % (
                d, funcs(), cases + AFTER)
            r = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
            return [l for l in r.stdout.splitlines() if l]

    def test_clean_restore_passes(self):
        self.assertEqual(self.run_cases(False, 'case_x() { echo z >"$ROOT/a.txt"; echo a >"$ROOT/a.txt"; }\n'), [])

    def test_leak_fails_its_own_case_only(self):
        f = self.run_cases(False, 'case_x() { echo leak >"$ROOT/probe"; }\n')
        self.assertEqual(len(f), 1)
        self.assertTrue(f[0].startswith("case_x"))

    def test_failing_case_that_leaks_is_caught(self):
        f = self.run_cases(False, 'case_x() { echo leak >"$ROOT/probe"; return 1; }\n')
        self.assertEqual(len(f), 1)
        self.assertIn("unrestored", f[0])

    def test_failing_case_that_restores_is_plain_failure(self):
        self.assertEqual(self.run_cases(False, 'case_x() { return 1; }\n'), ["case_x"])

    def test_dirty_file_rewritten_is_caught(self):
        # porcelain reads " M a.txt" before and after: only content tells.
        f = self.run_cases(True, 'case_x() { echo other >"$ROOT/a.txt"; }\n')
        self.assertEqual(len(f), 1)
        self.assertIn("unrestored", f[0])

    def test_leftover_dir_is_caught(self):
        f = self.run_cases(False, 'case_x() { mkdir "$ROOT/keep"; echo k >"$ROOT/keep/f"; }\n')
        self.assertEqual(len(f), 1)


if __name__ == "__main__":
    unittest.main()
