#!/usr/bin/env python3
# AI-hint: Task 1741 -- drift-gate security/law checks must go RED (not WARNING-pass) when python3 is absent under CI/strict mode.
# AI-related: automation/98-drift-checks.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Run the real python-gated check functions of 98-drift-checks.sh with no python3 on PATH."""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCRIPT = os.path.join(ROOT, "automation", "98-drift-checks.sh")
FUNCS = ["_violation", "_need_python", "_require_python3", "_template_conformance_is_strict",
         "check_unit_security", "check_preset_roster_complete", "check_unit_dependency_closure"]
CHECKS = FUNCS[4:]


def _extract(name: str) -> str:
    with open(SCRIPT, encoding="utf-8") as fh:
        text = fh.read()
    m = re.search(r"^%s\(\) \{\n.*?^\}\n" % re.escape(name), text, re.S | re.M)
    assert m, "function %s not found" % name
    return m.group(0)


def _run(check: str, env_extra: dict, with_python: bool = False):
    empty = tempfile.mkdtemp(prefix="t1741-")
    try:
        if with_python:
            os.symlink(shutil.which("python3") or "/usr/bin/python3", os.path.join(empty, "python3"))
        body = "VIOLATIONS=0\nROOT=%s\n%s\n%s\nrc=0\n%s || rc=$?\necho \"VIOL=$VIOLATIONS RC=$rc\"\n" % (
            ROOT, "\n".join(_extract(f) for f in FUNCS), "", check)
        env = {"PATH": empty}
        env.update(env_extra)
        p = subprocess.run(["/bin/bash", "-c", body], env=env, capture_output=True, text=True, timeout=60)
        return p.stdout + p.stderr
    finally:
        shutil.rmtree(empty, ignore_errors=True)


class DriftGateDegrade(unittest.TestCase):
    def test_checks_red_when_python_missing_under_ci(self):
        for env in ({"MIOS_DRIFT_REQUIRE_TOOLS": "1"}, {"CI": "true"}):
            for c in CHECKS:
                out = _run(c, env)
                self.assertIn("VIOLATION", out, (c, env, out))
                self.assertRegex(out, r"VIOL=[1-9]", (c, env, out))

    def test_require_python3_red_under_ci_env(self):
        out = _run("_require_python3", {"CI": "true"})
        self.assertRegex(out, r"VIOL=[1-9]", out)

    def test_interactive_run_still_degrades_open(self):
        for c in CHECKS + ["_require_python3"]:
            out = _run(c, {})
            self.assertIn("VIOL=0", out, (c, out))
            self.assertNotIn("VIOLATION", out, (c, out))

    def test_present_python_is_not_a_violation_of_the_gate(self):
        out = _run("_need_python", {"CI": "true"}, with_python=True)
        self.assertIn("VIOL=0 RC=0", out, out)


if __name__ == "__main__":
    unittest.main()
