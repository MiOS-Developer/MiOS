#!/usr/bin/env python3
"""Task 2168: trycmd fixtures lock the miosd drift-check PASS/FAIL contract."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
M = ROOT / "src/mios-rs/miosd"
CMD = M / "tests/cmd"
SCHEMA = "usr/share/mios/postgres/schema-init.sql"
BACKFILL = "usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py"


def emb_tables(sql):
    return set(re.findall(r"CREATE TABLE IF NOT EXISTS (\w+)\s*\((?:(?!\);).)*?emb vector", sql, re.S))


def mapped(py):
    m = re.search(r"PK_MAP = \{(.*?)\}", py, re.S)
    return set(re.findall(r'"(\w+)"\s*:', m.group(1))) if m else set()


class TrycmdFixtures(unittest.TestCase):
    def read(self, p):
        self.assertTrue(p.is_file(), f"missing {p}")
        return p.read_text()

    def test_harness_registered(self):
        self.assertIn("trycmd", self.read(M / "Cargo.toml"))
        src = self.read(M / "tests/cli.rs")
        self.assertIn("tests/cmd/*.trycmd", src)

    def test_pass_case(self):
        t = self.read(CMD / "drift-backfill-pass.trycmd")
        self.assertIn("drift-check --root . --only check_backfill_coverage", t)
        self.assertIn("PASS +[..]s] check_backfill_coverage", t)
        self.assertNotIn("? 1", t)
        d = CMD / "drift-backfill-pass.in"
        tabs = emb_tables(self.read(d / SCHEMA))
        self.assertTrue(tabs)
        self.assertEqual(tabs - mapped(self.read(d / BACKFILL)), set())

    def test_fail_case(self):
        t = self.read(CMD / "drift-backfill-fail.trycmd")
        self.assertIn("? 1", t)
        self.assertIn("FAIL 1", t)
        d = CMD / "drift-backfill-fail.in"
        missing = emb_tables(self.read(d / SCHEMA)) - mapped(self.read(d / BACKFILL))
        self.assertEqual(missing, {"agent_notes"})

    def test_negative_detector(self):
        # the helper itself must flag an uncovered table
        sql = "CREATE TABLE IF NOT EXISTS a (\n id int,\n emb vector(3)\n);"
        self.assertEqual(emb_tables(sql) - mapped('PK_MAP = {\n}'), {"a"})


if __name__ == "__main__":
    unittest.main()
