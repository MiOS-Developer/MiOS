#!/usr/bin/env python3
# AI-hint: Task 3161: the unused GBNF compiler is retired and the decision recorded.
"""Task 3161: the unused GBNF compiler is retired and the decision recorded."""
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
AP = ROOT / "usr/lib/mios/agent-pipe"
TOML = ROOT / "usr/share/mios/mios.toml"
NAMES = ("mios_grammar", "JsonGrammarCompiler", "test-json-grammar-compiler")


def live_references(root):
    """Python/TOML files under root (not docs or generated metadata) naming the compiler."""
    hits = []
    for p in list(root.rglob("*.py")) + [root / "usr/share/mios/mios.toml"]:
        if p.is_file() and any(n in p.read_text(errors="ignore") for n in NAMES):
            hits.append(p)
    return hits


class Retired(unittest.TestCase):
    def test_module_and_tests_gone(self):
        for rel in ("usr/lib/mios/agent-pipe/mios_grammar.py",
                    "usr/lib/mios/agent-pipe/test_mios_grammar.py",
                    "tests/test-json-grammar-compiler.py"):
            self.assertFalse((ROOT / rel).exists(), rel)

    def test_no_live_reference(self):
        hits = [h for h in live_references(ROOT)
                if h.name not in (pathlib.Path(__file__).name,
                                  "test-task-928-put-gbnf-compiler-dispatch.py")
                and h != TOML]
        self.assertEqual(hits, [])
        self.assertNotIn("test-json-grammar-compiler", TOML.read_text())

    def test_decision_recorded_next_to_lane_tool_cap(self):
        t = TOML.read_text()
        i = t.index('lane_tool_cap        = "')
        self.assertIn("task 3161", t[i - 400:i])
        self.assertIn("retired", t[i - 400:i])

    def test_negative_scanner_detects_reference(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            r = pathlib.Path(d)
            (r / "usr/share/mios").mkdir(parents=True)
            (r / "usr/share/mios/mios.toml").write_text("")
            (r / "x.py").write_text("import mios_grammar\n")
            self.assertEqual(len(live_references(r)), 1)
            (r / "x.py").write_text("import json\n")
            self.assertEqual(live_references(r), [])


if __name__ == "__main__":
    unittest.main()
