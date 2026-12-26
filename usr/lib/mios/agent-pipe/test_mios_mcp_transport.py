#!/usr/bin/env python3
# AI-hint: Checks the SDK-backed MCP transport adapters and secret-safe header rendering.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""The SDK owns wire framing; these checks cover only MiOS adapter behavior."""
import asyncio
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_mcp_transport as transport
import bench_mios_mcp_transport as mcp_beside


class _Model:
    def __init__(self, **values):
        self.values = values

    def model_dump(self, **_kwargs):
        return self.values


class _SDK:
    enters = 0
    exits = 0

    def __init__(self, _target, **_kwargs):
        self.protocol_version = "2026-07-28"
        self.server_info = _Model(name="fixture", version="1")

    async def __aenter__(self):
        type(self).enters += 1
        return self

    async def __aexit__(self, *_args):
        type(self).exits += 1

    async def list_tools(self, *, cursor=None):
        return _Model(tools=[{"name": "query", "inputSchema": {"type": "object"}}], nextCursor=cursor)

    async def call_tool(self, name, arguments, read_timeout_seconds=None):
        return _Model(content=[{"type": "text", "text": name}], isError=False)


class TransportTests(unittest.TestCase):
    def setUp(self):
        _SDK.enters = _SDK.exits = 0

    def test_header_templates_expand_without_mutating_source(self):
        os.environ["MIOS_TEST_TOKEN"] = "secret"
        source = {"Authorization": "Bearer ${MIOS_TEST_TOKEN}"}
        try:
            self.assertEqual(transport._mcp_render_headers(source), {"Authorization": "Bearer secret"})
            self.assertEqual(source["Authorization"], "Bearer ${MIOS_TEST_TOKEN}")
        finally:
            os.environ.pop("MIOS_TEST_TOKEN", None)

    def test_stdio_sdk_client_reuses_session_and_maps_results(self):
        async def check():
            with patch.object(transport, "Client", _SDK):
                client = transport._McpStdioClient("fixture", "python", ["server.py"])
                self.assertEqual((await client.initialize())["protocolVersion"], "2026-07-28")
                self.assertEqual((await client.initialize())["serverInfo"]["name"], "fixture")
                self.assertEqual(_SDK.enters, 1)
                self.assertEqual((await client.list_tools())["result"]["tools"][0]["name"], "query")
                self.assertEqual((await client.call_tool("query", {}))["result"]["content"][0]["text"], "query")
                await client.close()
                self.assertEqual(_SDK.exits, 1)
        asyncio.run(check())

    def test_unsupported_compatibility_method_returns_error(self):
        async def check():
            with patch.object(transport, "Client", _SDK):
                client = transport._McpStdioClient("fixture", "python")
                try:
                    result = await client._rpc("made-up/method")
                    self.assertEqual(result["error"]["code"], -32601)
                finally:
                    await client.close()
        asyncio.run(check())


def test_phase_metrics_use_fixed_redacted_labels_and_can_be_disabled():
    async def run():
        clients = [
            transport._McpHttpClient("private-peer", "http://private-url"),
            transport._McpHttpClient("private-peer", "http://private-url", transport="sse"),
            transport._McpStdioClient("private-peer", "private-command", [], {}),
        ]
        for client in clients:
            client._inited = True
            client._sdk = _SDK(None)
            assert "result" in await client.list_tools("private-cursor")
            assert "result" in await client.call_tool("private-tool", {"private-key": "private-value"})

    with patch.object(transport, "_PHASE_METRICS", {}):
        with patch.object(transport, "_PHASE_METRICS_ENABLED", False):
            asyncio.run(run())
        assert not transport._phase_metrics_snapshot()["histograms"]
        with patch.object(transport, "_PHASE_METRICS_ENABLED", True):
            asyncio.run(run())
        data = transport._phase_metrics_snapshot()
        histograms = data["histograms"]
        assert len(histograms) == 24
        assert {key[0] for key in histograms} == {"http", "sse", "stdio"}
        assert all(sum(buckets) == 1 for buckets in histograms.values())
        assert "private" not in str(data)


def test_phase_metrics_cancellation_does_not_retry():
    class Cancelled(_SDK):
        count = 0
        async def call_tool(self, *_args, **_kwargs):
            self.count += 1
            raise asyncio.CancelledError

    async def run():
        client = transport._McpHttpClient("peer", "http://fixture")
        client._inited, client._sdk = True, Cancelled(None)
        try:
            await client.call_tool("query", {})
        except asyncio.CancelledError:
            assert client._sdk.count == 1
        else:
            raise AssertionError("the adapter swallowed cancellation")

    with patch.object(transport, "_PHASE_METRICS", {}):
        with patch.object(transport, "_PHASE_METRICS_ENABLED", True):
            asyncio.run(run())
        data = transport._phase_metrics_snapshot()["histograms"]
        assert ("http", "call", "warm", "cancelled_wait", "total") in data

class TestMcpBesideParity(unittest.TestCase):
    def test_positive_typed_parity_with_named_volatile_fields(self):
        py_ans = {
            "result": {
                "score": 0.25,
                "count": 3,
                "ok": True,
                "timestamp": "2026-12-25T15:00:00Z",
                "pid": 1001,
                "uptime_s": 12.34,
                "request_id": "550e8400-e29b-41d4-a716-446655440000",
            }
        }
        rs_ans = {
            "result": {
                "score": 0.25,
                "count": 3,
                "ok": True,
                "timestamp": "2026-12-25T15:05:00Z",
                "pid": 2002,
                "uptime_s": 99.88,
                "request_id": "11111111-2222-3333-4444-555555555555",
            }
        }
        same, reason = mcp_beside.compare_pair(py_ans, rs_ans)
        self.assertTrue(same, f"expected parity, got reason={reason}")
        self.assertEqual(reason, "same")

    def test_negative_numeric_drift_is_not_masked(self):
        """Synthetic negative control 1: 0.25 vs 9.75 must NOT collapse under decimal masking."""
        py_ans = {"result": {"score": 0.25}}
        rs_ans = {"result": {"score": 9.75}}
        same, reason = mcp_beside.compare_pair(py_ans, rs_ans)
        self.assertFalse(same, "0.25 vs 9.75 must fail parity")
        self.assertEqual(reason, "differs")

        for lhs, rhs in [(True, 1), (1, 1.0), ("{}", {}), ("2025-01-01T00:00:00Z", "2026-01-01T00:00:00Z")]:
            self.assertFalse(mcp_beside.compare_pair({"result": {"x": lhs}}, {"result": {"x": rhs}})[0])

        # Also check JSON-in-text MCP content blocks
        py_text = {"result": {"content": [{"type": "text", "text": '{"ratio": 0.25}'}]}}
        rs_text = {"result": {"content": [{"type": "text", "text": '{"ratio": 9.75}'}]}}
        same_t, reason_t = mcp_beside.compare_pair(py_text, rs_text)
        self.assertFalse(same_t, "JSON-in-text 0.25 vs 9.75 must fail parity")
        self.assertEqual(reason_t, "differs")

    def test_negative_matching_transport_failure_sentinels_rejected(self):
        """Synthetic negative control 2: matching transport-failure sentinels must NEVER pass as parity."""
        sentinels = [
            {"__transport_error__": "server_ended", "server ended": 1},
            {"__transport_error__": "timeout", "no answer within seconds": 60},
            {"__transport_error__": "not_json", "not JSON on stdout": "boom"},
            {"server ended": 1},
            {"no answer within seconds": 60},
        ]
        for sentinel in sentinels:
            same, reason = mcp_beside.compare_pair(dict(sentinel), dict(sentinel))
            self.assertFalse(same, f"matching sentinel {sentinel!r} must be rejected")
            self.assertEqual(reason, "transport_failure")

    def test_multi_sample_pss_summary_and_separate_timings(self):
        summary = mcp_beside.summarize_pss([12.0, 14.5, 13.0, 18.2, 14.0])
        self.assertEqual(summary["count"], 5)
        self.assertEqual(summary["median_mb"], 14.0)
        self.assertEqual(summary["max_mb"], 18.2)
        self.assertEqual(len(summary["samples_mb"]), 5)

    def test_negative_matching_error_on_required_success_method_rejected(self):
        """Synthetic negative control 3: matching JSON-RPC error or MCP isError=True
        on a required-success method must NOT pass as parity."""
        rpc_err = {"error": {"code": -32603, "message": "internal error"}}
        same_rpc, reason_rpc = mcp_beside.compare_pair(dict(rpc_err), dict(rpc_err), expected="success")
        self.assertFalse(same_rpc, "matching JSON-RPC error on required-success must fail")
        self.assertEqual(reason_rpc, "unexpected_error")

        mcp_err = {"result": {"isError": True, "content": [{"type": "text", "text": "boom"}]}}
        same_mcp, reason_mcp = mcp_beside.compare_pair(dict(mcp_err), dict(mcp_err), expected="success")
        self.assertFalse(same_mcp, "matching MCP isError=True on required-success must fail")
        self.assertEqual(reason_mcp, "unexpected_error")

    def test_negative_equal_success_on_expected_negative_method_rejected(self):
        """Synthetic negative control 4: equal success replies on an expected-negative
        method (e.g. no_such_tool / no/such/method) must NOT pass as parity."""
        ok_reply = {"result": {"content": [{"type": "text", "text": "ok"}], "isError": False}}
        same, reason = mcp_beside.compare_pair(dict(ok_reply), dict(ok_reply), expected="error")
        self.assertFalse(same, "equal success on expected-negative method must fail")
        self.assertEqual(reason, "unexpected_success")

    def test_positive_expected_negative_method_accepts_matching_error(self):
        rpc_err = {"error": {"code": -32601, "message": "Method not found"}}
        same, reason = mcp_beside.compare_pair(dict(rpc_err), dict(rpc_err), expected="error")
        self.assertTrue(same, f"matching error on expected-negative should pass, got {reason}")
        self.assertTrue(mcp_beside.compare_pair(rpc_err, rpc_err, "method_missing")[0])
        internal = {"error": {"code": -32603}}
        self.assertFalse(mcp_beside.compare_pair(internal, internal, "method_missing")[0])
        offline = {"result": {"isError": True, "content": [{"text": "agent-pipe unreachable"}]}}
        self.assertFalse(mcp_beside.compare_pair(offline, offline, "error")[0])
        self.assertEqual(reason, "same")

        mcp_err = {"result": {"isError": True, "content": [{"type": "text", "text": "unknown tool"}]}}
        same_m, reason_m = mcp_beside.compare_pair(dict(mcp_err), dict(mcp_err), expected="error")
        self.assertTrue(same_m, f"matching MCP isError=True on expected-negative should pass, got {reason_m}")
        self.assertEqual(reason_m, "same")


def load_tests(loader, standard_tests, pattern):
    cases = [unittest.FunctionTestCase(value) for name, value in sorted(globals().items())
             if name.startswith("test_") and callable(value)]
    return unittest.TestSuite([standard_tests, *cases])


if __name__ == "__main__":
    unittest.main(verbosity=2)
