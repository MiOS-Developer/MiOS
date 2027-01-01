#!/usr/bin/env python3
# AI-hint: Loopback round-trip self-test for FED-CONSUME A2A and MCP client halves (task_22).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py, usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py, usr/lib/mios/agent-pipe/mios_pipe/federation/http_caps.py
"""Real loopback self-test verifying A2A Message->Task->Artifact and MCP tools/list + tools/call."""
from __future__ import annotations

import asyncio
import json
import os
import sys
import threading
import types
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httpx

_PIPE_DIR = os.path.dirname(os.path.abspath(__file__))
if _PIPE_DIR not in sys.path:
    sys.path.insert(0, _PIPE_DIR)

os.environ.setdefault("MIOS_DB_AUTHORITATIVE", "0")

from mios_pipe.federation import a2a_client as ac  # noqa: E402
from mios_pipe.transport import mcp_gateway as mg  # noqa: E402


def _make_loopback_handler(seen: dict):
    class _Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):  # noqa: A002
            pass

        def _send_json(self, code: int, payload: dict, extra_headers: dict | None = None):
            raw = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            if extra_headers:
                for k, v in extra_headers.items():
                    self.send_header(k, v)
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            if self.path in ("/.well-known/agent.json", "/.well-known/agent-card.json"):
                port = self.server.server_port
                self._send_json(200, {
                    "name": "loopback-peer",
                    "url": f"http://127.0.0.1:{port}",
                    "protocolVersion": "1.0",
                    "skills": [{"id": "echo", "name": "Echo", "description": "Loopback echo skill"}],
                })
                return
            self._send_json(404, {"error": "not found"})

        def do_DELETE(self):
            self.send_response(200)
            self.send_header("Connection", "close")
            self.end_headers()

        def do_POST(self):
            n = int(self.headers.get("Content-Length") or "0")
            body = json.loads(self.rfile.read(n).decode("utf-8")) if n else {}
            if self.path == "/a2a":
                seen["a2a_methods"].append(body.get("method"))
                if body.get("method") == "message/send":
                    parts = (((body.get("params") or {}).get("message") or {}).get("parts")) or []
                    in_text = "".join(str(p.get("text") or "") for p in parts if isinstance(p, dict))
                    self._send_json(200, {
                        "jsonrpc": "2.0",
                        "id": body.get("id"),
                        "result": {
                            "task": {
                                "id": "task-loop-1",
                                "status": {"state": "completed"},
                                "artifacts": [{"parts": [{"text": f"artifact:{in_text}"}]}],
                            }
                        },
                    })
                    return
                self._send_json(400, {"jsonrpc": "2.0", "id": body.get("id"), "error": {"code": -32601, "message": "method not found"}})
                return

            if self.path == "/mcp":
                method = body.get("method")
                seen["mcp_methods"].append(method)
                if method == "initialize":
                    req_ver = ((body.get("params") or {}).get("protocolVersion")) or "2025-06-18"
                    self._send_json(200, {
                        "jsonrpc": "2.0",
                        "id": body.get("id"),
                        "result": {
                            "protocolVersion": req_ver,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "loopback-mcp", "version": "1.0.0"},
                        },
                    }, {"Mcp-Session-Id": "loop-sess-1"})
                    return
                if method == "notifications/initialized":
                    self.send_response(202)
                    self.send_header("Connection", "close")
                    self.end_headers()
                    return
                if method == "tools/list":
                    self._send_json(200, {
                        "jsonrpc": "2.0",
                        "id": body.get("id"),
                        "result": {
                            "resultType": "complete",
                            "cacheScope": "private",
                            "ttlMs": 60000,
                            "tools": [{
                                "name": "ping_peer",
                                "description": "Echo back a loopback ping",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"msg": {"type": "string"}},
                                    "required": ["msg"],
                                },
                            }],
                        },
                    })
                    return
                if method == "tools/call":
                    params = body.get("params") or {}
                    tname = params.get("name")
                    targs = params.get("arguments") or {}
                    self._send_json(200, {
                        "jsonrpc": "2.0",
                        "id": body.get("id"),
                        "result": {
                            "resultType": "complete",
                            "content": [{"type": "text", "text": f"pong:{tname}:{targs.get('msg', '')}"}],
                            "isError": False,
                        },
                    })
                    return
                self._send_json(400, {"jsonrpc": "2.0", "id": body.get("id"), "error": {"code": -32601, "message": "unknown mcp method"}})
                return

            self._send_json(404, {"error": "not found"})

    return _Handler


class TestFedConsumeLoopback(unittest.TestCase):
    def setUp(self):
        self.seen = {"a2a_methods": [], "mcp_methods": []}
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), _make_loopback_handler(self.seen))
        self.port = self.srv.server_port
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.thread.join(timeout=5)

    def test_a2a_loopback_message_task_artifact_and_negative_controls(self):
        async def _run():
            peers: dict = {}
            skills: dict = {}
            lock = asyncio.Lock()
            async with httpx.AsyncClient(timeout=5.0) as client:
                async def _get_client():
                    return client

                ac.configure(
                    a2a_peers=peers,
                    a2a_peer_skills=skills,
                    a2a_peers_lock=lock,
                    a2a_self_id="self-loop",
                    a2a_reputation=types.SimpleNamespace(record=lambda *_a, **_k: None, attestation=lambda *_a, **_k: None),
                    get_client=_get_client,
                    payload_semantic_frame=False,
                )
                await ac._a2a_probe_peer({
                    "id": "loop-a2a",
                    "url": f"http://127.0.0.1:{self.port}",
                    "enabled": True,
                })
                self.assertEqual(peers["loop-a2a"]["status"], "ready", peers["loop-a2a"])
                self.assertEqual(peers["loop-a2a"]["agent_name"], "loopback-peer")

                env = await ac._a2a_send_message_to_peer("loop-a2a", "hello-fed", timeout_s=5.0)
                self.assertNotIn("error", env, env)
                self.assertEqual(env.get("id"), "task-loop-1")
                self.assertEqual(ac._a2a_extract_text(env), "artifact:hello-fed")
                self.assertIn("message/send", self.seen["a2a_methods"])

                # Negative control: unknown peer fails closed.
                miss = await ac._a2a_send_message_to_peer("no-such-peer", "x", timeout_s=2.0)
                self.assertIn("error", miss)

                # Negative control: unreachable peer fails closed without hanging.
                def _refuse(_req):
                    raise httpx.ConnectError("connection refused")
                async with httpx.AsyncClient(transport=httpx.MockTransport(_refuse)) as dead_client:
                    async def _get_dead():
                        return dead_client
                    ac.configure(get_client=_get_dead)
                    await ac._a2a_probe_peer({
                        "id": "dead-a2a",
                        "url": "http://127.0.0.1:1",
                        "enabled": True,
                    })
                    self.assertEqual(peers["dead-a2a"]["status"], "card-fetch-failed")
                    dead_res = await ac._a2a_send_message_to_peer("dead-a2a", "x", timeout_s=1.0)
                    self.assertIn("error", dead_res)

        asyncio.run(_run())

    def test_mcp_loopback_tools_list_openai_projection_and_tools_call(self):
        orig_servers = dict(mg._MCP_CLIENT_SERVERS)
        orig_tools_ref = mg._MCP_CLIENT_TOOLS
        orig_lock_ref = mg._MCP_CLIENT_LOCK
        orig_clients = dict(mg._MCP_HTTP_CLIENTS)

        async def _run():
            mg._MCP_CLIENT_SERVERS.clear()
            tools_reg: dict = {}
            mg.configure(mcp_client_tools=tools_reg, mcp_client_lock=asyncio.Lock())
            mg._MCP_HTTP_CLIENTS.clear()
            try:
                await mg._mcp_probe_server({
                    "id": "loop",
                    "url": f"http://127.0.0.1:{self.port}/mcp",
                    "transport": "streamable-http",
                    "enabled": True,
                })
                st = mg._MCP_CLIENT_SERVERS.get("loop") or {}
                if st.get("status") != "ready":
                    dbg = await asyncio.wait_for(mg._MCP_HTTP_CLIENTS["loop"].list_tools(), timeout=3.0)
                    self.fail(f"st={st} list_tools={dbg} seen={self.seen}")
                self.assertIn("mcp.loop.ping_peer", tools_reg)

                roster = mg.McpGateway().get_openai_tools()
                names = [t.get("function", {}).get("name") for t in roster]
                self.assertTrue(any("ping_peer" in (n or "") for n in names), roster)

                call_res = await mg._mcp_call_tool("mcp.loop.ping_peer", {"msg": "ok"}, timeout_s=5.0)
                self.assertNotIn("error", call_res, call_res)
                content = call_res.get("content") or []
                self.assertEqual(content[0]["text"], "pong:ping_peer:ok")

                # Negative control: unregistered MCP tool fails closed.
                bad = await mg._mcp_call_tool("mcp.loop.does_not_exist", {}, timeout_s=2.0)
                self.assertIn("error", bad)

                self.assertIn("tools/list", self.seen["mcp_methods"])
                self.assertIn("tools/call", self.seen["mcp_methods"])
            finally:
                for cli in list(mg._MCP_HTTP_CLIENTS.values()):
                    try:
                        await cli.close()
                    except Exception:
                        pass
                mg._MCP_CLIENT_SERVERS.clear()
                mg._MCP_CLIENT_SERVERS.update(orig_servers)
                mg.configure(mcp_client_tools=orig_tools_ref, mcp_client_lock=orig_lock_ref)
                mg._MCP_HTTP_CLIENTS.clear()
                mg._MCP_HTTP_CLIENTS.update(orig_clients)

        asyncio.run(_run())


if __name__ == "__main__":
    unittest.main()
