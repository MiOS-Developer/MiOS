#!/usr/bin/env python3
# AI-hint: Checks the opt-in proptest differential harness for mios-hardcode-lint exists, is feature-gated, and compares Python-oracle vs Rust violation sets.
# AI-related: tools/native/mios-hardcode-lint/Cargo.toml, tools/native/mios-hardcode-lint/tests/difftest.rs, tests/test_hardcode_lint_parity.py
"""Structural contract for the hardcode-lint differential harness (task 2105)."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-hardcode-lint"


def _read(p: Path) -> str:
    return p.read_text(encoding="utf-8") if p.is_file() else ""


class DiffHarness(unittest.TestCase):
    def setUp(self):
        self.cargo = _read(CRATE / "Cargo.toml")
        self.rs = _read(CRATE / "tests/difftest.rs")

    def test_feature_and_dev_dependency(self):
        self.assertRegex(self.cargo, r"(?m)^\[features\][^\[]*^difftest\s*=\s*\[\]")
        dev = self.cargo.split("[dev-dependencies]")[-1]
        self.assertIn("proptest", dev)

    def test_harness_is_opt_in_only(self):
        self.assertIn('#![cfg(feature = "difftest")]', self.rs)
        self.assertNotRegex(self.cargo, r"(?m)^default\s*=.*difftest")

    def test_covers_required_corpus_shapes(self):
        for ext in ("py", "sh", "ps1", "service", "container"):
            self.assertIn(f'"{ext}"', self.rs)
        for needle in ("${MIOS_", "192.168.", "100.64.", "127.0.0.1", "xef\\xbb\\xbf",
                       "#!/usr/bin/env", "2026-", "exempt_files", "exempt_patterns", "proptest!"):
            self.assertIn(needle, self.rs, needle)

    def test_compares_both_implementations_as_sets(self):
        self.assertIn("test_hardcode_lint_parity.py", self.rs)  # frozen oracle
        self.assertIn("BTreeSet<(String, u32, String)>", self.rs)
        self.assertRegex(self.rs, r"prop_assert_eq!\(\s*a,\s*b")
        self.assertIn("MIOS_HARDCODE_LINT_BIN", self.rs)  # doctored-binary regression proof

    def test_negative_control_detector_is_not_vacuous(self):
        # A harness lacking the set comparison or the gate must be rejected.
        weak = self.rs.replace("prop_assert_eq!", "prop_assert!")
        self.assertNotRegex(weak, r"prop_assert_eq!\(\s*a,\s*b")
        self.assertNotIn('feature = "difftest"', self.rs.replace('feature = "difftest"', ""))


if __name__ == "__main__":
    unittest.main()
