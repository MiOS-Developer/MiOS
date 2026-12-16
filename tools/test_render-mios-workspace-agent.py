#!/usr/bin/env python3
"""Unit tests for tools/render-mios-workspace-agent.py."""
import importlib.util
import pathlib
import unittest

_MOD_PATH = pathlib.Path(__file__).resolve().parent / "render-mios-workspace-agent.py"
_SPEC = importlib.util.spec_from_file_location("render_mios_workspace_agent", _MOD_PATH)
_MOD = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_MOD)


class TestRenderMiosWorkspaceAgent(unittest.TestCase):
    def test_render_outputs_expected_targets(self):
        out = _MOD.render("Body text.\n")
        self.assertIsInstance(out, dict)
        self.assertGreater(len(out), 0)
        for content in out.values():
            self.assertIn(_MOD.MARK, content)
        self.assertTrue(any("Body text." in c for c in out.values()))

    def test_opencode_workspace_dispatch_stays_in_current_visible_session(self):
        outputs = _MOD.render("Canonical workspace role.\n")
        agent = outputs[".opencode/agents/mios-workspace.md"].split("---")[1]
        command = outputs[".opencode/commands/agent.md"].split("---")[1]
        self.assertIn('mode: "primary"', agent)
        self.assertNotIn('mode: "subagent"', agent)
        self.assertIn('agent: "mios-workspace"', command)
        self.assertIn("subagent: false", command)
        self.assertIn("subtask: false", command)
        self.assertIn("$ARGUMENTS", outputs[".opencode/commands/agent.md"])

    def test_opencode_status_stays_in_current_session_and_is_read_only(self):
        command = _MOD.render("Canonical role.\n")[".opencode/commands/agents.md"]
        self.assertIn("subagent: false", command)
        self.assertIn("subtask: false", command)
        self.assertIn("mios_agent_observe", command)
        self.assertIn("Do not start, stop, or refill", command)
        self.assertNotIn("restore", command)


if __name__ == "__main__":
    unittest.main()
