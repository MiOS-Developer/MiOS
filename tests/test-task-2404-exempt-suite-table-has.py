#!/usr/bin/env python3
"""Task 2404: every [ci.exempt] entry needs a reason and an owning task id."""
import copy
import importlib.util
import io
import contextlib
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("ci_suites", ROOT / "tools" / "ci-suites.py")
MOD = importlib.util.module_from_spec(spec)
spec.loader.exec_module(MOD)


def violations(ci):
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()), \
            tempfile.TemporaryDirectory() as d:
        MOD.cmd_check(d, ci)
    return [l for l in out.getvalue().splitlines() if "[ci.exempt]" in l]


class ExemptExpiry(unittest.TestCase):
    def setUp(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            self.ci = tomllib.load(fh)["ci"]

    def test_real_table_names_a_task_per_entry(self):
        self.assertEqual([], violations(self.ci))

    def test_missing_task_id_fails(self):
        ci = copy.deepcopy(self.ci)
        ci["exempt"]["tests/bake-smoke.sh"] = "needs an image reference"
        v = violations(ci)
        self.assertTrue(any("bake-smoke" in l and "task_" in l for l in v), v)

    def test_missing_reason_fails(self):
        ci = copy.deepcopy(self.ci)
        ci["exempt"]["tests/bake-smoke.sh"] = ""
        self.assertTrue(any("no reason" in l for l in violations(ci)))

    def test_task_id_alone_is_not_a_word_match(self):
        ci = copy.deepcopy(self.ci)
        ci["exempt"]["tests/bake-smoke.sh"] = "see subtask_12x for why"
        self.assertTrue(violations(ci))


if __name__ == "__main__":
    unittest.main()
