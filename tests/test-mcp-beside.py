#!/usr/bin/env python3
# AI-hint: Positive and synthetic negative control tests for tools/mcp-beside.py typed parity, transport failure rejection, and timing/PSS metrics (MCP-BESIDE-PARITY).
# AI-doc: usr/share/doc/mios/manual/tests.md
from __future__ import annotations

import importlib.util
import os
import sys
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_MOD_PATH = os.path.join(_ROOT, "tools", "mcp-beside.py")

_SPEC = importlib.util.spec_from_file_location("mcp_beside", _MOD_PATH)
assert _SPEC is not None and _SPEC.loader is not None
mcp_beside = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(mcp_beside)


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
        self.assertEqual(reason, "same")

        mcp_err = {"result": {"isError": True, "content": [{"type": "text", "text": "unknown tool"}]}}
        same_m, reason_m = mcp_beside.compare_pair(dict(mcp_err), dict(mcp_err), expected="error")
        self.assertTrue(same_m, f"matching MCP isError=True on expected-negative should pass, got {reason_m}")
        self.assertEqual(reason_m, "same")


if __name__ == "__main__":
    unittest.main()
