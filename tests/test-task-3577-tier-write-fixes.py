#!/usr/bin/env python3
"""Task 3577 review fixes: tier write modes and root-visible rollback history.

Runs the named mios-resolver Rust tests and fails if any of them did not run
(on a tree without the fixes they do not exist, so this fails there).
CARGO_TARGET_DIR comes from the environment, default /var/tmp/mios-lane-x570-b550-p28/target.
"""
import os
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-resolver"
RUST = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
NAMED = [
    "atomic_write::tests::atomic_write_keeps_the_mode_of_an_existing_tier",
    "atomic_write::tests::atomic_write_new_tier_mode_depends_on_the_tier",
    "atomic_write::tests::atomic_write_keeps_the_owner_of_an_existing_tier",
    "atomic_write::tests::atomic_write_rollback_finds_versions_kept_in_a_users_fallback_store",
]


class TierWriteFixes(unittest.TestCase):
    def test_named_rust_tests_ran_and_passed(self):
        env = dict(os.environ)
        env["PATH"] = RUST + os.pathsep + env.get("PATH", "")
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-b550-p28/target")
        env.setdefault("CARGO_BUILD_JOBS", "4")
        out = subprocess.run(
            ["cargo", "test", "--offline", "--lib", "atomic_write"],
            cwd=CRATE, env=env, capture_output=True, text=True,
        )
        text = out.stdout + out.stderr
        self.assertEqual(out.returncode, 0, text[-3000:])
        for name in NAMED:
            self.assertRegex(text, re.escape(name) + r" \.\.\. ok", f"{name} did not run")


if __name__ == "__main__":
    unittest.main()
