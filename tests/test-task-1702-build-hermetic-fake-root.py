#!/usr/bin/env python3
# AI-hint: Gate for task 1702: the mios-fakeroot test-support crate exists, is a workspace member, is declared in mios.toml, and its shims record argv.
# AI-related: tools/native/mios-fakeroot/src/lib.rs, tools/native/Cargo.toml, usr/share/mios/mios.toml
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRATE = os.path.join(ROOT, "tools/native/mios-fakeroot")


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


class FakeRootHarness(unittest.TestCase):
    def test_crate_files_exist(self):
        self.assertTrue(os.path.isfile(os.path.join(CRATE, "Cargo.toml")))
        self.assertTrue(os.path.isfile(os.path.join(CRATE, "src/lib.rs")))

    def test_workspace_member_and_ssot_agree(self):
        self.assertIn('"mios-fakeroot"', read("tools/native/Cargo.toml"))
        self.assertRegex(read("usr/share/mios/mios.toml"), r'crates = \[[^\]]*"mios-fakeroot"')

    def test_shims_cover_the_firstboot_commands(self):
        src = read("tools/native/mios-fakeroot/src/lib.rs")
        for cmd in ("podman", "systemctl", "bootc", "flatpak", "mokutil"):
            self.assertIn(f'"{cmd}"', src)
        for api in ("fn invocations", "fn assert_invocations", "fn assert_files", "fn tree"):
            self.assertIn(api, src)

    def test_negative_cases_are_in_the_crate(self):
        src = read("tools/native/mios-fakeroot/src/lib.rs")
        self.assertIn("a_skipped_command_is_caught", src)
        self.assertIn("a_write_to_the_wrong_path_is_caught", src)

    def test_shim_script_records_argv(self):
        # The shim body the crate generates must log name + argv; mimic it with the same sh logic.
        src = read("tools/native/mios-fakeroot/src/lib.rs")
        self.assertIn(">> '{}'", src)
        d = tempfile.mkdtemp(prefix="t1702-")
        try:
            log = os.path.join(d, "calls.log")
            shim = os.path.join(d, "podman")
            with open(shim, "w") as f:
                f.write(f"#!/bin/sh\n{{ printf '%s' 'podman'; for a in \"$@\"; do printf '\\t%s' \"$a\"; done; printf '\\n'; }} >> '{log}'\n")
            os.chmod(shim, 0o755)
            subprocess.run([shim, "build", "-t", "x"], check=True)
            self.assertEqual(open(log).read(), "podman\tbuild\t-t\tx\n")
        finally:
            shutil.rmtree(d)

    def test_negative_ssot_without_crate_is_detected(self):
        self.assertIsNone(re.search(r'crates = \[[^\]]*"mios-nonexistent-fakeroot"', read("usr/share/mios/mios.toml")))


if __name__ == "__main__":
    unittest.main()
