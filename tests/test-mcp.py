#!/usr/bin/env python3
# AI-hint: Consolidated unit test suite for MiOS Model Context Protocol (MCP) domain (task_3353 / GATECAT-01).
# AI-related: usr/lib/mios/agent-pipe/mios_mcp.py, usr/libexec/mios/mcp/sandbox.py, usr/lib/mios/agent-pipe/server.py
"""Automated unit test suite for MiOS MCP Domain.

Consolidates:
- Declarative MCP Server Lifecycle, JSON-RPC Handshakes, OpenAI Schemas & Tool Dispatch (test-mcp-gateway-handshake.py)
- Bubblewrap Namespace, Filesystem Mount Sandboxing & Capability Dropping (test-mcp-sandbox.py)
"""

from __future__ import annotations

import asyncio
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Dict, List
from unittest import mock
from unittest.mock import MagicMock, patch

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
os.environ.setdefault("MIOS_TOML_ROOT", _ROOT)

# Resolve mios library and agent-pipe paths
_LIB_MIOS = os.path.join(_ROOT, "usr", "lib", "mios")
if _LIB_MIOS not in sys.path:
    sys.path.insert(0, _LIB_MIOS)
import mios_toml

_AGENT_PIPE = os.path.join(_LIB_MIOS, "agent-pipe")
if _AGENT_PIPE not in sys.path:
    sys.path.insert(0, _AGENT_PIPE)

import mios_mcp
import mios_mcp_transport
import httpx2

# Resolve sandbox path
_LIBEXEC_MCP = os.path.join(_ROOT, "usr", "libexec", "mios", "mcp")
if _LIBEXEC_MCP not in sys.path:
    sys.path.insert(0, _LIBEXEC_MCP)

try:
    import sandbox
except ImportError:
    import importlib.util
    _spec = importlib.util.spec_from_file_location("sandbox", os.path.join(_LIBEXEC_MCP, "sandbox.py"))
    if _spec and _spec.loader:
        sandbox = importlib.util.module_from_spec(_spec)
        _spec.loader.exec_module(sandbox)
    else:
        raise ImportError(f"Could not load sandbox module from {_LIBEXEC_MCP}")


def _run_async(coro):
    return asyncio.run(coro)


# ============================================================================
# Domain 3.1: MCP Gateway Lifecycle & Tool Dispatch
# (Migrated from tests/test-mcp-gateway-handshake.py)
# ============================================================================

class TestMcpGatewayHandshake(unittest.TestCase):
    """Validates Declarative MCP server discovery, stdio/SSE protocol handshakes,
    OpenAI function schema conversion, and dynamic tool call dispatch."""

    def setUp(self):
        """Reset internal registries for test isolation."""
        mios_mcp._MCP_CLIENT_SERVERS.clear()
        mios_mcp._MCP_STDIO_CLIENTS.clear()
        mios_mcp._MCP_HTTP_CLIENTS.clear()
        mios_mcp.configure(
            mcp_client_tools={},
            mcp_client_lock=asyncio.Lock(),
            mcp_embed_new_tools=None,
            invalidate_worker_cache=lambda: None,
        )

    # -----------------------------------------------------------------------
    # 1. Declarative TOML Server Discovery
    # -----------------------------------------------------------------------

    def test_load_servers_from_toml_dict(self):
        """Verify parsing [mcp.servers] from a dictionary source."""
        toml_dict = {
            "mcp": {
                "protocol_version": "2025-11-25",
                "servers": {
                    "playwright": {
                        "enabled": True,
                        "transport": "stdio",
                        "command": "npx",
                        "args": ["-y", "@playwright/mcp@0.0.76", "--headless"],
                        "cwd": "/var/lib/mios/ai",
                        "env": {"HOME": "/var/lib/mios/ai"},
                        "tier": "rare",
                        "namespace": "browser_",
                        "taint": "untrusted_web",
                        "allowed_tools": ["navigate", "click", "snapshot"],
                    },
                    "weather_api": {
                        "enabled": True,
                        "transport": "sse",
                        "url": "http://127.0.0.1:8000/sse",
                        "headers": {"Authorization": "Bearer ${WEATHER_API_KEY}"},
                        "tier": "common",
                    },
                    "disabled_svc": {
                        "enabled": False,
                        "transport": "stdio",
                        "command": "legacy_bin",
                    },
                }
            }
        }

        specs = mios_mcp.load_servers_from_toml(toml_dict)
        self.assertEqual(len(specs), 3)

        spec_map = {s.id: s for s in specs}
        self.assertIn("playwright", spec_map)
        self.assertIn("weather_api", spec_map)
        self.assertIn("disabled_svc", spec_map)

        pw = spec_map["playwright"]
        self.assertEqual(pw.transport, "stdio")
        self.assertEqual(pw.command, "npx")
        self.assertEqual(pw.args, ["-y", "@playwright/mcp@0.0.76", "--headless"])
        self.assertEqual(pw.cwd, "/var/lib/mios/ai")
        self.assertEqual(pw.env, {"HOME": "/var/lib/mios/ai"})
        self.assertEqual(pw.namespace, "browser_")
        self.assertEqual(pw.taint, "untrusted_web")
        self.assertEqual(pw.allowed_tools, ["navigate", "click", "snapshot"])
        self.assertTrue(pw.enabled)

        w = spec_map["weather_api"]
        self.assertEqual(w.transport, "sse")
        self.assertEqual(w.url, "http://127.0.0.1:8000/sse")
        self.assertEqual(w.headers, {"Authorization": "Bearer ${WEATHER_API_KEY}"})

        d = spec_map["disabled_svc"]
        self.assertFalse(d.enabled)

    def test_load_servers_from_toml_string(self):
        """Verify parsing raw TOML string syntax into McpServerSpec instances."""
        toml_text = """
[mcp]
protocol_version = "2025-11-25"

[mcp.servers.duckdb]
enabled = true
transport = "stdio"
command = "uvx"
args = ["mcp-server-motherduck", "--db-path", ":memory:"]
tier = "rare"
namespace = "duckdb_"

[mcp.servers.remote_hub]
enabled = true
transport = "http"
url = "http://localhost:9090/mcp"
"""
        specs = mios_mcp.load_servers_from_toml(toml_text)
        self.assertEqual(len(specs), 2)
        spec_map = {s.id: s for s in specs}

        self.assertIn("duckdb", spec_map)
        self.assertIn("remote_hub", spec_map)
        self.assertEqual(spec_map["duckdb"].command, "uvx")
        self.assertEqual(spec_map["remote_hub"].transport, "http")

    def test_load_servers_from_toml_file(self):
        """Verify loading MCP server definitions from a temporary TOML file on disk."""
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False, encoding="utf-8") as f:
            f.write("""
[mcp.servers.disk_server]
enabled = true
transport = "stdio"
command = "python"
args = ["-m", "disk_mcp"]
""")
            temp_path = f.name

        try:
            specs = mios_mcp.load_servers_from_toml(temp_path)
            self.assertEqual(len(specs), 1)
            self.assertEqual(specs[0].id, "disk_server")
            self.assertEqual(specs[0].command, "python")
        finally:
            if os.path.exists(temp_path):
                os.remove(temp_path)

    def test_spec_serialization_roundtrip(self):
        """Verify McpServerSpec to_dict() and from_dict() fidelity."""
        original = mios_mcp.McpServerSpec(
            id="test_spec",
            transport="stdio",
            command="custom_bin",
            args=["--flag", "val"],
            env={"KEY": "VAL"},
            cwd="/tmp",
            enabled=True,
            tier="core",
            namespace="custom_",
            taint="safe",
            allowed_tools=["tool_a", "tool_b"],
            label="Custom Test Spec",
            examples=["run tool_a"],
            note="unit test spec",
        )

        d = original.to_dict()
        reconstructed = mios_mcp.McpServerSpec.from_dict(d)

        self.assertEqual(reconstructed.id, original.id)
        self.assertEqual(reconstructed.transport, original.transport)
        self.assertEqual(reconstructed.command, original.command)
        self.assertEqual(reconstructed.args, original.args)
        self.assertEqual(reconstructed.env, original.env)
        self.assertEqual(reconstructed.cwd, original.cwd)
        self.assertEqual(reconstructed.tier, original.tier)
        self.assertEqual(reconstructed.namespace, original.namespace)
        self.assertEqual(reconstructed.taint, original.taint)
        self.assertEqual(reconstructed.allowed_tools, original.allowed_tools)
        self.assertEqual(reconstructed.label, original.label)
        self.assertEqual(reconstructed.examples, original.examples)
        self.assertEqual(reconstructed.note, original.note)

    # -----------------------------------------------------------------------
    # 2. Strict OpenAI Function Schema Conversion
    # -----------------------------------------------------------------------

    def test_convert_mcp_to_openai_schema_basic(self):
        """Verify standard MCP inputSchema conversion to strict OpenAI tools definition."""
        mcp_tool = {
            "name": "calculate",
            "description": "Perform math calculation",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expression": {
                        "type": "string",
                        "description": "Math expression to evaluate",
                    },
                    "precision": {
                        "type": "integer",
                        "description": "Decimal precision",
                    },
                },
                "required": ["expression"],
            },
        }

        openai_tool = mios_mcp.convert_mcp_to_openai_schema(mcp_tool, server_id="math_srv")

        self.assertEqual(openai_tool["type"], "function")
        self.assertEqual(openai_tool["x-mios-mcp-server"], "math_srv")

        fn = openai_tool["function"]
        self.assertEqual(fn["name"], "mcp.math_srv.calculate")
        self.assertEqual(fn["description"], "Perform math calculation")
        self.assertTrue(fn["strict"])

        params = fn["parameters"]
        self.assertEqual(params["type"], "object")
        self.assertFalse(params["additionalProperties"])
        self.assertEqual(set(params["required"]), {"expression", "precision"})

        # Required property retains clean type
        self.assertEqual(params["properties"]["expression"]["type"], "string")
        # Optional property widened to nullable
        self.assertIn("null", params["properties"]["precision"]["type"])

    def test_convert_mcp_to_openai_schema_nested_objects(self):
        """Verify strict schema transformation handles nested objects and arrays."""
        mcp_tool = {
            "name": "create_user",
            "description": "Create a user account",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "user": {
                        "type": "object",
                        "properties": {
                            "username": {"type": "string"},
                            "profile": {
                                "type": "object",
                                "properties": {
                                    "bio": {"type": "string"},
                                    "age": {"type": "integer"},
                                },
                                "required": ["bio"],
                            },
                        },
                        "required": ["username"],
                    },
                    "tags": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                            },
                            "required": ["name"],
                        },
                    },
                },
                "required": ["user"],
            },
        }

        openai_tool = mios_mcp.convert_mcp_to_openai_schema(mcp_tool, server_id="users")
        params = openai_tool["function"]["parameters"]

        # Check top-level strictness
        self.assertFalse(params["additionalProperties"])
        self.assertIn("tags", params["required"])

        # Check nested user object
        user_prop = params["properties"]["user"]
        self.assertFalse(user_prop["additionalProperties"])
        self.assertIn("profile", user_prop["required"])

        # Check deeply nested profile object
        profile_prop = user_prop["properties"]["profile"]
        self.assertFalse(profile_prop["additionalProperties"])
        self.assertEqual(set(profile_prop["required"]), {"bio", "age"})

        # Check array item strictness
        tag_items = params["properties"]["tags"]["items"]
        self.assertFalse(tag_items["additionalProperties"])
        self.assertEqual(tag_items["required"], ["name"])

    def test_convert_mcp_to_openai_schema_fallback_cases(self):
        """Verify graceful fallback on empty, missing, or malformed schema fields."""
        tool_empty = {"name": "ping"}
        out = mios_mcp.convert_mcp_to_openai_schema(tool_empty)
        self.assertEqual(out["function"]["name"], "ping")
        self.assertEqual(out["function"]["description"], "MCP tool ping")
        self.assertEqual(out["function"]["parameters"]["type"], "object")
        self.assertEqual(out["function"]["parameters"]["properties"], {})
        self.assertEqual(out["function"]["parameters"]["required"], [])
        self.assertFalse(out["function"]["parameters"]["additionalProperties"])

    # -----------------------------------------------------------------------
    # 3. Real Subprocess Stdio MCP Server Handshake & Execution
    # -----------------------------------------------------------------------

    def test_stdio_handshake_discovery_and_execution(self):
        """Spawn a genuine Python MCP server subprocess over stdio, verify JSON-RPC 2.0
        initialize handshake, notifications/initialized, tools/list discovery, and
        dynamic tool call execution dispatch."""

        # Self-contained mock stdio MCP server script
        mock_server_code = """import sys, json

for line in sys.stdin:
    if not line.strip():
        continue
    try:
        req = json.loads(line)
    except Exception:
        continue
    rid = req.get("id")
    method = req.get("method")
    params = req.get("params") or {}

    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-calc-server", "version": "1.0.0"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "tools": [
                    {
                        "name": "add_numbers",
                        "description": "Add two numbers together",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "a": {"type": "number"},
                                "b": {"type": "number"}
                            },
                            "required": ["a", "b"]
                        }
                    },
                    {
                        "name": "format_greeting",
                        "description": "Format greeting string",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "shout": {"type": "boolean"}
                            },
                            "required": ["name"]
                        }
                    }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\\n")
        sys.stdout.flush()
    elif method == "tools/call":
        tname = params.get("name")
        args = params.get("arguments") or {}
        if tname == "add_numbers":
            a = float(args.get("a", 0))
            b = float(args.get("b", 0))
            resp = {
                "jsonrpc": "2.0",
                "id": rid,
                "result": {"content": [{"type": "text", "text": str(a + b)}], "isError": False}
            }
        elif tname == "format_greeting":
            name = str(args.get("name", "world"))
            msg = f"HELLO {name.upper()}!" if args.get("shout") else f"Hello {name}!"
            resp = {
                "jsonrpc": "2.0",
                "id": rid,
                "result": {"content": [{"type": "text", "text": msg}], "isError": False}
            }
        else:
            resp = {
                "jsonrpc": "2.0",
                "id": rid,
                "error": {"code": -32601, "message": f"Tool '{tname}' not found"}
            }
        sys.stdout.write(json.dumps(resp) + "\\n")
        sys.stdout.flush()
"""

        with tempfile.NamedTemporaryFile("w", suffix=".py", delete=False, encoding="utf-8") as f:
            f.write(mock_server_code)
            mock_script_path = f.name

        try:
            async def _run_test():
                # 1. Configure and probe server
                server_cfg = {
                    "id": "calc_srv",
                    "transport": "stdio",
                    "command": sys.executable,
                    "args": [mock_script_path],
                    "enabled": True,
                    "namespace": "calc_",
                    "tier": "core",
                }

                await mios_mcp._mcp_probe_server(server_cfg)

                # 2. Verify server state
                srv_state = mios_mcp._MCP_CLIENT_SERVERS.get("calc_srv")
                self.assertIsNotNone(srv_state)
                self.assertEqual(srv_state["status"], "ready")
                self.assertEqual(srv_state["protocolVersion"], "2025-11-25")
                self.assertEqual(srv_state["tools_count"], 2)

                # 3. Verify registered tools
                async with mios_mcp._MCP_CLIENT_LOCK:
                    tools = dict(mios_mcp._MCP_CLIENT_TOOLS)

                self.assertIn("mcp.calc_srv.add_numbers", tools)
                self.assertIn("mcp.calc_srv.format_greeting", tools)

                add_tool = tools["mcp.calc_srv.add_numbers"]
                self.assertEqual(add_tool["description"], "Add two numbers together")
                self.assertEqual(add_tool["namespace"], "calc_")

                # 4. Dispatch tool call: add_numbers
                res_add = await mios_mcp.dispatch_tool_call(
                    server_id="calc_srv",
                    tool_name="add_numbers",
                    arguments={"a": 15.5, "b": 24.5},
                )
                self.assertNotIn("error", res_add)
                self.assertEqual(res_add["content"][0]["text"], "40.0")

                # 5. Dispatch tool call via namespaced key: format_greeting
                res_greet = await mios_mcp._mcp_call_tool(
                    "mcp.calc_srv.format_greeting",
                    {"name": "Developer", "shout": True},
                )
                self.assertNotIn("error", res_greet)
                self.assertEqual(res_greet["content"][0]["text"], "HELLO DEVELOPER!")

                # 6. Dispatch tool call with default optional argument
                res_greet_default = await mios_mcp.dispatch_tool_call(
                    server_id="calc_srv",
                    tool_name="format_greeting",
                    arguments={"name": "Alice"},
                )
                self.assertNotIn("error", res_greet_default)
                self.assertEqual(res_greet_default["content"][0]["text"], "Hello Alice!")

                # 7. Clean shutdown
                cli = mios_mcp._MCP_STDIO_CLIENTS.get("calc_srv")
                if cli is not None:
                    await cli.close()
                    self.assertIsNone(cli._sdk)
                    self.assertFalse(cli._inited)

            _run_async(_run_test())

        finally:
            if os.path.exists(mock_script_path):
                os.remove(mock_script_path)

    # -----------------------------------------------------------------------
    # 4. SSE / HTTP Mock Transport Handshake & Execution
    # -----------------------------------------------------------------------

    def test_http_sse_handshake_and_dispatch(self):
        """Verify HTTP/SSE JSON-RPC transport handshake, tools/list, and execution."""
        def respond(request):
            if request.method != "POST":
                return httpx2.Response(405)
            body = json.loads(request.content)
            method, rid = body.get("method"), body.get("id")
            params = body.get("params") or {}
            if rid is None:
                return httpx2.Response(202)
            if method == "initialize":
                result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                          "serverInfo": {"name": "fixture-http-hub", "version": "1"}}
            elif method == "tools/list":
                result = {"tools": [{"name": "lookup_ip", "description": "Look up geolocation for IP address",
                                     "inputSchema": {"type": "object", "properties": {"ip": {"type": "string"}}, "required": ["ip"]}}]}
            elif method == "tools/call":
                ip = params.get("arguments", {}).get("ip", "127.0.0.1")
                result = {"content": [{"type": "text", "text": f"Loc: {ip} -> Localhost"}], "isError": False}
            else:
                return httpx2.Response(200, json={"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unknown method"}})
            return httpx2.Response(200, json={"jsonrpc": "2.0", "id": rid, "result": result})

        http_client = httpx2.AsyncClient(transport=httpx2.MockTransport(respond))

        async def _run_test():

            server_cfg = {
                "id": "geo_hub",
                "transport": "http",
                "url": "http://127.0.0.1:9191/mcp",
                "enabled": True,
            }

            await mios_mcp._mcp_probe_server(server_cfg)

            srv_state = mios_mcp._MCP_CLIENT_SERVERS.get("geo_hub")
            self.assertIsNotNone(srv_state)
            self.assertEqual(srv_state["status"], "ready")
            self.assertEqual(srv_state["tools_count"], 1)

            res = await mios_mcp.dispatch_tool_call(
                server_id="geo_hub",
                tool_name="lookup_ip",
                arguments={"ip": "192.168.1.1"},
            )
            self.assertNotIn("error", res)
            self.assertIn("192.168.1.1", res["content"][0]["text"])
            await mios_mcp._MCP_HTTP_CLIENTS["geo_hub"].close()

        with mock.patch.object(mios_mcp_transport.httpx2, "AsyncClient", return_value=http_client):
            _run_async(_run_test())

    # -----------------------------------------------------------------------
    # 5. Error Handling & Edge Cases
    # -----------------------------------------------------------------------

    def test_dispatch_unknown_server_or_tool(self):
        """Verify proper error structure when querying unknown servers or tools."""
        async def _run_test():
            res = await mios_mcp.dispatch_tool_call(
                server_id="nonexistent_srv",
                tool_name="missing_tool",
                arguments={},
            )
            self.assertIn("error", res)
            self.assertEqual(res["code"], -32601)
            self.assertIn("unknown MCP server", res["error"])

        _run_async(_run_test())

    def test_stdio_timeout_handling(self):
        """Verify stdio timeout handling returns structured timeout error."""
        cli = mios_mcp._McpStdioClient("hang_srv", "dummy_cmd")

        async def _run_test():
            cli._sdk = mock.AsyncMock()
            cli._sdk.call_tool.side_effect = TimeoutError("tool timeout")
            cli._inited = True
            res = await cli.call_tool("slow_tool", {}, timeout_s=0.05)
            self.assertIn("error", res)
            self.assertEqual(res["error"]["code"], -32000)
            self.assertIn("timeout", res["error"]["message"])
            cli._sdk.call_tool.assert_awaited_once_with("slow_tool", {}, read_timeout_seconds=0.05)
            await cli.close()

        _run_async(_run_test())

    # -----------------------------------------------------------------------
    # 6. Declarative McpGateway Full Lifecycle
    # -----------------------------------------------------------------------

    def test_mcp_gateway_lifecycle(self):
        """Verify McpGateway management, schema queries, and shutdown lifecycle."""
        gateway = mios_mcp.McpGateway()
        toml_content = """
[mcp.servers.local_tool]
enabled = true
transport = "stdio"
command = "echo"
args = ["test"]
"""
        gateway.load_from_toml(toml_content)
        self.assertIn("local_tool", gateway.specs)

        mios_mcp._MCP_CLIENT_TOOLS["mcp.local_tool.sample"] = {
            "server_id": "local_tool",
            "tool": "sample",
            "description": "Sample test tool",
            "inputSchema": {
                "type": "object",
                "properties": {"val": {"type": "string"}},
                "required": ["val"],
            },
        }

        openai_tools = gateway.get_openai_tools()
        self.assertTrue(len(openai_tools) >= 1)
        sample_tool = next(t for t in openai_tools if t["function"]["name"] == "mcp.local_tool.sample")
        self.assertEqual(sample_tool["function"]["strict"], True)
        self.assertEqual(sample_tool["function"]["description"], "Sample test tool")

        _run_async(gateway.shutdown())
        self.assertEqual(len(mios_mcp._MCP_STDIO_CLIENTS), 0)

    # -----------------------------------------------------------------------
    # 7. Allowed Tools Filter & Environment Rendering
    # -----------------------------------------------------------------------

    def test_stdio_allowed_tools_filtering(self):
        """Verify allowed_tools filters discovered tools correctly."""
        mock_server_code = """import sys, json

for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    rid = req.get("id")
    method = req.get("method")
    if method == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "filter-srv", "version": "1"}}}) + "\\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "allowed_one", "inputSchema": {"type": "object"}}, {"name": "blocked_two", "inputSchema": {"type": "object"}}]}}) + "\\n")
        sys.stdout.flush()
"""
        with tempfile.NamedTemporaryFile("w", suffix=".py", delete=False, encoding="utf-8") as f:
            f.write(mock_server_code)
            mock_path = f.name

        try:
            async def _run_test():
                cfg = {
                    "id": "filter_test",
                    "transport": "stdio",
                    "command": sys.executable,
                    "args": [mock_path],
                    "allowed_tools": ["allowed_one"],
                }
                await mios_mcp._mcp_probe_server(cfg)
                srv = mios_mcp._MCP_CLIENT_SERVERS.get("filter_test")
                self.assertEqual(srv["tools_count"], 1)

                async with mios_mcp._MCP_CLIENT_LOCK:
                    tools = dict(mios_mcp._MCP_CLIENT_TOOLS)
                self.assertIn("mcp.filter_test.allowed_one", tools)
                self.assertNotIn("mcp.filter_test.blocked_two", tools)

                cli = mios_mcp._MCP_STDIO_CLIENTS.get("filter_test")
                if cli:
                    await cli.close()

            _run_async(_run_test())
        finally:
            if os.path.exists(mock_path):
                os.remove(mock_path)

    def test_env_header_rendering(self):
        """Verify environment variable substitution in headers and configs."""
        os.environ["MIOS_TEST_ENV_VAR_1"] = "bearer_token_123"
        try:
            headers = {"Authorization": "Bearer ${MIOS_TEST_ENV_VAR_1}", "X-Custom": "static"}
            rendered = mios_mcp._mcp_render_headers(headers)
            self.assertEqual(rendered["Authorization"], "Bearer bearer_token_123")
            self.assertEqual(rendered["X-Custom"], "static")
        finally:
            os.environ.pop("MIOS_TEST_ENV_VAR_1", None)

    def test_fastapi_endpoints_logic(self):
        """Verify REST API response handlers for clients, tools, and dispatch."""
        mios_mcp._MCP_CLIENT_SERVERS["test_srv"] = {
            "id": "test_srv",
            "status": "ready",
            "protocolVersion": "2025-11-25",
            "tools_count": 1,
        }
        mios_mcp._MCP_CLIENT_TOOLS["mcp.test_srv.test_tool"] = {
            "server_id": "test_srv",
            "tool": "test_tool",
            "description": "Test tool desc",
            "inputSchema": {"type": "object"},
        }

        async def _run_test():
            clients_resp = await mios_mcp.mcp_clients_logic()
            clients_data = json.loads(clients_resp.body)
            self.assertEqual(clients_data["object"], "mios.mcp.clients")
            self.assertEqual(len(clients_data["servers"]), 1)

            tools_resp = await mios_mcp.mcp_tools_list_logic()
            tools_data = json.loads(tools_resp.body)
            self.assertEqual(tools_data["object"], "mios.mcp.tools")
            self.assertEqual(len(tools_data["tools"]), 1)
            self.assertEqual(tools_data["tools"][0]["name"], "mcp.test_srv.test_tool")

            class _FakeRequest:
                def __init__(self, data):
                    self._data = data
                async def json(self):
                    return self._data

            bad_resp = await mios_mcp.mcp_dispatch_logic(_FakeRequest({}))
            self.assertEqual(bad_resp.status_code, 400)

        _run_async(_run_test())


# ============================================================================
# Domain 3.2: MCP Bubblewrap Process & Filesystem Isolation
# (Migrated from tests/test-mcp-sandbox.py)
# ============================================================================

class TestMcpSandbox(unittest.TestCase):
    """Validates bubblewrap command construction, filesystem isolation, and policy enforcement."""

    def test_bwrap_argument_generation(self):
        """Verify bubblewrap arguments, default flags, and read-only mounts."""
        sb = sandbox.McpSandbox(server_name="test-server", allow_net=False)
        cmd = sb.build_command(["python3", "server.py"])

        self.assertEqual(cmd[0], "bwrap")
        self.assertIn("--die-with-parent", cmd)
        self.assertIn("--new-session", cmd)
        self.assertIn("--unshare-all", cmd)
        self.assertIn("--unshare-net", cmd)
        self.assertNotIn("--share-net", cmd)

        self.assertIn("--ro-bind", cmd)
        self.assertIn("/usr", cmd)
        self.assertIn("/etc", cmd)
        self.assertIn("/lib64", cmd)

        self.assertIn("--dev", cmd)
        self.assertIn("/dev", cmd)
        self.assertIn("--proc", cmd)
        self.assertIn("/proc", cmd)
        self.assertIn("--tmpfs", cmd)
        self.assertIn("/tmp", cmd)

        self.assertEqual(cmd[-2:], ["python3", "server.py"])

    def test_network_isolation_toggle(self):
        """Verify --unshare-net and --share-net toggle based on allow_net parameter."""
        sb_nonet = sandbox.McpSandbox(server_name="isolated", allow_net=False)
        cmd_nonet = sb_nonet.build_command(["run"])
        self.assertIn("--unshare-net", cmd_nonet)
        self.assertNotIn("--share-net", cmd_nonet)

        sb_net = sandbox.McpSandbox(server_name="networked", allow_net=True)
        cmd_net = sb_net.build_command(["run"])
        self.assertIn("--share-net", cmd_net)
        self.assertNotIn("--unshare-net", cmd_net)

    def test_disallowed_host_write_paths(self):
        """Verify that attempting to mount protected system directories as writable raises ValueError."""
        sb = sandbox.McpSandbox(server_name="test-server")

        disallowed = [
            "/etc",
            "/usr",
            "/boot",
            "/sys",
            "/root",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/dev",
            "/proc",
            "/etc/passwd",
            "/usr/local/bin",
            "/boot/efi",
            "/sys/fs/cgroup",
            "/var/lib/mios/../../../etc",
            "/var/../usr/bin",
        ]

        for path in disallowed:
            with self.assertRaises(ValueError, msg=f"Should reject writable mount for {path}"):
                sb.add_custom_bind(path, writable=True)

            with self.assertRaises(ValueError, msg=f"Should reject direct add_rw_bind for {path}"):
                sb.add_rw_bind(path)

            with self.assertRaises(ValueError, msg=f"Should reject workspace_dir for {path}"):
                sb.set_workspace_dir(path)

    def test_custom_ro_binds(self):
        """Verify custom read-only bind mounts can be added and rendered in bwrap command."""
        sb = sandbox.McpSandbox(
            server_name="test-ro",
            custom_ro_binds=[
                "/usr/share/custom-data",
                ("/opt/models", "/var/models"),
            ],
        )
        sb.add_ro_bind("/opt/extra-docs")
        sb.add_custom_bind("/opt/configs", "/etc/local-config", writable=False)

        cmd = sb.build_command(["run"])

        def find_subseq(seq, sub):
            for i in range(len(seq) - len(sub) + 1):
                if seq[i : i + len(sub)] == sub:
                    return True
            return False

        self.assertTrue(find_subseq(cmd, ["--ro-bind", "/usr/share/custom-data", "/usr/share/custom-data"]))
        self.assertTrue(find_subseq(cmd, ["--ro-bind", "/opt/models", "/var/models"]))
        self.assertTrue(find_subseq(cmd, ["--ro-bind", "/opt/extra-docs", "/opt/extra-docs"]))
        self.assertTrue(find_subseq(cmd, ["--ro-bind", "/opt/configs", "/etc/local-config"]))

    def test_custom_rw_binds(self):
        """Verify authorized writable bind mounts are accepted and added with --bind."""
        sb = sandbox.McpSandbox(
            server_name="test-rw",
            custom_rw_binds=[
                "/var/lib/mios/ai/workspace",
                ("/var/tmp/mcp-cache", "/cache"),
            ],
        )
        sb.add_rw_bind("/tmp/mcp-scratch")
        sb.add_custom_bind("/home/user/project", writable=True)

        cmd = sb.build_command(["node", "index.js"])

        def find_subseq(seq, sub):
            for i in range(len(seq) - len(sub) + 1):
                if seq[i : i + len(sub)] == sub:
                    return True
            return False

        self.assertTrue(find_subseq(cmd, ["--bind", "/var/lib/mios/ai/workspace", "/var/lib/mios/ai/workspace"]))
        self.assertTrue(find_subseq(cmd, ["--bind", "/var/tmp/mcp-cache", "/cache"]))
        self.assertTrue(find_subseq(cmd, ["--bind", "/tmp/mcp-scratch", "/tmp/mcp-scratch"]))
        self.assertTrue(find_subseq(cmd, ["--bind", "/home/user/project", "/home/user/project"]))

    def test_workspace_dir_configuration(self):
        """Verify workspace_dir configuration sets --bind and --chdir."""
        sb = sandbox.McpSandbox(
            server_name="test-ws",
            workspace_dir="/var/lib/mios/workspace",
        )
        cmd = sb.build_command(["cargo", "run"])

        self.assertIn("--bind", cmd)
        self.assertIn("/var/lib/mios/workspace", cmd)
        self.assertIn("--chdir", cmd)

        idx_chdir = cmd.index("--chdir")
        self.assertEqual(cmd[idx_chdir + 1], "/var/lib/mios/workspace")

    def test_initialization_edge_cases(self):
        """Verify input validation during McpSandbox initialization and command generation."""
        with self.assertRaises(ValueError):
            sandbox.McpSandbox(server_name="")

        with self.assertRaises(ValueError):
            sandbox.McpSandbox(server_name="   ")

        with self.assertRaises(TypeError):
            sandbox.McpSandbox(server_name="test", custom_ro_binds=[123])  # type: ignore

        with self.assertRaises(TypeError):
            sandbox.McpSandbox(server_name="test", custom_rw_binds=[{"bad": "type"}])  # type: ignore

        sb = sandbox.McpSandbox(server_name="test")
        with self.assertRaises(ValueError):
            sb.build_command([])

    def test_to_dict_serialization(self):
        """Verify dictionary export contains all configuration properties."""
        sb = sandbox.McpSandbox(
            server_name="export-test",
            allow_net=True,
            workspace_dir="/var/tmp/workspace",
            custom_ro_binds=["/usr/share/dict"],
            custom_rw_binds=["/var/tmp/scratch"],
        )
        d = sb.to_dict()

        self.assertEqual(d["server_name"], "export-test")
        self.assertTrue(d["allow_net"])
        self.assertEqual(d["workspace_dir"], "/var/tmp/workspace")
        self.assertEqual(d["ro_binds"], [("/usr/share/dict", "/usr/share/dict")])
        self.assertEqual(d["rw_binds"], [("/var/tmp/scratch", "/var/tmp/scratch")])

    def test_parse_bind_arg(self):
        """Verify parsing of command-line bind mount syntax."""
        self.assertEqual(sandbox.parse_bind_arg("/usr/share"), ("/usr/share", "/usr/share"))
        self.assertEqual(sandbox.parse_bind_arg("/host/path:/container/path"), ("/host/path", "/container/path"))

    def test_cli_dry_run_command(self):
        """Verify CLI --dry-run prints generated bwrap command as JSON."""
        captured_stdout = io.StringIO()
        with patch("sys.stdout", captured_stdout):
            exit_code = sandbox.main([
                "--server-name", "cli-test",
                "--allow-net",
                "--workspace-dir", "/var/lib/mios/ws",
                "--ro-bind", "/usr/share/locale",
                "--rw-bind", "/var/tmp/scratch:/scratch",
                "--dry-run",
                "--", "python3", "-m", "mcp_server",
            ])

        self.assertEqual(exit_code, 0)
        output = captured_stdout.getvalue()
        cmd_list = json.loads(output)

        self.assertIsInstance(cmd_list, list)
        self.assertEqual(cmd_list[0], "bwrap")
        self.assertIn("--share-net", cmd_list)
        self.assertIn("/var/lib/mios/ws", cmd_list)
        self.assertIn("--chdir", cmd_list)
        self.assertEqual(cmd_list[-3:], ["python3", "-m", "mcp_server"])

    def test_cli_dry_run_config_dump(self):
        """Verify CLI --dry-run without inner command prints config JSON."""
        captured_stdout = io.StringIO()
        with patch("sys.stdout", captured_stdout):
            exit_code = sandbox.main([
                "--server-name", "config-dump",
                "--allow-net",
                "--dry-run",
            ])

        self.assertEqual(exit_code, 0)
        output = captured_stdout.getvalue()
        cfg = json.loads(output)
        self.assertEqual(cfg["server_name"], "config-dump")
        self.assertTrue(cfg["allow_net"])

    def test_validate_rw_path_direct(self):
        """Verify direct calls to validate_rw_path with various path formats."""
        sb = sandbox.McpSandbox(server_name="validate-test")
        self.assertEqual(sb.validate_rw_path("/var/lib/mios/data"), "/var/lib/mios/data")
        self.assertEqual(sb.validate_rw_path("/home/mios/projects"), "/home/mios/projects")
        self.assertEqual(sb.validate_rw_path("/tmp/scratch"), "/tmp/scratch")

        with self.assertRaises(ValueError):
            sb.validate_rw_path("")
        with self.assertRaises(ValueError):
            sb.validate_rw_path(None)  # type: ignore

    def test_custom_bwrap_binary(self):
        """Verify custom bubblewrap binary path is used in command generation."""
        sb = sandbox.McpSandbox(server_name="custom-bin", bwrap_binary="/usr/local/bin/bwrap-hardened")
        cmd = sb.build_command(["echo", "test"])
        self.assertEqual(cmd[0], "/usr/local/bin/bwrap-hardened")

    def test_property_immutability(self):
        """Verify ro_binds and rw_binds property getters return copies."""
        sb = sandbox.McpSandbox(server_name="prop-test")
        sb.add_ro_bind("/usr/share/doc")
        ro_list = sb.ro_binds
        ro_list.append(("/injected", "/injected"))
        self.assertEqual(len(sb.ro_binds), 1)

    def test_cli_disallowed_write_returns_error(self):
        """Verify CLI execution with forbidden writable path exits with non-zero error."""
        captured_stderr = io.StringIO()
        with patch("sys.stderr", captured_stderr):
            exit_code = sandbox.main([
                "--server-name", "bad-cli",
                "--rw-bind", "/etc",
                "--dry-run",
                "--", "ls",
            ])

        self.assertEqual(exit_code, 1)
        self.assertIn("Disallowed writable bind path", captured_stderr.getvalue())

    def test_execute_invokes_subprocess(self):
        """Verify execute method constructs command and invokes subprocess.run."""
        sb = sandbox.McpSandbox(server_name="exec-test")
        mock_proc = MagicMock()
        mock_proc.returncode = 0

        with patch("subprocess.run", return_value=mock_proc) as mock_run:
            res = sb.execute(["echo", "hello"], capture_output=True)
            self.assertEqual(res.returncode, 0)
            mock_run.assert_called_once()
            called_args = mock_run.call_args[0][0]
            self.assertEqual(called_args[0], "bwrap")
            self.assertEqual(called_args[-2:], ["echo", "hello"])


# Domain 3.3: Agent CLI Catalog & Dynamic Nested Workflow Dispatch


def _relay():
    """The built program, found where tools/lib/native.sh looks."""
    name = "mios-agent-relay"
    beside = Path(os.environ.get("MIOS_NATIVE_BIN_DIR", os.devnull)) / name
    if beside.is_file():
        return str(beside.resolve())
    built = [path for tree in ("src/mios-rs", "tools/native") for pattern in ("target/*/", "target/*/*/")
             for path in Path(_ROOT, tree).glob(pattern + name) if os.access(path, os.X_OK)]
    if built:
        return str(max(built, key=lambda path: path.stat().st_mtime))
    return f"/usr/libexec/mios/{name}"


class ServerProgram(unittest.TestCase):
    """Starts mios-mcp-server in a private home, with stand-ins for the programs it calls beside it."""

    # Each stand-in adds "NAME<TAB>argument..." to the log; mios-ai-config also keeps its standard input.
    LOG = "#!/bin/sh\n{ printf %s \"${0##*/}\"; [ $# = 0 ] || printf '\\t%s' \"$@\"; echo; } >> 'BASE/log'\n"
    AI_CONFIG = ("cat > 'BASE/stdin'\n[ \"$3\" = --probe-inference ] || exec cat 'BASE/stdin'\n"
                 "echo private-value; echo private-value >&2\n")

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mios-mcp-program-")
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.base.chmod(0o755)
        self.prefix = self.base / "prefix"
        self.home = self.base / "home"
        self.home.mkdir(mode=0o700)
        (self.base / "bin").mkdir()
        self.server = self.base / "bin/mios-mcp-server"
        self.server.symlink_to(_relay())
        self.overlay = self.base / "host.toml"
        self.environment = {
            "PATH": os.environ["PATH"], "HOME": str(self.home),
            "MIOS_VENDOR_TOML": os.path.join(_ROOT, "usr/share/mios/mios.toml"),
            "MIOS_VENDOR_TOML_D": "/nonexistent/vendor.d",
            "MIOS_HOST_TOML": str(self.overlay), "MIOS_HOST_TOML_D": "/nonexistent/host.d",
            "MIOS_USER_TOML": "/nonexistent/user.toml", "MIOS_USER_TOML_D": "/nonexistent/user.d",
        }

    def script(self, path, body="", *, log=True):
        path = self.base / path
        path.parent.mkdir(parents=True, exist_ok=True)
        text = (self.LOG if log else "#!/bin/sh\n") + body
        path.write_text(text.replace("BASE", str(self.base)))
        path.chmod(0o755)
        return str(path)

    def program(self, *arguments, environment=None, cwd=None, **options):
        return subprocess.run(
            [str(self.server), *arguments], env={**self.environment, **(environment or {})},
            cwd=cwd or self.home, capture_output=True, text=True, timeout=60, **options)

    def launch(self, agent, arguments, *, tools, timeout=3, probe="exit 0", **options):
        """One `--launch-agent`; .probes, .projections and .launches are the argument lists seen."""
        def value(item):
            if isinstance(item, dict):
                return "{" + ", ".join(f"{key} = {value(row)}" for key, row in item.items()) + "}"
            return json.dumps(item, ensure_ascii=False)
        self.overlay.write_text(
            f"[agent_cli]\nlinux_prefix = {value(str(self.prefix))}\n"
            f"tools = [{', '.join(value(tool) for tool in tools)}]\n"
            f"[mcp.tmux]\ntimeout_s = {timeout}\n"
            f"[mcp.tmux.workspace.worktrees]\nroot = {value(str(self.base / 'worktrees'))}\n")
        folder = {"native": "native", "npm": "npm/bin"}
        for tool in tools:
            # The projection asks one installed CLI for its version; that is no launch.
            self.script(self.prefix / folder.get(tool["kind"], "bin") / tool["name"],
                        "env > 'BASE/agent.env'\n" if tool["name"] != "opencode" else "")
        self.script("bin/mios-gen")
        self.script("bin/mios-ai-config", self.AI_CONFIG + probe + "\n")
        log = self.base / "log"
        log.unlink(missing_ok=True)
        done = self.program("--launch-agent", agent, *arguments, **options)
        rows = [line.split("\t") for line in log.read_text().splitlines()] if log.exists() else []
        done.probes = [row for row in rows if "--probe-inference" in row]
        done.projections = [row for row in rows if "--opencode-stdin" in row]
        done.launches = [row[1:] for row in rows if row[0] == agent and row[1:] != ["--version"]
                         or row[0] == agent and agent != "opencode"]
        if not done.projections:
            self.assertFalse([row for row in rows if row[0] == "mios-gen"], "a projection was started")
        return done

    def refused(self, done, problem):
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(f"mios-mcp-server: {problem}\n", done.stderr)


class TestVendoredMember(unittest.TestCase):
    """mios_toml.vendored_member: a source-tree reader gets a bundled member from a cache, never the checkout."""

    def _bundle(self, name, members):
        import tarfile
        with tarfile.open(self.vdir / name, "w") as tf:
            for arcname, data in members:
                info = tarfile.TarInfo(arcname)
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.vdir = Path(self.tmp.name) / "usr/share/mios/vendored"
        (self.vdir / "k3s").mkdir(parents=True)
        self.tracked = "tmux_mcp=v2.0.0\n\n# Locked Python wheel provenance\npython_wheel_openai_version=2.24.0\n"
        (self.vdir / "VERSIONS.txt").write_text(self.tracked)
        (self.vdir / "k3s" / "k3s-install.sh").write_text("current\n")
        self._bundle("bin.tar", [("VERSIONS.txt", b"tmux_mcp=v1.0.0\n"), ("k3s/k3s-install.sh", b"stale\n"),
                                 ("k3s/sha256sum-amd64.txt", b"only-in-bundle\n")])
        self.addCleanup(self.tmp.cleanup)
        self.cache = tempfile.TemporaryDirectory()
        self.addCleanup(self.cache.cleanup)
        patcher = mock.patch.dict(os.environ, {"XDG_CACHE_HOME": self.cache.name})
        patcher.start()
        self.addCleanup(patcher.stop)
        self.root = self.tmp.name

    def test_bundle_only_member_comes_from_the_cache(self):
        got = mios_toml.vendored_member(self.root, "usr/share/mios/vendored/k3s/sha256sum-amd64.txt")
        self.assertTrue(got.startswith(self.cache.name), got)
        self.assertEqual(Path(got).read_text(), "only-in-bundle\n")
        self.assertFalse((self.vdir / "k3s" / "sha256sum-amd64.txt").exists())   # the tree stays bundle-only

    def test_a_loose_file_wins_over_its_bundle(self):
        got = mios_toml.vendored_member(self.root, "/usr/share/mios/vendored/VERSIONS.txt")
        self.assertEqual(Path(got).read_text(), self.tracked)

    def test_a_rebuilt_bundle_never_serves_the_old_member(self):
        rel = "usr/share/mios/vendored/k3s/new.txt"
        self._bundle("bin.tar", [("k3s/new.txt", b"one\n")])
        self.assertEqual(Path(mios_toml.vendored_member(self.root, rel)).read_text(), "one\n")
        self._bundle("bin.tar", [("k3s/new.txt", b"two\n")])   # same size: only the bundle's sha256 tells them apart
        mios_toml._BUNDLE_SHA.clear()                             # a later process
        self.assertEqual(Path(mios_toml.vendored_member(self.root, rel)).read_text(), "two\n")

    def test_negative_a_same_size_tampered_cache_copy_is_replaced(self):
        rel = "usr/share/mios/vendored/k3s/sha256sum-amd64.txt"
        got = Path(mios_toml.vendored_member(self.root, rel))
        got.write_text("tampered-bundl\n")                    # same size as the member, different bytes
        self.assertEqual(Path(mios_toml.vendored_member(self.root, rel)).read_text(), "only-in-bundle\n")

    def test_negative_a_member_no_bundle_holds_is_named(self):
        with self.assertRaisesRegex(FileNotFoundError, "vendored member fonts/geist-nerd.zip is in no bundle"):
            mios_toml.vendored_member(self.root, "usr/share/mios/vendored/fonts/geist-nerd.zip")

    def test_negative_paths_outside_the_tree_or_the_vendored_dir_are_refused(self):
        outside = Path(self.cache.name) / "outside.txt"
        outside.write_text("x")
        up = os.path.relpath(outside, self.root).replace(os.sep, "/")
        for rel in (up, "usr/share/mios/vendored/../../../../" + up, "etc/hosts"):
            with self.subTest(rel=rel), self.assertRaises(FileNotFoundError):
                mios_toml.vendored_member(self.root, rel)


class TestAgentCliCatalog(unittest.TestCase):
    """Validates SSOT agent_cli catalog conformance and approval defaults."""

    def setUp(self):
        self.orig_env = os.environ.get("MIOS_TOML_ROOT")
        os.environ["MIOS_TOML_ROOT"] = _ROOT
        mios_toml.clear_cache()

    def tearDown(self):
        if self.orig_env is not None:
            os.environ["MIOS_TOML_ROOT"] = self.orig_env
        else:
            os.environ.pop("MIOS_TOML_ROOT", None)
        mios_toml.clear_cache()

    def test_agent_cli_catalog_enabled_and_branch_rule(self):
        """Verify [agent_cli] is enabled and specifies default cloud branch rule."""
        cfg = mios_toml.load_merged()["agent_cli"]
        self.assertTrue(cfg.get("enabled"))
        self.assertEqual(cfg.get("branch_rule"), "^cloud/[a-zA-Z0-9._-]+$")

    def test_all_adr0029_verified_tools_present(self):
        """Verify all verified local and cloud agent CLIs from ADR-0029 are catalogued."""
        cfg = mios_toml.load_merged()["agent_cli"]
        tool_names = {row["name"] for row in cfg.get("tools", [])}
        expected_tools = {
            "claude", "claude-cloud",
            "codex", "codex-cloud",
            "gemini", "copilot", "opencode",
            "agy", "aider", "jules", "gh-agent-task",
        }
        for expected in expected_tools:
            self.assertIn(expected, tool_names, f"Expected agent tool '{expected}' missing from SSOT catalog")

    def test_tool_schema_conformance(self):
        """Verify each tool entry conforms to the schema with required templates and metadata."""
        cfg = mios_toml.load_merged()["agent_cli"]
        valid_kinds = {"npm", "native", "python", "cloud"}
        for tool in cfg.get("tools", []):
            name = tool["name"]
            self.assertRegex(name, r"^[a-z][a-z0-9-]*$", f"Tool '{name}' has invalid name format")
            self.assertIn(tool.get("kind"), valid_kinds, f"Tool '{name}' has unknown kind '{tool.get('kind')}'")
            self.assertIn("launch_template", tool, f"Tool '{name}' missing launch_template")
            self.assertIsInstance(tool.get("experimental"), bool, f"Tool '{name}' experimental flag must be bool")
            self.assertIsInstance(tool.get("required_credentials"), list, f"Tool '{name}' required_credentials must be list")

    def test_adr_0029_verified_cloud_templates(self):
        """Verify cloud templates strictly match ADR-0029 verified table (--env, --repo, -b, -R)."""
        cfg = mios_toml.load_merged()["agent_cli"]
        tools_by_name = {tool["name"]: tool for tool in cfg.get("tools", [])}

        codex_cloud = tools_by_name["codex-cloud"]
        self.assertIn("--env", codex_cloud["launch_template"], "codex-cloud launch_template must include --env")

        jules = tools_by_name["jules"]
        self.assertIn("--repo", jules["launch_template"], "jules launch_template must include --repo")

        gh = tools_by_name["gh-agent-task"]
        self.assertIn("-b", gh["launch_template"], "gh-agent-task launch_template must include -b <base>")
        self.assertIn("-R", gh["launch_template"], "gh-agent-task launch_template must include -R <repo>")

    def test_no_invented_local_status_result_templates(self):
        """Verify local tools do NOT have invented status/result subcommands."""
        cfg = mios_toml.load_merged()["agent_cli"]
        local_tools = [tool for tool in cfg.get("tools", []) if tool.get("kind") != "cloud"]
        for tool in local_tools:
            name = tool["name"]
            self.assertNotIn("status_template", tool, f"Local tool '{name}' has invented status_template")
            self.assertNotIn("result_template", tool, f"Local tool '{name}' has invented result_template")

    def test_cloud_tools_enforce_branch_rule(self):
        """Verify all cloud agent CLIs have branch_rule set to '^cloud/'."""
        cfg = mios_toml.load_merged()["agent_cli"]
        cloud_tools = [row for row in cfg.get("tools", []) if row.get("kind") == "cloud"]
        self.assertGreater(len(cloud_tools), 0, "No cloud tools found in catalog")
        for tool in cloud_tools:
            self.assertEqual(
                tool.get("branch_rule"),
                "^cloud/[a-zA-Z0-9._-]+$",
                f"Cloud tool '{tool['name']}' must define branch_rule = '^cloud/[a-zA-Z0-9._-]+$'",
            )


    def test_experimental_capabilities(self):
        """Verify experimental tools are tagged as experimental in SSOT per ADR-0029."""
        cfg = mios_toml.load_merged()["agent_cli"]
        tools_by_name = {row["name"]: row for row in cfg.get("tools", [])}
        self.assertTrue(tools_by_name["codex-cloud"]["experimental"], "codex-cloud must be marked experimental=true")
        self.assertFalse(tools_by_name["claude"]["experimental"], "claude is stable (experimental=false)")
        self.assertFalse(tools_by_name["gemini"]["experimental"], "gemini is stable (experimental=false)")
        self.assertFalse(tools_by_name["agy"]["experimental"], "agy is stable (experimental=false)")

    def test_no_blanket_permission_bypass_flags_in_defaults(self):
        """Verify defaults contain NO blanket bypass flags (--dangerously-skip-permissions, --approval-mode yolo)."""
        cfg = mios_toml.load_merged()["agent_cli"]
        forbidden_flags = [
            "--dangerously-skip-permissions",
            "--approval-mode yolo",
            "--approval-mode=yolo",
            "--yolo",
            "-y",
            "--dangerously-bypass-approvals-and-sandbox",
        ]
        for tool in cfg.get("tools", []):
            for key in ("launch_template", "status_template", "result_template"):
                val = tool.get(key, "")
                for flag in forbidden_flags:
                    self.assertNotIn(
                        flag,
                        val.split(),
                        f"Forbidden bypass flag '{flag}' found in tool '{tool['name']}' {key}: {val}",
                    )
                    self.assertNotIn(
                        flag,
                        val,
                        f"Forbidden bypass flag '{flag}' substring found in tool '{tool['name']}' {key}: {val}",
                    )

        # Assert gemini explicitly uses safe default approval mode
        gemini_tool = next(t for t in cfg["tools"] if t["name"] == "gemini")
        self.assertIn("--approval-mode default", gemini_tool["launch_template"])

    def test_required_credentials_referenced_by_name_only(self):
        """Verify required credentials only contain valid uppercase variable names, never literal secrets."""
        cfg = mios_toml.load_merged()["agent_cli"]
        for tool in cfg.get("tools", []):
            creds = tool.get("required_credentials", [])
            for cred in creds:
                self.assertRegex(
                    cred,
                    r"^[A-Z][A-Z0-9_]*$",
                    f"Credential '{cred}' in tool '{tool['name']}' must be valid env var name",
                )
                self.assertFalse(
                    cred.startswith("sk-") or "secret" in cred.lower(),
                    f"Credential '{cred}' looks like a literal secret, not a variable name",
                )


class TestManagedMcpClientStartup(ServerProgram):
    """The owned local tool server is ready before the first client model turn."""

    def test_local_coordination_policy_preserves_mcp_and_other_provider_delegation(self):
        import pathlib
        import subprocess
        import tomllib
        vendor = pathlib.Path(_ROOT) / "usr/share/mios/mios.toml"
        with tempfile.TemporaryDirectory(prefix="mios-coordination-policy-") as directory:
            base = pathlib.Path(directory)
            overlay = base / "operator.toml"
            env = {**os.environ, "MIOS_VENDOR_TOML": str(vendor),
                   "MIOS_VENDOR_TOML_D": "/nonexistent/vendor.d",
                   "MIOS_HOST_TOML": str(overlay),
                   "MIOS_HOST_TOML_D": "/nonexistent/host.d",
                   "MIOS_USER_TOML": "/nonexistent/user.toml",
                   "MIOS_USER_TOML_D": "/nonexistent/user.d"}
            for provider in ("mios", "hosted"):
                home = base / provider
                (home / ".codex").mkdir(parents=True)
                path = home / ".codex/config.toml"
                path.write_text(
                    f'model_provider = "{provider}"\n'
                    '[agents]\nenabled = true\n'
                    '[agents.reviewer]\ndescription = "Operator role"\n'
                    '[mcp_servers.operator]\ncommand = "/operator/tool"\n'
                )
                command = ["/usr/libexec/mios/mios-gen", "render-agent-interaction",
                           "--root", _ROOT, "--home", str(home), "--runtime"]
                subprocess.run(command, env=env, check=True, capture_output=True, timeout=15)
                data = tomllib.loads(path.read_text())
                self.assertEqual(data["agents"]["enabled"], provider != "mios")
                self.assertEqual(data["agents"]["reviewer"]["description"], "Operator role")
                self.assertEqual(data["model_provider"], provider)
                self.assertTrue(data["mcp_servers"]["mios-control"]["required"])
                self.assertNotIn("enabled_tools", data["mcp_servers"]["mios-control"])
                self.assertNotIn("disabled_tools", data["mcp_servers"]["mios-control"])
                self.assertEqual(data["mcp_servers"]["operator"]["command"], "/operator/tool")
                before = path.read_bytes()
                subprocess.run(command, env=env, check=True, capture_output=True, timeout=15)
                self.assertEqual(path.read_bytes(), before)
            overlay.write_text(
                "[agent_cli.interaction.clients.codex.provider_values.mios.agents]\n"
                "enabled = true\n"
            )
            subprocess.run(["/usr/libexec/mios/mios-gen", "render-agent-interaction",
                            "--root", _ROOT, "--home", str(base / "mios"), "--runtime"],
                           env=env, check=True, capture_output=True, timeout=15)
            self.assertTrue(tomllib.loads((base / "mios/.codex/config.toml").read_text())["agents"]["enabled"])

    def test_local_context_projection_uses_allocated_window_without_changing_other_providers(self):
        import pathlib
        import subprocess
        import tomllib
        vendor = pathlib.Path(_ROOT) / "usr/share/mios/mios.toml"
        policy = tomllib.loads(vendor.read_text())
        allocated = policy["llamacpp"]["heavy_context"]
        projected = policy["agent_cli"]["interaction"]["clients"]["codex"]["provider_values"]["mios"]["model_context_window"]
        self.assertEqual(projected, allocated)
        with tempfile.TemporaryDirectory(prefix="mios-context-policy-") as directory:
            base = pathlib.Path(directory)
            overlay = base / "operator.toml"
            env = {**os.environ, "MIOS_VENDOR_TOML": str(vendor),
                   "MIOS_VENDOR_TOML_D": "/nonexistent/vendor.d",
                   "MIOS_HOST_TOML": str(overlay),
                   "MIOS_HOST_TOML_D": "/nonexistent/host.d",
                   "MIOS_USER_TOML": "/nonexistent/user.toml",
                   "MIOS_USER_TOML_D": "/nonexistent/user.d"}
            for provider in (None, "mios", "operator"):
                home = base / ("fresh" if provider is None else provider)
                (home / ".codex").mkdir(parents=True)
                path = home / ".codex/config.toml"
                if provider is not None:
                    path.write_text(f'model_provider = "{provider}"\nmodel_context_window = 4096\n')
                command = ["/usr/libexec/mios/mios-gen", "render-agent-interaction",
                           "--root", _ROOT, "--home", str(home), "--runtime"]
                subprocess.run(command, env=env, check=True, capture_output=True, timeout=15)
                data = tomllib.loads(path.read_text())
                self.assertEqual(data["model_context_window"],
                                 4096 if provider == "operator" else allocated)
                self.assertEqual(data.get("model_provider"), provider)
                self.assertTrue(data["mcp_servers"]["mios-control"]["required"])
                before = path.read_bytes()
                subprocess.run(command, env=env, check=True, capture_output=True, timeout=15)
                self.assertEqual(path.read_bytes(), before)
            overlay.write_text(
                "[agent_cli.interaction.clients.codex.provider_values.mios]\n"
                "model_context_window = 49152\n"
            )
            subprocess.run(["/usr/libexec/mios/mios-gen", "render-agent-interaction",
                            "--root", _ROOT, "--home", str(base / "mios"), "--runtime"],
                           env=env, check=True, capture_output=True, timeout=15)
            data = tomllib.loads((base / "mios/.codex/config.toml").read_text())
            self.assertEqual(data["model_context_window"], 49152)

    def test_native_projection_preserves_managed_policy_and_external_servers(self):
        import tomllib
        # This test exercises the real terminal settings generator; the
        # unrelated JSON client projection passes its input through.
        self.script("bin/mios-ai-config", "exec cat\n", log=False)
        target = self.home / ".codex/config.toml"
        target.parent.mkdir()
        target.write_text(
            'model_provider = "operator"\nmodel = "operator-model"\n'
            '[mcp_servers.operator-service]\ncommand = "/operator/tool"\n'
            'required = false\nstartup_timeout_sec = 2\n'
        )
        for required, timeout in ((True, 10), (False, 17)):
            with self.subTest(required=required, timeout=timeout):
                if not required:
                    self.overlay.write_text(
                        "[agent_cli.interaction.clients.codex.values.mcp_servers.mios-control]\n"
                        "required = false\nstartup_timeout_sec = 17\n"
                    )
                done = self.program("--project-agent-clients")
                self.assertEqual(done.returncode, 0, done.stderr)
                data = tomllib.loads(target.read_text())
                owned = data["mcp_servers"]["mios-control"]
                self.assertEqual(owned["required"], required)
                self.assertEqual(owned["startup_timeout_sec"], timeout)
                self.assertTrue(owned["enabled"])
                self.assertEqual(data["model_verbosity"], "low")
                self.assertIn("TMUX", owned["env_vars"])
                self.assertIn("TMUX_PANE", owned["env_vars"])
                self.assertIn("/usr/libexec/mios/mios-mcp-server", owned["args"])
                self.assertEqual(data["model_provider"], "operator")
                self.assertEqual(data["model"], "operator-model")
                self.assertEqual(data["mcp_servers"]["operator-service"], {
                    "command": "/operator/tool", "required": False,
                    "startup_timeout_sec": 2,
                })
                before = target.read_bytes()
                self.assertEqual(self.program("--project-agent-clients").returncode, 0)
                self.assertEqual(target.read_bytes(), before)


class TestAgentSkillProjection(unittest.TestCase):
    """Every agent CLI gets the same skills (/dev-loop included) from [agent_cli.skills]."""

    def test_vendor_ssot_declares_dev_loop_for_every_cli(self):
        vendor = mios_toml.load_merged().get("agent_cli", {}).get("skills", {})
        self.assertIn({"repo": "-dev-loop", "path": "skills"}, vendor.get("repo_trees", []))
        for rel in (".agents/skills", ".claude/skills"):
            self.assertIn(rel, vendor.get("targets", []))


class TestLaunchAgentReadiness(ServerProgram):
    """A real launch must prove inference; local metadata needs no backend."""

    def run_launch(self, arguments, *, backend="local", probe="exit 0", **options):
        tool = {"name": "local-agent", "kind": "native", "runtime_backend": backend}
        return self.launch("local-agent", arguments, tools=[tool], probe=probe, **options)

    def agent_environment(self):
        return dict(line.split("=", 1) for line in (self.base / "agent.env").read_text().splitlines() if "=" in line)

    def test_cloud_runtime_launches_without_local_inference(self):
        done = self.run_launch(["work"], backend="cloud", probe="exit 2")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.probes, [])
        self.assertEqual(len(done.projections), 1)
        self.assertEqual(done.launches, [["work"]])
        self.assertNotIn("OPENAI_BASE_URL", self.agent_environment())
        self.assertNotIn("OPENAI_API_BASE", self.agent_environment())

    def test_cloud_runtime_preserves_operator_endpoint(self):
        endpoint = "https://operator.invalid/v1"
        done = self.run_launch(["work"], backend="cloud", probe="exit 2",
                               environment={"OPENAI_BASE_URL": endpoint})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.probes, [])
        self.assertEqual(self.agent_environment()["OPENAI_BASE_URL"], endpoint)
        self.assertNotIn("OPENAI_API_BASE", self.agent_environment())

    def test_invalid_runtime_backend_fails_before_probe_or_launch(self):
        for backend in ("unknown", 1, []):
            with self.subTest(backend=backend):
                done = self.run_launch(["work"], backend=backend)
                self.refused(done, "Agent runtime_backend must be native, local, or cloud")
                self.assertEqual((done.probes, done.projections, done.launches), ([], [], []))

    def test_launch_requires_completed_inference(self):
        done = self.run_launch(["work"], input="private-value")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(len(done.probes), 1)
        self.assertEqual(len(done.projections), 1)
        self.assertEqual(done.launches, [["work"]])

    def test_local_probe_failure_is_safe_and_does_not_change_provider(self):
        config = self.home / "config.toml"
        original = b'model_provider = "mios"\n'
        config.write_bytes(original)
        budget = 1
        for probe, reason in (("exit 7", "unavailable"), ("exec sleep 30", "timed out"), (None, "Could not run")):
            with self.subTest(reason=reason):
                if probe is None:
                    # A directory cannot be started, not even by root.
                    self.AI_CONFIG = ""
                    self.LOG = "#!/nonexistent/private-value\n"
                began = time.monotonic()
                done = self.launch("codex", ["private-value"], tools=[{"name": "codex", "kind": "npm"}],
                                   timeout=budget, probe=probe or "", input="private-value",
                                   environment={"MIOS_AGENT_ROLE": "head", "CODEX_HOME": str(self.home)})
                spent = time.monotonic() - began
                self.assertEqual(done.returncode, 69, done.stderr)
                self.assertEqual(config.read_bytes(), original)
                self.assertIn(reason, done.stderr)
                self.assertIn("provider selection is unchanged", done.stderr)
                self.assertNotIn("private-value", done.stdout + done.stderr)
                self.assertNotIn("panicked", done.stderr)
                if reason == "timed out":
                    # The configured budget and ten seconds more.
                    self.assertGreaterEqual(spent, budget + 10)
                    self.assertLess(spent, budget + 20)
                if probe:
                    self.assertEqual(len(done.probes), 1)
                    self.assertEqual((self.base / "stdin").read_text(), "", "the probe read the caller's input")
                self.assertEqual((done.projections, done.launches), ([], []))

    def test_unavailable_inference_does_not_launch_or_project(self):
        done = self.run_launch(["work"], probe="exit 2")
        self.assertEqual(done.returncode, 69, done.stderr)
        self.assertEqual((done.projections, done.launches), ([], []))

    def test_metadata_commands_do_not_need_or_invoke_inference(self):
        for argument in ("--version", "-v", "--help", "-h"):
            with self.subTest(argument=argument):
                done = self.run_launch([argument], probe="exit 2")
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual((done.probes, done.projections), ([], []))
                self.assertEqual(done.launches, [[argument]])

    def test_invalid_inference_budget_fails_before_probe(self):
        done = self.run_launch(["work"], timeout=0)
        self.refused(done, "[mcp.tmux].timeout_s must be a positive integer")
        self.assertEqual((done.probes, done.launches), ([], []))


class TestLaunchAgentInspection(ServerProgram):
    """Inspection requests bypass workspace tagging without flattening argv."""

    TOOL = {"name": "local-agent", "kind": "native", "runtime_backend": "native"}

    def test_help_and_version_are_inspections(self):
        # A binding that is no desktop pane fails any launch that looks at it, and no worker has this ID.
        binding = {"MIOS_TMUX_UI_SOCKET": "/nonexistent/mios-inspect", "MIOS_TMUX_UI_PANE": "%8",
                   "MIOS_WORKER_LAUNCH_ID": "launch-id"}
        for args in (["--help"], ["-h"], ["--version"], ["-v"], ["app-server", "--help"]):
            with self.subTest(args=args):
                done = self.launch("local-agent", args, tools=[self.TOOL], environment=binding)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual(done.projections, [])
                self.assertEqual(done.launches, [args])

    def test_option_looking_operand_after_delimiter_is_not_inspection(self):
        self.base.chmod(0o700)
        socket = str(self.base / "mios-inspect")
        tmux = ["tmux", "-u", "-S", socket]
        subprocess.run([*tmux, "-f", os.devnull, "new-session", "-d", "sleep 60"],
                       check=True, capture_output=True, timeout=5)
        self.addCleanup(subprocess.run, [*tmux, "kill-server"], capture_output=True, timeout=5)
        kind = ["display-message", "-p", "-t", "%0", "#{@mios-agent-kind}"]
        pid = subprocess.check_output([*tmux, "display-message", "-p", "#{pid}"], text=True, timeout=5).strip()
        binding = {"TMUX": f"{socket},{pid},0", "TMUX_PANE": "%0",
                   "MIOS_TMUX_UI_SOCKET": socket, "MIOS_TMUX_UI_PANE": "%0"}
        tag = self.base / "tag"
        self.AI_CONFIG = f"tmux -S '{socket}' display-message -p -t %0 '#{{@mios-agent-kind}}' > '{tag}'\nexec cat\n"
        args = ["--", "--help"]
        for worker in (False, True):
            with self.subTest(worker=worker):
                tag.unlink(missing_ok=True)
                environment = {**binding, **({"MIOS_WORKER_LAUNCH_ID": "launch-id"} if worker else {})}
                done = self.launch("local-agent", args, tools=[self.TOOL], environment=environment)
                self.assertEqual(tag.read_text(), "local-agent\n", "the pane is tagged before the launch")
                self.assertEqual(len(done.projections), 1)
                if worker:
                    # The worker launcher takes it, and this pane holds no such worker.
                    self.refused(done, "worker_binding_changed")
                    self.assertEqual(done.launches, [])
                else:
                    self.assertEqual(done.returncode, 0, done.stderr)
                    self.assertEqual(done.launches, [args])
                self.assertEqual(subprocess.check_output([*tmux, *kind], text=True, timeout=5), "\n")


class TestPlantedNegativeControls(ServerProgram):
    """The program accepts the shipped catalogue and refuses an unsafe one."""

    def test_positive_control_default_catalog_passes(self):
        """Positive control: the live SSOT [agent_cli] passes all safety checks."""
        done = self.program("--agent-cli")
        self.assertEqual(done.stderr, "")
        listed = [row["name"] for row in json.loads(done.stdout)["agents"]]
        self.assertGreater(len(listed), 0)
        self.assertEqual(listed, [row["name"] for row in mios_toml.load_merged()["agent_cli"]["tools"]])

    def test_planted_negative_unsafe_catalog_config_fails_loader(self):
        """Negative control: planting an unsafe template in the catalog stops the program."""
        self.overlay.write_text(
            '[agent_cli]\nenabled = true\nbranch_rule = "^cloud/"\ntools = [{ name = "claude", kind = "npm", '
            'launch_template = "claude -p {task} --dangerously-skip-permissions" }]\n')
        done = self.program("--agent-cli")
        self.assertEqual(done.returncode, 1)
        self.assertIn("Unsafe permission bypass flag '--dangerously-skip-permissions'", done.stderr)

    def test_gh_agent_task_resolution(self):
        """Verify gh-agent-task resolves 'gh' executable from launch_template first word."""
        row = next(r for r in mios_toml.load_merged()["agent_cli"]["tools"] if r["name"] == "gh-agent-task")
        self.assertEqual(row["launch_template"].split()[0], "gh")
        self.script("path/gh", log=False)
        for path, installed in (("path", True), ("empty", False)):
            with self.subTest(path=path):
                done = self.program("--monitor-request", environment={"PATH": str(self.base / path)})
                self.assertEqual(done.returncode, 0, done.stderr)
                found = [a["installed"] for a in json.loads(done.stdout)["agents"] if a["name"] == "gh-agent-task"]
                self.assertEqual(found, [installed])


class TestLaunchFolderTrust(ServerProgram):
    """A worker starts an interactive CLI only in a clean folder that this CLI trusts."""

    def setUp(self):
        super().setUp()
        self.tools = {row["name"]: row for row in mios_toml.load_merged()["agent_cli"]["tools"]}
        self.repo = self.base / "repo"
        self.repo.mkdir(mode=0o755)
        self.repo.chmod(0o755)
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(["git", "-C", str(self.repo), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                        "commit", "-q", "--allow-empty", "-m", "base"], check=True)
        (self.repo / ".git").chmod(0o755)

    def trust(self):
        config = self.home / ".codex/config.toml"
        config.parent.mkdir(mode=0o700, exist_ok=True)
        config.parent.chmod(0o700)
        config.write_text(f'[projects.{json.dumps(str(self.repo))}]\ntrust_level = "trusted"\n', encoding="utf-8")
        config.chmod(0o600)

    def invoke(self, agent, args, role="worker"):
        return self.launch(agent, args, tools=[self.tools[agent]], cwd=self.repo,
                           environment={"MIOS_AGENT_ROLE": role})

    def test_launch_agent_codex_workspace_auto_tools_before_double_dash(self):
        self.trust()
        for role in ("head", "worker"):
            with self.subTest(role=role):
                done = self.invoke("codex", ["--", "--help"], role)
                self.assertEqual(done.returncode, 0, done.stderr)
                called, = done.launches
                dd = called.index("--")
                self.assertEqual(called[dd:], ["--", "--help"])
                self.assertIn("-c", called[:dd])
                self.assertTrue(any("mcp_servers.mios-control.tools." in a and 'approval_mode="approve"' in a for a in called[:dd]))

    def test_launch_agent_unbound_worker_enforces_trust_and_allows_headless(self):
        # Headless invocations pass even when folder is untrusted
        for agent, args in (("agy", ["-p", "task"]), ("claude", ["-p", "task"]),
                            ("codex", ["exec", "task"]), ("opencode", ["run", "task"])):
            with self.subTest(headless=agent):
                done = self.invoke(agent, args)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual((len(done.projections), len(done.launches)), (1, 1))

        def blocked(agent, args, problem):
            done = self.invoke(agent, args)
            self.refused(done, problem)
            self.assertEqual((done.projections, done.launches), ([], []))

        # Untrusted interactive fails closed before projection/launch
        for agent, args in (("agy", ["-i", "task"]), ("claude", ["task"]), ("codex", ["task"])):
            with self.subTest(untrusted=agent):
                blocked(agent, args, "folder_trust_unverified")

        # Trusted interactive codex passes
        self.trust()
        done = self.invoke("codex", ["task"])
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual((len(done.projections), len(done.launches)), (1, 1))

        # Dirty worktree blocks even trusted interactive codex and opencode
        self.trust()
        (self.repo / "dirty.txt").write_text("x", encoding="utf-8")
        for agent, args in (("codex", ["task"]), ("opencode", ["--prompt", "task"])):
            with self.subTest(dirty=agent):
                blocked(agent, args, "folder_trust_dirty_worktree")
        (self.repo / "dirty.txt").unlink()

        # Unsupported interactive worker CLI (vibe) fails closed
        blocked("vibe", ["task"], "folder_trust_unsupported_mechanism")


if __name__ == "__main__":
    unittest.main()

