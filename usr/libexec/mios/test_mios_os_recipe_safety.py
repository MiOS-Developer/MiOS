#!/usr/bin/env python3
# AI-hint: Safety tests for mios-os-recipe: a recipe parameter reaches the command as an argument and never as shell text.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_os_recipe.rs, tools/lib/miosd.sh, automation/98-drift-checks.sh
# AI-functions: run_recipe, test_build_argv_metacharacters_inert, test_execution_no_command_injection, main

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest

_ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
_MIOSD_SH = os.path.join(_ROOT, "tools", "lib", "miosd.sh")


class TestRecipeSafety(unittest.TestCase):
    def run_recipe(self, template: str, key: str, value: str) -> tuple[list[str], dict]:
        """The argv and the JSON report of a recipe whose one parameter is `key`."""
        with tempfile.TemporaryDirectory() as tmpdir:
            layer = os.path.join(tmpdir, "mios.toml")
            with open(layer, "w", encoding="utf-8") as f:
                f.write(f"[recipes.safety-probe]\nargs = [{json.dumps(key)}]\nlinux = {json.dumps(template)}\n")
            r = subprocess.run(
                ["bash", _MIOSD_SH, "mios-os-recipe", "--json", "safety-probe", f"{key}={value}"],
                env={**os.environ, "MIOS_TOML": layer}, capture_output=True, text=True, timeout=60,
            )
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        self.assertEqual(r.returncode, 0, r.stderr)
        report = json.loads(r.stdout)
        return shlex.split(report["template"]), report

    def test_build_argv_metacharacters_inert(self):
        malicious_input = "; rm -rf /tmp/fake_target; echo pwned"

        # 1. Non-pipeline template
        argv, report = self.run_recipe("echo -n {msg}", "msg", malicious_input)
        self.assertEqual(argv, ["echo", "-n", malicious_input])
        self.assertEqual(report["stdout"], malicious_input)

        # 2. Pipeline template
        argv_pipe, report = self.run_recipe(
            "echo {msg} | tr 'a-z' 'A-Z'", "msg", malicious_input
        )
        self.assertEqual(argv_pipe[0], "/bin/bash")
        self.assertEqual(argv_pipe[1], "-c")
        self.assertIn('"$1"', argv_pipe[2])
        self.assertEqual(argv_pipe[3], "mios-os-recipe")
        self.assertEqual(argv_pipe[4], malicious_input)
        self.assertEqual(report["stdout"], malicious_input.upper() + "\n")

    def test_execution_no_command_injection(self):
        for template in ("echo -n {data}", "echo -n {data} | cat"):
            with self.subTest(template=template), tempfile.TemporaryDirectory() as tmpdir:
                marker_file = os.path.join(tmpdir, "injected.txt")
                payload = f"safe_text; touch {marker_file}"
                _, report = self.run_recipe(template, "data", payload)
                self.assertEqual(report["exit_code"], 0)
                self.assertEqual(report["stdout"], payload)
                self.assertFalse(
                    os.path.exists(marker_file), "Command injection succeeded!"
                )


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestRecipeSafety)
    runner = unittest.TextTestRunner(verbosity=2)
    res = runner.run(suite)
    return 0 if res.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
