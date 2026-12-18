#!/usr/bin/env python3
# AI-hint: Task 1912 wrapper: runs the template-walk leftover tests of mios-template-compile.
# AI-related: tools/native/mios-template-compile/tests/compile_templates.rs
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "tools" / "native"
NAMES = [
    "test_walk_skips_editor_and_build_leftovers",
    "test_walk_still_fails_unregistered_real_file",
]


class TemplateWalk(unittest.TestCase):
    def test_named_cargo_tests_ran_and_passed(self):
        env = dict(os.environ)
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1912-rs/target")
        env.setdefault("CARGO_BUILD_JOBS", "4")
        # The workspace pins the musl target; use the host target when its std is absent.
        if "CARGO_BUILD_TARGET" not in env:
            libdir = subprocess.run(
                ["rustc", "--print", "target-libdir", "--target", "x86_64-unknown-linux-musl"],
                capture_output=True, text=True,
            ).stdout.strip()
            if not (libdir and Path(libdir).is_dir()):
                env["CARGO_BUILD_TARGET"] = "x86_64-unknown-linux-gnu"
        proc = subprocess.run(
            ["cargo", "test", "-p", "mios-template-compile", "--", "test_walk_"],
            cwd=NATIVE, env=env, capture_output=True, text=True,
        )
        out = proc.stdout + proc.stderr
        self.assertEqual(proc.returncode, 0, out)
        for name in NAMES:
            self.assertIn(f"{name} ... ok", out, f"{name} did not run/pass\n{out}")


if __name__ == "__main__":
    sys.exit(unittest.main())
