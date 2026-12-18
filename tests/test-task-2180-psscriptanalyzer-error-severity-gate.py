#!/usr/bin/env python3
"""Task 2180: the drift gate runs the PSScriptAnalyzer Error-severity check.

Run as `python3 tests/test-task-2180-psscriptanalyzer-error-severity-gate.py`.
"""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def parse_function():
    text = (ROOT / "automation/98-drift-checks.sh").read_text()
    m = re.search(r"^check_powershell_parse\(\) \{\n(.*?)^\}\n", text, re.S | re.M)
    return m.group(1) if m else ""


class AnalyzerGate(unittest.TestCase):
    def test_drift_gate_runs_analyzer_adapter(self):
        body = parse_function()
        self.assertIn("lint-ps-analyzer.sh", body)
        self.assertIn("_violation", body.split("lint-ps-analyzer.sh", 1)[1])

    def test_gate_has_off_switch_defaulting_to_enforce(self):
        self.assertRegex(parse_function(), r"MIOS_DRIFT_LINT_POWERSHELL_ANALYZER:-enforce")

    def test_ssot_knob(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertEqual(t["drift"]["lint"]["powershell_analyzer"], "enforce")

    def test_settings_floor_is_error(self):
        s = (ROOT / "automation/PSScriptAnalyzerSettings.psd1").read_text()
        self.assertRegex(s, r"Severity\s*=\s*@\('Error'\)")

    def test_negative_adapter_exists_and_wired_to_native_gate(self):
        a = (ROOT / "automation/lint-ps-analyzer.sh").read_text()
        self.assertIn("powershell-analyze", a)
        self.assertNotIn("powershell-analyze", parse_function())  # adapter, not inline


if __name__ == "__main__":
    unittest.main()
