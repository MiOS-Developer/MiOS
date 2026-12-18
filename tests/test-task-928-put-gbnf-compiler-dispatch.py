#!/usr/bin/env python3
# AI-hint: task_928 -- the unused GBNF compiler is retired; no dispatch code may reference it, and the decision is recorded in mios.toml.
"""Guards the task_928 retirement decision: mios_grammar is gone and nothing imports it."""
import glob
import os
import re
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PIPE = os.path.join(ROOT, "usr", "lib", "mios", "agent-pipe")


def _read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


class RetiredGbnfCompiler(unittest.TestCase):
    def test_module_and_tests_removed(self):
        for rel in ("usr/lib/mios/agent-pipe/mios_grammar.py",
                    "usr/lib/mios/agent-pipe/test_mios_grammar.py",
                    "tests/test-json-grammar-compiler.py"):
            self.assertFalse(os.path.exists(os.path.join(ROOT, rel)), rel)

    def test_no_dispatch_code_references_it(self):
        hits = [p for p in glob.glob(os.path.join(PIPE, "**", "*.py"), recursive=True)
                if re.search(r"mios_grammar|JsonGrammarCompiler", _read(p))]
        self.assertEqual(hits, [])

    def test_toml_parses_lists_no_dead_test_and_records_decision(self):
        text = _read(os.path.join(ROOT, "usr/share/mios/mios.toml"))
        tomllib.loads(text)
        self.assertNotIn("test-json-grammar-compiler", text)
        self.assertRegex(text, r"task_928.*no MiOS-side GBNF compiler")
        self.assertIn("lane_tool_cap", text)

    def test_negative_control_detects_reference(self):
        self.assertTrue(re.search(r"mios_grammar|JsonGrammarCompiler", "from mios_grammar import X"))


if __name__ == "__main__":
    unittest.main()
