import asyncio, os, sys, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_mcp_wire as w


class Reply:
    def __init__(self, action, content=None):
        self.action, self.content = action, content


class WireTests(unittest.TestCase):
    def test_structured_result(self):
        r = w.structured_result({"success": True, "result": {"a": 1}})
        self.assertEqual(r["structuredContent"]["result"], {"a": 1})
        self.assertFalse(r["isError"])
        self.assertTrue(w.structured_result({"success": False})["isError"])
        self.assertEqual(w.structured_result("x")["structuredContent"]["result"], "x")

    def test_output_schema(self):
        rows = w.with_output_schema([{"name": "a"}, {"name": "b", "outputSchema": {"type": "object"}}])
        self.assertEqual(rows[0]["outputSchema"], w.DISPATCH_OUTPUT_SCHEMA)
        self.assertEqual(rows[1]["outputSchema"], {"type": "object"})

    def test_card_registry(self):
        c = w.server_card("s", "1", "http://h:1/", tools=[{"name": "t"}])
        self.assertEqual(c["remotes"][0]["url"], "http://h:1/mcp")
        self.assertEqual(c["protocolVersion"], "2026-07-28")
        self.assertIn("2025-06-18", c["supportedProtocolVersions"])
        self.assertEqual(w.registry([c])["servers"][0]["card"], w.WELL_KNOWN_CARD)

    def test_headers(self):
        self.assertTrue(w.request_headers_ok({}, "tools/call", "x"))
        self.assertTrue(w.request_headers_ok({"Mcp-Method": "tools/call", "Mcp-Name": "x"}, "tools/call", "x"))
        self.assertFalse(w.request_headers_ok({"Mcp-Method": "tools/list"}, "tools/call", "x"))
        self.assertFalse(w.request_headers_ok({"mcp-name": "y"}, "tools/call", "x"))

    def test_elicit(self):
        async def run(reply, tools=("risky",), tool="risky", sender=True):
            async def send(msg, schema):
                if isinstance(reply, Exception):
                    raise reply
                return reply
            return await w.elicit_gate(send if sender else None, tool, tools)
        go = lambda *a, **k: asyncio.run(run(*a, **k))
        self.assertIsNone(go(Reply("accept", {"approve": True})))
        self.assertIn("declined", go(Reply("decline")))
        self.assertIsNotNone(go(Reply("accept", {"approve": False})))
        self.assertIsNotNone(go(Reply("cancel")))
        self.assertIsNone(go(Reply("decline"), tool="safe"))      # ungated tool
        self.assertIsNone(go(Reply("decline"), sender=False))     # no capability: degrade-open
        self.assertIsNotNone(go(RuntimeError("boom")))            # negative control


if __name__ == "__main__":
    unittest.main()
