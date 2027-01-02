#!/usr/bin/env python3
# AI-hint: Tests that an empty MIOS_* variable counts as unset, and which tools a worker and its child get.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
import asyncio
import os
import sys
import unittest
from unittest import mock

BASE_DIR = os.path.abspath(os.path.dirname(__file__))
for path in (os.path.abspath(os.path.join(BASE_DIR, "..")), BASE_DIR):
    if path not in sys.path:
        sys.path.insert(0, path)

from mios_env import strip_empty_mios_env
from mios_pipe.routing.toolsurface import (
    _select_child_tools,
    _worker_tools_surface,
    configure as configure_toolsurface,
)


class TestMiosEnvContract(unittest.TestCase):
    def setUp(self):
        saved = mock.patch.dict(os.environ)
        saved.start()
        self.addCleanup(saved.stop)

    def test_strip_empty_mios_env(self):
        test_env = {
            "MIOS_FIXTURE_FOO": "",
            "MIOS_FIXTURE_BAR": "123",
            "OTHER_VAR": "",
        }
        stripped = strip_empty_mios_env(test_env)
        self.assertNotIn("MIOS_FIXTURE_FOO", stripped)
        self.assertIn("MIOS_FIXTURE_BAR", stripped)
        self.assertIn("OTHER_VAR", stripped)

    def test_import_agent_pipe_with_empty_env(self):
        sample_keys = [
            "MIOS_FIXTURE_PORT_AGENT_PIPE",
            "MIOS_FIXTURE_PORT_HTTP",
            "MIOS_FIXTURE_TIMEOUT",
            "MIOS_FIXTURE_MAX_WORKERS",
            "MIOS_FIXTURE_ENABLE_FEATURE",
        ]
        for k in sample_keys:
            os.environ[k] = ""

        import mios_pipe
        strip_empty_mios_env(os.environ)
        import mios_pipe.kernel.config

        for k in sample_keys:
            self.assertNotIn(k, os.environ)


def mock_verb_to_openai_tool(name, cfg):
    return {
        "type": "function",
        "function": {
            "name": name,
            "description": cfg.get("description", ""),
            "parameters": {"type": "object", "properties": {}},
        },
    }

class TestToolSurface(unittest.TestCase):

    def setUp(self):
        self.stub_catalog = {
            "read_file": {"permission": "read", "description": "Read file contents"},
            "run_cmd": {"permission": "exec", "description": "Run terminal command"},
        }
        configure_toolsurface(
            worker_tools_scope="all",
            child_tool_select=True,
            stable_prefix=False,
            child_tool_floor=1,
            verb_catalog=self.stub_catalog,
            verb_to_openai_tool=mock_verb_to_openai_tool,
        )

    def test_worker_tools_surface_shape(self):
        surface = _worker_tools_surface()
        self.assertEqual(len(surface), 2)
        names = [t["function"]["name"] for t in surface]
        self.assertIn("read_file", names)
        self.assertIn("run_cmd", names)

    def test_select_child_tools_capping(self):
        surface = _worker_tools_surface()
        res = asyncio.run(_select_child_tools(surface, "read a file", cap=1))
        self.assertEqual(len(res), 1)


if __name__ == "__main__":
    unittest.main()
