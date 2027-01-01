#!/usr/bin/env python3
# AI-hint: Task 3415: the llama-swap trace plan lives in the SSOT and makes no unmeasured claim.
"""Task 3415: the llama-swap trace plan lives in the SSOT and makes no unmeasured claim."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
MAP = (ROOT / "usr/share/mios/llamacpp/llama-swap.yaml").read_text()
ALLOWED = {"unverified", "verified", "contradicted"}


def trace():
    return TOML.get("llamacpp", {}).get("swap_trace", {})


class SwapTrace(unittest.TestCase):
    def test_plan_present(self):
        t = trace()
        self.assertIn(t.get("endpoint_port_key"), TOML["ports"])
        self.assertTrue(t.get("concurrency") and all(isinstance(n, int) and n > 0 for n in t["concurrency"]))
        for m in ("queue_wait_s", "ttl_unload_s", "child_rss_mib"):
            self.assertIn(m, t.get("measure", []))
        self.assertGreater(t.get("trial_deadline_s", 0), 0)
        self.assertTrue(t.get("log_unit") and t.get("hung_child_cmd"))

    def test_claims_cover_task(self):
        c = trace().get("claims", {})
        for k in ("fixed_five_second_kill", "durable_kv_cache", "oom_child_restart", "hung_child_bounded_failure"):
            self.assertIn(k, c)
        self.assertTrue(set(c.values()) <= ALLOWED)

    def test_no_claim_verified_without_trace(self):
        # Negative: a verified claim needs an evidence trace; none is shipped yet.
        c = trace().get("claims", {})
        self.assertFalse([k for k, v in c.items() if v == "verified"])

    def test_map_states_no_fixed_kill_or_durable_cache(self):
        # Negative: the shipped map must not assert either unverified claim.
        self.assertIsNone(re.search(r"(?i)five.second|5.?s(econd)? kill|durable", MAP))

    def test_checker_rejects_bad_status(self):
        self.assertFalse({"maybe"} <= ALLOWED)


if __name__ == "__main__":
    unittest.main()
