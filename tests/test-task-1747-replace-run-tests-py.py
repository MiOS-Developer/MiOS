#!/usr/bin/env python3
# AI-hint: task_1747 - run_tests.py is a pytest shim with coverage XML, coverage floor and a drift-gate check.
"""Verify the pytest-backed run_tests.py shim and check_agentpipe_coverage."""
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
RUNNER = ROOT / "usr/lib/mios/agent-pipe/run_tests.py"
DRIFT = ROOT / "automation/98-drift-checks.sh"


def load():
    spec = importlib.util.spec_from_file_location("rt1747", RUNNER)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class RunnerTests(unittest.TestCase):
    def test_command_uses_pytest_and_coverage(self):
        rt = load()
        with mock.patch.object(rt, "has_module", return_value=True):
            cmd = rt.build_pytest_command([], floor=40)
        self.assertEqual(cmd[1:4], ["-m", "pytest", "-q"])
        self.assertIn("--cov=mios_pipe", cmd)
        self.assertTrue(any(c.startswith("--cov-report=xml") for c in cmd))
        self.assertIn("--cov-fail-under=40", cmd)
        self.assertEqual(cmd[cmd.index("-n") + 1], "auto")

    def test_command_degrades_without_plugins(self):
        rt = load()
        with mock.patch.object(rt, "has_module", return_value=False):
            cmd = rt.build_pytest_command([], floor=40)
        for bad in ("-n", "--cov=mios_pipe", "--cov-fail-under=40"):
            self.assertNotIn(bad, cmd)

    def test_env_scrub(self):
        rt = load()
        out = rt.scrubbed_env({"MIOS_X": "1", "PATH": "/bin"})
        self.assertEqual(out, {"PATH": "/bin"})

    def test_floor_degrades_open_without_cov(self):
        rt = load()
        with mock.patch.object(rt, "has_module", return_value=False):
            self.assertEqual(rt.main(["--cov-fail-under", "99"]), 0)

    def test_rejects_foreign_test_file(self):
        rt = load()
        with self.assertRaises(SystemExit):
            rt.main(["../../../../etc/passwd"])


class GateTests(unittest.TestCase):
    def _run_gate(self, py_exit, require=False, probe_exit=0):
        src = DRIFT.read_text()
        m = re.search(r"^check_agentpipe_coverage\(\) \{.*?^\}\n", src, re.S | re.M)
        self.assertIsNotNone(m, "check_agentpipe_coverage missing")
        with tempfile.TemporaryDirectory() as d:
            # bash function stub (no exec of a freshly written file: avoids ETXTBSY under load)
            script = (f'ROOT="{ROOT}"\n_violation(){{ echo "VIOLATION $*"; }}\n'
                      '_violations_from(){ echo "VIOLATION $*"; }\n'
                      f'python3(){{ if [ "$1" = -c ]; then return {probe_exit}; fi; echo "$@" >> {d}/calls; return {py_exit}; }}\n'
                      + m.group(0) + "check_agentpipe_coverage\n")
            env = {"PATH": f"{d}:/usr/bin:/bin"}
            if require:
                env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
            res = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
            calls = Path(d, "calls").read_text() if Path(d, "calls").exists() else ""
        return res.stdout + res.stderr, calls

    def test_gate_passes(self):
        out, calls = self._run_gate(0)
        self.assertNotIn("VIOLATION", out)
        self.assertIn("--cov-fail-under", calls)

    def test_gate_fails_below_floor(self):
        out, _ = self._run_gate(1)
        self.assertIn("VIOLATION", out)

    def test_gate_degrades_open_when_pytest_absent(self):
        out, calls = self._run_gate(1, probe_exit=1)
        self.assertNotIn("VIOLATION", out)
        self.assertIn("skipping coverage gate", out)
        self.assertEqual(calls, "")

    def test_gate_required_tools_violation(self):
        out, _ = self._run_gate(0, require=True, probe_exit=1)
        self.assertIn("VIOLATION", out)

    def test_gate_is_wired_into_run_list(self):
        self.assertRegex(DRIFT.read_text(), r"(?m)^    check_agentpipe_coverage$")


if __name__ == "__main__":
    unittest.main()
