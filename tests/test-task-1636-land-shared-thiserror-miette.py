#!/usr/bin/env python3
# AI-hint: task 1636 gate: thiserror/miette error model, span diagnostics, miette::Result main.
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RS = ROOT / "src" / "mios-rs"


def read(rel):
    return (RS / rel).read_text(encoding="utf-8")


class ErrorModel(unittest.TestCase):
    def test_config_diagnostics_module(self):
        s = read("mios-config/src/diagnostics.rs")
        self.assertIn("derive(Debug, Error, Diagnostic)", s)
        for needle in ("#[source_code]", "#[label(", "help(", "SourceSpan", "code(mios::ssot::port_range)"):
            self.assertIn(needle, s)
        self.assertIn("pub mod diagnostics;", read("mios-config/src/lib.rs"))

    def test_spans_use_byte_offsets(self):
        s = read("mios-config/src/diagnostics.rs")
        self.assertNotIn(".chars()", s.split("#[cfg(test)]")[0])
        self.assertIn("café", s)  # UTF-8 fixture in the unit tests

    def test_build_registry_error_is_thiserror(self):
        s = read("mios-build/src/lib.rs")
        m = re.search(r"#\[derive\([^)]*\)\]\s*pub enum RegistryError", s)
        self.assertIsNotNone(m)
        self.assertIn("thiserror::Error", m.group(0))
        self.assertIn("miette::Diagnostic", m.group(0))
        self.assertNotIn("impl fmt::Display for RegistryError", s)
        self.assertIn("thiserror", read("mios-build/Cargo.toml"))
        self.assertIn("miette", read("mios-build/Cargo.toml"))

    def test_miosd_main_returns_miette_result(self):
        self.assertRegex(read("miosd/src/main.rs"), r"async fn main\(\) -> miette::Result<\(\)>")
        self.assertIn("miette", read("miosd/Cargo.toml"))

    def test_negative_controls(self):
        # the checks above must not be satisfiable by an unrelated file
        self.assertIsNone(re.search(r"async fn main\(\) \{", read("miosd/src/main.rs")))


if __name__ == "__main__":
    unittest.main()
