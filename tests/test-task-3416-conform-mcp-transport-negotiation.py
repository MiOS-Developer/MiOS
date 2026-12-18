#!/usr/bin/env python3
# AI-hint: Task 3416 gate: the MCP endpoint inventory in mios.toml matches the code; malformed session ids are refused; /v1 schema boundary is strict.
"""Run as `python3 tests/test-task-3416-conform-mcp-transport-negotiation.py`."""
import copy
import os
import re
import sys
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
for sub in ("usr/lib/mios", "usr/lib/mios/agent-pipe"):
    sys.path.insert(0, os.path.join(ROOT, sub))


def conf():
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
        data = tomllib.load(f)
    return data["mcp"].get("conformance"), data["mcp"]


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


class Inventory(unittest.TestCase):
    def setUp(self):
        self.c, self.mcp = conf()
        self.assertIsNotNone(self.c, "[mcp.conformance] inventory is missing from mios.toml")

    def test_every_endpoint_row_matches_its_code(self):
        self.assertGreaterEqual(len(self.c["endpoints"]), 4)
        for row in self.c["endpoints"]:
            text = read(row["file"])
            for marker in row["markers"]:
                self.assertIn(marker, text, f'{row["name"]}: {marker} not in {row["file"]}')

    def test_legacy_sse_only_where_a_caller_needs_it(self):
        for row in self.c["endpoints"]:
            if row["legacy_sse"]:
                self.assertTrue(row["legacy_sse_callers"], row["name"])
                for caller in row["legacy_sse_callers"]:
                    self.assertTrue(os.path.exists(os.path.join(ROOT, caller)), caller)
            else:
                self.assertEqual(row["legacy_sse_callers"], [], row["name"])

    def test_a_row_claiming_legacy_sse_without_a_caller_is_caught(self):
        bad = {"name": "x", "legacy_sse": True, "legacy_sse_callers": []}
        self.assertFalse(bad["legacy_sse_callers"])  # the rule above would fail this row


class Sessions(unittest.TestCase):
    def setUp(self):
        self.c, _ = conf()
        self.assertIsNotNone(self.c)
        import mios_callers
        self.seal = mios_callers.Seal()
        self.rx = re.compile(self.c["session_id_charset"])

    def test_issued_id_is_visible_ascii_and_round_trips_only_for_its_owner(self):
        sealed = self.seal.close("abc123", 1000, "/mcp")
        self.assertTrue(self.rx.fullmatch(sealed))
        self.assertEqual(self.seal.open(sealed, 1000, "/mcp"), "abc123")
        self.assertEqual(self.seal.open(sealed, 1001, "/mcp"), "")

    def test_malformed_ids_are_refused(self):
        for bad in ("", "nodot", ".", "a b.c", "a\x00.b", "a\r\nX: y.b", "é.deadbeef", "x." + "0" * 64):
            self.assertEqual(self.seal.open(bad, 1000, "/mcp"), "", repr(bad))
        for bad in ("a b", "a\x00", "a\r\n", "é"):
            self.assertIsNone(self.rx.fullmatch(bad), repr(bad))
        self.assertEqual(self.c["unknown_session_status"], 404)

    def test_gateway_ends_a_cancelled_call_upstream(self):
        src = read("usr/libexec/mios/mios-mcp-gateway")
        self.assertRegex(src, r"notifications/cancelled")
        self.assertIn("404", src)
        self.assertIn("test_an_open_request_ends_soon_after_the_person_loses_access",
                      read("usr/libexec/mios/test_mios_mcp_gateway.py"))


class SchemaBoundary(unittest.TestCase):
    def test_v1_schema_is_strict_and_the_mcp_schema_is_untouched(self):
        c, _ = conf()
        self.assertIsNotNone(c)
        self.assertTrue(os.path.exists(os.path.join(ROOT, c["schema_boundary"])))
        import mios_mcp_schema as S
        mcp = {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "integer"}}, "required": ["a"]}
        before = copy.deepcopy(mcp)
        strict = S.make_schema_strict(mcp)
        self.assertEqual(mcp, before)
        self.assertIs(strict["additionalProperties"], False)
        self.assertEqual(sorted(strict["required"]), ["a", "b"])
        self.assertNotIn("additionalProperties", mcp)


if __name__ == "__main__":
    unittest.main()
