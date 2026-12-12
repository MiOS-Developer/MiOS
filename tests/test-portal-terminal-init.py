#!/usr/bin/env python3
"""Prove the embedded browser sends ttyd initialization before resize."""
import ast
import asyncio
import html
import json
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch


class PortalTerminalInit(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "Node is needed for the browser handshake test")
    def test_first_packet_is_plain_json_and_resize_keeps_its_prefix(self):
        path = Path(__file__).resolve().parents[1] / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py"
        tree = ast.parse(path.read_text())
        fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "render_terminal_html")
        scope = {"html": html}
        exec(compile(ast.Module(body=[fn], type_ignores=[]), str(path), "exec"), scope)
        script = scope["render_terminal_html"](8310, "Terminal").split("<script>")[1].split("</script>")[0]
        node = r"""
const assert = require("node:assert/strict");
let resize, input, sock;
const frames = [];
const props = {};
global.document = {getElementById(){return {};}, title: "", documentElement: {className: "", style: {setProperty(k, v){props[k] = v;}}}};
global.window = {addEventListener(){}, devicePixelRatio: 3};
global.location = {protocol:"https:", host:"mios.test"};
global.Terminal = class {
  constructor(){this.cols=92; this.rows=31;}
  loadAddon(){} open(){} focus(){}
  onData(fn){input=fn;} onResize(fn){resize=fn;}
};
global.FitAddon = {FitAddon: class { fit(){} }};
global.WebSocket = class {
  constructor(url, protocols){this.readyState=1; sock=this;
    assert.equal(url,"wss://mios.test/portal/term/8310");
    assert.deepEqual(protocols,["tty"]);
  }
  send(d){frames.push(new TextDecoder().decode(d));}
};
"""
        check = r"""
sock.onopen(); resize(); input("x");
assert.deepEqual(JSON.parse(frames[0]),{AuthToken:"",columns:92,rows:31});
assert.equal(frames[1][0],"1");
assert.equal(frames[2],"0x");
assert.equal(props["--mh-device-px"], 1/3 + "px", "frost in device pixels on an iPhone (DPR 3)");
"""
        subprocess.run(["node", "-"], input=node + script + check, text=True, check=True)


def _render(*args):
    path = Path(__file__).resolve().parents[1] / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py"
    tree = ast.parse(path.read_text())
    fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "render_terminal_html")
    scope = {"html": html}
    exec(compile(ast.Module(body=[fn], type_ignores=[]), str(path), "exec"), scope)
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



DEVICE_PX = 'document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");'


def _device_px(script: str, dpr) -> dict:
    """Run a page script far enough to see what it sets on <html>, with this devicePixelRatio (None: none given)."""
    stub = ("const props = {};\n"
            "global.document = {getElementById(){return {};}, title: '', documentElement: {className: '', style: {setProperty(k, v){props[k] = v;}}}};\n"
            f"global.window = {{addEventListener(){{}}{'' if dpr is None else ', devicePixelRatio: ' + str(dpr)}}};\n"
            "global.location = {protocol: 'https:', host: 'mios.test'};\n"
            "global.Terminal = class { loadAddon(){} open(){} focus(){} onData(){} onResize(){} };\n"
            "global.FitAddon = {FitAddon: class { fit(){} }};\n"
            "global.WebSocket = class { send(){} };\n"
            "global.TextEncoder = TextEncoder; global.TextDecoder = TextDecoder;\n")
    out = subprocess.run(["node", "-"], input=stub + script + "\nprocess.stdout.write(JSON.stringify(props));",
                         text=True, check=True, capture_output=True).stdout
    return json.loads(out)


@unittest.skipUnless(shutil.which("node"), "Node runs the page script")
class PortalTerminalDevicePx(unittest.TestCase):
    """The terminal page sets --mh-device-px from devicePixelRatio, as the home page and /portal/desktop do, so the
    shared glass' frost (blur(calc(frost * var(--mh-device-px,1px)))) is the same on an iPhone (DPR 3)."""

    def _script(self):
        return _render(8310, "Terminal", {"bg": "#101010"}, "<style></style>").split("<script>")[-1].split("</script>")[0]

    def test_positive_device_pixels_follow_the_screen(self):
        script = self._script()
        self.assertIn(DEVICE_PX, script)
        self.assertEqual(_device_px(script, 3), {"--mh-device-px": f"{1 / 3}px"})
        self.assertEqual(_device_px(script, 2), {"--mh-device-px": "0.5px"})
        self.assertEqual(_device_px(script, None), {"--mh-device-px": "1px"}, "no ratio: one CSS pixel")

    def test_negative_without_the_line_the_frost_falls_back_to_css_pixels(self):
        script = self._script().replace(DEVICE_PX, "")
        self.assertEqual(_device_px(script, 3), {}, "nothing sets it: frost would be 3x too strong on an iPhone")


if __name__ == "__main__":
    unittest.main()
