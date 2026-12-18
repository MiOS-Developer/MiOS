#!/usr/bin/env python3
"""task 1772: code_mode is sandbox-only, degrade-closed, and never eval/execs model output."""
import asyncio
import json
import os
import sys
import unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
AP = os.path.join(ROOT, "usr/lib/mios/agent-pipe")
sys.path[:0] = [AP, os.path.join(ROOT, "usr/lib/mios")]
import mios_codemode as cm  # noqa: E402

TOOLEXEC = os.path.join(AP, "mios_pipe/routing/toolexec.py")


class Gate(unittest.TestCase):
    def test_closed_without_podman(self):
        ok, why = cm.sandbox_gate({}, which=lambda _: None)
        self.assertFalse(ok)
        self.assertIn("refusing", why)

    def test_open_with_podman(self):
        self.assertEqual(cm.sandbox_gate({}, which=lambda _: "/usr/bin/podman"), (True, ""))

    def test_default_and_junk_stay_required(self):
        self.assertTrue(cm.sandbox_required(None))
        self.assertTrue(cm.sandbox_required({}))
        self.assertTrue(cm.sandbox_required({"codemode_require_sandbox": "maybe"}))
        self.assertTrue(cm.sandbox_required({"codemode_require_sandbox": True}))

    def test_toggle_off_only_when_explicit(self):
        mig = {"codemode_require_sandbox": False}
        self.assertFalse(cm.sandbox_required(mig))
        self.assertTrue(cm.sandbox_gate(mig, which=lambda _: None)[0])

    def test_toml_declares_toggle_true(self):
        txt = open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read()
        self.assertRegex(txt, r"(?m)^codemode_require_sandbox\s*=\s*true")


class ExecPath(unittest.TestCase):
    def test_only_sandbox_containers(self):
        argv = cm.sandbox_exec_argv("mios-coderun-sandbox-cm-abc", "python", "/work/s.py")
        self.assertEqual(argv[:3], ["podman", "exec", "-i"])
        for bad in ("", "host", "mios-coderun-sandbox-", "other-mios-coderun-sandbox-x", None):
            with self.assertRaises(ValueError):
                cm.sandbox_exec_argv(bad, "python", "/work/s.py")

    def test_profile_selection(self):
        self.assertEqual(cm.sandbox_exec_argv("mios-coderun-sandbox-a", "bash", "/w")[-2:], ["bash", "/w"])
        self.assertEqual(cm.sandbox_exec_argv("mios-coderun-sandbox-a", "ruby", "/w")[-2:], ["python3", "/w"])
        self.assertFalse(cm.net_allowed({"allow_net": False}, True))
        self.assertTrue(cm.net_allowed({"allow_net": True}, True))


class NoDynamicExec(unittest.TestCase):
    def test_clean_modules(self):
        for p in (os.path.join(AP, "mios_codemode.py"),
                  os.path.join(ROOT, "usr/libexec/mios/mios-coderun-codemode")):
            self.assertEqual(cm.find_dynamic_exec(open(p).read()), [], p)

    def test_planted_violation_detected(self):
        self.assertEqual(cm.find_dynamic_exec("x = eval(code)\n"), [(1, "eval")])
        self.assertEqual(cm.find_dynamic_exec("import builtins\nbuiltins.exec(s)")[0][1], "exec")
        self.assertTrue(cm.find_dynamic_exec("compile(s,'f','exec')"))
        self.assertEqual(cm.find_dynamic_exec("print('eval(x)')"), [])


class ToolexecDegradesClosed(unittest.TestCase):
    def _helper(self):
        # toolexec needs the full server deps (fastapi...); load just the gate helper.
        import ast
        src = open(TOOLEXEC).read()
        fn = next(n for n in ast.parse(src).body
                  if isinstance(n, ast.FunctionDef) and n.name == "_codemode_sandbox_gate")
        ns: dict = {}
        exec(compile(ast.Module([fn], []), TOOLEXEC, "exec"), ns)  # test-only: our own source
        return ns["_codemode_sandbox_gate"]

    def test_wired_before_dispatch(self):
        src = open(TOOLEXEC).read()
        self.assertLess(src.index("_codemode_sandbox_gate()"), src.index('dispatch_mios_verb(vname, args),\n                        timeout=READ_TOOL_ENRICH_TIMEOUT * 4'))

    def test_refuses(self):
        gate = self._helper()
        with mock.patch("mios_pipe.routing.codemode.sandbox_gate", return_value=(False, "no podman")):
            self.assertEqual(gate(), (False, "no podman"))
        with mock.patch("mios_pipe.routing.codemode.sandbox_gate", side_effect=RuntimeError("x")):
            ok, why = gate()
        self.assertFalse(ok)
        self.assertIn("refusing", why)


class Migration(unittest.TestCase):
    RUNNER = os.path.join(ROOT, "usr/libexec/mios/mios-coderun-codemode")
    NEW = os.path.join(AP, "mios_pipe/routing/codemode.py")

    def test_logic_lives_in_mios_pipe_and_shim_reexports(self):
        from mios_pipe.routing import codemode as new
        self.assertTrue(os.path.isfile(self.NEW))
        self.assertIs(cm.sandbox_gate, new.sandbox_gate)
        self.assertNotIn("def sandbox_gate", open(os.path.join(AP, "mios_codemode.py")).read())

    def test_runner_has_no_unwrapped_exec_path(self):
        src = open(self.RUNNER).read()
        self.assertIn("cm.sandbox_exec_argv(", src)
        self.assertIn("cm.sandbox_gate(", src)
        self.assertNotIn("cm.podman_exec_argv(", src)

    def test_runner_and_module_lint_clean_planted_flagged(self):
        for f in (self.NEW, self.RUNNER):
            self.assertEqual(cm.find_dynamic_exec(open(f).read()), [], f)
        self.assertEqual(cm.find_dynamic_exec("x = eval(code)\n")[0][1], "eval")

    def test_drift_check_registered_and_runs_lint(self):
        sh = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertEqual(sh.count("check_codemode_no_dynamic_exec"), 3)  # call, def, violation prefix
        self.assertIn("find_dynamic_exec", sh)


if __name__ == "__main__":
    unittest.main()
