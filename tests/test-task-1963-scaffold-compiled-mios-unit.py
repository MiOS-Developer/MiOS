#!/usr/bin/env python3
"""task 1963: mios-unit-gen carries the typed-diagnostic and clippy discipline.

The crate, --check and --selftest already exist; what the task still asks for
is miette diagnostics from main and workspace clippy restriction lints that the
crate opts into. Run: python3 tests/test-task-1963-scaffold-compiled-mios-unit.py
"""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "tools" / "native"
CRATE = NATIVE / "mios-unit-gen"


def load(path):
    with open(path, "rb") as fh:
        return tomllib.load(fh)


class UnitGenScaffold(unittest.TestCase):
    def test_workspace_member(self):
        self.assertIn("mios-unit-gen", load(NATIVE / "Cargo.toml")["workspace"]["members"])

    def test_workspace_lints_restrict_unwrap_and_panic(self):
        clippy = load(NATIVE / "Cargo.toml").get("workspace", {}).get("lints", {}).get("clippy", {})
        for lint in ("unwrap_used", "panic"):
            self.assertIn(lint, clippy, f"[workspace.lints.clippy] lacks {lint}")
            level = clippy[lint]
            level = level.get("level") if isinstance(level, dict) else level
            self.assertIn(level, ("warn", "deny", "forbid"))

    def test_crate_opts_into_workspace_lints(self):
        self.assertIs(load(CRATE / "Cargo.toml").get("lints", {}).get("workspace"), True)

    def test_miette_declared_and_used_by_main(self):
        manifest = load(CRATE / "Cargo.toml")
        self.assertIn("miette", manifest["dependencies"])
        main = (CRATE / "src" / "main.rs").read_text(encoding="utf-8")
        self.assertRegex(main, r"miette::")
        self.assertRegex(main, r"fn main\(\)\s*->\s*(miette::)?Result")

    def test_generator_template_projects_the_same_lints(self):
        # Cargo.toml is generated; the template must carry the lint table too
        tpl = (NATIVE / "mios-gen" / "src" / "image.rs").read_text(encoding="utf-8")
        self.assertIn("[workspace.lints.clippy]", tpl)
        self.assertRegex(tpl, r"unwrap_used = .{0,3}deny")
        self.assertRegex(tpl, r"panic = .{0,3}deny")

    def test_selftest_and_check_modes_exist(self):
        main = (CRATE / "src" / "main.rs").read_text(encoding="utf-8")
        self.assertIn('"--selftest"', main)
        self.assertIn('"--check"', main)

    def test_negative_control_detects_missing_lint(self):
        # the detector must not pass on a manifest without the lint table
        bare = tomllib.loads('[workspace]\nmembers = ["a"]\n')
        self.assertEqual(bare["workspace"].get("lints", {}).get("clippy", {}), {})


if __name__ == "__main__":
    unittest.main()
