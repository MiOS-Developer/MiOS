import asyncio
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "usr/lib/mios"))
from mios_callers import LocalCallers
from mios_portal_entry import _url

class Entry(unittest.TestCase):
    def test_canonical(self):
        self.assertEqual(_url("portal", "tail123.ts.net."), "https://portal.tail123.ts.net/login")
        for suffix in ("evil.example", "tail123.ts.net.evil.test", "tail123.ts.net/path", "tail123.ts.net:443"):
            self.assertEqual(_url("portal", suffix), "")
        self.assertEqual(_url("portal@evil", "tail123.ts.net"), "")

    def refusal(self, path="/", method="GET", accept=b"text/html", kind="http", tailnet=False):
        events = []
        async def send(event):
            events.append(event)
        with patch("mios_portal_entry.portal_entry", return_value="https://portal.tail123.ts.net/login"):
            asyncio.run(LocalCallers.refuse({"type": kind, "path": path, "method": method, "headers":
                                            [(b"accept", accept)], "mios_tailnet": tailnet}, send, 401))
        return events

    def test_browser_entry_is_still_denied(self):
        for path in ("/", "/login"):
            events = self.refusal(path)
            self.assertEqual(events[0]["status"], 401)
            self.assertIn(b"https://portal.tail123.ts.net/login", events[1]["body"])

    def test_alternate_requests_keep_existing_denial(self):
        for event in (self.refusal("/api/tools"), self.refusal(method="POST"),
                      self.refusal(accept=b"application/json"), self.refusal(tailnet=True)):
            self.assertEqual(event[0]["status"], 401)
            self.assertNotIn(b"https://", event[1]["body"])
            self.assertIn((b"www-authenticate", b"Bearer"), event[0]["headers"])
        self.assertEqual(self.refusal(kind="websocket"), [{"type": "websocket.close", "code": 1008}])

if __name__ == "__main__":
    unittest.main()
