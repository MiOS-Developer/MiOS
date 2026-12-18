#!/usr/bin/env python3
# AI-hint: Task 1964: [units.*] is deserialized into typed structs by mios-unit-gen, with span errors on bad shapes.
"""Run as `python3 tests/test-task-1964-define-units-typed-ssot.py`.

Static checks always run. The Rust check runs the crate's own
`units_schema_tests` when a cargo toolchain is on PATH (or under
/usr/lib/mios/rustup), building into MIOS_TEST_TARGET_DIR or a scratch dir.
"""
import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "tools/native/mios-unit-gen/src/lib.rs"
SSOT = ROOT / "usr/share/mios/mios.toml"
RUSTUP_BIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


class TypedUnitSchema(unittest.TestCase):
    def test_typed_structs_exist(self):
        src = LIB.read_text()
        for name in ("UnitSection", "ServiceSection", "InstallSection",
                     "DirectiveSection", "UnitDef", "validate_units_schema"):
            self.assertRegex(src, rf"\b(struct|fn) {name}\b", name)
        self.assertIn("Schema(SchemaError)", src)

    def test_validation_runs_before_rendering(self):
        src = LIB.read_text()
        body = src.split("fn render_units_mode(", 1)[1]
        self.assertIn("validate_units_schema(ssot_toml)?", body[:400])

    def test_ssot_parses_and_encodes_the_representative_units(self):
        text = SSOT.read_text()
        d = tomllib.loads(text)
        self.assertLess(len(text.splitlines()), 60000)
        for u in ("mios-podman-gc.timer", "mios-storage-link.service",
                  "mios-ras-check.service", "mios-ras-check.timer",
                  "mios-firstboot.target"):
            self.assertIn(u, d["units"], u)
        self.assertIn("Timer", d["units"]["mios-podman-gc.timer"])
        self.assertNotIn("Service", d["units"]["mios-firstboot.target"])

    def test_negative_ssot_shape_is_detectable(self):
        # A section owned by another unit type must be caught by the Rust rule.
        self.assertRegex(LIB.read_text(), r"only valid in a \.\{owner\} unit")

    def _cargo(self):
        env = dict(os.environ)
        env["PATH"] = RUSTUP_BIN + os.pathsep + env.get("PATH", "")
        return shutil.which("cargo", path=env["PATH"]), env

    def test_rust_schema_tests_pass(self):
        cargo, env = self._cargo()
        if not cargo:
            self.skipTest("no cargo toolchain")
        env.setdefault("CARGO_TARGET_DIR", os.environ.get(
            "MIOS_TEST_TARGET_DIR", os.path.join(tempfile.gettempdir(), "mios-1964-target")))
        env.setdefault("CARGO_BUILD_JOBS", "4")
        argv = [cargo, "test", "-p", "mios-unit-gen", "--lib", "units_schema"]
        r = subprocess.run(argv[:4] + ["--offline"] + argv[4:],
                           cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)
        if r.returncode and "failed to select a version" in r.stderr:
            # Offline resolution fails when the lockfile pins a yanked crate; retry online.
            r = subprocess.run(argv, cwd=ROOT / "tools/native", env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout[-2000:] + r.stderr[-2000:])
        self.assertRegex(r.stdout, r"test result: ok\. [1-9]\d* passed")


if __name__ == "__main__":
    unittest.main()
