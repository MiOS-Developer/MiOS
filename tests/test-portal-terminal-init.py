#!/usr/bin/env python3
# AI-hint: The server side of the Portal terminal: its themed page, the bridge to ttyd, and the return to the same signed-in session ([portal.terminal]). The page's own script runs in the mios-tests portal table (src/mios-rs/mios-tests).
"""The server side of the Portal terminal: its themed page, the bridge to ttyd, and the return to the same signed-in
session ([portal.terminal]). The page's own script runs in the mios-tests portal table (src/mios-rs/mios-tests)."""
import ast
import asyncio
import copy
import html
import json
import sys
import tomllib
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch


def _render(*args):
    """render_terminal_html and its script constant alone, without importing the agent-pipe package."""
    path = Path(__file__).resolve().parents[1] / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py"
    tree = ast.parse(path.read_text())
    body = [n for n in tree.body if (isinstance(n, ast.FunctionDef) and n.name == "render_terminal_html")
            or (isinstance(n, ast.Assign) and any(getattr(t, "id", "") == "_TERMINAL_SCRIPT" for t in n.targets))]
    scope = {"html": html}
    exec(compile(ast.Module(body=body, type_ignores=[]), str(path), "exec"), scope)
    return scope["render_terminal_html"](*args)


class PortalTerminalGlass(unittest.TestCase):
    """The terminal page is glass: no black strip at the right/bottom where the fitted grid leaves a remainder."""

    PALETTE = {"bg": "#282262", "fg": "#E7DFD3", "cursor": "#F35C15", "ansi_1_red": "#C0392B"}

    def test_framed_page_is_transparent_and_themed_from_ssot(self):
        page = _render(8310, "Terminal", self.PALETTE)
        style = page.split("<style>")[1].split("</style>")[0]
        script = page.split("<script>")[-1].split("</script>")[0]
        self.assertIn("html, body, #term { margin: 0; padding: 0; width: 100%; height: 100%; background: transparent;", style)
        self.assertIn(".xterm, .xterm .xterm-viewport, .xterm .xterm-screen { background-color: transparent !important; }", style)
        self.assertIn("html:not(.mh-framed), html:not(.mh-framed) body { background: #282262; }", style)
        self.assertNotIn("#0f111a", page)
        theme = json.loads(script.split("theme: ")[1].split(" });")[0])
        self.assertEqual(theme["background"], "rgba(0,0,0,0)")
        self.assertEqual((theme["foreground"], theme["cursor"], theme["red"]), ("#E7DFD3", "#F35C15", "#C0392B"))
        self.assertIn("allowTransparency: true", script)
        self.assertIn('window.top !== window.self) document.documentElement.className += " mh-framed"', script)

    def test_negative_bad_colours_never_reach_the_page(self):
        page = _render(8310, "Terminal", {"bg": "#zz0000", "fg": "</script><script>alert(1)", "cursor": 7})
        script = page.split("<script>")[-1].split("</script>")[0]
        theme = json.loads(script.split("theme: ")[1].split(" });")[0])
        self.assertEqual(theme, {"background": "rgba(0,0,0,0)"})
        self.assertNotIn("alert(1)", page)
        self.assertIn("html:not(.mh-framed) body { background: #0f111a; }", page)   # no SSOT bg: the old solid stays standalone only
        self.assertEqual(_render(8310, "Terminal").count("rgba(0,0,0,0)"), 1)


class PortalTerminalBridge(unittest.IsolatedAsyncioTestCase):
    async def test_initialized_terminal_echoes_input_through_the_portal_bridge(self):
        root = Path(__file__).resolve().parents[1]
        lib = root / "usr/lib/mios"
        sys.path[:0] = [str(lib / "agent-pipe"), str(lib)]
        self.addCleanup(lambda: sys.path.__delitem__(slice(0, 2)))
        from mios_pipe.routing import portal

        to_portal = asyncio.Queue()
        to_browser = asyncio.Queue()
        to_terminal = asyncio.Queue()
        accepted = asyncio.Event()
        seen = []
        port = 8310

        class BrowserSocket:
            cookies = {}
            scope = {"mios_signed_in": True}

            async def accept(self, subprotocol):
                self.subprotocol = subprotocol
                accepted.set()

            async def receive(self):
                return await to_portal.get()

            async def send_bytes(self, value):
                await to_browser.put(value)

            async def close(self, code=1000):
                pass

        class TerminalSocket:
            async def send(self, frame):
                await to_terminal.put(frame)

            async def close(self):
                pass

            async def __aiter__(self):
                seen.append(json.loads(await to_terminal.get()))
                yield b"0$ "
                seen.append(await to_terminal.get())
                yield b"0MIOSTERM_OK\r\n"

        async def browser():
            await accepted.wait()
            await to_portal.put({"type": "websocket.receive", "bytes": b'{"AuthToken":"","columns":92,"rows":31}'})
            self.assertEqual(await to_browser.get(), b"0$ ")
            await to_portal.put({"type": "websocket.receive", "bytes": b"0printf MIOSTERM_OK\r"})
            self.assertEqual(await to_browser.get(), b"0MIOSTERM_OK\r\n")
            await to_portal.put({"type": "websocket.disconnect"})

        socket_path = "/run/test-portal/ttyd.sock"
        ws = BrowserSocket()
        connect = AsyncMock(return_value=TerminalSocket())
        with patch.object(portal, "PORTAL_REQUIRE_LOGIN", True), \
             patch.object(portal, "_PORTAL_SERVICES", [{"port": port, "kind": "terminal"}]), \
             patch.object(portal, "_terminal_socket", return_value=socket_path), \
             patch.object(portal, "websockets", SimpleNamespace(unix_connect=connect)):
            await asyncio.wait_for(asyncio.gather(portal.portal_term_ws_logic(ws, port), browser()), 5)
        connect.assert_awaited_once_with(socket_path, "ws://localhost/ws", subprotocols=["tty"],
                                         max_size=None, open_timeout=10)
        self.assertEqual(ws.subprotocol, "tty")
        self.assertEqual(seen, [{"AuthToken": "", "columns": 92, "rows": 31}, b"0printf MIOSTERM_OK\r"])



# --- Persistence and reconnect ([portal.terminal], mios_pipe/routing/portal_term.py) ---------------------------------
# Two-sided: the SSOT timers nest (heartbeat below every idle timer, a dead link noticed before the park ends) and a
# broken layer is refused; a dropped page reattaches to the SAME ttyd session (no second connect, so no new logon) with
# the same Portal identity and token, and is refused with another identity, no identity or an expired Portal sign-in.
ROOT = Path(__file__).resolve().parents[1]
LIB = ROOT / "usr/lib/mios"
sys.path[:0] = [str(LIB / "agent-pipe"), str(LIB)]
from mios_pipe.routing import portal, portal_term  # noqa: E402

VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def _settings(**over):
    table = dict(VENDOR["portal"]["terminal"], **over)
    return portal_term.Settings(**{k: table[k] for k in portal_term._KEYS})


class SsotTimersNest(unittest.TestCase):
    def test_positive_the_vendor_timers_are_accepted(self):
        s = portal_term.settings(VENDOR)
        cfg = portal_term.page_config(s)
        self.assertEqual((cfg["heartbeat_ms"], cfg["dead_ms"]), (s.heartbeat_s * 1000, s.dead_after_s * 1000))
        page = _render(8310, "Terminal", None, "", 0, cfg)
        for text in (f"var cfg = {json.dumps(cfg, sort_keys=True)};", '"/portal/term/8310"', '"mios-term-8310"'):
            self.assertIn(text, page)
        self.assertNotRegex(page, "__(SIZE|THEME|CFG|PORT)__")
        self.assertIn("var cfg = null;", _render(8310, "Terminal"))

    def test_negative_timers_that_do_not_nest_are_refused(self):
        t = VENDOR["portal"]["terminal"]
        only_heartbeat = {"heartbeat_s": t["ws_ping_interval_s"], "dead_after_s": 3 * t["ws_ping_interval_s"]}
        for over in (only_heartbeat, {"dead_after_s": 2 * t["heartbeat_s"]},
                     {"park_s": t["dead_after_s"]}, {"reconnect_max_ms": t["reconnect_min_ms"] - 1},
                     {"heartbeat_s": "11"}, {"park_s": 0}, {"max_parked": True}):
            merged = copy.deepcopy(VENDOR)
            merged["portal"]["terminal"].update(over)
            with self.assertRaises(ValueError, msg=over):
                portal_term.settings(merged)
        merged = copy.deepcopy(VENDOR)
        del merged["portal"]["terminal"]["heartbeat_s"]
        with self.assertRaises(ValueError):
            portal_term.settings(merged)
        self.assertIsNone(portal_term.page_config(None), "no settings: the page keeps its old, non-resuming behaviour")


class Browser:
    """A Starlette WebSocket stand-in driven by a queue."""

    def __init__(self, query="", cookie=None, scope=None):
        self.url = SimpleNamespace(query=query)
        self.cookies = {} if cookie is None else {portal.PORTAL_COOKIE: cookie}
        self.scope = scope or {}
        self.headers = {}
        self.inbox: asyncio.Queue = asyncio.Queue()
        self.sent: list[bytes] = []
        self.accepted = None
        self.closed = None
        self.got = asyncio.Event()

    async def accept(self, subprotocol=None):
        self.accepted = subprotocol

    async def receive(self):
        return await self.inbox.get()

    async def send_bytes(self, b):
        if self.closed is not None:
            raise RuntimeError("closed")
        self.sent.append(b)
        self.got.set()

    async def close(self, code=1000):
        self.closed = code

    def say(self, b):
        self.inbox.put_nowait({"type": "websocket.receive", "bytes": b})

    def leave(self):
        self.inbox.put_nowait({"type": "websocket.disconnect", "code": 1006})

    def hello(self):
        return json.loads(self.sent[0][1:]) if self.sent and self.sent[0][:1] == b"9" else None


class Ttyd:
    """One ttyd connection: records what reached it, emits frames on demand, ends on close."""

    def __init__(self):
        self.seen: list[bytes] = []
        self.out: asyncio.Queue = asyncio.Queue()
        self.closed = False

    async def send(self, d):
        self.seen.append(d)

    async def close(self):
        self.closed = True
        self.out.put_nowait(None)

    def __aiter__(self):
        return self

    async def __anext__(self):
        item = await self.out.get()
        if item is None:
            raise StopAsyncIteration
        return item


async def _settle():
    for _ in range(5):
        await asyncio.sleep(0)


class Reattach(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.registry = portal_term.Terminals()
        self.ttyds: list[Ttyd] = []
        self.s = _settings()

    async def connect(self):
        t = Ttyd()
        self.ttyds.append(t)
        return t

    def serve(self, ws, identity, resume, s=None):
        return asyncio.create_task(portal_term.serve(ws, 8310, identity, resume, self.connect, s or self.s, self.registry))

    async def open_then_drop(self, identity="cookie:owner"):
        first = Browser()
        task = self.serve(first, identity, "")
        await _settle()
        first.say(b'{"AuthToken":"","columns":80,"rows":20}')
        await _settle()
        first.leave()
        await asyncio.wait_for(task, 2)
        return first

    async def test_positive_same_session_id_reattaches_without_a_new_logon(self):
        first = await self.open_then_drop()
        token = first.hello()["session"]
        self.assertTrue(token and first.hello()["resumed"] is False)
        self.assertEqual(len(self.ttyds), 1)
        ttyd = self.ttyds[0]
        self.assertFalse(ttyd.closed, "the dropped page parks the signed-in terminal instead of ending it")
        ttyd.out.put_nowait(b"0while-away")                  # output while nobody watches is kept
        await _settle()
        again = Browser()
        task = self.serve(again, "cookie:owner", token)
        await _settle()
        self.assertEqual(len(self.ttyds), 1, "no second ttyd connection: no second process, no new sign-in screen")
        self.assertEqual(again.hello(), {"session": token, "resumed": True, "overflow": False})
        self.assertEqual(again.sent[1], b"0while-away")
        again.say(b'{"AuthToken":"","columns":80,"rows":20}')  # a stale init never restarts the running process
        again.say(b"9")                                        # MiOS heartbeat: never ttyd's
        again.say(b"0ls\r")
        await _settle()
        self.assertEqual(ttyd.seen, [b'{"AuthToken":"","columns":80,"rows":20}', b"0ls\r"])
        ttyd.out.put_nowait(b"0live")
        await _settle()
        self.assertEqual(again.sent[-1], b"0live")
        again.leave()
        await asyncio.wait_for(task, 2)

    async def test_positive_a_reattach_takes_over_a_connection_that_did_not_notice_it_died(self):
        stale = Browser()
        task = self.serve(stale, "cookie:owner", "")
        await _settle()
        token = stale.hello()["session"]
        fresh = Browser()
        task2 = self.serve(fresh, "cookie:owner", token)
        await _settle()
        self.assertEqual(stale.closed, portal_term.REPLACED)
        self.assertEqual(len(self.ttyds), 1)
        stale.leave()
        await asyncio.wait_for(task, 2)
        self.ttyds[0].out.put_nowait(b"0still-here")
        await _settle()
        self.assertEqual(fresh.sent[-1], b"0still-here", "the replaced connection's exit does not park the session")
        fresh.leave()
        await asyncio.wait_for(task2, 2)

    async def test_negative_another_identity_or_none_never_reattaches(self):
        first = await self.open_then_drop()
        token = first.hello()["session"]
        for identity in ("cookie:intruder", None):
            other = Browser()
            task = self.serve(other, identity, token)
            await _settle()
            self.assertNotEqual(other.hello()["session"], token)
            other.leave()
            await asyncio.wait_for(task, 2)
        self.assertEqual(len(self.ttyds), 3, "each refused reattach got its own new terminal (its own logon)")
        self.assertTrue(self.ttyds[2].closed, "no Portal identity: no token, the terminal ends with its connection")
        self.assertEqual(self.registry.claim(token, "cookie:owner", 8310).token, token, "the owner's stays parked")
        self.assertIsNone(self.registry.claim(token, "cookie:owner", 8320), "a token is bound to its terminal")

    async def test_negative_the_park_ends_and_the_token_dies(self):
        s = _settings(park_s=1)
        with patch.object(portal_term.asyncio, "sleep", side_effect=asyncio.sleep) as _:
            first = Browser()
            task = self.serve(first, "cookie:owner", "", s)
            await _settle()
            first.leave()
            await asyncio.wait_for(task, 2)
        token = first.hello()["session"]
        await asyncio.sleep(1.2)
        await _settle()
        self.assertTrue(self.ttyds[0].closed, "past park_s the parked terminal ends (its tmux session stays)")
        self.assertIsNone(self.registry.claim(token, "cookie:owner", 8310))

    async def test_positive_server_heartbeat_reaches_the_page_and_never_ttyd(self):
        s = _settings(heartbeat_s=1)
        ws = Browser()
        task = self.serve(ws, "cookie:owner", "", s)
        await _settle()
        await asyncio.sleep(1.3)
        self.assertIn(b"9", ws.sent[1:], "agent-pipe sends its own heartbeat inside heartbeat_s")
        self.assertNotIn(b"9", self.ttyds[0].seen)
        ws.leave()
        await asyncio.wait_for(task, 2)
        # Negative: a parked page (the browser gone) gets no heartbeat; the session waits silently.
        count = len(ws.sent)
        await asyncio.sleep(1.3)
        self.assertEqual(len(ws.sent), count)

    async def test_max_parked_per_identity_ends_the_oldest_and_spares_others(self):
        s = _settings(max_parked=2)
        other = Browser()
        task = self.serve(other, "cookie:other", "", s)
        await _settle()
        other.leave()
        await asyncio.wait_for(task, 2)
        for _ in range(3):
            ws = Browser()
            task = self.serve(ws, "cookie:owner", "", s)
            await _settle()
            ws.leave()
            await asyncio.wait_for(task, 2)
        self.assertFalse(self.ttyds[0].closed, "another identity's parked terminal is not counted against the owner")
        self.assertTrue(self.ttyds[1].closed, "past max_parked the owner's oldest parked terminal ends")
        self.assertEqual([t.closed for t in self.ttyds[2:]], [False, False])

    async def test_ended_process_tells_the_page(self):
        ws = Browser()
        task = self.serve(ws, "cookie:owner", "")
        await _settle()
        await self.ttyds[0].close()
        await asyncio.wait_for(task, 2)
        self.assertEqual(ws.sent[-1], b'9{"ended": true}')
        self.assertEqual(ws.closed, 1000)


class PortalGate(unittest.IsolatedAsyncioTestCase):
    """portal_term_ws_logic: the Portal sign-in is checked on every connection, a reattach included."""

    async def asyncSetUp(self):
        portal_term.TERMINALS.sessions.clear()
        self.ttyds = []

        async def unix_connect(*a, **k):
            t = Ttyd()
            self.ttyds.append(t)
            return t
        self.patches = [patch.object(portal, "_PORTAL_SERVICES", [{"port": 8310, "kind": "terminal"}]),
                        patch.object(portal, "_terminal_socket", return_value="/run/test/ttyd.sock"),
                        patch.object(portal, "_portal_term_settings", return_value=_settings()),
                        patch.object(portal, "websockets", SimpleNamespace(unix_connect=unix_connect))]
        for p in self.patches:
            p.start()
        self.addCleanup(lambda: [p.stop() for p in self.patches])

    async def parked(self, cookie):
        ws = Browser(query="resume=", cookie=cookie)
        task = asyncio.create_task(portal.portal_term_ws_logic(ws, 8310))
        await _settle()
        ws.leave()
        await asyncio.wait_for(task, 2)
        return ws.hello()["session"]

    async def test_positive_valid_portal_identity_skips_the_logon(self):
        with patch.object(portal, "PORTAL_REQUIRE_LOGIN", True):
            cookie = portal._portal_make_token("owner")
            token = await self.parked(cookie)
            ws = Browser(query="resume=" + token, cookie=cookie)
            task = asyncio.create_task(portal.portal_term_ws_logic(ws, 8310))
            await _settle()
            self.assertEqual(ws.hello()["resumed"], True)
            self.assertEqual(len(self.ttyds), 1)
            ws.leave()
            await asyncio.wait_for(task, 2)

    async def test_negative_an_expired_portal_session_is_refused_even_with_the_token(self):
        with patch.object(portal, "PORTAL_REQUIRE_LOGIN", True):
            token = await self.parked(portal._portal_make_token("owner"))
            expired = portal._portal_make_token("owner", ttl=-5)
            ws = Browser(query="resume=" + token, cookie=expired)
            await portal.portal_term_ws_logic(ws, 8310)
            self.assertEqual((ws.closed, ws.accepted, ws.sent), (1008, None, []), "closed unopened, nothing replayed")
            self.assertEqual(len(self.ttyds), 1)
        with patch.object(portal, "PORTAL_REQUIRE_LOGIN", False):
            ws = Browser(query="resume=" + token, cookie=portal._portal_make_token("owner", ttl=-5))
            task = asyncio.create_task(portal.portal_term_ws_logic(ws, 8310))
            await _settle()
            self.assertEqual(ws.hello()["resumed"], False, "login not required: still no unauthenticated reattach")
            self.assertEqual(ws.hello()["session"], "")
            self.assertEqual(len(self.ttyds), 2, "it got a terminal of its own, which asks for its own sign-in")
            ws.leave()
            await asyncio.wait_for(task, 2)

    def test_identity_comes_only_from_a_valid_portal_sign_in(self):
        def _identity(conn):
            return portal_term.identity(conn, portal.PORTAL_COOKIE, portal._portal_token_ok)
        self.assertEqual(_identity(Browser(cookie=portal._portal_make_token("ann"))), "cookie:ann")
        self.assertIsNone(_identity(Browser(cookie=portal._portal_make_token("ann", ttl=-5))))
        self.assertIsNone(_identity(Browser(cookie=portal._portal_make_token("ann") + "x")))
        self.assertIsNone(_identity(Browser()))
        self.assertEqual(_identity(Browser(scope={"mios_signed_in": True, "mios_portal_username": "kim"})),
                         "tailnet:kim")


if __name__ == "__main__":
    unittest.main()
