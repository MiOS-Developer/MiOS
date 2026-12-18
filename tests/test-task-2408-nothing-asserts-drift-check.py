#!/usr/bin/env python3
# AI-hint: Task 2408 test: a drift-check subcommand named only in a gate comment must not count as invoked.
# AI-related: tools/test_drift-checks.py, tools/drift-checks.py, automation/98-drift-checks.sh
import importlib.util
import os
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_spec = importlib.util.spec_from_file_location(
    "t_drift", os.path.join(_ROOT, "tools", "test_drift-checks.py"))
T = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(T)

REAL = 'MIOS_DRIFT_ROOT="$ROOT" python3 tools/drift-checks.py drift-projection'


class TestGateInvocationForm(unittest.TestCase):
    def test_real_invocation_counts(self):
        self.assertTrue(T.gate_invokes("if " + REAL + "; then\n", "drift-projection"))
        self.assertTrue(T.gate_invokes('x "tools/drift-checks.py drift-projection"\n', "drift-projection"))

    def test_full_line_comment_does_not_count(self):
        self.assertFalse(T.gate_invokes("# " + REAL + "\n", "drift-projection"))

    def test_trailing_comment_does_not_count(self):
        self.assertFalse(T.gate_invokes("true  # " + REAL + "\n", "drift-projection"))

    def test_bare_name_does_not_count(self):
        self.assertFalse(T.gate_invokes("# drift-projection is checked elsewhere\n", "drift-projection"))

    def test_hash_inside_quotes_is_kept(self):
        self.assertTrue(T.gate_invokes('echo "#"; ' + REAL + "\n", "drift-projection"))

    def test_prefix_name_does_not_match(self):
        self.assertFalse(T.gate_invokes(REAL + "-extra\n", "drift-projection"))

    def test_comment_is_stripped_and_code_kept(self):
        self.assertEqual("a \nb", T.strip_shell_comments("a # x\nb"))


if __name__ == "__main__":
    unittest.main()
