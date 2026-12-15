#!/usr/bin/env python3
"""Unit tests for tools/render-myos-workspace-agent.py."""
import importlib.util
import pathlib
import unittest

_MOD_PATH = pathlib.Path(__file__).resolve().parent / "render-myos-workspace-agent.py"
_SPEC = importlib.util.spec_from_file_location("render_myos_workspace_agent", _MOD_PATH)
_MOD = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_MOD)


class TestRenderMyosWorkspaceAgent(unittest.TestCase):
    def test_render_outputs_expected_targets(self):
        out = _MOD.render("Body text.\n")
        self.assertIsInstance(out, dict)
        self.assertGreater(len(out), 0)
        for content in out.values():
            self.assertIn(_MOD.MARK, content)
        self.assertTrue(any("Body text." in c for c in out.values()))


if __name__ == "__main__":
    unittest.main()
