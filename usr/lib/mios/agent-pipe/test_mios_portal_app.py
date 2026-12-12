# AI-hint: Sibling unit test for portal_app (GET /portal/desktop, the phone's full-screen Guacamole desktop) and portal_guacamole.portal_desktop_href: the stream address and its refusals, [portal.app] fallbacks, the page's pure JS run under node (uniform fit in portrait and landscape at any pixel ratio, keyboard and pinch hold the canvas, each failure stage gives readable text), and an iPhone-emulated browser run of the real page against a stub Guacamole: first picture in portrait, re-fit on rotation, a tap reaching the desktop, and a readable Retry when Guacamole asks for its own login, the tunnel fails or no picture comes.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, /usr/lib/mios/ts/portal/desktops.ts
# AI-functions: TestStreamAndConfig, TestPageScript, TestPhoneBrowser

import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

_HERE = os.path.dirname(os.path.abspath(__file__))
_LIB = os.path.normpath(os.path.join(_HERE, ".."))
for _p in (_HERE, _LIB):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from mios_pipe.routing import portal_app, portal_guacamole  # noqa: E402

MERGED = {
    "ports": {"guacamole_web": 8220},
    "guacamole": {"url_path": "/guacamole"},
    "network": {"loopback": "127.0.0.1"},
}
CID = base64.b64encode(b"mios@mios-b550\0c\0mios").decode()


class TestStreamAndConfig(unittest.TestCase):
    def test_stream_goes_through_the_portal_proxy(self):
        self.assertEqual(
            portal_app.stream_src(MERGED, CID),
            "/portal/proxy/8220/guacamole/#/client/" + CID.replace("=", "%3D"),
        )

    def test_stream_refuses_bad_ids_and_ports(self):
        for cid in ("", "a b", "x" * 600, "<script>"):
            self.assertIsNone(portal_app.stream_src(MERGED, cid), cid)
        self.assertIsNone(portal_app.stream_src({"guacamole": {"url_path": "/guacamole"}}, CID))
        self.assertIsNone(portal_app.stream_src({**MERGED, "ports": {"guacamole_web": 70000}}, CID))

    def test_config_falls_back_without_portal_app(self):
        cfg = portal_app.app_config({})
        self.assertEqual(
            (cfg["max_width"], cfg["max_height"], cfg["touch_mode"], cfg["first_frame_s"]),
            (0, 0, "touchpad", 20),
        )
        cfg = portal_app.app_config(
            {
                "portal": {
                    "app": {"touch_mode": "direct", "first_frame_s": 7, "stream_max_width_px": -3}
                }
            }
        )
        self.assertEqual(
            (cfg["touch_mode"], cfg["first_frame_s"], cfg["max_width"]), ("direct", 7, 0)
        )

    def test_page_has_status_and_retry_and_no_markup_injection(self):
        page = portal_app.desktop_html(
            "/x</script><b>",
            portal_app.app_config({}),
            {"bg": "#101010", "fg": "red"},
            "A<b>",
            True,
        )
        self.assertIn('id="state" role="status"', page)
        self.assertIn('id="retry"', page)
        self.assertNotIn("</script><b>", page)
        self.assertNotIn("A<b>", page)
        self.assertIn("--bg:#101010;", page)
        self.assertNotIn("--fg:red", page)

    def test_local_stream_link_becomes_the_portal_desktop(self):
        target = {
            "transport": "guacamole-browser",
            "browser": "https://guacamole.tail.ts.net/guacamole/#/client/" + CID,
        }
        self.assertEqual(
            portal_guacamole.portal_desktop_href(target),
            "/portal/desktop?c=" + CID.replace("=", "%3D"),
        )
        for bad in (
            {"transport": "rdp", "browser": target["browser"]},
            {"transport": "guacamole-browser", "browser": "https://h/guacamole/#/settings"},
            {
                "transport": "guacamole-browser",
                "browser": "https://h/guacamole/#/client/bm90LWEtY2xpZW50",
            },
            {"transport": "guacamole-browser"},
        ):
            self.assertEqual(portal_guacamole.portal_desktop_href(bad), "", bad)

    def test_route_is_registered(self):
        paths = {getattr(r, "path", "") for r in portal_app.app_router.routes}
        self.assertIn("/portal/desktop", paths)


_NODE = shutil.which("node")


def _node(script: str):
    js = "\n".join((portal_app._FIT_JS, portal_app._KEYS_JS, portal_app._STAGE_JS, script))
    out = subprocess.run([_NODE, "-e", js], capture_output=True, text=True, timeout=30)
    if out.returncode:
        raise AssertionError(out.stderr)
    return json.loads(out.stdout)


@unittest.skipUnless(_NODE, "node is required for the page script")
class TestPageScript(unittest.TestCase):
    def test_fit_is_uniform_and_centred_in_both_orientations(self):
        # iPhone 15: 393 x 852 CSS px at dpr 3, capped to 1920 x 1080 device px, then rotated.
        got = _node(
            "console.log(JSON.stringify([fit(393,852,3,1920,1080),fit(852,393,3,1920,1080),fit(393,852,3,0,0)]))"
        )
        for (w, h), r in zip(((393, 852), (852, 393), (393, 852)), got):
            self.assertLessEqual(r["width"] * r["scale"], w + 1e-6)
            self.assertLessEqual(r["height"] * r["scale"], h + 1e-6)
            self.assertAlmostEqual(r["left"], (w - r["width"] * r["scale"]) / 2)
            self.assertAlmostEqual(r["top"], (h - r["height"] * r["scale"]) / 2)
            self.assertTrue(
                abs(r["width"] * r["scale"] - w) < 1.5 or abs(r["height"] * r["scale"] - h) < 1.5
            )
        self.assertLessEqual(got[0]["pixels"][1], 1080)
        self.assertEqual(
            got[2],
            {"width": 393, "height": 852, "scale": 1, "left": 0, "top": 0, "pixels": [1179, 2556]},
        )

    def test_keyboard_and_pinch_keep_the_canvas(self):
        got = _node(
            "console.log(JSON.stringify(["
            "canvasSize(393,852,393,852,{scale:1,width:393,height:852},0,0),"
            "canvasSize(393,852,393,852,{scale:1,width:393,height:500},393,852),"
            "canvasSize(393,852,393,852,{scale:2.5,width:150,height:300},393,852),"
            "canvasSize(0,0,393,852,null,0,0)]))"
        )
        self.assertEqual(got[0], {"w": 393, "h": 852})
        self.assertEqual(
            got[1], {"w": 393, "h": 500}
        )  # the page then ignores a keyboard-only shrink
        self.assertEqual(got[2], {"w": 393, "h": 852})  # a pinch keeps the last size
        self.assertEqual(got[3], {"w": 393, "h": 852})

    def test_each_failure_stage_says_what_failed(self):
        base = {
            "loaded": True,
            "login": False,
            "found": True,
            "state": "CONNECTED",
            "drawn": False,
            "ms": 0,
            "limit": 20000,
        }
        cases = {
            "ok": {**base, "drawn": True},
            "connecting": {**base},
            "sign-in": {**base, "found": False, "login": True},
            "tunnel": {**base, "state": "TUNNEL_ERROR"},
            "nopage": {**base, "loaded": False, "found": False, "ms": 25000},
            "noclient": {**base, "found": False, "ms": 25000},
            "noframe": {**base, "ms": 25000},
        }
        got = _node(
            "var c="
            + json.dumps(cases)
            + ",o={};for(var k in c)o[k]=stageOf(c[k]);console.log(JSON.stringify(o))"
        )
        self.assertEqual(got["ok"], {"stage": "ok", "fail": False, "text": ""})
        self.assertEqual(
            (got["connecting"]["stage"], got["connecting"]["fail"]), ("first-frame", False)
        )
        want = {
            "sign-in": "sign-in",
            "tunnel": "tunnel",
            "nopage": "page",
            "noclient": "client",
            "noframe": "first-frame",
        }
        for name, stage in want.items():
            self.assertEqual((got[name]["stage"], got[name]["fail"]), (stage, True), name)
            self.assertGreater(len(got[name]["text"]), 15, name)

    def test_keysyms(self):
        self.assertEqual(
            _node(
                'console.log(JSON.stringify([keysymOf("a"),keysymOf("\\n"),keysymOf("\\u00e9"),keysymOf("\\u20ac")]))'
            ),
            [97, 0xFF0D, 0xE9, 0x010020AC],
        )


# The stub Guacamole the real page frames: an angular-shaped scope whose client draws (or fails) as the query says.
_STUB = """<!DOCTYPE html><html><body style="margin:0"><div class="main" id="m" style="width:100%;height:100vh"></div>
<script>
var q=new URLSearchParams((location.hash.split("?")[1])||""),how=q.get("how")||"draw",w=0;
window.taps=[];
document.addEventListener("pointerdown",function(e){taps.push([e.clientX,e.clientY,innerWidth,innerHeight]);});
if(how==="login"){document.body.innerHTML='<div class="login-ui"><div class="login-fields"><input type="password"></div></div>';}
else{
  var client={client:{sendKeyEvent:function(){},getDisplay:function(){return {getWidth:function(){return w;},getHeight:function(){return w?720:0;}};}},
              clientState:{connectionState:"CONNECTING"},clientProperties:{}};
  var scope={client:client,$parent:null,$applyAsync:function(){}};
  window.angular={element:function(){return {scope:function(){return scope;}};}};
  setTimeout(function(){
    if(how==="draw"){w=1280;client.clientState.connectionState="CONNECTED";}
    if(how==="tunnel")client.clientState.connectionState="TUNNEL_ERROR";
  },300);
}
</script></body></html>"""


def _playwright():
    try:
        import playwright.sync_api  # noqa: F401

        return True
    except ImportError:
        return False


@unittest.skipUnless(_playwright(), "playwright with its Chromium is required for the phone run")
class TestPhoneBrowser(unittest.TestCase):
    """The real page in an emulated iPhone (portrait, touch, dpr 3). Chromium stands in for WebKit here: layout, touch and
    the status logic are the page's own; a device run on the iPhone is still the final check."""

    @classmethod
    def setUpClass(cls):
        from playwright.sync_api import sync_playwright

        cls.dir = tempfile.mkdtemp()
        with open(os.path.join(cls.dir, "guac.html"), "w") as f:
            f.write(_STUB)
        for how in ("draw", "login", "tunnel", "never"):
            cfg = {**portal_app.app_config({}), "first_frame_s": 2}
            with open(os.path.join(cls.dir, how + ".html"), "w") as f:
                f.write(
                    portal_app.desktop_html(
                        "/guac.html#/client/x?how=" + how,
                        cfg,
                        {"bg": "#000000", "fg": "#ffffff"},
                        "MiOS desktop",
                        True,
                    )
                )
        cls.httpd = ThreadingHTTPServer(
            ("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=cls.dir)
        )
        cls.httpd.RequestHandlerClass.log_message = lambda *a: None
        threading.Thread(target=cls.httpd.serve_forever, daemon=True).start()
        cls.pw = sync_playwright().start()
        cls.browser = cls.pw.chromium.launch(executable_path=os.environ.get("MIOS_CHROMIUM") or None)  # a preinstalled Chromium

    @classmethod
    def tearDownClass(cls):
        cls.browser.close()
        cls.pw.stop()
        cls.httpd.shutdown()
        shutil.rmtree(cls.dir, ignore_errors=True)

    def _page(self, how):
        ctx = self.browser.new_context(**self.pw.devices["iPhone 13"])
        page = ctx.new_page()
        page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/{how}.html")
        return ctx, page

    def test_first_picture_rotation_and_touch(self):
        ctx, page = self._page("draw")
        try:
            page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
            self.assertTrue(page.eval_on_selector("#state", "e=>e.hidden"))
            box = page.eval_on_selector(
                "#stream",
                "e=>{var r=e.getBoundingClientRect();return [r.left,r.top,r.width,r.height]}",
            )
            self.assertAlmostEqual(box[2], 390, delta=1)
            self.assertAlmostEqual(box[3], 664, delta=1)
            page.set_viewport_size({"width": 750, "height": 342})
            page.wait_for_function(
                "(()=>{var r=document.getElementById('stream').getBoundingClientRect();return Math.abs(r.width-750)<1.5&&Math.abs(r.height-342)<1.5})()",
                timeout=3000,
            )
            page.touchscreen.tap(375, 171)
            frame = page.frame_locator("#stream")
            taps = frame.locator("body").evaluate("()=>window.taps")
            self.assertEqual(len(taps), 1)
            x, y, iw, ih = taps[0]
            self.assertAlmostEqual(x / iw, 0.5, delta=0.02)
            self.assertAlmostEqual(y / ih, 0.5, delta=0.02)
        finally:
            ctx.close()

    def test_failures_are_readable_with_retry(self):
        for how, words in (
            ("login", "sign you in"),
            ("tunnel", "connection"),
            ("never", "picture"),
        ):
            ctx, page = self._page(how)
            try:
                page.wait_for_function(
                    "document.getElementById('state').dataset.fail==='true'", timeout=6000
                )
                self.assertIn(words, page.inner_text("#statetext"), how)
                self.assertTrue(page.is_visible("#retry"), how)
            finally:
                ctx.close()


if __name__ == "__main__":
    unittest.main()
