# AI-hint: Unit tests for the real mios_pipe.transport.mcp_gateway.mcp_dispatch_logic seam (task_1165).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py
"""Tests binding directly to mios_pipe.transport.mcp_gateway.mcp_dispatch_logic."""
from __future__ import annotations

import asyncio
import json
import os
import sys
import unittest
from unittest.mock import patch

_PIPE_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
if _PIPE_DIR not in sys.path:
    sys.path.insert(0, _PIPE_DIR)

from mios_pipe.transport import mcp_gateway as mg  # noqa: E402


class _FakeRequest:
    def __init__(self, payload=None, *, raw_error: Exception | None = None):
        self._payload = payload
        self._raw_error = raw_error

    async def json(self):
        if self._raw_error is not None:
            raise self._raw_error
        return self._payload


def _decode(resp) -> dict:
    return json.loads(resp.body.decode("utf-8"))


class TestMcpDispatchLogic(unittest.TestCase):
    def test_invalid_json_non_object_and_missing_tool_return_400_without_dispatch(self):
        called = []

        async def _spy(tool, args):
            called.append((tool, args))
            return {"ok": True}

        with patch.object(mg, "_mcp_call_tool", _spy):
            r_bad_json = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest(raw_error=ValueError("bad json"))))
            r_list = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest(["not", "an", "object"])))
            r_missing = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest({"args": {"x": 1}})))
            r_blank = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest({"tool": "   "})))

        self.assertEqual(r_bad_json.status_code, 400)
        self.assertEqual(_decode(r_bad_json), {"error": "invalid json"})
        self.assertEqual(r_list.status_code, 400)
        self.assertEqual(_decode(r_list), {"error": "request must be an object"})
        self.assertEqual(r_missing.status_code, 400)
        self.assertEqual(_decode(r_missing), {"error": "missing 'tool'"})
        self.assertEqual(r_blank.status_code, 400)
        self.assertEqual(_decode(r_blank), {"error": "missing 'tool'"})
        self.assertEqual(called, [])

    def test_forwards_tool_args_and_name_arguments_aliases_to_mcp_call_tool(self):
        seen = []

        async def _fake_call(tool, args):
            seen.append((tool, args))
            return {"result": {"echo": tool, "args": args}}

        with patch.object(mg, "_mcp_call_tool", _fake_call):
            r1 = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest({"tool": " mcp.s1.ping ", "args": {"n": 1}})))
            r2 = asyncio.run(mg.mcp_dispatch_logic(_FakeRequest({"name": "mcp.s2.echo", "arguments": {"q": "hi"}})))

        self.assertEqual(r1.status_code, 200)
        self.assertEqual(_decode(r1), {"result": {"echo": "mcp.s1.ping", "args": {"n": 1}}})
        self.assertEqual(r2.status_code, 200)
        self.assertEqual(_decode(r2), {"result": {"echo": "mcp.s2.echo", "args": {"q": "hi"}}})
        self.assertEqual(seen, [("mcp.s1.ping", {"n": 1}), ("mcp.s2.echo", {"q": "hi"})])


if __name__ == "__main__":
    unittest.main()
