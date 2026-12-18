#!/usr/bin/env python3
"""Task 2394: a drift check that fails with no output must yield a named violation."""
import os, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
TOOL = os.path.join(ROOT, "tools", "drift-checks.py")


def run(body, name="stubcheck"):
    """Run the real dispatcher with check `name` replaced by `body`."""
    code = (
        "import runpy,sys\n"
        "sys.argv=[%r,%r]\n"
        "src=open(%r).read().replace('if __name__ == \"__main__\":','if False:')\n"
        "g={'__file__':%r,'__name__':'dc'}\n"
        "exec(compile(src,%r,'exec'),g)\n"
        "g['SUBCOMMANDS'][%r]=%s\n"
        "raise SystemExit(g['_run_checked'](%r))\n"
    ) % (TOOL, name, TOOL, TOOL, TOOL, name, body, name)
    return subprocess.run([sys.executable, "-I", "-c", code], capture_output=True, text=True)


class SilentFailure(unittest.TestCase):
    def test_silent_exit_1_is_named_violation(self):
        r = run("lambda: sys.exit(1)")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("stubcheck", r.stdout + r.stderr)

    def test_silent_return_code_is_named_violation(self):
        r = run("lambda: 2")
        self.assertEqual(r.returncode, 2)
        self.assertIn("stubcheck", r.stdout)

    def test_whitespace_only_counts_as_silent(self):
        r = run("lambda: (print('  '), 1)[1]")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("stubcheck", r.stdout)

    def test_any_wording_is_accepted_and_preserved(self):
        r = run("lambda: (print('zzz odd text'), 1)[1]")
        self.assertEqual(r.returncode, 1)
        self.assertIn("zzz odd text", r.stdout)
        self.assertNotIn("no diagnostic", r.stdout)

    def test_stderr_only_diagnostic_is_enough(self):
        r = run("lambda: (print('bad', file=sys.stderr), 1)[1]")
        self.assertEqual(r.returncode, 1)
        self.assertNotIn("no diagnostic", r.stdout)

    def test_child_process_output_counts(self):
        r = run("lambda: __import__('subprocess').call(['echo','from child']) or 1")
        self.assertEqual(r.returncode, 1)
        self.assertNotIn("no diagnostic", r.stdout)
        self.assertIn("from child", r.stdout)

    def test_silent_success_stays_success(self):
        r = run("lambda: 0")
        self.assertEqual(r.returncode, 0)
        self.assertEqual(r.stdout.strip(), "")


if __name__ == "__main__":
    unittest.main()
