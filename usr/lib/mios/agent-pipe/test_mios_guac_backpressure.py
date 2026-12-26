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

    async def test_a_frozen_picture_shows_as_desktop_syncs_without_browser_syncs(self):
        """The browser answers a frame's sync once it has drawn it."""
        done = asyncio.Event()

        class Desktop:
            close_code = 1000

            async def send(self, _message):
                pass

            async def __aiter__(self):
                for n in range(5):
                    yield f"4.sync,1.{n},1.1;"
                done.set()
                await asyncio.sleep(1)

            async def close(self):
                pass

        class Browser:
            sent = 0

            async def receive(self):
                self.sent += 1
                if self.sent == 1:
                    return {"type": "websocket.receive", "text": "4.sync,1.0;"}
                await done.wait()
                return {"type": "websocket.disconnect", "code": 1005}

            async def send_text(self, _message):
                pass

            async def close(self):
                pass

        with patch.object(portal_proxy.log, "info") as log:
            await asyncio.wait_for(portal_proxy.bridge_ws(Browser(), Desktop(), trace_desktop=True), timeout=3)
        args = log.call_args.args
        self.assertEqual(args[0].count("%"), len(args) - 1)
        self.assertEqual(args[14:16], (1, 5))


class SizeHoldTests(unittest.IsolatedAsyncioTestCase):
    """guacd 1.6.0 dies (SIGSEGV) on a size that arrives before its VNC connection exists."""

    PICTURE = "4.size,1.0,4.1280,3.800;3.img,1.3,2.14,1.0,9.image/png,1.0,1.0;"

    async def bridge(self, browser_messages, hold):
        """What guacd receives, in order: the browser's messages first, then the first picture, then one more size."""
        got, picture, last = [], asyncio.Event(), asyncio.Event()
        test = self

        class Desktop:
            close_code = 1000

            async def send(self, message):
                got.append(message)

            async def __aiter__(self):
                await picture.wait()
                yield test.PICTURE
                last.set()
                await asyncio.sleep(0.02)

            async def close(self):
                pass

        class Browser:
            queue = [{"type": "websocket.receive", "text": m} for m in browser_messages]

            async def receive(self):
                if self.queue:
                    return self.queue.pop(0)
                if not picture.is_set():
                    picture.set()
                    await last.wait()
                    await asyncio.sleep(0.01)
                    return {"type": "websocket.receive", "text": "4.size,3.700,4.1500;"}
                return {"type": "websocket.disconnect", "code": 1000}

            async def send_text(self, message):
                pass

            async def close(self):
                pass

        await asyncio.wait_for(portal_proxy.bridge_ws(Browser(), Desktop(), size_hold=hold), timeout=2)
        return got

    async def test_sizes_wait_for_the_first_picture_and_only_the_last_is_sent(self):
        got = await self.bridge(
            ["4.size,3.735,4.1599;", "3.nop;4.size,4.1599,3.735;3.nop;", "4.blob,1.0,4.QUJD;"],
            portal_proxy.GuacSizeHold())
        self.assertEqual(got, ["3.nop;3.nop;", "4.blob,1.0,4.QUJD;", "4.size,4.1599,3.735;", "4.size,3.700,4.1500;"])

    async def test_other_tunnels_are_untouched(self):
        got = await self.bridge(["4.size,3.735,4.1599;"], None)
        self.assertEqual(got, ["4.size,3.735,4.1599;", "4.size,3.700,4.1500;"])

    def test_a_cursor_picture_is_not_the_desktop(self):
        hold = portal_proxy.GuacSizeHold()
        hold.from_browser("4.size,3.735,4.1599;")
        self.assertEqual(hold.from_desktop("3.img,1.1,2.14,2.-1,9.image/png,1.0,1.0;"), "")
        self.assertEqual(hold.from_desktop(self.PICTURE), "4.size,3.735,4.1599;")


if __name__ == "__main__":
    unittest.main()
