#!/usr/bin/env python3
# AI-hint: Offline process-list regressions: no shell/profile execution, argv-safe regex filtering, ordering and one bounded deadline.
# AI-related: usr/libexec/mios/mios-sysview
import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SOURCE = os.environ.get("MIOS_TEST_SYSVIEW", str(ROOT / "usr/libexec/mios/mios-sysview"))
loader = importlib.machinery.SourceFileLoader("mios_test_sysview", SOURCE)
spec = importlib.util.spec_from_loader(loader.name, loader)
MODULE = importlib.util.module_from_spec(spec)
loader.exec_module(MODULE)


class ProcessTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-sysview-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        ps = self.bin / "ps"
        ps.write_text("""#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
Path(os.environ['TEST_PS_ARGS']).write_text(json.dumps(sys.argv[1:]))
time.sleep(float(os.environ.get('TEST_PS_DELAY', '0')))
rows = [(10, 300, 2, 'Worker'), (20, 100, 8, 'worker'), (30, 200, 4, 'Other')]
field = next(v.split('=',1)[1] for v in sys.argv if v.startswith('--sort='))
idx = {'-rss':1, '-pcpu':2, '-pid':0}[field]
for pid, rss, cpu, name in sorted(rows, key=lambda r:r[idx], reverse=True):
    print(f'{pid} fixture {rss} {cpu} {name} /fixture/{name}')
""")
        ps.chmod(0o755)
        shell = self.bin / "bash"
        shell.write_text("#!/usr/bin/python3\nimport os\nfrom pathlib import Path\nPath(os.environ['TEST_PROFILE_MARKER']).write_text('login shell executed')\n")
        shell.chmod(0o755)
        profile = self.root / "profile"
        profile.write_text("printf profile > \"$TEST_PROFILE_MARKER\"\n")
        self.environment = mock.patch.dict(os.environ, {
            "PATH":str(self.bin) + ":/usr/bin:/bin", "BASH_ENV":str(profile),
            "TEST_PS_ARGS":str(self.root / "ps-args.json"), "TEST_PROFILE_MARKER":str(self.root / "profile-marker")})
        self.environment.start()
        self.addCleanup(self.environment.stop)

    def run_proc(self, filter="", sort="rss", limit=20):
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = MODULE.cmd_proc(SimpleNamespace(filter=filter, sort=sort, limit=limit))
        return code, stdout.getvalue(), stderr.getvalue()

    def test_no_login_shell_or_profile_runs(self):
        code, output, error = self.run_proc()
        self.assertEqual(code, 0, error)
        self.assertFalse((self.root / "profile-marker").exists())
        self.assertTrue(output)

    def test_filter_order_and_limit(self):
        for sort, expected in (("rss", "10"), ("cpu", "20"), ("pid", "20")):
            with self.subTest(sort=sort):
                code, output, error = self.run_proc("worker", sort, 1)
                self.assertEqual(code, 0, error)
                self.assertEqual(output.split()[0], expected)
                self.assertEqual(len(output.splitlines()), 1)

    def test_basic_regex_and_case_insensitivity_are_preserved(self):
        code, output, error = self.run_proc(r"worker\|other", "rss", 20)
        self.assertEqual(code, 0, error)
        self.assertEqual([line.split()[0] for line in output.splitlines()], ["10", "30", "20"])

    def test_no_filter_and_nonpositive_limit_keep_existing_behavior(self):
        code, output, error = self.run_proc("  ", "unknown", 0)
        self.assertEqual(code, 0, error)
        self.assertEqual(len(output.splitlines()), 1)
        self.assertTrue(output.startswith("10 "))

    def test_no_matches_are_empty_success(self):
        self.assertEqual(self.run_proc("absent")[:2], (0, ""))

    def test_injection_and_leading_dash_are_data_not_commands(self):
        marker = self.root / "injection-marker"
        for pattern in ("-n", "; touch " + str(marker), "$(touch " + str(marker) + ")",
                        "`touch " + str(marker) + "`"):
            with self.subTest(pattern=pattern):
                code, _, _ = self.run_proc(pattern)
                self.assertIn(code, (0, 2))
                self.assertFalse(marker.exists())
                self.assertFalse((self.root / "profile-marker").exists())

    def test_invalid_regex_is_explicit_failure(self):
        code, output, error = self.run_proc("[")
        self.assertEqual(code, 2)
        self.assertEqual(output, "")
        self.assertTrue(error)

    def test_ps_failure_is_not_hidden_by_a_final_head(self):
        failed = subprocess.CompletedProcess(["ps"], 7, "", "fixture ps failure")
        with mock.patch.object(MODULE.subprocess, "run", return_value=failed) as run:
            code, output, error = self.run_proc("worker")
        self.assertEqual(code, 7)
        self.assertEqual(output, "")
        self.assertIn("fixture ps failure", error)
        self.assertEqual(run.call_count, 1)

    def test_filter_receives_only_remaining_budget(self):
        results = [subprocess.CompletedProcess(["ps"], 0, "fixture\n", ""),
                   subprocess.CompletedProcess(["grep"], 0, "fixture\n", "")]
        with mock.patch.object(MODULE.subprocess, "run", side_effect=results) as run, mock.patch.object(MODULE.time, "monotonic", side_effect=[100, 102.5]):
            code, _, _ = self.run_proc("fixture")
        self.assertEqual(code, 0)
        self.assertEqual(run.call_args_list[0].kwargs["timeout"], 30)
        self.assertEqual(run.call_args_list[1].kwargs["timeout"], 27.5)
        self.assertEqual(run.call_args_list[1].args[0], ["grep", "-i", "--", "fixture"])

    def test_expired_budget_never_launches_filter(self):
        result = subprocess.CompletedProcess(["ps"], 0, "fixture\n", "")
        with mock.patch.object(MODULE.subprocess, "run", return_value=result) as run, mock.patch.object(MODULE.time, "monotonic", side_effect=[100, 131]):
            code, output, error = self.run_proc("fixture")
        self.assertEqual(code, 1)
        self.assertEqual(output, "")
        self.assertIn("TimeoutExpired", error)
        self.assertEqual(run.call_count, 1)

    def test_actual_child_timeout_is_bounded_and_reported(self):
        started = time.monotonic()
        with mock.patch.object(MODULE, "_COMMAND_TIMEOUT_S", 0.03), mock.patch.dict(os.environ, {"TEST_PS_DELAY":"1"}):
            code, output, error = self.run_proc()
        self.assertEqual(code, 1)
        self.assertEqual(output, "")
        self.assertIn("TimeoutExpired", error)
        self.assertLess(time.monotonic() - started, 0.8)

    def test_filter_timeout_is_reported(self):
        result = subprocess.CompletedProcess(["ps"], 0, "fixture\n", "")
        with mock.patch.object(MODULE.subprocess, "run", side_effect=[result, subprocess.TimeoutExpired(["grep"], 1)]):
            code, output, error = self.run_proc("fixture")
        self.assertEqual(code, 1)
        self.assertEqual(output, "")
        self.assertIn("TimeoutExpired", error)


if __name__ == "__main__":
    unittest.main()
