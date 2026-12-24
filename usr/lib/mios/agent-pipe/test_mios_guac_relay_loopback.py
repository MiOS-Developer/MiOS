# AI-hint: Loopback regression for the Portal Guacamole WebSocket relay (portal_proxy.proxy_ws/bridge_ws): a real uvicorn ASGI server and a real upstream WebSocket carry 20 synthetic 64 KiB text packets per round plus sync and pointer round trips, paced so the relay is exercised under sustained traffic. MIOS_GUAC_RELAY_ROUNDS (1..30) sets the rounds. No desktop data, credentials or live nodes are used.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, usr/lib/mios/agent-pipe/test_mios_guac_backpressure.py
# AI-doc: tools/patches/portal/README.md
"""Exercise real ASGI and upstream WebSockets with synthetic Portal traffic."""
import asyncio
import base64
import os
import random
import socket
import unittest

from fastapi import FastAPI, WebSocket

from mios_pipe.routing import portal_proxy

try:
    import uvicorn
    from websockets.asyncio.client import connect
    from websockets.asyncio.server import serve
except ImportError:  # the relay needs a real ASGI server and WebSocket client
    uvicorn = connect = serve = None

PATH = "/guacamole/websocket-tunnel"
PACKETS = 20
INTERVAL = 0.1


@unittest.skipUnless(connect and uvicorn, "uvicorn and websockets are required for the loopback relay")
class GuacamoleRelayTest(unittest.IsolatedAsyncioTestCase):
    async def test_frames_and_pointer_round_trips(self):
        rounds = int(os.environ.get("MIOS_GUAC_RELAY_ROUNDS", "2"))
        self.assertTrue(1 <= rounds <= 30)
        rng = random.Random(42)
        # 64 KiB of artificial WebSocket text per packet, not desktop data.
        bodies = [base64.b64encode(rng.randbytes(48 * 1024)).decode()
                  for _ in range(PACKETS)]
        pointer_count = 0
        completed = asyncio.Event()

        async def desktop(peer):
            nonlocal pointer_count
            self.assertEqual(peer.subprotocol, "guacamole")
            self.assertEqual(peer.request.path, PATH)
            for tick in range(rounds):
                for sequence, body in enumerate(bodies):
                    await asyncio.sleep(INTERVAL)
                    await peer.send(f"{tick}:{sequence}:{body}")
                await peer.send(f"sync:{tick}")
                self.assertEqual(await asyncio.wait_for(peer.recv(), 2), f"sync:{tick}")
                self.assertEqual(await asyncio.wait_for(peer.recv(), 2), f"pointer:{tick}:73:137")
                pointer_count += 1
                await peer.send(f"pointer-ack:{tick}")
            completed.set()
            await peer.wait_closed()

        async with serve(desktop, "127.0.0.1", 0, subprotocols=["guacamole"],
                         compression=None) as upstream:
            upstream_port = upstream.sockets[0].getsockname()[1]
            service_map = {upstream_port: {"local": f"http://127.0.0.1:{upstream_port}"}}
            app = FastAPI()

            @app.websocket(PATH)
            async def relay(websocket: WebSocket):
                await portal_proxy.proxy_ws(websocket, upstream_port, PATH, service_map,
                                             ws_connect=connect)

            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                host, port = listener.getsockname()
                config = uvicorn.Config(app, access_log=False, log_level="warning",
                                        lifespan="off", ws_per_message_deflate=False)
                server = uvicorn.Server(config)
                task = asyncio.create_task(server.serve(sockets=[listener]))
                try:
                    for _ in range(100):
                        if server.started or task.done():
                            break
                        await asyncio.sleep(0.02)
                    self.assertTrue(server.started)
                    started = asyncio.get_running_loop().time()
                    async with connect(f"ws://{host}:{port}{PATH}",
                                       subprotocols=["guacamole"], compression=None) as phone:
                        self.assertEqual(phone.subprotocol, "guacamole")
                        for tick in range(rounds):
                            for sequence, body in enumerate(bodies):
                                self.assertEqual(await asyncio.wait_for(phone.recv(), 2),
                                                 f"{tick}:{sequence}:{body}")
                            self.assertEqual(await asyncio.wait_for(phone.recv(), 2), f"sync:{tick}")
                            await phone.send(f"sync:{tick}")
                            await phone.send(f"pointer:{tick}:73:137")
                            self.assertEqual(await asyncio.wait_for(phone.recv(), 2),
                                             f"pointer-ack:{tick}")
                        await asyncio.wait_for(completed.wait(), 2)
                    self.assertEqual(pointer_count, rounds)
                    self.assertGreaterEqual(asyncio.get_running_loop().time() - started,
                                            rounds * PACKETS * INTERVAL)
                finally:
                    server.should_exit = True
                    await asyncio.wait_for(task, 5)


if __name__ == "__main__":
    unittest.main()
