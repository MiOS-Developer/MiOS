#!/usr/bin/env python3
"""Task 2017: the live-HOME apply/diff safety core exists in Rust and keeps the wrapper wording."""
import os, re, shutil, subprocess, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RS = os.path.join(ROOT, "src/mios-rs/miosd/src/dotfiles/apply.rs")
MOD = os.path.join(ROOT, "src/mios-rs/miosd/src/dotfiles/mod.rs")
WRAP = os.path.join(ROOT, "usr/libexec/mios/mios-dotfiles")
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


class ApplyPort(unittest.TestCase):
    def test_module_registered_and_present(self):
        self.assertTrue(os.path.isfile(RS), "apply.rs missing")
        self.assertRegex(read(MOD), r"(?m)^pub mod apply;")

    def test_wrapper_wording_kept(self):
        src = read(RS)
        for w in ("REFUSED --", "WOULD-write", "up-to-date", "backed up existing ->",
                  "wrote ", ".mios-bak.", "destination is a symlink",
                  "resolves outside HOME via a symlink", "did not expand"):
            self.assertIn(w, src)
        # the wrapper regex still parses the engine's prefix
        self.assertIn("mios-dotfiles-render", read(WRAP))

    def test_negative_never_follows_symlink(self):
        src = read(RS)
        self.assertNotIn("fs::metadata(dest).map(|m| m.file_type().is_symlink", src)
        self.assertIn("symlink_metadata", src)

    def test_rust_unit_tests_pass(self):
        if not shutil.which("cargo", path=TOOLCHAIN):
            self.skipTest("no rust toolchain")
        env = dict(os.environ, PATH=TOOLCHAIN + ":" + os.environ["PATH"],
                   CARGO_BUILD_JOBS="4",
                   CARGO_TARGET_DIR=os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2017/target"))
        p = subprocess.run(["cargo", "test", "-p", "miosd", "--lib", "dotfiles::apply"],
                           cwd=os.path.join(ROOT, "src/mios-rs"), env=env,
                           capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stdout[-800:] + p.stderr[-800:])
        self.assertRegex(p.stdout, r"2 passed")


if __name__ == "__main__":
    unittest.main()
