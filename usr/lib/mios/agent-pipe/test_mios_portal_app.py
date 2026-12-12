# AI-hint: Sibling unit test for portal_app (GET /portal/desktop, the phone's full-screen Guacamole desktop) and portal_guacamole.portal_desktop_href: the stream address and its refusals, [portal.app] fallbacks, the page's pure JS run under node (uniform fit in portrait and landscape at any pixel ratio, keyboard and pinch hold the canvas, each failure stage gives readable text), and an iPhone-emulated browser run of the real page against a stub Guacamole: first picture in portrait, re-fit on rotation, a tap reaching the desktop, and a readable Retry when Guacamole asks for its own login, the tunnel fails, no picture comes or the display is sized but blank; and the owner-only rule: no other signed-in account gets the owner's Guacamole login.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, /usr/lib/mios/ts/portal/desktops.ts
# AI-functions: TestStreamAndConfig, TestOwnerOnly, TestPageScript, TestPhoneBrowser

import base64
import json
import re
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

from mios_pipe.routing import portal_app, portal_guacamole, portal_proxy  # noqa: E402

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


class TestProxyBase(unittest.TestCase):
    """Guacamole's own page through the Portal proxy: its CSS and scripts load by relative name, so the page's base
    must stay on /portal/proxy/<port>/guacamole/. A base at the proxy root 404s every file: the white page."""
    # Guacamole 1.5's index.html as served (webpack names; no <base> in the page).
    INDEX = (
        '<!DOCTYPE html><html ng-app="index" ng-controller="indexController"><head>'
        '<meta name="viewport" content="width=device-width, initial-scale=1"/>'
        '<link rel="icon" type="image/png" href="images/logo-64.png"/>'
        '<link href="1.guacamole.c2fc0ad3.css" rel="stylesheet"><link href="guacamole.02ba4b77.css" rel="stylesheet">'
        '</head><body><div ng-view></div>'
        '<script type="text/javascript" src="guacamole-common-js/all.min.js"></script>'
        '<script src="1.guacamole.f8f0c1a2.js"></script><script src="guacamole.02ba4b77.js"></script></body></html>'
    )

    def assets(self, page: str, page_url: str) -> list:
        from urllib.parse import urljoin
        import re as _re
        base = _re.search(r'<base\b[^>]*\bhref="([^"]*)"', page)
        root = urljoin(page_url, base[1]) if base else page_url
        return [urljoin(root, u) for u in _re.findall(r'(?:href|src)="([^"]+)"', page) if not u.startswith(("http", "/portal/proxy/8220/guacamole/\""))]

    def test_guacamole_page_loads_its_files_from_its_own_folder(self):
        for path in ("/guacamole/", "/guacamole/index.html"):
            page = portal_proxy._rewrite_html(self.INDEX, 8220, path)
            got = [u for u in self.assets(page, "https://portal.tail0000.ts.net/portal/proxy/8220" + path) if "<base" not in u]
            self.assertTrue(got)
            for url in got:
                if url.endswith("/guacamole/"):
                    continue
                self.assertTrue(url.startswith("https://portal.tail0000.ts.net/portal/proxy/8220/guacamole/"), (path, url))

    def test_a_pages_own_base_keeps_its_path_under_the_proxy(self):
        rewrite = portal_proxy._rewrite_html
        self.assertIn('<base href="/portal/proxy/8220/guacamole/">', rewrite('<head><base href="/guacamole/"></head>', 8220, "/guacamole/"))
        self.assertIn('<base href="/portal/proxy/8220/guacamole/">', rewrite('<head><base href=""></head>', 8220, "/guacamole/"))
        self.assertIn('<base href="/portal/proxy/8220/">', rewrite("<head></head>", 8220, "/index.html"))
        self.assertIn('<base href="/portal/proxy/8220/">', rewrite("<head></head>", 8220))
        self.assertIn('<base href="/portal/proxy/8220/x/">', rewrite('<head><base href="/portal/proxy/8220/x/"></head>', 8220, "/"))

    def test_a_path_cannot_break_out_of_the_base_attribute(self):
        out = portal_proxy._rewrite_html("<head></head>", 8220, '/"><script>alert(1)</script>/x')
        self.assertNotIn("<script>", out)
        out = portal_proxy._rewrite_html('<head><base href="/a b"></head>', 8220, "/")
        self.assertIn('<base href="/portal/proxy/8220/a%20b">', out)


class TestProxyRevalidation(unittest.TestCase):
    """A page the proxy rewrote is not the app's bytes: a browser holding a copy from before a rewrite fix must not
    revalidate it into a 304 and keep it (the iPhone's second white Guacamole page). Files keep their caching."""

    def _proxy(self, headers, up_status=200, up_type="text/html", up_headers=None):
        import asyncio
        import types
        seen = {}

        class Client:
            def __init__(self, **kw):
                pass

            async def __aenter__(self):
                return self

            async def __aexit__(self, *a):
                return False

            async def request(self, method, target, headers=None, content=b""):
                seen["headers"] = {k.lower(): v for k, v in (headers or {}).items()}
                h = {"content-type": up_type, **(up_headers or {})} if up_type else dict(up_headers or {})
                body = b"<html><head></head><body></body></html>" if up_type == "text/html" else b"x"
                return types.SimpleNamespace(status_code=up_status, content=body if up_status == 200 else b"",
                                             headers=httpx_headers(h))

        import httpx

        def httpx_headers(h):
            return httpx.Headers(h)

        class Req:
            def __init__(self, h):
                self.headers = h
                self.method = "GET"
                self.url = types.SimpleNamespace(query="", scheme="https")

            async def body(self):
                return b""
        resp = asyncio.run(portal_proxy.proxy_http(Req(headers), 8220, "guacamole/", {8220: {"local": "http://127.0.0.1:8220"}},
                                                   client_factory=Client))
        return resp, seen["headers"]

    def test_a_page_is_fetched_whole_and_never_revalidated(self):
        for dest in ({"sec-fetch-dest": "iframe"}, {"sec-fetch-dest": "document"}, {"accept": "text/html,*/*"}):
            resp, sent = self._proxy({**dest, "if-none-match": '"old"', "if-modified-since": "Thu, 11 Dec 2026 00:00:00 GMT"},
                                     up_headers={"etag": '"new"', "last-modified": "Fri, 12 Dec 2026 00:00:00 GMT",
                                                 "cache-control": "max-age=3600"})
            self.assertNotIn("if-none-match", sent, dest)
            self.assertNotIn("if-modified-since", sent, dest)
            self.assertNotIn("etag", resp.headers, dest)
            self.assertNotIn("last-modified", resp.headers, dest)
            self.assertEqual(resp.headers.get("cache-control"), "no-cache", dest)
            self.assertIn('<base href="/portal/proxy/8220/guacamole/">', resp.body.decode(), dest)

    def test_files_keep_their_validators(self):
        resp, sent = self._proxy({"sec-fetch-dest": "script", "accept": "*/*", "if-none-match": '"js"'},
                                 up_type="application/javascript", up_headers={"etag": '"js"'})
        self.assertEqual(sent.get("if-none-match"), '"js"')
        self.assertEqual(resp.headers.get("etag"), '"js"')


class _Req:
    def __init__(self, headers=None):
        self.headers = headers or {}


class TestOwnerOnly(unittest.TestCase):
    """The page signs in to Guacamole with the OWNER's login, so only the owner's own Portal session may get it: every
    other signed-in account fails closed, and Guacamole is never even asked for a token for them."""

    def _run(self, session, raises=False, cid=CID, bindings=frozenset()):
        import asyncio
        from unittest import mock
        import types
        calls = []

        async def signed_in(_request):
            if raises:
                raise RuntimeError("database gone")
            return session

        async def token(*args):
            calls.append(args)
            return "T" * 32

        fake_auth = types.ModuleType("mios_pipe.auth")
        fake_auth._signed_in = signed_in
        fake_portal = types.ModuleType("mios_pipe.routing.portal")
        fake_portal._portal_authed = lambda request: True
        fake_portal.PORTAL_USER, fake_portal.PORTAL_PASSWORD = "machine", "not-a-real-password"
        fake_home = types.ModuleType("mios_pipe.routing.portal_home")
        fake_home._merged = lambda: MERGED
        import mios_pipe
        import mios_pipe.routing as routing
        with mock.patch.dict(sys.modules, {"mios_pipe.auth": fake_auth, "mios_pipe.routing.portal": fake_portal,
                                           "mios_pipe.routing.portal_home": fake_home}), \
                mock.patch.object(mios_pipe, "auth", fake_auth, create=True), \
                mock.patch.object(routing, "portal", fake_portal, create=True), \
                mock.patch.object(routing, "portal_home", fake_home, create=True), \
                mock.patch.object(portal_app, "guacamole_token", token), \
                mock.patch.object(portal_guacamole, "guacamole_bindings", lambda merged: set(bindings)):
            response = asyncio.run(portal_app.portal_desktop(_Req(), cid))
        return response, calls

    def test_owner_gets_the_stream_signed_in(self):
        response, calls = self._run({"uid": 1000, "is_admin": True, "username": "owner"})
        self.assertEqual(response.status_code, 200)
        self.assertEqual(len(calls), 1)
        self.assertIn("?token=" + "T" * 32, response.body.decode())

    def test_other_accounts_never_inherit_the_owners_login(self):
        for who in ({"uid": 2000, "is_admin": False, "username": "gaboo"},
                    {"uid": 1001, "is_admin": True, "username": "another-admin"},
                    {"uid": "1000", "is_admin": True},          # a uid that is not an int is nobody
                    {}):                                          # a tailnet identity or caller key, no person
            response, calls = self._run(who)
            self.assertEqual(response.status_code, 403, who)
            self.assertEqual(calls, [], who)
            self.assertNotIn("token=", response.body.decode(), who)
            self.assertIn("owner only", response.body.decode(), who)

    def test_gateway_lists_each_desktop_for_the_portal_page(self):
        # /portal/desktop with no connection: one full-screen button per desktop of this machine, Guacamole's own page
        # only as the fallback, and no Guacamole token on the page.
        response, calls = self._run({"uid": 1000, "is_admin": True, "username": "owner"}, cid="",
                                    bindings={("mios@x570", "mios"), ("windows@x570", "mios")})
        body = response.body.decode()
        self.assertEqual(response.status_code, 200)
        self.assertEqual(calls, [])
        links = re.findall(r'<a class="go mios-glass" href="([^"]+)">([^<]+)</a>', body)
        self.assertEqual([label for _, label in links], ["mios@x570", "windows@x570"])
        for href, label in links:
            cid = href.split("c=", 1)[1].replace("%3D", "=").replace("%2F", "/").replace("%2B", "+")
            self.assertEqual(portal_guacamole.guacamole_client_binding(cid), (label, "mios"))
        self.assertIn('href="/portal/proxy/8220/guacamole/">Guacamole in the browser', body)
        self.assertNotIn("token", body)
        empty, _ = self._run({"uid": 1000}, cid="")
        self.assertIn("No desktop on this machine", empty.body.decode())

    def test_gateway_list_is_owner_only_too(self):
        for who, code in (({"uid": 2000, "username": "gaboo"}, 403), ({}, 403), (None, 503)):
            response, _ = self._run(who, cid="", bindings={("mios@x570", "mios")})
            self.assertEqual(response.status_code, code, who)
            self.assertNotIn("/portal/desktop?c=", response.body.decode(), who)

    def test_no_answer_fails_closed(self):
        for session, raises in ((None, False), ({"uid": 1000}, True)):
            response, calls = self._run(session, raises)
            self.assertEqual(response.status_code, 503)
            self.assertEqual(calls, [])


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
  var layer=document.createElement("canvas");layer.width=layer.height=0;
  var display={getWidth:function(){return w;},getHeight:function(){return w?720:0;},getDefaultLayer:function(){return {getCanvas:function(){return layer;}};}};
  var client={client:{sendKeyEvent:function(){},getDisplay:function(){return display;}},
              clientState:{connectionState:"CONNECTING"},clientProperties:{}};
  var scope={client:client,$parent:null,$applyAsync:function(){}};
  window.angular={element:function(){return {scope:function(){return scope;}};}};
  setTimeout(function(){
    if(how==="draw"||how==="sized"){w=1280;layer.width=1280;layer.height=720;client.clientState.connectionState="CONNECTED";}
    // "sized": Guacamole knows the size but nothing is painted yet (a transparent layer), which is not a picture
    if(how==="draw"){var x=layer.getContext("2d");x.fillStyle="#000";x.fillRect(0,0,1280,720);x.fillStyle="#2a6";x.fillRect(100,100,200,80);}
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
        for how in ("draw", "login", "tunnel", "never", "sized"):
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
            ("sized", "picture"),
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
