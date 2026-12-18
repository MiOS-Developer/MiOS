#!/usr/bin/env python3
"""task_1633: phase failures are miette diagnostics naming phase, exit code and step log."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RS = ROOT / "src/mios-rs"


def read(rel):
    p = ROOT / rel
    return p.read_text() if p.is_file() else ""


class PhaseDiagnostic(unittest.TestCase):
    def test_module_is_miette_and_thiserror(self):
        s = read("src/mios-rs/mios-build/src/diagnostic.rs")
        self.assertIn("derive(Debug, Error, Diagnostic)", s)
        self.assertRegex(s, r"enum DiagnosticError")
        self.assertIn("#[help]", s)
        self.assertIn("exit_code", s)

    def test_module_registered_and_deps_declared(self):
        self.assertRegex(read("src/mios-rs/mios-build/src/lib.rs"), r"(?m)^pub mod diagnostic;")
        toml = read("src/mios-rs/mios-build/Cargo.toml")
        self.assertRegex(toml, r"(?m)^miette\.workspace = true")
        self.assertRegex(toml, r"(?m)^thiserror\.workspace = true")

    def test_cli_carries_log_and_exit_code_and_prints_diagnostic(self):
        m = read("src/mios-rs/miosd/src/main.rs")
        self.assertIn("exit_code: i32", m)
        self.assertIn("mios_build::diagnostic::PhaseFailure::new", m)

    def test_build_sh_passes_step_log_on_fail(self):
        b = read("automation/build.sh")
        self.assertRegex(b, r'--log "\$step_log" --exit-code "\$rc"')
        self.assertRegex(b, r"\[\[ \"\$status\" == fail \]\] && _diag=")

    def test_negative_controls_present(self):
        s = read("src/mios-rs/mios-build/src/diagnostic.rs")
        self.assertIn("BadPhase", s)
        self.assertIn("BadLogPath", s)
        # a passing phase must not request a diagnostic
        self.assertNotRegex(read("automation/build.sh"), r"status\" == pass \]\] && _diag")


if __name__ == "__main__":
    unittest.main()
