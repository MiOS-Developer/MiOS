# AI-hint: Offline regression for the Guacamole tunnel backpressure counters in portal_proxy.bridge_ws (start_write/finish_write, payload units, slowest and pending write time), logged only when trace_desktop is on. A browser that closes while a desktop frame write is still pending must be reported as the first close with the pending write age, and no payload may reach the log.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, usr/lib/mios/agent-pipe/test_mios_portal.py
# AI-doc: tools/patches/portal/README.md
"""Offline Guacamole tunnel write telemetry tests; no user sessions or network."""
import asyncio
import unittest
from unittest.mock import patch

from mios_pipe.routing import portal_proxy


class BackpressureTests(unittest.IsolatedAsyncioTestCase):
    async def test_browser_can_close_while_frame_send_waits(self):
        sending = asyncio.Event()
        release = asyncio.Event()
        payload = "simulated pixel payload"

        class Desktop:
            close_code = 1000

            async def __aiter__(self):
                yield payload

            async def close(self):
                release.set()

        class Browser:
            async def receive(self):
                await sending.wait()
                await asyncio.sleep(0.02)
                return {"type": "websocket.disconnect", "code": 1005}

            async def send_text(self, message):
                sending.set()
                await release.wait()

            async def close(self):
                pass

        with patch.object(portal_proxy.log, "info") as log:
            await asyncio.wait_for(portal_proxy.bridge_ws(
                Browser(), Desktop(), trace_desktop=True), timeout=1)
        log.assert_called_once()
        args = log.call_args.args
        self.assertEqual(args[1:3], ("browser", 1005))
        self.assertEqual(args[4:6], (0, 0))
        self.assertEqual(args[8:10], (0, 0))
        self.assertGreaterEqual(args[13], 10)
        self.assertNotIn(payload, str(args))


if __name__ == "__main__":
    unittest.main()
