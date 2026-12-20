#!/usr/bin/env python3
"""Task 2394: a drift check that fails with no output must yield a named violation."""
import os, subprocess, sys, tempfile, unittest
from pathlib import Path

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


def run_shell_gate(body, *, full=False):
    """Run automation/98's check wrapper against a single scratch function."""
    with tempfile.TemporaryDirectory() as tmp:
        script = os.path.join(tmp, "98-drift-checks.sh")
        source = (Path(ROOT) / "automation/98-drift-checks.sh").read_text(encoding="utf-8")
        marker = 'main "$@"'
        if source.count(marker) != 1:
            raise AssertionError("98-drift-checks.sh must have one main invocation")
        if full:
            main = source.index("main() {")
            list_start = source.index('    set +e\n    _RO_BEFORE="$(_tracked_tree)" || _RO_BEFORE=""', main)
            list_start = source.index("\n", list_start) + 1
            list_end = source.index('    _assert_read_only "the gate run', list_start)
            source = source[:list_start] + "    _run_check check_task_2394_stub\n" + source[list_end:]
            entry = 'main "$@"\n'
        else:
            entry = "main check_task_2394_stub\n"
        stub = "check_task_2394_stub() {\n" + body + "\n}\n" + entry
        with open(script, "w", encoding="utf-8") as fh:
            fh.write(source.replace(marker, stub, 1))
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=tmp, TMPDIR="/tmp")
        return subprocess.run(["bash", script], env=env, capture_output=True, text=True)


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

    def test_bash_gate_names_silent_nonzero_check(self):
        r = run_shell_gate("return 17")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check_task_2394_stub", r.stdout + r.stderr)
        self.assertIn("no diagnostic", r.stdout + r.stderr)

    def test_bash_gate_preserves_a_nonzero_check_diagnostic(self):
        r = run_shell_gate("echo planted-check-diagnostic >&2\nreturn 4")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("planted-check-diagnostic", r.stderr)
        self.assertIn("check_task_2394_stub", r.stdout + r.stderr)

    def test_bash_gate_accepts_a_silent_zero_check(self):
        r = run_shell_gate("return 0")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_full_drift_gate_routes_registered_checks_through_guard(self):
        source = Path(ROOT, "automation/98-drift-checks.sh").read_text(encoding="utf-8")
        main = source.split("main() {", 1)[1].split("\n}\n\ncheck_template_self_conformance() {", 1)[0]
        self.assertNotRegex(main, r"(?m)^    check_[A-Za-z0-9_]+$")
        self.assertIn("_run_check check_gate_registry", main)
        self.assertIn("_run_check check_units_generated", main)
        self.assertGreaterEqual(main.count("_run_check check_"), 250)

    def test_full_gate_fails_a_silent_nonzero_check(self):
        r = run_shell_gate("return 23", full=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("check_task_2394_stub", r.stdout + r.stderr)
        self.assertIn("no diagnostic", r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
