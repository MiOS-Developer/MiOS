#!/usr/bin/env python3
# AI-hint: Task 2049 gate: mios-ssot-walk exposes walk/process_val/alias_lookup and the alias table parity holds.
"""Run as `python3 tests/test-task-2049-grow-mios-ssot-walk.py`."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LIB = (ROOT / "tools/native/mios-ssot-walk/src/lib.rs").read_text(encoding="utf-8")
TSV = ROOT / "usr/share/mios/reference/alias-derivation.tsv"
NAMES = (ROOT / "usr/share/mios/names.generated.txt").read_text(encoding="utf-8")


def rows(text):
    out = []
    for line in text.splitlines():
        cols = line.split("\t")
        if not line.startswith("#") and len(cols) >= 2:
            out.append((cols[0], cols[1]))
    return out


class SsotWalkLib(unittest.TestCase):
    def test_public_api(self):
        for sig in (r"pub fn walk\(", r"pub fn process_val\(", r"pub fn alias_lookup\(",
                    r"pub fn parse_alias_table\("):
            self.assertRegex(LIB, sig)

    def test_walk_skips_routing_domains(self):
        self.assertRegex(LIB, r'WALK_SKIP_PATH: &str = "routing\.domains"')

    def test_process_val_keeps_dns_and_stack_id_unshifted(self):
        self.assertIn('"ports.stack_id"', LIB)
        self.assertRegex(LIB, r"n != 53")

    def test_alias_table_is_compiled_in_and_tested(self):
        self.assertIn("alias-derivation.tsv", LIB)
        self.assertIn("fn alias_lookup_reproduces_the_tsv", LIB)

    def test_crate_is_workspace_member(self):
        ws = (ROOT / "tools/native/Cargo.toml").read_text(encoding="utf-8")
        self.assertIn('"mios-ssot-walk"', ws)

    def test_alias_rows_match_names_registry(self):
        table = rows(TSV.read_text(encoding="utf-8"))
        self.assertGreaterEqual(len(table), 10)
        for key, stem in table:
            line = next((l for l in NAMES.splitlines() if re.match(rf"ports\.{key}\s", l)), None)
            self.assertIsNotNone(line, key)
            self.assertIn(f"MIOS_PORT_{stem}", line)

    # negative cases
    def test_negative_comment_and_short_rows_skipped(self):
        self.assertEqual(rows("# c\nonly\nk\tS\n"), [("k", "S")])

    def test_negative_unknown_key_absent(self):
        self.assertNotIn("no_such_port", dict(rows(TSV.read_text(encoding="utf-8"))))


if __name__ == "__main__":
    unittest.main()
