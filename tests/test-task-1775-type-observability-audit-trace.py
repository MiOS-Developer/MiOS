#!/usr/bin/env python3
# AI-hint: Task 1775: audit/trace/cost records are pydantic models whose model_dump() is byte-identical to the historical ad-hoc dict JSON (golden below).
"""Task 1775: audit/trace/cost records are pydantic models whose model_dump()
is byte-identical to the historical ad-hoc dict JSON (golden below)."""
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))

from mios_pipe.observability import audit, cost, trace  # noqa: E402

G_LOCAL = '{"lane": "a", "energy_wh": 1.2003, "usd": 0.00024, "tokens": 15, "elapsed_s": 12.346, "remote": false}'
G_REMOTE = '{"lane": "r", "energy_wh": 0.0, "usd": 0.0045, "tokens": 1500, "elapsed_s": 1.0, "remote": true}'
G_SPAN = '{"trace_id": "t1", "span_id": "s1", "parent_id": "", "name": "root", "status": "ok", "error": "", "ts": 1000.123, "duration_ms": 12.346, "attrs": {"k": 1}}'
G_AUDIT = '{"source": "x", "kind": "k", "severity": "info", "summary": "s", "payload": {"a": 1}, "id": 7, "chain_seq": 5, "prev_hash": "' + "ab" * 32 + '", "chain_hash": "cd8c0b6e7621c2e588ab0de1b868394f903432ada4f7cd2ff862ad0d76f58f1d"}'


def span():
    s = trace.Span("t1", "s1", "", "root", {"k": 1})
    s._t0_wall, s._t0_perf, s._t1_perf = 1000.12345, 0.0, 0.0123456
    s.ended, s.status = True, "ok"
    return s


class T(unittest.TestCase):
    def test_models_exist(self):
        from mios_pipe.observability import events
        for n in ("AuditEvent", "TraceSpan", "CostRecord"):
            self.assertTrue(hasattr(events, n), n)

    def test_cost_golden(self):
        m = cost.CostModel(gpu_watts=350, usd_per_kwh=0.2, remote_usd_per_mtok=3)
        self.assertEqual(json.dumps(m.estimate(lane="a", elapsed_s=12.3456, prompt_tokens=10, completion_tokens=5)), G_LOCAL)
        self.assertEqual(json.dumps(m.estimate(lane="r", elapsed_s=1, prompt_tokens=1000, completion_tokens=500, is_remote=True)), G_REMOTE)

    def test_trace_golden(self):
        self.assertEqual(json.dumps(span().to_dict()), G_SPAN)

    def test_audit_golden_and_chain_verifies(self):
        c = audit.EventChainer()
        c.seed(4, "ab" * 32)
        out = c.stamp({"source": "x", "kind": "k", "severity": "info", "summary": "s", "payload": {"a": 1}, "id": 7})
        self.assertEqual(json.dumps(out), G_AUDIT)

    def test_schema_rejects_bad_records(self):
        from pydantic import ValidationError
        from mios_pipe.observability.events import AuditEvent, CostRecord, TraceSpan
        with self.assertRaises(ValidationError):
            CostRecord(lane="a", energy_wh=1.0, usd=0.0, tokens="x", elapsed_s=0.0, remote=False)
        with self.assertRaises(ValidationError):
            CostRecord(**json.loads(G_LOCAL), bogus=1)  # dropped/extra field is noticed
        d = json.loads(G_SPAN)
        del d["status"]
        with self.assertRaises(ValidationError):
            TraceSpan(**d)
        with self.assertRaises(ValidationError):
            AuditEvent(source="x", kind="k", severity="info")  # no summary

    def test_degrade_open(self):
        orig = cost.CostRecord
        try:
            cost.CostRecord = None
            r = cost.CostModel().estimate(lane="z", elapsed_s=1)
            self.assertEqual(r["lane"], "z")
        finally:
            cost.CostRecord = orig
        # unseeded chainer: event passes through unchanged
        f = {"source": "x", "kind": "k", "severity": "i", "summary": "s"}
        self.assertEqual(audit.EventChainer().stamp(f), f)
        # span with an un-validatable attr container still emits
        s = span()
        s.attrs = "notadict"  # type: ignore[assignment]
        self.assertEqual(s.to_dict()["attrs"], "notadict")


if __name__ == "__main__":
    unittest.main()
