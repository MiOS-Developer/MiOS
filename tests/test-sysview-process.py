#!/usr/bin/env python3
# AI-hint: Offline process-list regressions: no shell/profile execution, argv-safe regex filtering, ordering and one bounded deadline.
# AI-related: usr/libexec/mios/mios-sysview
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SYSVIEW = [str(ROOT / "tools/lib/miosd.sh"), "mios-sysview"]


def setUpModule():
    probe = subprocess.run([*SYSVIEW, "--help"], capture_output=True, text=True)
    if probe.returncode == 127:
        raise unittest.SkipTest(probe.stderr.strip())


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
if 'TEST_PS_FAIL' in os.environ:
    print(os.environ['TEST_PS_FAIL'], file=sys.stderr)
    sys.exit(7)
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

    def start_proc(self, filter="", sort="rss", limit=20, **environment):
        # The launcher is a bash script: the real bash runs it, and -p keeps it from reading BASH_ENV itself.
        argv = ["/bin/bash", "-p", *SYSVIEW, "proc", f"--filter={filter}", f"--sort={sort}", f"--limit={limit}"]
        return subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                env={**os.environ, **environment})

    def run_proc(self, *args, **environment):
        process = self.start_proc(*args, **environment)
        output, error = process.communicate(timeout=60)
        return process.returncode, output, error

    def stub_grep(self, script):
        grep = self.bin / "grep"
        grep.write_text("#!/bin/sh\n" + script)
        grep.chmod(0o755)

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
        # The launcher itself uses grep, so only a grep given the filter is recorded.
        marker = self.root / "filter-marker"
        self.stub_grep(f'case "$*" in *worker*) echo > "{marker}";; esac\nexec /usr/bin/grep "$@"\n')
        code, output, error = self.run_proc("worker", TEST_PS_FAIL="fixture ps failure")
        self.assertEqual(code, 7)
        self.assertEqual(output, "")
        self.assertIn("fixture ps failure", error)
        self.assertFalse(marker.exists())

    def test_ps_and_the_filter_share_one_deadline(self):
        """The 30 second budget covers both programs: a slow ps leaves the filter only what remains."""
        args = self.root / "grep-args"
        self.stub_grep(f'case "$*" in *fixture*) echo "$*" > "{args}"; exec sleep 60;; esac\nexec /usr/bin/grep "$@"\n')
        started = time.monotonic()
        slow = [self.start_proc(TEST_PS_DELAY="60"), self.start_proc("fixture", TEST_PS_DELAY="5")]
        for process in slow:
            output, error = process.communicate(timeout=60)
            self.assertEqual(process.returncode, 1)
            self.assertEqual(output, "")
            self.assertIn("TimeoutExpired", error)
            self.assertAlmostEqual(time.monotonic() - started, 30, delta=3)
        self.assertEqual(args.read_text(), "-i -- fixture\n")


if __name__ == "__main__":
    unittest.main()
