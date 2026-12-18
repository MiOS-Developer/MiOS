#!/usr/bin/env python3
"""Runs the lane HUD file Rust unit tests by name; fails if any did not run."""
import os, subprocess, sys, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NAMES = [
    "hud_file_fields_match_header_for_waiting_states",
    "hud_crash_between_temp_and_rename_leaves_no_partial_file",
    "hud_release_removes_file",
]

class HudFile(unittest.TestCase):
    def run_tests(self, names):
        env = dict(os.environ)
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-lane12-hudfile/target")
        env.setdefault("CARGO_BUILD_JOBS", "4")
        return subprocess.run(
            ["cargo", "test", "-p", "mios-agent-relay", "--"] + names,
            cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)

    def test_named_tests_ran_and_passed(self):
        r = self.run_tests(NAMES)
        out = r.stdout + r.stderr
        self.assertEqual(r.returncode, 0, out)
        for n in NAMES:
            self.assertIn(f"supervision::tests::{n} ... ok", out, f"{n} did not run")

    def test_missing_name_is_detected(self):
        r = self.run_tests(["hud_no_such_test_xyz"])
        self.assertNotIn("... ok", r.stdout)

if __name__ == "__main__":
    unittest.main()
