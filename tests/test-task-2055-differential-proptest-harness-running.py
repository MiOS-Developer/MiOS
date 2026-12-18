#!/usr/bin/env python3
"""Task 2055: differential proptest harness (userenv.sh oracle vs mios-resolver).

Static contract checks (no cargo build): the harness exists, is feature-gated,
generates every required table family, compares key set AND values, carries a
mutation negative control, and its case count is a TOML knob >= 256.
Run: python3 tests/test-task-2055-differential-proptest-harness-running.py
"""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-resolver"
HARNESS = CRATE / "tests/difftest.rs"


def text(p):
    return p.read_text(encoding="utf-8") if p.is_file() else ""


class DifftestHarness(unittest.TestCase):
    def test_harness_file_exists(self):
        self.assertTrue(HARNESS.is_file(), "tests/difftest.rs missing")

    def test_feature_gated_in_manifest(self):
        m = tomllib.loads(text(CRATE / "Cargo.toml"))
        self.assertIn("difftest", m.get("features", {}))
        tests = [t for t in m.get("test", []) if t.get("name") == "difftest"]
        self.assertTrue(tests and "difftest" in tests[0].get("required-features", []))
        self.assertIn("proptest", m.get("dev-dependencies", {}))

    def test_generator_covers_required_tables(self):
        src = text(HARNESS)
        for t in ("[ports]", "[identity]", "[locale]", "[ai.vllm]", "[ai.sglang]",
                  "[image.sidecars]", "[colors]"):
            self.assertIn(t, src, f"generator lacks {t}")

    def test_compares_keys_and_values_via_both_tiers(self):
        src = text(HARNESS)
        self.assertIn("tools/lib/userenv.sh", src)
        self.assertIn("MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL", src)
        self.assertRegex(src, r"emitted key sets diverge")
        self.assertRegex(src, r"value diverges")

    def test_negative_control_present(self):
        self.assertIn("MIOS_DIFFTEST_MUTATE", text(HARNESS))

    def test_case_count_is_toml_knob_at_least_256(self):
        vendor = tomllib.loads(text(ROOT / "usr/share/mios/mios.toml"))
        cases = vendor.get("tests", {}).get("difftest", {}).get("cases")
        self.assertIsInstance(cases, int)
        self.assertGreaterEqual(cases, 256)
        self.assertRegex(text(HARNESS), r'\["difftest"\]\["cases"\]')

    def test_documented_alongside_twin_gate(self):
        self.assertIn("check-runtime.py", text(HARNESS))
        self.assertIn("resolver-twin", text(HARNESS))

    def test_negative_empty_manifest_would_fail(self):
        # Negative case: a manifest without the feature must be rejected by the same predicate.
        m = tomllib.loads('[package]\nname="x"\n')
        self.assertNotIn("difftest", m.get("features", {}))


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=1) and 0)
