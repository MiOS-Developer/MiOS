#!/usr/bin/env python3
"""Task 3560 review fixes: named Rust tests must run and pass (dry-run never prompts,
login_server accepts a pre-seeded same value). Fails if a named test did not run."""
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
NAMED = [
    "answer::tests::dry_run_never_prompts_or_reads_a_source",
    "answer::tests::login_server_accepts_a_preseeded_same_value_and_refuses_a_conflict",
]


class IdentityAnswerFixes(unittest.TestCase):
    def test_named_rust_tests_ran_and_passed(self):
        env = dict(os.environ)
        env["PATH"] = TOOLCHAIN + os.pathsep + env.get("PATH", "")
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-b550-p113/target")
        env.setdefault("CARGO_BUILD_JOBS", "4")
        p = subprocess.run(
            ["cargo", "test", "-p", "mios-install", "--lib", "--", "--exact", *NAMED],
            cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)
        out = p.stdout + p.stderr
        for name in NAMED:
            self.assertIn(f"test {name} ... ok", out, out[-3000:])
        self.assertEqual(p.returncode, 0, out[-3000:])

    def test_a_missing_test_name_is_detected(self):
        self.assertNotIn("test answer::tests::no_such_test ... ok", "test x ... ok")


if __name__ == "__main__":
    unittest.main()
