#!/usr/bin/env python3
# AI-hint: Task 1784: server.py wires mios_chat / mios_clusterhealth by explicit mios_pipe imports, never by __import__("mios_...") strings.
"""Task 1784: server.py wires mios_chat / mios_clusterhealth by explicit
mios_pipe imports, never by __import__("mios_...") strings."""
import ast
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SERVER = ROOT / "usr/lib/mios/agent-pipe/server.py"


def dynamic_mios_imports(src):
    bad = []
    for n in ast.walk(ast.parse(src)):
        if (isinstance(n, ast.Call) and isinstance(n.func, ast.Name)
                and n.func.id == "__import__" and n.args
                and isinstance(n.args[0], ast.Constant)
                and str(n.args[0].value).startswith("mios_")):
            bad.append(n.args[0].value)
    return bad


class T(unittest.TestCase):
    def test_no_dynamic_import(self):
        self.assertEqual(dynamic_mios_imports(SERVER.read_text()), [])

    def test_explicit_imports_present(self):
        s = SERVER.read_text()
        self.assertRegex(s, r"from mios_pipe\.routing import chat\b")
        self.assertRegex(s, r"from mios_pipe\.kernel import clusterhealth\b")

    def test_target_modules_exist(self):
        base = ROOT / "usr/lib/mios/agent-pipe/mios_pipe"
        self.assertTrue((base / "routing/chat.py").is_file())
        self.assertTrue((base / "kernel/clusterhealth.py").is_file())

    def test_detector_negative(self):
        self.assertEqual(dynamic_mios_imports('__import__("mios_x")'), ["mios_x"])
        self.assertEqual(dynamic_mios_imports('__import__("os")'), [])
        self.assertEqual(dynamic_mios_imports('import mios_pipe'), [])


if __name__ == "__main__":
    unittest.main()
