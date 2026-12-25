#!/usr/bin/env python3
# AI-hint: Tests of what Python still uses of mios_mcp_federation: finding the MCP servers of a tailnet, and the monitor's child process that reads the agent overview. The federation itself is Rust and tested there.
# AI-related: usr/lib/mios/mios_mcp_federation.py, .devcontainer/boot-mios-systems.sh, usr/libexec/mios/mios-mon.py, tools/native/mios-agent-relay/src/front/federation.rs

import asyncio
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "usr/lib/mios"))
import mios_mcp_federation as fed  # noqa: E402


class TailnetDiscoveryTests(unittest.TestCase):
    """Two-sided controls for Tailscale CGNAT MCP upstream discovery and SSRF validation."""

    def test_positive_discovers_online_tailnet_blade_peers(self):
        sample = {
            "Peer": {
                "nodekey:1": {
                    "HostName": "mios-blade-01",
                    "DNSName": "mios-blade-01.tailnet.ts.net.",
                    "Online": True,
                    "TailscaleIPs": ["100.64.0.124", "fd7a:115c:a1e0::1"],
                }
            }
        }
        peers = fed.discover_tailnet_upstreams(port=8770, status_json=sample)
        self.assertEqual(len(peers), 1)
        self.assertEqual(peers[0]["name"], "mios_blade_01")
        self.assertEqual(peers[0]["url"], "http://100.64.0.124:8770/mcp")
        self.assertEqual(peers[0]["namespace"], "remote__mios_blade_01__")

        class _Resp:
            def __init__(self, body: dict):
                self._raw = json.dumps(body).encode("utf-8")

            def read(self):
                return self._raw

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        def fake_opener(req, timeout=5.0):
            req_body = json.loads(req.data.decode("utf-8"))
            if req_body["method"] == "tools/list":
                return _Resp({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "tools": [
                            {"name": "", "description": "Empty tool name must be ignored"},
                            {"name": "mios_agent_send", "description": "Send message to Blade agent"},
                            {"name": "mios_agent_list", "description": "List Blade agents"},
                        ]
                    },
                })
            if req_body["method"] == "tools/call":
                return _Resp({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "delivered": True,
                        "tool": req_body["params"]["name"],
                        "arguments": req_body["params"]["arguments"],
                    },
                })
            raise AssertionError(f"Unexpected JSON-RPC method: {req_body}")

        tools = fed.discover_federated_tools(status_json=sample, opener=fake_opener)
        self.assertEqual(
            [t["name"] for t in tools],
            ["remote__mios_blade_01__mios_agent_send", "remote__mios_blade_01__mios_agent_list"],
        )
        res = fed.call_federated_tool(
            "remote__mios_blade_01__mios_agent_send",
            {"recipient": "blade-agy", "message": "sync"},
            upstreams=peers,
            opener=fake_opener,
        )
        self.assertTrue(res["delivered"])
        self.assertEqual(res["tool"], "mios_agent_send")

    def test_negative_rejects_offline_loopback_metadata_and_rfc1918_peers(self):
        sample = {
            "Peer": {
                "offline": {
                    "HostName": "mios-blade-offline",
                    "Online": False,
                    "TailscaleIPs": ["100.64.0.125"],
                },
                "loopback": {
                    "HostName": "spoof-local",
                    "Online": True,
                    "TailscaleIPs": ["127.0.0.1"],
                },
                "metadata": {
                    "HostName": "spoof-meta",
                    "Online": True,
                    "TailscaleIPs": ["169.254.169.254"],
                },
                "rfc1918": {
                    "HostName": "lan-only",
                    "Online": True,
                    "TailscaleIPs": ["192.168.1.50"],
                },
            }
        }
        peers = fed.discover_tailnet_upstreams(port=8770, status_json=sample)
        self.assertEqual(peers, [])
        for bad_url in (
            "http://127.0.0.1:8770/mcp",
            "http://localhost:8770/mcp",
            "http://169.254.169.254:8770/mcp",
            "http://192.168.1.10:8770/mcp",
            "ftp://100.64.0.1:8770/mcp",
        ):
            with self.assertRaises(ValueError, msg=bad_url):
                fed.validate_upstream_url(bad_url, allow_private=False)
        with self.assertRaises(ValueError):
            fed.call_federated_tool("mios_agent_send", {}, upstreams=[])
        with self.assertRaises(LookupError):
            fed.call_federated_tool("remote__absent_blade__mios_agent_send", {}, upstreams=[])


class ObservationProcessTests(unittest.IsolatedAsyncioTestCase):
    async def test_ui_observation_process_keeps_remote_rows_and_degrades_on_stream_loss(self):
        local={"agents":[{"agent_id":"local","source":"local-relay","online":True}],
               "messages":[],"panes":[],"sessions":[],"subagents":[],"errors":[],
               "sources":[{"source":"local-relay","state":"ready"}]}
        frame={**local,"agents":[*local["agents"],{"agent_id":"system","source":"system/root-relay","online":True}],
               "sources":[*local["sources"],{"source":"system","state":"ready"}]}
        program="import sys,time;print("+repr(json.dumps(frame))+",flush=True);time.sleep(30)"
        inventory=fed.AgentObservationProcess([sys.executable,"-I","-c",program],65536)
        inventory.start_background()
        try:
            for _ in range(100):
                if inventory.state=="ready":break
                await asyncio.sleep(.01)
            result=inventory.snapshot(local)
            self.assertEqual([row["agent_id"] for row in result["agents"]],["local","system"])
            self.assertEqual(result["online_total"],2)
            inventory.process.terminate()
            await asyncio.wait_for(inventory.task,5)
            result=inventory.snapshot(local)
            self.assertEqual(result["online_total"],1)
            self.assertTrue(result["agents"][1]["stale"])
            self.assertEqual(result["sources"][1]["state"],"unavailable")
            self.assertTrue(result["errors"])
        finally:await inventory.close()

    async def test_ui_observation_process_rejects_invalid_or_oversized_frames(self):
        for frame in ("{}", "x"*2048):
            inventory=fed.AgentObservationProcess([sys.executable,"-I","-c","print("+repr(frame)+")"],1024)
            inventory.start_background()
            await asyncio.wait_for(inventory.task,5)
            self.assertEqual(inventory.state,"unavailable")
            self.assertIsNone(inventory.latest)


if __name__ == "__main__":
    unittest.main(verbosity=2)
