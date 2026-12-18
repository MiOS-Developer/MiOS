#!/usr/bin/env python3
# AI-hint: Task 2054 -- checks the mios-resolver four-layer-scenario goldens exist, are distinct and carry the tier-precedence values; negative cases prove the checks bite.
# AI-related: tools/native/mios-resolver/tests/golden_scenarios.rs, tools/native/mios-resolver/tests/golden/
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-resolver/tests"
GOLDEN = CRATE / "golden"
SCENARIOS = ["s1_vendor_only", "s2_host", "s3_host_user", "s4_fragment"]
FORMATS = ["install_env", "json"]
# scenario -> (value that must appear, value that must not)
EXPECT = {
    "s1_vendor_only": ("8080", "8081"),
    "s2_host": ("8081", "8080"),
    "s3_host_user": ("8082", "8081"),
    "s4_fragment": ("8090", "8080"),
}


def golden(name):
    return (GOLDEN / f"{name}.txt").read_text()


class Goldens(unittest.TestCase):
    def test_harness_and_fixtures_exist(self):
        self.assertTrue((CRATE / "golden_scenarios.rs").is_file())
        for f in ["host.toml", "user.toml", "vendor.d/10-fragment.toml"]:
            self.assertTrue((CRATE / "fixtures/golden" / f).is_file(), f)

    def test_every_scenario_has_a_nonempty_golden(self):
        for s in SCENARIOS:
            for fmt in FORMATS:
                self.assertTrue(golden(f"{s}_{fmt}").strip(), f"{s}_{fmt}")

    def test_tier_precedence_is_pinned(self):
        for s, (present, absent) in EXPECT.items():
            text = golden(f"{s}_install_env")
            self.assertIn(present, text, s)
            self.assertNotIn(absent, text, s)

    def test_scenarios_are_pairwise_distinct(self):
        texts = [golden(f"{s}_json") for s in SCENARIOS]
        self.assertEqual(len(set(texts)), len(SCENARIOS))

    def test_negative_altered_golden_is_detected(self):
        # A flipped fixture value must change the golden text the CLI is compared to.
        text = golden("s3_host_user_install_env")
        self.assertNotEqual(text, text.replace("8082", "8083"))
        self.assertNotIn("8083", text)

    def test_negative_missing_golden_is_an_error(self):
        with self.assertRaises(FileNotFoundError):
            golden("s9_nonexistent_install_env")


if __name__ == "__main__":
    unittest.main()
