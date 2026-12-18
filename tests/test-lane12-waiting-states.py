#!/usr/bin/env python3
"""Run the waiting-state HUD cargo tests; each named test must run and pass."""
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "tools" / "native"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-lane12-hud/target")

CASES = [
    ("mios-agent-relay", "supervisor_waits_render_without_implying_completion"),
    ("mios-service-core", "waiting_state_aliases_map_in_header_tiled_and_title_formats"),
]


def run_cargo(package, name):
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET)
    # The pinned rust-toolchain.toml lists lint components; resolving it makes
    # rustup try to install them, which fails on a read-only toolchain home.
    # Running tests needs only the installed stable toolchain.
    env.setdefault("RUSTUP_TOOLCHAIN", "stable")
    env.setdefault("CARGO_BUILD_JOBS", "4")
    proc = subprocess.run(
        ["cargo", "test", "-p", package, name, "--", "--nocapture"],
        cwd=NATIVE, env=env, capture_output=True, text=True,
    )
    return proc.returncode, proc.stdout + proc.stderr


def summarize(output, name):
    """Return (ran, passed_names, failed_count) for tests whose path contains name."""
    passed = re.findall(r"^test (\S*%s\S*) \.\.\. ok$" % re.escape(name), output, re.M)
    failed = re.findall(r"^test (\S*%s\S*) \.\.\. FAILED$" % re.escape(name), output, re.M)
    return passed, failed


class WaitingStates(unittest.TestCase):
    def test_cargo_tests_ran_and_passed(self):
        for package, name in CASES:
            with self.subTest(package=package, test=name):
                code, out = run_cargo(package, name)
                passed, failed = summarize(out, name)
                self.assertEqual(code, 0, out[-2000:])
                self.assertFalse(failed, failed)
                self.assertTrue(passed, "filter %r matched zero tests" % name)


class Negative(unittest.TestCase):
    def test_zero_matches_is_rejected(self):
        out = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed\n"
        self.assertEqual(summarize(out, "x")[0], [])

    def test_failure_is_detected(self):
        out = "test a::supervisor_waits_x ... FAILED\n"
        passed, failed = summarize(out, "supervisor_waits_x")
        self.assertEqual(passed, [])
        self.assertEqual(len(failed), 1)

    def test_manifest_present(self):
        self.assertTrue((NATIVE / "Cargo.toml").is_file())


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=2).result.wasSuccessful() is False)
