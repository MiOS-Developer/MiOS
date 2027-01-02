#!/usr/bin/env python3
# AI-hint: Tests of the rules inside drift-checks.py: blocking calls in async code, temporary files left behind, alias tables and silent failures.
# AI-related: tools/drift-checks.py, src/mios-rs/mios-tests/src/repo_checks/check_tools.rs
import ast
import importlib.util
import subprocess
import sys
import types
import unittest
from pathlib import Path

TOOL = Path(__file__).with_name("drift-checks.py")
SPEC = importlib.util.spec_from_file_location("drift_checks", TOOL)
checks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(checks)


class DriftChecks(unittest.TestCase):
    def test_blocking_calls_count_only_in_async_code(self):
        found = lambda text: len(checks.nb_offences(ast.parse(text), "f.py"))
        self.assertEqual(found("async def a():\n    time.sleep(1)\n"), 1)
        self.assertEqual(found("def a():\n    time.sleep(1)\n"), 0)
        self.assertEqual(found("async def a():\n    def b():\n        time.sleep(1)\n"), 0)

    def test_a_temporary_directory_needs_its_removal(self):
        made = "import tempfile, shutil\ndef t():\n    d = tempfile.mkdtemp()\n"
        self.assertTrue(checks.tfc_uncleaned(made))
        self.assertFalse(checks.tfc_uncleaned(made + "    shutil.rmtree(d)\n"))
        self.assertTrue(checks.tfc_uncleaned(made + "    shutil.rmtree(d)\n", failsafe=True))

    def test_an_alias_rule_that_can_never_match_is_named(self):
        table = lambda *rules: types.SimpleNamespace(COMPAT_ALIAS=rules, COMPAT_ALIAS_EXACT={})
        rule = {"prefix": ("a.",), "default": ("MIOS_A_{key}",)}
        errors = lambda *rules: checks.ca_table_errors(table(*rules))
        self.assertIn("unreachable", " ".join(errors(rule, dict(rule, prefix=("a.b.",)))))
        self.assertIn("unknown field", " ".join(errors(dict(rule, typo=1))))

    def test_exports_differ_by_value_and_not_by_absence(self):
        diff = checks.rt_diff_exports({"A": "1", "B": "", "C": "x"}, {"A": "2", "C": "y"}, {"C"}, "t")
        self.assertEqual(len(diff), 1)
        self.assertIn("Var A", diff[0])

    def test_an_unknown_check_is_refused(self):
        done = subprocess.run([sys.executable, str(TOOL), "no-such"], capture_output=True, text=True)
        self.assertEqual(done.returncode, 2)
        self.assertIn("usage:", done.stderr)


if __name__ == "__main__":
    unittest.main()
