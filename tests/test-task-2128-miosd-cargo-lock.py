#!/usr/bin/env python3
"""Task 2128: miosd builds use the tracked lockfile and reject lock drift."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOCK = ROOT / "src/mios-rs/Cargo.lock"


def cargo(*args, manifest):
    env = dict(os.environ, TMPDIR="/tmp", CARGO_NET_OFFLINE="true")
    return subprocess.run(["cargo", *args, "--manifest-path", str(manifest)],
                          cwd=ROOT, env=env, capture_output=True, text=True)


class MiosdCargoLock(unittest.TestCase):
    def test_workspace_lockfile_is_tracked_and_not_ignored(self):
        self.assertTrue(LOCK.is_file())
        tracked = subprocess.run(["git", "ls-files", "--error-unmatch", str(LOCK.relative_to(ROOT))],
                                 cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(tracked.returncode, 0, tracked.stderr)
        ignored = subprocess.run(["git", "check-ignore", "--no-index", "-q",
                                  str(LOCK.relative_to(ROOT))], cwd=ROOT)
        self.assertNotEqual(ignored.returncode, 0, "Cargo.lock must not be ignored")

    def test_container_and_ci_miosd_build_paths_are_locked(self):
        container = (ROOT / "Containerfile").read_text()
        native = (ROOT / "automation/55-native-build.sh").read_text()
        workflow = (ROOT / ".github/workflows/mios-ci.yml").read_text()
        self.assertIn("cargo fetch --locked --target host-tuple --manifest-path /build/src/mios-rs/Cargo.toml", container)
        self.assertIn("bash /build/automation/55-native-build.sh", container)
        self.assertIn("cargo build --release --locked -p miosd", native)
        miosd_builds = [line for line in workflow.splitlines()
                        if "cargo build" in line and "miosd" in line]
        self.assertGreaterEqual(len(miosd_builds), 2)
        for line in miosd_builds:
            self.assertIn("--locked", line)

    def test_locked_metadata_rejects_dependency_change_without_mutating_lock(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            app = root / "app"
            dep = root / "local-dep"
            (app / "src").mkdir(parents=True)
            (dep / "src").mkdir(parents=True)
            (app / "src/main.rs").write_text("fn main() {}\n")
            (dep / "src/lib.rs").write_text("pub fn value() -> u8 { 1 }\n")
            app_manifest = app / "Cargo.toml"
            app_manifest.write_text("[package]\nname='lock-probe'\nversion='0.1.0'\nedition='2021'\n")
            (dep / "Cargo.toml").write_text("[package]\nname='local-dep'\nversion='0.1.0'\nedition='2021'\n")

            generated = cargo("generate-lockfile", "--offline", manifest=app_manifest)
            self.assertEqual(generated.returncode, 0, generated.stderr)
            lock = app / "Cargo.lock"
            original = lock.read_bytes()
            app_manifest.write_text(app_manifest.read_text() + "\n[dependencies]\nlocal-dep={path='../local-dep'}\n")

            result = cargo("metadata", "--locked", "--offline", "--format-version", "1",
                           manifest=app_manifest)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("cannot update the lock file", result.stderr)
            self.assertIn("--locked was passed to prevent this", result.stderr)
            self.assertEqual(lock.read_bytes(), original, "--locked must leave the lockfile untouched")


if __name__ == "__main__":
    unittest.main()
