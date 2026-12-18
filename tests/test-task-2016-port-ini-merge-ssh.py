# AI-hint: Task 2016 gate: the native ini-merge, ssh-merge and registry derive (dotfiles::merge) exists, is registered, and byte-matches the committed fixtures.
# AI-related: src/mios-rs/miosd/src/dotfiles/merge.rs, usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/fixtures
# AI-functions: TestNativeMerge

import os
import re
import shutil
import subprocess
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
MERGE = os.path.join(ROOT, "src/mios-rs/miosd/src/dotfiles/merge.rs")
MOD = os.path.join(ROOT, "src/mios-rs/miosd/src/dotfiles/mod.rs")
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def _text(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class TestNativeMerge(unittest.TestCase):
    def test_module_exists_and_is_registered(self):
        self.assertTrue(os.path.isfile(MERGE), "dotfiles/merge.rs is missing")
        self.assertRegex(_text(MOD), r"(?m)^pub mod merge;")

    def test_all_three_kinds_are_derived(self):
        src = _text(MERGE)
        for sym in ("merge_ini_text", "merge_ssh_text", "registry_text", "derive_merge"):
            self.assertRegex(src, r"pub fn %s\b" % sym)
        for kind in ("IniMerge", "SshMerge", "Registry"):
            self.assertIn("SurfaceKind::%s" % kind, src)

    def test_policy_branches_and_guards_kept(self):
        src = _text(MERGE)
        for needle in ("Policy::Enforce", "Policy::SeedOnly", "Policy::SeedOrEnforce",
                       "only HKCU paths allowed", "MUST declare fixture.base"):
            self.assertIn(needle, src)

    def test_negative_control_missing_fixture_guard_is_not_vacuous(self):
        # the guard text must live in an error path, not a comment
        self.assertRegex(_text(MERGE), r'ok_or_else\(\|\| \{\s*MergeError::fatal')

    def test_rust_tests_byte_match_fixtures(self):
        cargo = shutil.which("cargo", path=TOOLCHAIN + os.pathsep + os.environ.get("PATH", ""))
        if not cargo:
            self.skipTest("no cargo toolchain")
        env = dict(os.environ)
        env["PATH"] = TOOLCHAIN + os.pathsep + env.get("PATH", "")
        env.setdefault("CARGO_BUILD_JOBS", "4")
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-cargo-target-task-2016")
        proc = subprocess.run(
            [cargo, "test", "-p", "miosd", "--lib", "dotfiles::merge"],
            cwd=os.path.join(ROOT, "src/mios-rs"), env=env,
            capture_output=True, text=True)
        out = proc.stdout + proc.stderr
        self.assertEqual(proc.returncode, 0, out[-3000:])
        self.assertRegex(out, r"test result: ok\. [4-9] passed")


if __name__ == "__main__":
    unittest.main()
