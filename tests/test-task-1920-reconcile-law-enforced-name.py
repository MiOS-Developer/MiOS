#!/usr/bin/env python3
"""task 1920: Law 16 enforced_by names both template gates, and every named
gate is a real check wired into the run with a registered negative test."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
DRIFT = ROOT / "automation/98-drift-checks.sh"
NEG = ROOT / "tests/drift-gate-negatives.sh"
BOTH = ("check_template_conformance", "check_templates_compilation")


def law_gates(laws, lid=16):
    row = next(r for r in laws if r["id"] == lid)
    return set(row["enforced_by"].split(":", 1)[1].split(","))


class Law16(unittest.TestCase):
    def setUp(self):
        with TOML.open("rb") as fh:
            data = tomllib.load(fh)
        self.laws = data["laws"]["table"] if "table" in data.get("laws", {}) else None
        if self.laws is None:
            self.laws = self._find_laws(data)
        self.exempt = set(data["testing"]["negative_coverage_exempt"]["exempt"])

    @staticmethod
    def _find_laws(node):
        if isinstance(node, list) and node and isinstance(node[0], dict) and "enforced_by" in node[0]:
            return node
        if isinstance(node, dict):
            for v in node.values():
                r = Law16._find_laws(v)
                if r:
                    return r
        return None

    def test_enforced_by_names_both_gates(self):
        self.assertTrue(set(BOTH) <= law_gates(self.laws))

    def test_named_gates_are_wired_into_the_run(self):
        src = DRIFT.read_text()
        for g in BOTH:
            self.assertRegex(src, rf"(?m)^\s+{g}\s*$")

    def test_compile_gate_has_registered_negative_not_exempt(self):
        neg = NEG.read_text()
        self.assertIn("_run_test test_templates_compilation", neg)
        self.assertRegex(neg, r"(?s)test_templates_compilation\(\).*?INVALID_SYNTAX_BOGUS")
        self.assertNotIn("check_templates_compilation", self.exempt)

    def test_negative_cases(self):
        self.assertFalse(set(BOTH) <= law_gates([{"id": 16, "enforced_by": "98-drift-checks.sh:check_template_conformance"}]))
        self.assertFalse(set(BOTH) <= law_gates([{"id": 16, "enforced_by": "98-drift-checks.sh:check_templates_compilation"}]))


if __name__ == "__main__":
    unittest.main()
