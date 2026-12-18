#!/usr/bin/env python3
# AI-hint: task 2175 -- mios-ssot-walk carries proptest determinism, lexical-order and key-collision invariants.
# AI-related: tools/native/mios-ssot-walk/src/lib.rs, tools/native/mios-resolver/src/walk.rs
"""Runs the crate's proptest module in a scratch copy (the crate manifest is not
owned by this task, so the scratch manifest adds the proptest dev-dependency),
then proves the invariants bite by mutating the walk and expecting failures."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "tools/native/mios-ssot-walk/src/lib.rs"
TC = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2175/target")
CRATE = ROOT / "tools/native/mios-ssot-walk"
MANIFEST = (CRATE / "Cargo.toml").read_text()


def cargo_test(src: str, manifest: str = MANIFEST):
    """Copy the real crate (workspace inheritance resolved) into scratch, run it."""
    with tempfile.TemporaryDirectory(dir="/var/tmp") as d:
        d = Path(d)
        assert str(d) != "/" and str(d).startswith("/var/tmp/")
        (d / "crate/src").mkdir(parents=True)
        man = manifest.replace("version.workspace = true", 'version = "0.0.0"')
        man = man.replace("edition.workspace = true", 'edition = "2021"')
        man = man.replace("toml.workspace = true", 'toml = "0.8"')
        (d / "crate/Cargo.toml").write_text(man)
        (d / "crate/src/lib.rs").write_text(src.replace("../../../../usr", "../../usr"))
        (d / "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", d / "usr/share/mios/mios.toml")
        env = dict(os.environ, PATH=f"{TC}:{os.environ['PATH']}",
                   CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=TARGET)
        return subprocess.run(["cargo", "test", "--offline"], cwd=d / "crate",
                              env=env, capture_output=True, text=True, timeout=500)


class Manifest(unittest.TestCase):
    def test_proptest_is_a_dev_dependency(self):
        self.assertRegex(MANIFEST, r"\[dev-dependencies\]\s*proptest\s*=")
        lock = (ROOT / "tools/native/Cargo.lock").read_text()
        self.assertRegex(lock, r'name = "mios-ssot-walk"\nversion = "[^"]+"\ndependencies = \[[^\]]*"proptest"')

    def test_manifest_without_proptest_fails_to_build(self):
        bare = MANIFEST.split("[dev-dependencies]")[0]
        r = cargo_test(LIB.read_text(), bare) if Path(TC, "cargo").exists() else None
        if r:
            self.assertNotEqual(r.returncode, 0)


@unittest.skipUnless(Path(TC, "cargo").exists(), "stable toolchain missing")
class SsotWalkProps(unittest.TestCase):
    def test_invariants_pass(self):
        r = cargo_test(LIB.read_text())
        out = r.stdout + r.stderr
        self.assertEqual(r.returncode, 0, out[-3000:])
        for name in ("walk_is_deterministic", "walk_order_is_lexical_and_unique",
                     "dropins_apply_in_lexical_order", "safe_segments_never_collide",
                     "a_colliding_generator_fails_and_shrinks_to_two_leaves"):
            self.assertIn(name, out)

    def test_unsorted_dropins_are_caught(self):
        src = LIB.read_text()
        self.assertIn("ordered.sort_by(|a, b| a.0.cmp(&b.0));", src)
        r = cargo_test(src.replace("ordered.sort_by(|a, b| a.0.cmp(&b.0));", ""))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("dropins_apply_in_lexical_order", r.stdout + r.stderr)

    def test_unsanitised_key_is_caught(self):
        src = LIB.read_text()
        old = "if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }"
        self.assertIn(old, src)
        r = cargo_test(src.replace(old, "c", 1))
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
