#!/usr/bin/env python3
# AI-hint: task_1774: typed MCP tool manifest at the boundary; http_caps off the ceiling list.
"""task_1774: typed MCP tool manifest at the boundary; http_caps off the ceiling list."""
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
sys.path.insert(0, str(PIPE))


class ManifestTypes(unittest.TestCase):
    def setUp(self):
        from mios_pipe.transport import mcp_manifest as m
        self.m = m

    def test_valid_tool_kept_with_extras(self):
        t = self.m.validate_tool_manifest(
            {"name": "x", "inputSchema": {}, "outputSchema": {}, "annotations": {"a": 1}})
        self.assertEqual(t.name, "x")

    def test_malformed_rejected_not_raised(self):
        bad = [None, [], "x", {"inputSchema": {}}, {"name": "", "inputSchema": {}},
               {"name": " x", "inputSchema": {}}, {"name": 5, "inputSchema": {}},
               {"name": "x"}, {"name": "x", "inputSchema": []},
               {"name": "x", "inputSchema": {}, "outputSchema": "s"},
               {"name": "x", "inputSchema": {}, "description": 7}]
        for raw in bad:
            self.assertIsNone(self.m.validate_tool_manifest(raw), raw)


class Wiring(unittest.TestCase):
    def test_inventory_uses_typed_validator(self):
        src = (PIPE / "mios_pipe/transport/mcp_gateway.py").read_text()
        self.assertIn("validate_tool_manifest(tool)", src)

    def test_http_caps_not_on_ceiling_allowlist(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        paths = [r["path"] for r in cfg["refactor"]["oversize"]]
        self.assertNotIn("mios_pipe/federation/http_caps.py", paths)
        lines = len((PIPE / "mios_pipe/federation/http_caps.py").read_text().splitlines())
        self.assertLess(lines, cfg["refactor"]["max_lines"])


if __name__ == "__main__":
    unittest.main()
