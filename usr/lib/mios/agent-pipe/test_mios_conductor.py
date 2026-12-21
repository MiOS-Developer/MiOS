# AI-hint: Offline checks for typed, shell-free conductor steps.
# AI-related: usr/lib/mios/agent-pipe/, usr/share/mios/mios.toml
"""Focused offline checks for typed, shell-free conductor steps."""

import asyncio
import unittest
from unittest.mock import AsyncMock, MagicMock, patch

from mios_pipe.routing.conductor import StepSpec, _run_exec
from pydantic import ValidationError


class TestConductorStepSpec(unittest.TestCase):
    def test_rejects_legacy_free_form_command(self):
        with self.assertRaises(ValidationError):
            StepSpec.model_validate({
                "name": "legacy",
                "action": "exec",
                "cmd": "printf ok",
            })

    def test_rejects_nul_in_argv(self):
        with self.assertRaises(ValidationError):
            StepSpec.model_validate({
                "name": "invalid",
                "action": "exec",
                "argv": ["/usr/bin/printf", "bad\x00arg"],
            })

    def test_accepts_literal_shell_metacharacters_as_argv_data(self):
        literal = "left;right"
        spec = StepSpec.model_validate({
            "name": "literal",
            "action": "exec",
            "argv": ["/usr/bin/printf", "%s", literal],
        })
        self.assertEqual(spec.argv[-1], literal)


class TestConductorExec(unittest.IsolatedAsyncioTestCase):
    async def test_exec_receives_argv_without_shell(self):
        literal = "left;right"
        proc = MagicMock(returncode=0)
        proc.communicate = AsyncMock(return_value=(literal.encode(), b""))
        with patch("mios_pipe.routing.conductor._allowed_exec_commands", return_value=frozenset({"/usr/bin/printf"})), \
             patch("mios_pipe.routing.conductor.asyncio.create_subprocess_exec", new=AsyncMock(return_value=proc)) as spawn, \
             patch("mios_pipe.routing.conductor.asyncio.create_subprocess_shell") as shell, \
             patch.dict("os.environ", {"GH_TOKEN": "conductor-secret-proof"}, clear=False):
            result = await _run_exec(["/usr/bin/printf", "%s", literal], 2)

        spawn.assert_awaited_once()
        self.assertEqual(spawn.await_args.args, ("/usr/bin/printf", "%s", literal))
        kwargs = spawn.await_args.kwargs
        self.assertEqual(kwargs["stdout"], asyncio.subprocess.PIPE)
        self.assertEqual(kwargs["stderr"], asyncio.subprocess.PIPE)
        self.assertIs(kwargs["close_fds"], True)
        self.assertIsInstance(kwargs["env"], dict)
        self.assertNotIn("GH_TOKEN", kwargs["env"])
        shell.assert_not_called()
        self.assertTrue(result["success"])
        self.assertEqual(result["output"], literal)


if __name__ == "__main__":
    unittest.main()
