#!/usr/bin/env python3
"""task_2045: check_native_lint runs clippy -D warnings + fmt --check; SSOT crates deny unwrap/panic/todo."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK = ROOT / "automation" / "98-drift-checks.sh"
RUSTBIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
CLEAN = 'pub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n'
DIRTY = 'pub fn add(a: u32, b: u32) -> u32 {\n    let unused = 1;\n    return a + b;\n}\n'


def env():
    e = dict(os.environ)
    if os.path.isdir(RUSTBIN):
        e["PATH"] = RUSTBIN + ":" + e["PATH"]
    return e


def have_clippy():
    return subprocess.run(["cargo", "clippy", "--version"], env=env(),
                          capture_output=True).returncode == 0


def make_root(tmp, src):
    for ws in ("tools/native", "src/mios-rs"):
        d = Path(tmp) / ws
        (d / "demo/src").mkdir(parents=True)
        (d / "Cargo.toml").write_text('[workspace]\nmembers=["demo"]\nresolver="2"\n')
        (d / "demo/Cargo.toml").write_text('[package]\nname="demo"\nversion="0.1.0"\nedition="2021"\n')
        (d / "demo/src/lib.rs").write_text(src)
    return tmp


def run_check(tmp, extra=None):
    e = env()
    e.update(MIOS_DRIFT_CHECK_ROOT=tmp, CARGO_TARGET_DIR=os.path.join(tmp, "t"))
    e.update(extra or {})
    return subprocess.run(["bash", str(CHECK), "check_native_lint"], env=e,
                          capture_output=True, text=True, timeout=300)


class NativeLint(unittest.TestCase):
    def test_source_wiring(self):
        s = CHECK.read_text()
        body = s[s.index("check_native_lint() {"):]
        body = body[:body.index("\n}\n")]
        self.assertIn("cargo clippy", body)
        self.assertIn("-D warnings", body)
        self.assertIn("-Dwarnings", body)
        self.assertIn("fmt", body)
        self.assertNotIn("cargo check", body)
        self.assertIn("check_native_lint\n", s[s.index("check_lint_is_final\n"):])

    def test_ssot_crates_deny_restriction_lints(self):
        for c in ("mios-ssot-lint", "mios-version-check"):
            t = (ROOT / "tools/native" / c / "src/main.rs").read_text()
            self.assertIn("#![deny(clippy::unwrap_used, clippy::panic, clippy::todo)]", t, c)

    @unittest.skipUnless(have_clippy(), "clippy not installed")
    def test_clean_crate_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            make_root(tmp, CLEAN)
            r = run_check(tmp)
            self.assertEqual(r.returncode, 0, r.stderr)

    @unittest.skipUnless(have_clippy(), "clippy not installed")
    def test_warning_ridden_crate_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            make_root(tmp, DIRTY)
            r = run_check(tmp)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("clippy -D warnings failed", r.stderr)

    @unittest.skipUnless(have_clippy(), "clippy not installed")
    def test_unformatted_crate_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            make_root(tmp, "pub fn add(a:u32,b:u32)->u32{a+b}\n")
            r = run_check(tmp)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("fmt --check failed", r.stderr)

    def test_missing_cargo_soft_skips(self):
        with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryDirectory() as bindir:
            make_root(tmp, DIRTY)
            for tool in ("bash", "env", "git", "dirname", "cat", "sort", "mktemp", "rm", "grep", "sed", "awk", "head", "tr", "python3"):
                p = shutil.which(tool)
                if p:
                    os.symlink(p, os.path.join(bindir, tool))
            r = run_check(tmp, {"PATH": bindir})
            self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
