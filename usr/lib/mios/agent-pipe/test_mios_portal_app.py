# AI-hint: Sibling unit test for portal_app (GET /portal/desktop, the phone's full-screen Guacamole desktop) and portal_guacamole.portal_desktop_href: the stream address and its refusals, [portal.app] fallbacks, the page's pure JS run under node (uniform fit in portrait and landscape at any pixel ratio, a device keyboard shrinks the canvas while a pinch holds it, each failure stage gives readable text), and an iPhone-emulated browser run of the real page against a stub Guacamole: first picture in portrait, re-fit on rotation, a tap reaching the desktop, and a readable Retry when Guacamole asks for its own login, the tunnel fails, no picture comes or the display is sized but blank, the glass keyboard typing Ctrl+c with the modifier held around the key and the stream fitted above it, and a view-only embed tile that takes no tap or key and asks its page to open; the glass keyboard module under node (every key's X11 keysym, sticky and locked modifiers pressed and released in order, Ctrl+Alt+Del, local Caps, key repeat at [portal.app].repeat_ms, mutants that must fail, SSOT defaults and overlay fallback); the page and keyboard CSS free of literal sizes, blurs and colours (and a reintroduced one caught), drawn with and following the SSOT glass; embed only for a same-origin frame; /portal/osk.js with its ETag; and the owner-only rule: no other signed-in account gets the owner's Guacamole login.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, /usr/lib/mios/ts/portal/desktops.ts
# AI-functions: TestStreamAndConfig, TestOwnerOnly, TestPageScript, TestPhoneBrowser, TestGlassKeyboard, TestStreamPage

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

    def test_guacamole_decodes_with_plain_images_and_other_apps_are_untouched(self):
        """Guacamole 1.6.0 freezes for good when one ImageDecoder picture never arrives; the switch must run first."""
        page = portal_proxy._rewrite_html(self.INDEX, 8220, "/guacamole/")
        self.assertIn("window.ImageDecoder=undefined", page)
        self.assertEqual(page.index("<script"), page.index(portal_proxy._GUAC_PLAIN_IMAGES))
        self.assertNotIn("ImageDecoder", portal_proxy._rewrite_html(self.INDEX, 8080, "/app/"))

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

    def _run(self, session, raises=False, cid=CID, bindings=frozenset(), headers=None, embed="",
             own="", place=(frozenset(), ())):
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

        async def desktop_place(_merged):
            return set(place[0]), list(place[1])
        fake_home.desktop_place = desktop_place
        import mios_pipe
        import mios_pipe.routing as routing
        with mock.patch.dict(sys.modules, {"mios_pipe.auth": fake_auth, "mios_pipe.routing.portal": fake_portal,
                                           "mios_pipe.routing.portal_home": fake_home}), \
                mock.patch.object(mios_pipe, "auth", fake_auth, create=True), \
                mock.patch.object(routing, "portal", fake_portal, create=True), \
                mock.patch.object(routing, "portal_home", fake_home, create=True), \
                mock.patch.object(portal_app, "guacamole_token", token), \
                mock.patch.object(portal_guacamole, "guacamole_bindings", lambda merged: set(bindings)):
            response = asyncio.run(portal_app.portal_desktop(_Req(headers), cid, embed, own))
        return response, calls

    def test_owner_gets_the_stream_signed_in(self):
        response, calls = self._run({"uid": 1000, "is_admin": True, "username": "owner"})
        self.assertEqual(response.status_code, 200)
        self.assertEqual(len(calls), 1)
        self.assertIn("?token=" + "T" * 32, response.body.decode())

    def test_embed_is_the_view_only_tile_only_in_a_same_origin_frame(self):
        owner = {"uid": 1000, "is_admin": True, "username": "owner"}
        framed = {"sec-fetch-dest": "iframe", "sec-fetch-site": "same-origin"}
        tile, _ = self._run(owner, headers=framed, embed="1")
        self.assertIn("<body data-embed>", tile.body.decode())
        self.assertNotIn('id="bar"', tile.body.decode())
        self.assertEqual(tile.headers["content-security-policy"], "frame-ancestors 'self'")
        for headers in ({}, {"sec-fetch-dest": "document", "sec-fetch-site": "none"}):
            full, _ = self._run(owner, headers=headers, embed="1")
            self.assertNotIn("<body data-embed>", full.body.decode(), headers)
            self.assertIn('id="bar"', full.body.decode(), headers)

    def test_own_desktop_opens_over_the_mesh_portals_only(self):
        owner = {"uid": 1000, "is_admin": True, "username": "owner"}
        peers = ["https://mios-ps5.tail1.ts.net", "https://portal.tail1.ts.net"]
        has = {("mios@mios-b550", "mios"), ("mios@mios-ps5", "mios"), ("gnome@mios-b550", "mios")}
        framed = {"sec-fetch-dest": "iframe", "sec-fetch-site": "same-site"}
        page, calls = self._run(owner, cid="", own="1", bindings=has, headers=framed, place=({"mios-b550"}, peers))
        body = page.body.decode()
        self.assertEqual(page.status_code, 200)
        self.assertEqual(len(calls), 1)
        self.assertEqual(page.headers["content-security-policy"], "frame-ancestors 'self' " + " ".join(peers))
        self.assertIn(CID.rstrip("="), body)
        cfg = json.loads(re.search(r'id="cfg">(.*?)</script>', body)[1])
        self.assertEqual((cfg["own"], cfg["parents"]), (True, peers))
        # No known mesh: only this Portal may show it. Another site, or a named connection from a peer, gets no page.
        alone, _ = self._run(owner, cid="", own="1", bindings=has, headers=framed, place=({"mios-b550"}, ()))
        self.assertEqual(alone.headers["content-security-policy"], "frame-ancestors 'self'")
        for cid, own, site in (("", "1", "cross-site"), (CID, "", "same-site"), (CID, "1", "same-site"), ("", "", "same-site")):
            r, calls = self._run(owner, cid=cid, own=own, bindings=has, headers={**framed, "sec-fetch-site": site},
                                 place=({"mios-b550"}, peers))
            self.assertEqual((r.status_code, calls), (303, []), (cid, own, site))
        plain, _ = self._run(owner, bindings=has)
        self.assertEqual(plain.headers["content-security-policy"], "frame-ancestors 'self'")
        # Nobody but the owner, and no guess between two desktops.
        for who, code in (({"uid": 2000}, 403), (None, 503)):
            r, calls = self._run(who, cid="", own="1", bindings=has, headers=framed, place=({"mios-b550"}, peers))
            self.assertEqual((r.status_code, calls), (code, []))
        r, calls = self._run(owner, cid="", own="1", bindings=has, headers=framed, place=({"mios-b550", "mios-ps5"}, peers))
        self.assertEqual((r.status_code, calls), (404, []))

    def test_portal_origins_are_the_named_mesh_portals(self):
        from mios_pipe.routing import portal_home
        ssot = {"host_tags": ["tag:mios-blade"], "services": {"items": {
            "portal": {"enabled": True, "routes": ["portal"]}, "forge": {"enabled": True, "routes": ["forge_http"]}}}}
        net = {"suffix": "tail1.ts.net", "self": {"dns_name": "mios-b550.tail1.ts.net.", "tags": ["tag:mios-blade"]},
               "peers": [{"dns_name": "mios-ps5.tail1.ts.net", "tags": ["tag:mios-blade"]},
                         {"dns_name": "iphone.tail1.ts.net", "tags": []}, {"dns_name": "guest.tail1.ts.net", "tags": ["tag:guest"]},
                         {"dns_name": "x.other.ts.net", "tags": ["tag:mios-blade"]},
                         {"dns_name": "a;b.tail1.ts.net", "tags": ["tag:mios-blade"]}]}
        self.assertEqual(portal_home.portal_origins(ssot, net),
                         ["https://mios-b550.tail1.ts.net", "https://mios-ps5.tail1.ts.net", "https://portal.tail1.ts.net"])
        # The shared name counts also on a machine that does not serve it itself: another one does (b550, Dec 2026).
        ssot["services"]["items"]["portal"]["enabled"] = False
        self.assertIn("https://portal.tail1.ts.net", portal_home.portal_origins(ssot, net))
        for suffix in ("", "ts.net", "tail1.example.com", "*.ts.net"):
            self.assertEqual(portal_home.portal_origins(ssot, {**net, "suffix": suffix}), [], suffix)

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
            # It covers the whole canvas: rounding may cut a sliver off one side, never leave a bar.
            self.assertGreaterEqual(r["width"] * r["scale"], w - 1e-6)
            self.assertGreaterEqual(r["height"] * r["scale"], h - 1e-6)
            self.assertAlmostEqual(r["left"], (w - r["width"] * r["scale"]) / 2)
            self.assertAlmostEqual(r["top"], (h - r["height"] * r["scale"]) / 2)
            self.assertTrue(
                r["width"] * r["scale"] - w < 5 and r["height"] * r["scale"] - h < 5
            )
        self.assertLessEqual(got[0]["pixels"][1], 1080)
        self.assertEqual(
            got[2],
            {"width": 393, "height": 852, "scale": 1, "left": 0, "top": 0, "pixels": [1179, 2556]},
        )

    def test_a_capped_size_is_even_so_the_desktop_can_draw_at_scale_2(self):
        # 402 x 874 CSS px at dpr 3 under a 1600 px cap was 735 x 1599, which Hyprland can only divide by 1.5.
        got = _node("console.log(JSON.stringify([[402,874],[440,956],[393,852],[874,402]].map(function(c){"
                    "return fit(c[0],c[1],3,1600,1600);})))")
        self.assertEqual(got[0]["pixels"], [732, 1596])
        for (w, h), r in zip(((402, 874), (440, 956), (393, 852), (874, 402)), got):
            self.assertEqual([n % 2 for n in r["pixels"]], [0, 0])
            self.assertLessEqual(max(r["pixels"]), 1600)
            self.assertGreaterEqual(r["width"] * r["scale"], w - 1e-6)
            self.assertGreaterEqual(r["height"] * r["scale"], h - 1e-6)

    def test_fractional_dpr_grid_matches_the_wire_and_headless_scale(self):
        from pathlib import Path
        fallback = Path(_HERE).parents[3] / "tools/mios-portal-app/app/src/main/assets/desktop-grid.js"
        self.assertIn(portal_app._PHONE_GRID_JS, fallback.read_text())
        got = _node("""console.log(JSON.stringify([[484.0336,1048.7395],[1048.7395,484.0336]].map(
            ([w,h]) => phoneGrid(w,h,2.975000143,1600,1600,360))))""")
        for i,r in enumerate(got):
            self.assertEqual(r["pixels"], [[642,1392],[1392,642]][i])
            self.assertEqual([int(r[k]*2.975000143) for k in ("width","height")], r["pixels"])
            self.assertTrue(all(n*120 % 180 == 0 for n in r["pixels"]))
            self.assertTrue(0 <= r["left"] < 0.01 and 0 <= r["top"] < 0.01)

    def test_phone_grid_keeps_clean_modes_across_keyboard_and_orientation(self):
        sizes=[[484,1048],[484,976],[484,603],[484,708],[484,599],[484,300],
               [484,474],[484,763],[1048,484],[484,1048]]
        for ratio in (1.25,1.5,2,2.625,2.75,2.975000143,3,4):
            rows=_node("let k=240;console.log(JSON.stringify("+json.dumps(sizes)+
                ".map(([w,h])=>{const a=phoneGrid(w,h,"+str(ratio)+",1600,1600,360,k);"
                "if(a)k=a.scale120;return a})))")
            prior=240
            for (w,h),row in zip(sizes,rows):
                self.assertIsNotNone(row)
                dims=row["pixels"]
                self.assertEqual(dims,[int(row[key]*ratio) for key in ["width","height"]])
                self.assertTrue(all(0<n<=1600 and n%2==0 for n in dims))
                self.assertTrue(all(n*120%prior==0 for n in dims))
                prior=row["scale120"]
                self.assertTrue(120<=prior<=300 and prior%30==0)
                self.assertTrue(all(n*120%prior==0 for n in dims))
                self.assertLessEqual(row["width"]*row["scale"],w+1e-6)
                self.assertLessEqual(row["height"]*row["scale"],h+1e-6)
            if ratio==2.975000143:
                self.assertEqual(rows[-1]["pixels"],[642,1392])
                self.assertEqual(prior,180)
        synthetic=_node("console.log(JSON.stringify(phoneGrid(411,891,3.5,1920,3840,360,240)))")
        self.assertEqual(synthetic["pixels"],[728,1578])
        self.assertEqual(synthetic["scale120"],240)
        bad=_node("console.log(JSON.stringify([[0,1,2],[1,-1,2],[100,100,NaN],[300,400,0]]"
                  ".map(([w,h,d])=>phoneGrid(w,h,d,1600,1600,360))))")
        self.assertEqual(bad,[None]*4)

    def test_whole_window_preserves_coordinates_and_even_transport(self):
        cases = [[440,956],[393,852],[956,440],[820,1180],[360,740]]
        got = _node("console.log(JSON.stringify(" + json.dumps(cases) +
                    ".map(([w,h])=>wholeFrame(w,h,3,fit(w,h,3,1600,1600)))))")
        for (w,h),r in zip(cases,got):
            self.assertEqual([r["left"],r["top"]],[0,0])
            self.assertAlmostEqual(r["width"]*r["scale"],w)
            self.assertAlmostEqual(r["height"]*r["scale"],h)
            self.assertTrue(all(n % 2 == 0 and 0 < n <= 1600 for n in r["pixels"]))

    def test_turning_the_phone_never_asks_for_a_square_desktop(self):
        # 440 x 956 CSS px turned: the page is wide already while the visual viewport is still tall, and the reverse.
        got = _node(
            "console.log(JSON.stringify(["
            "canvasSize(956,440,956,440,{scale:1,width:440,height:956},440,956),"
            "canvasSize(440,956,440,956,{scale:1,width:956,height:440},956,440),"
            "canvasSize(956,440,956,440,{scale:1,width:956,height:200},440,956)]))"
        )
        self.assertEqual(got, [{"w": 956, "h": 440}, {"w": 440, "h": 956}, {"w": 956, "h": 200}])

    def test_device_keyboard_shrinks_canvas_but_pinch_keeps_it(self):
        got = _node(
            "console.log(JSON.stringify(["
            "canvasSize(393,852,393,852,{scale:1,width:393,height:852},0,0),"
            "canvasSize(393,852,393,852,{scale:1,width:393,height:500},393,852),"
            "canvasSize(393,852,393,852,{scale:2.5,width:150,height:300},393,852),"
            "canvasSize(0,0,393,852,null,0,0),"
            "canvasSize(393,852,393,852,{scale:1,width:393,height:759},0,0,93),"
            "canvasSize(393,852,393,852,{scale:1,width:393,height:490},393,852,93)]))"
        )
        self.assertEqual(got[0], {"w": 393, "h": 852})
        self.assertEqual(
            got[1], {"w": 393, "h": 500}
        )  # the stream fits above the device keyboard
        self.assertEqual(got[2], {"w": 393, "h": 852})  # a pinch keeps the last size
        self.assertEqual(got[3], {"w": 393, "h": 852})
        self.assertEqual(got[4], {"w": 393, "h": 852})  # safe area only
        self.assertEqual(got[5], {"w": 393, "h": 490})  # keyboard

    def test_ios_visible_rect_tracks_keyboard_pan_and_not_pinch(self):
        got = _node(
            "console.log(JSON.stringify(["
            "canvasOrigin(393,852,{w:393,h:500},{scale:1,offsetLeft:0,offsetTop:90},0,0),"
            "canvasOrigin(393,852,{w:393,h:500},{scale:2,offsetLeft:50,offsetTop:300},0,90),"
            "canvasOrigin(393,852,{w:393,h:852},{scale:1,offsetLeft:0,offsetTop:90},0,90),"
            "canvasOrigin(852,393,{w:800,h:350},{scale:1,offsetLeft:500,offsetTop:-2},0,0)]))"
        )
        self.assertEqual(got, [{"x":0,"y":90},{"x":0,"y":90},{"x":0,"y":0},{"x":52,"y":0}])

    def test_installed_phone_immersive_default_only(self):
        got = _node(
            "console.log(JSON.stringify(["
            "standaloneMode({navigator:{standalone:true},matchMedia:()=>({matches:false})}),"
            "standaloneMode({navigator:{},matchMedia:()=>({matches:true})}),"
            "standaloneMode({navigator:{},matchMedia:()=>({matches:false})}),"
            "immersiveDefault(true,true),immersiveDefault(true,false),immersiveDefault(false,true)]))"
        )
        self.assertEqual(got,[True,True,False,True,False,False])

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
            "prompt": {**base, "found": True, "asks": True, "ms": 10**9},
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
        self.assertEqual(got["prompt"], {"stage": "prompt", "fail": False, "text": ""})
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

    def test_adaptive_display_capability_stays_false_without_runtime_proof(self):
        cfg = {**portal_app.app_config({}), "adaptive_display": True}
        page = portal_app.desktop_html("/guac", cfg, {"bg":"#000000"}, "Desktop")
        self.assertIn('"adaptiveDisplay": false', page)
        self.assertNotIn('"adaptiveDisplay": true', page)

    def test_actual_frame_aspect_and_explicit_native_guac_fill(self):
        got = _node("""
          var fixed=displayLayout(393,852,1280,720),
              portrait=displayLayout(393,852,1179,2556),
              landscape=displayLayout(852,393,2556,1179),
              props={autoFit:true,minScale:fixed.fit,maxScale:3,scale:fixed.fit};
          var filled=setGuacLayout(props,fixed,true),fillScale=props.scale;
          var reset=setGuacLayout(props,fixed,false);
          props.autoFit=false;props.minScale=NaN;
          var refused=setGuacLayout(props,fixed,true);
          console.log(JSON.stringify({fixed:fixed,portrait:portrait,landscape:landscape,
            filled:filled,fillScale:fillScale,reset:reset,refused:refused,autoFit:props.autoFit,
            invalid:displayLayout(0,393,1280,720),unknown:setGuacLayout({},fixed,true)}));
        """)
        self.assertFalse(got["fixed"]["matched"])
        self.assertTrue(got["portrait"]["matched"])
        self.assertTrue(got["landscape"]["matched"])
        self.assertGreater(got["fixed"]["fill"],got["fixed"]["fit"])
        self.assertAlmostEqual(got["fillScale"],852/720)
        self.assertTrue(got["filled"] and got["reset"] and got["autoFit"])
        self.assertFalse(got["refused"])
        self.assertIsNone(got["invalid"])
        self.assertFalse(got["unknown"])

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
var q=new URLSearchParams((location.hash.split("?")[1])||""),how=q.get("how")||"draw",w=0,h=0;
window.resizes=[];window.addEventListener("resize",function(){window.resizes.push([innerWidth,innerHeight]);});
window.taps=[];
document.addEventListener("pointerdown",function(e){taps.push([e.clientX,e.clientY,innerWidth,innerHeight]);});
if(how==="login"){document.body.innerHTML='<div class="login-ui"><div class="login-fields"><input type="password"></div></div>';}
else{
  var layer=document.createElement("canvas");layer.width=layer.height=0;
  var display={getWidth:function(){return w;},getHeight:function(){return h;},getDefaultLayer:function(){return {getCanvas:function(){return layer;}};}};
  window.remoteFrame=function(width,height){w=width;h=height;layer.width=w;layer.height=h;
    var x=layer.getContext("2d");x.fillStyle="#000";x.fillRect(0,0,w,h);};
  window.keys=[];
  window.composites=0;
  display.flatten=function(){
    var copy=document.createElement("canvas");
    copy.width=w;copy.height=h;copy.getContext("2d").drawImage(layer,0,0);
    window.composites++;
    return copy;
  };
  var client={client:{sendKeyEvent:function(p,k){keys.push([p,k]);},getDisplay:function(){return display;}},
              clientState:{connectionState:"CONNECTING"},clientProperties:{autoFit:true,minScale:0.1,maxScale:3,scale:0.1}};
  window.guacProps=client.clientProperties;
  var scope={client:client,$parent:null,$applyAsync:function(){}};
  window.angular={element:function(){return {scope:function(){return scope;}};}};
  setTimeout(function(){
    if(how==="draw"||how==="sized"){w=1280;h=720;layer.width=1280;layer.height=720;client.clientState.connectionState="CONNECTED";}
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
        os.makedirs(os.path.join(cls.dir, "portal"))
        with open(os.path.join(cls.dir, "portal", "osk.js"), "w") as f:
            f.write(portal_app.osk_js(portal_app.app_config({})))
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
            with open(os.path.join(cls.dir, how + "-embed.html"), "w") as f:
                f.write(portal_app.desktop_html("/guac.html#/client/x?how=" + how, cfg, {"bg": "#000000"}, "MiOS desktop",
                                                True, embed=True, open_href="/portal/desktop?c=abc"))
        # The vendor look and a top-centre toolbar, for the wide-screen layout.
        from mios_pipe.routing import portal_glass
        import mios_toml
        vendor = mios_toml.load_vendor()
        assets = os.path.join(_LIB, "..", "..", "share", "mios", "portal")
        for name in ("xterm.js", "addon-fit.js", "xterm.css", "home.js"):
            shutil.copyfile(os.path.join(assets, name), os.path.join(cls.dir, "portal", name))
        with open(os.path.join(cls.dir, "term.html"), "w") as f:
            f.write(portal_proxy.render_terminal_html(8310, "Console", mios_toml.colors(vendor),
                                                      portal_glass.glass_head(vendor)))
        from mios_pipe.routing import portal_home
        home = portal_home.home_config(vendor)
        with open(os.path.join(cls.dir, "home.html"), "w") as f:
            f.write(portal_home.shell_html("", "", portal_home.boot_payload(home, "", "phone", vendor)))
        wide = {**portal_app.app_config(vendor), "first_frame_s": 2, "toolbar": "top-center"}
        with open(os.path.join(cls.dir, "wide.html"), "w") as f:
            f.write(portal_app.desktop_html("/guac.html#/client/x?how=draw", wide, mios_toml.colors(vendor), "MiOS desktop",
                                            True, portal_glass.glass_head(vendor)))
        cls.wide_cfg = wide
        with open(os.path.join(cls.dir, "tile.html"), "w") as f:
            f.write('<!DOCTYPE html><body style="margin:0"><iframe id="t" src="/draw-embed.html" style="width:390px;height:220px;border:0">'
                    '</iframe><script>window.msgs=[];addEventListener("message",function(e){msgs.push(e.data);});</script></body>')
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
        cls.httpd.server_close()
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
            page.tap(".mios-osk button[data-k=Hide]")
            page.wait_for_function("document.querySelector('#stream').getBoundingClientRect().height > 660")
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

    def test_a_phone_fills_a_fixed_frame_by_default_and_does_not_claim_resize(self):
        ctx = self.browser.new_context(**self.pw.devices["iPhone 13"])
        try:
            page = ctx.new_page()
            page.add_init_script("Object.defineProperty(navigator,'standalone',{value:true})")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            self.assertEqual(page.locator("body").get_attribute("data-display-aspect"),"letterboxed")
            self.assertEqual(page.locator("body").get_attribute("data-display-adaptive"),"unverified")
            frame=page.frame_locator("#stream").locator("body")
            self.assertFalse(frame.evaluate("()=>window.guacProps.autoFit"))
            self.assertGreater(frame.evaluate("()=>window.guacProps.scale"),0.5)
            page.tap("#handle");page.tap("#morebtn");page.tap("#layout")
            self.assertTrue(frame.evaluate("()=>window.guacProps.autoFit"))
            self.assertEqual(page.locator("body").get_attribute("data-display-adaptive"),"unverified")
            page.tap("#morebtn");page.tap("#layout")
            self.assertFalse(frame.evaluate("()=>window.guacProps.autoFit"))
        finally:
            ctx.close()

    @staticmethod
    def _simulate_pip_window(page):
        # Only the host PiP transition is simulated. The canvas, captured
        # video track, compositing and original Guacamole fixture are real.
        page.add_init_script("""(() => {
            Object.defineProperty(document,'pictureInPictureEnabled',{value:true});
            Object.defineProperty(document,'pictureInPictureElement',{get:()=>window.pipVideo||null});
            HTMLVideoElement.prototype.requestPictureInPicture=function(){
                window.pipVideo=this;
                window.pipTrack=this.srcObject.getVideoTracks()[0];
                this.dispatchEvent(new Event('enterpictureinpicture'));
                return Promise.resolve({});
            };
            document.exitPictureInPicture=async()=>{
                const video=window.pipVideo;window.pipVideo=null;
                video.dispatchEvent(new Event('leavepictureinpicture'));
            };
        })()""")

    def test_large_pip_bounds_real_layer_reads_and_keeps_one_client(self):
        ctx=self.browser.new_context(viewport={"width":1100,"height":700})
        try:
            page=ctx.new_page()
            proofs=[]
            def validate(route):
                proofs.append(True)
                route.fulfill(status=200,content_type="application/javascript",body="")
            page.route("**/portal/home.js",validate)
            self._simulate_pip_window(page)
            page.add_init_script("""(() => {
              const capture=HTMLCanvasElement.prototype.captureStream;
              HTMLCanvasElement.prototype.captureStream=function(rate){
                window.output=this;window.rate=rate;return capture.call(this,rate);
              };
              const paint=CanvasRenderingContext2D.prototype.drawImage;
              const fill=CanvasRenderingContext2D.prototype.fillRect;
              window.budget=[];
              CanvasRenderingContext2D.prototype.fillRect=function(...args){
                if(this.canvas.width===960&&this.canvas.height===540)
                  budget.push({at:performance.now(),pixels:0});
                return fill.apply(this,args);
              };
              CanvasRenderingContext2D.prototype.drawImage=function(source,...args){
                if(this.canvas.width===960&&this.canvas.height===540){
                  if(args.length!==8||args[3]!==1)throw Error("unbounded PiP source read");
                  budget[budget.length-1].pixels+=args[2]*args[3];
                }
                return paint.call(this,source,...args);
              };
            })()""")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            frame=page.frame_locator("#stream").locator("body")
            frame.evaluate("""()=>{
              remoteFrame(3840,2160);
              window.originalClient=client;
              window.flatCalls=0;
              display.flatten=()=>{flatCalls++;throw Error("full-size copy forbidden")};
              const make=(c,x,y,z)=>({width:c.width,height:c.height,alpha:255,x,y,z,
                matrix:[1,0,0,1,0,0],children:{},getCanvas:()=>c,getElement:()=>c});
              window.base=make(layer,0,0,0);display.getDefaultLayer=()=>base;
              function tile(color,z){
                const c=document.createElement("canvas");c.width=400;c.height=200;
                const g=c.getContext("2d");g.fillStyle=color;g.fillRect(0,0,400,200);
                return make(c,80,80,z);
              }
              base.children={upper:tile("red",2),lower:tile("blue",1)};
              base.children.upper.alpha=128;
            }""")
            identity=frame.evaluate("()=>performance.timeOrigin")
            page.locator("#handle").click();page.locator("#pip").click()
            page.wait_for_function("window.pipVideo || document.querySelector('#pip').textContent==='Open picture in picture'",timeout=6000)
            if not page.evaluate("!!window.pipVideo"):
                page.locator("#handle").click();page.locator("#pip").click()
            page.wait_for_function("window.pipVideo && pipVideo.videoWidth===960 && budget.length>=2")
            self.assertEqual(page.evaluate("[output.width,output.height,rate]"),[960,540,6])
            self.assertEqual(page.evaluate("Array.from(output.getContext('2d').getImageData(32,32,1,1).data)"),[128,0,127,255])
            before=len(proofs)
            page.evaluate("""()=>{
                window.trackBefore=pipTrack;
                (navigator.connection||window).dispatchEvent(new Event(navigator.connection?"change":"online"));
            }""")
            frame.evaluate("""()=>{
                const g=base.children.upper.getCanvas().getContext('2d');
                g.fillStyle="lime";g.fillRect(0,0,400,200);
            }""")
            page.wait_for_function("output.getContext('2d').getImageData(32,32,1,1).data[1]>=127")
            self.assertGreater(len(proofs),before)
            self.assertTrue(page.evaluate("trackBefore===pipTrack && pipTrack.readyState==='live'"))
            self.assertEqual(frame.evaluate("()=>[performance.timeOrigin,client===originalClient,flatCalls,w,h]"),[identity,True,0,3840,2160])
            self.assertEqual(page.locator("iframe").count(),1)
            for sample in page.evaluate("budget"):
                self.assertLessEqual(sample["pixels"],4194304)
                self.assertGreater(sample["pixels"],0)
            self.assertTrue(page.evaluate("""budget.every(b=>{
                const last=budget.filter(a=>a.at<=b.at && a.at>b.at-990);
                return last.length<=6 && last.reduce((n,s)=>n+s.pixels,0)<=8000000;
            })"""))
            # Layer multiplication cannot overflow the work cap or fall back to flatten.
            frame.evaluate("()=>{base.children={a:{...base,z:1,children:{}},b:{...base,z:2,children:{}}}}")
            page.wait_for_function("!window.pipVideo && pipTrack.readyState==='ended'",timeout=6000)
            self.assertEqual(frame.evaluate("()=>flatCalls"),0)
            self.assertEqual(page.locator("video").count(),0)
        finally:
            ctx.close()

    def test_pip_composites_the_current_display_and_releases_on_revocation(self):
        ctx = self.browser.new_context(viewport={"width":1100,"height":700})
        try:
            page = ctx.new_page()
            authorized = [True]
            page.route("**/portal/home.js", lambda route: route.fulfill(
                status=200 if authorized[0] else 401, content_type="application/javascript", body=""))
            self._simulate_pip_window(page)
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            frame=page.frame_locator("#stream").locator("body")
            identity=frame.evaluate("()=>performance.timeOrigin")
            self.assertEqual(frame.evaluate("()=>window.composites"),0)
            page.locator("#handle").click()
            page.locator("#pip").click()
            page.wait_for_function("window.pipVideo || document.querySelector('#pip').textContent==='Open picture in picture'",timeout=6000)
            if not page.evaluate("!!window.pipVideo"):
                page.locator("#handle").click()
                page.locator("#pip").click()
            page.wait_for_function("window.pipVideo && window.pipVideo.videoWidth>0 && window.pipVideo.muted",timeout=5000)
            page.wait_for_function("document.querySelector('#stream').contentWindow.composites>=3",timeout=5000)
            self.assertEqual(page.evaluate("document.querySelectorAll('iframe').length"),1)
            self.assertEqual(page.evaluate("pipTrack.readyState"),"live")
            self.assertLessEqual(page.evaluate("pipVideo.videoWidth*pipVideo.videoHeight"),518400)
            authorized[0]=False
            page.wait_for_function("!window.pipVideo && !document.querySelector('video')",timeout=12000)
            self.assertEqual(page.evaluate("pipTrack.readyState"),"ended")
            self.assertEqual(frame.evaluate("()=>performance.timeOrigin"),identity)
        finally:
            ctx.close()

    def test_webkit_pip_rejection_never_claims_visibility(self):
        ctx = self.browser.new_context(viewport={"width":1100,"height":700})
        try:
            page=ctx.new_page()
            page.route("**/portal/home.js",lambda route:route.fulfill(status=200,content_type="application/javascript",body=""))
            page.add_init_script("""(() => {
                Object.defineProperty(document,'pictureInPictureEnabled',{value:false});
                HTMLVideoElement.prototype.webkitSupportsPresentationMode=()=>true;
                HTMLVideoElement.prototype.webkitSetPresentationMode=function(){throw Error("Unavailable");};
            })()""")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            page.locator("#handle").click();page.locator("#pip").click()
            page.wait_for_function("!document.querySelector('video') || document.querySelector('#pip').textContent==='Open picture in picture'",timeout=6000)
            if page.evaluate("!!document.querySelector('video')"):
                page.locator("#handle").click();page.locator("#pip").click()
            page.wait_for_function("document.querySelector('#pip').textContent==='PiP unavailable here'", timeout=6000)
            self.assertEqual(page.locator("#pip").get_attribute("aria-pressed"),"false")
            self.assertEqual(page.locator("video").count(),0)
            self.assertEqual(page.locator("iframe").count(),1)
        finally:
            ctx.close()

    def test_android_grid_first_load_and_old_host_ime_without_navigation(self):
        # Fractional mobile DPR must be validated before the first iframe load.
        ctx=self.browser.new_context(viewport={"width":484,"height":1048}, is_mobile=True,
             has_touch=True,device_scale_factor=2.975000143,
             user_agent="Mozilla/5.0 (Linux; Android; wv) AppleWebKit/537.36 Mobile")
        try:
            page=ctx.new_page()
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            stream=page.frame_locator("#stream").locator("body")
            identity=stream.evaluate("()=>performance.timeOrigin")
            self.assertEqual(page.locator("#stream").get_attribute("data-pixels"),"642x1392")
            # The browser sees the Guacamole raster, not the compositor scale.
            # A deliberate size change keeps the same client and touch mapping.
            self.assertEqual(page.locator("#stream").get_attribute("data-planned-scale120"),"180")
            self.assertEqual(page.locator("body").get_attribute("data-display-adaptive"),"unverified")
            page.evaluate("document.getElementById('touchsize').click()")
            page.wait_for_function("document.getElementById('stream').dataset.plannedScale120==='120'")
            dims=list(map(int,page.locator("#stream").get_attribute("data-pixels").split("x")))
            self.assertTrue(360<=min(dims)<450)
            stream.evaluate("(_, [w,h])=>window.remoteFrame(w,h)",dims)
            page.wait_for_function("document.body.dataset.displayResolution==='matched'")
            self.assertEqual(page.locator("#stream").get_attribute("data-framebuffer"),"x".join(map(str,dims)))
            self.assertEqual(page.locator("body").get_attribute("data-display-adaptive"),"unverified")
            self.assertEqual(stream.evaluate("()=>performance.timeOrigin"),identity)
            page.touchscreen.tap(242,524)
            x,y,iw,ih=stream.evaluate("()=>window.taps[window.taps.length-1]")
            self.assertAlmostEqual(x/iw,0.5,delta=0.02)
            self.assertAlmostEqual(y/ih,0.5,delta=0.02)
            page.evaluate("document.getElementById('touchsize').click()")
            page.wait_for_function("document.getElementById('stream').dataset.pixels==='642x1392'")
            self.assertEqual(page.locator("body").get_attribute("data-display-adaptive"),"unverified")
            # An older host advertises grid v1 but still emits an odd CSS-derived
            # wire size on intermediate resizes. Check the bundled Android path.
            from pathlib import Path
            script=(Path(_HERE).parents[3]/"tools/mios-portal-app/app/src/main/assets/desktop-grid.js").read_text()
            page.evaluate("""()=>{
              const cfg=document.getElementById("cfg");
              cfg.textContent=JSON.stringify({...JSON.parse(cfg.textContent),nativeGrid:1,validatedGrid:0});
              const root=document.documentElement;
              root.setAttribute('data-mios-native-dock','true');
              root.setAttribute('data-mios-native-desktop','true');
              root.style.setProperty('--mios-safe-top','49px');
              root.style.setProperty('--mios-safe-bottom','24px');
            }""")
            page.evaluate("()=>{"+script+"}")
            page.wait_for_function("document.getElementById('mios-transport-grid')!==null")
            page.evaluate("""()=>{
                const frame=document.getElementById("stream");
                frame.setAttribute('data-pixels','791x1594');
                document.getElementById('view').style.height='976px';
            }""")
            page.wait_for_function("document.querySelector('#stream').dataset.pixels==='642x1392'",timeout=4000)
            page.evaluate("document.getElementById('view').style.height=''")
            # During a rotation both axes can briefly report the old long side.
            # The native and hosted grids must both retain the previous raster.
            page.set_viewport_size({"width":1048,"height":1048})
            page.evaluate("()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(()=>done())))")
            self.assertEqual(page.locator("#stream").get_attribute("data-pixels"),"642x1392")
            self.assertEqual(stream.evaluate("()=>[innerWidth,innerHeight]"),[216,468])
            for w,h in [(484,1048),(484,708),(1048,484),(484,1048)]:
                page.set_viewport_size({"width":w,"height":h})
                page.wait_for_function("""([w,h])=>{
                  const a=document.getElementById('stream'),r=a.getBoundingClientRect();
                  const dims=[a.clientWidth,a.clientHeight].map(n=>Math.floor(n*devicePixelRatio));
                  return dims.every(n=>n>0 && n%2===0 && n<=1600) && a.dataset.pixels===dims.join('x')
                    && Math.abs(r.width-w)<2 && Math.abs(r.height-h)<2;
                }""",arg=[w,h],timeout=5500)
                self.assertEqual(page.locator("#view").bounding_box()["y"],0)
            self.assertEqual(stream.evaluate("()=>performance.timeOrigin"),identity)
            page.wait_for_function("document.getElementById('stream').dataset.pixels==='642x1392'",timeout=4000)
        finally:
            ctx.close()

    def test_android_desktop_tracks_controls_without_reloading_the_frame(self):
        ctx = self.browser.new_context(viewport={"width": 484, "height": 1048}, is_mobile=True, has_touch=True)
        try:
            page = ctx.new_page()
            page.add_init_script("""document.addEventListener('DOMContentLoaded', () => {
                const root=document.documentElement;
                root.setAttribute('data-mios-native-dock','true');
                root.style.setProperty('--mios-safe-top','49px');
                root.style.setProperty('--mios-safe-bottom','96px');
            });""")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/draw.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            stream = page.frame_locator("#stream").locator("body")
            first = stream.evaluate("()=>performance.timeOrigin")
            for bottom in (96, 24, 96):
                page.evaluate("b=>document.documentElement.style.setProperty('--mios-safe-bottom',b+'px')", bottom)
                page.wait_for_function("""b=>{const view=document.getElementById('view').getBoundingClientRect(),
                    picture=document.getElementById('stream').getBoundingClientRect();
                    return view.top===49 && view.bottom===innerHeight-b && Math.abs(picture.height-view.height)<4}""", arg=bottom)
                self.assertEqual(stream.evaluate("()=>performance.timeOrigin"), first)
                self.assertFalse(page.is_visible(".mios-osk"))
            page.evaluate("document.documentElement.setAttribute('data-mios-native-desktop','true')")
            page.wait_for_function("document.getElementById('view').getBoundingClientRect().top===0")
            self.assertEqual(page.locator("#view").bounding_box()["height"], 1048)
            self.assertEqual(stream.evaluate("()=>performance.timeOrigin"), first)
        finally:
            ctx.close()

    def test_home_screen_fullscreen_starts_without_keys_and_refits_real_frame(self):
        ctx = self.browser.new_context(**self.pw.devices["iPhone 13"])
        try:
            page = ctx.new_page()
            page.add_init_script("Object.defineProperty(navigator,'standalone',{value:true})")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            self.assertTrue(page.evaluate("document.body.hasAttribute('data-immersive')"))
            self.assertFalse(page.is_visible(".mios-osk"))
            self.assertTrue(page.is_visible("#handle"))
            page.wait_for_function("document.querySelector('#stream').getBoundingClientRect().height > 660")
            # folded, the handle waits at the right edge halfway down, clear of the desktop's own top bar and dock
            folded=page.locator("#handle").bounding_box();view=page.viewport_size
            self.assertGreater(folded["x"]+folded["width"],view["width"]-10)
            self.assertAlmostEqual(folded["y"]+folded["height"]/2,view["height"]/2,delta=3)
            page.tap("#handle");page.tap("#morebtn")
            self.assertLess(page.locator("#handle").bounding_box()["y"],60)
            self.assertEqual(page.inner_text("#full"),"Exit full screen")
            page.tap("#full")
            self.assertFalse(page.evaluate("document.body.hasAttribute('data-immersive')"))
            self.assertFalse(page.evaluate("document.querySelector('#more').classList.contains('open')"))
            page.tap("#morebtn");page.tap("#full")
            self.assertTrue(page.evaluate("document.body.hasAttribute('data-immersive')"))
            self.assertFalse(page.is_visible(".mios-osk"))
            # Real framebuffer replacement, without a viewport resize.
            frame=page.frame_locator("#stream").locator("body")
            n=frame.evaluate("()=>window.resizes.length")
            frame.evaluate("()=>window.remoteFrame(720,1280)")
            page.wait_for_function("n=>document.querySelector('#stream').contentWindow.resizes.length>n",arg=n)
            page.evaluate("""() => {
                Object.defineProperties(visualViewport,{height:{configurable:true,value:475},offsetTop:{configurable:true,value:80}});
                visualViewport.dispatchEvent(new Event('scroll'));
            }""")
            page.wait_for_function("Math.abs(document.querySelector('#stream').getBoundingClientRect().top-80)<1.5")
            self.assertAlmostEqual(page.locator("#stream").bounding_box()["height"],475,delta=2)
            handle=page.locator("#handle").bounding_box()
            self.assertGreaterEqual(handle["y"],79)
            self.assertLessEqual(handle["y"]+handle["height"],555)
            page.evaluate("""() => {
                Object.defineProperties(visualViewport,{height:{configurable:true,value:664},offsetTop:{configurable:true,value:0}});
                visualViewport.dispatchEvent(new Event('resize'));
            }""")
            page.wait_for_function("document.querySelector('#stream').getBoundingClientRect().height>660")
            # Cramped landscape/keyboard height: More must remain a scrollable
            # visible menu, not extend under the keyboard.
            page.evaluate("""() => {
                Object.defineProperties(visualViewport,{height:{configurable:true,value:140},offsetTop:{configurable:true,value:80}});
                visualViewport.dispatchEvent(new Event('resize'));
            }""")
            page.wait_for_function("document.documentElement.style.getPropertyValue('--mios-view-y')==='80px'")
            page.tap("#handle");page.tap("#morebtn")
            menu=page.locator("#more").bounding_box()
            self.assertGreaterEqual(menu["y"],79)
            self.assertLessEqual(menu["y"]+menu["height"],222)
            self.assertEqual(page.locator("#more").evaluate("e=>getComputedStyle(e).overflowY"),"auto")
        finally:
            ctx.close()

    def test_initial_home_display_check_measures_without_starting_a_stream(self):
        ctx = self.browser.new_context(viewport={"width":390,"height":844}, is_mobile=True, has_touch=True)
        try:
            page = ctx.new_page()
            page.add_init_script("Object.defineProperty(navigator,'standalone',{value:true})")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/home.html")
            page.locator(".mh-user summary").click()
            page.locator("[data-act=display-check]").click()
            probe = page.locator(".mh-display-check")
            self.assertTrue(probe.is_visible())
            self.assertEqual(page.locator("#stream").count(),0)
            self.assertIn("root 2",probe.inner_text())
            self.assertIn("Bottom hit",probe.inner_text())
            self.assertNotIn("http",probe.inner_text())
            for w,h in [(390,844),(844,390),(360,740)]:
                page.set_viewport_size({"width":w,"height":h})
                page.wait_for_function("h=>Math.abs(document.querySelector('.mh-edge-fixed').getBoundingClientRect().bottom-h)<1",arg=h)
                page.wait_for_function("()=>Math.abs(document.querySelector('.mh-edge-shell').getBoundingClientRect().bottom-document.querySelector('.mh-shell').getBoundingClientRect().bottom)<1")
            probe.locator("button").click()
            self.assertEqual(page.locator(".mh-display-check").count(),0)
            self.assertEqual(page.locator("#stream").count(),0)
        finally:
            ctx.close()

    def test_standalone_uses_reachable_window_edge_even_with_zero_insets(self):
        ctx=self.browser.new_context(viewport={"width":440,"height":956}, is_mobile=True,
                                     device_scale_factor=3, has_touch=True)
        try:
            page=ctx.new_page()
            page.add_init_script("Object.defineProperty(navigator,'standalone',{value:true})")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            stamp=page.frame_locator("#stream").locator("body").evaluate("()=>performance.timeOrigin")
            for w,h,gap in ((440,956,62),(393,852,59),(956,440,34),(820,1180,48),(360,740,0)):
                page.set_viewport_size({"width":w,"height":h})
                page.evaluate("""h=>{
                    Object.defineProperty(visualViewport,'height',{configurable:true,value:h});
                    visualViewport.dispatchEvent(new Event('resize'));
                }""",h-gap)
                page.wait_for_function("""h=>Math.abs(document.querySelector('#stream').getBoundingClientRect().bottom-h)<1""",arg=h)
                rect=page.locator("#stream").bounding_box()
                self.assertAlmostEqual(rect["x"],0,delta=1)
                self.assertAlmostEqual(rect["y"],0,delta=1)
                self.assertAlmostEqual(rect["width"],w,delta=1)
                self.assertTrue(page.evaluate("document.elementFromPoint(innerWidth/2,innerHeight-1).id==='stream'"))
            page.evaluate("""()=>{
                document.querySelector('#kbd').focus();
                Object.defineProperty(visualViewport,'height',{configurable:true,value:398});
                visualViewport.dispatchEvent(new Event('resize'));
            }""")
            page.wait_for_function("Math.abs(document.querySelector('#stream').getBoundingClientRect().height-398)<1")
            self.assertEqual(stamp,page.frame_locator("#stream").locator("body").evaluate("()=>performance.timeOrigin"))
        finally:
            ctx.close()

    def test_browser_fullscreen_rejection_and_escape_follow_actual_state(self):
        ctx=self.browser.new_context(viewport={"width":1100,"height":700})
        try:
            page=ctx.new_page()
            page.add_init_script("""(() => {
                Object.defineProperty(document,'fullscreenEnabled',{value:true});
                Object.defineProperty(document,'fullscreenElement',{get:()=>window.demoFull||null});
                Element.prototype.requestFullscreen=()=>Promise.reject(new Error('Denied'));
                document.exitFullscreen=()=>Promise.reject(new Error('Denied'));
            })()""")
            page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/draw.html")
            page.wait_for_function("document.body.dataset.stage==='ok'")
            page.locator("#handle").click()
            page.locator("#full").click()
            page.wait_for_function("document.querySelector('#full').textContent==='Full screen'")
            self.assertFalse(page.evaluate("document.body.hasAttribute('data-immersive')"))
            page.evaluate("""() => {window.demoFull=document.documentElement;document.dispatchEvent(new Event('fullscreenchange'));}""")
            page.wait_for_function("document.body.hasAttribute('data-immersive')")
            page.locator("#handle").click();page.locator("#full").click()
            self.assertTrue(page.evaluate("document.body.hasAttribute('data-immersive')"))
            page.evaluate("""() => {window.demoFull=null;document.dispatchEvent(new Event('fullscreenchange'));}""")
            page.wait_for_function("!document.body.hasAttribute('data-immersive')")
            self.assertEqual(page.locator("#full").inner_text(),"Full screen")
        finally:
            ctx.close()

    def test_device_keyboard_shrinks_and_restores_remote_desktop(self):
        ctx, page = self._page("draw")
        try:
            page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
            page.tap(".mios-osk [data-k=Device]")
            self.assertTrue(page.evaluate("document.activeElement.id==='kbd'"))
            self.assertFalse(page.is_visible(".mios-osk"))
            for height in (475, 664):
                page.evaluate("""h => {
                    Object.defineProperty(visualViewport, 'height', {configurable:true, value:h});
                    visualViewport.dispatchEvent(new Event('resize'));
                }""", height)
                page.wait_for_function(
                    "h => Math.abs(document.querySelector('#stream').getBoundingClientRect().bottom - h)<1.5",
                    arg=height, timeout=3000)
        finally:
            ctx.close()

    def test_a_tap_that_closes_the_glass_keyboard_stays_out_of_the_desktop(self):
        ctx, page = self._page("draw")
        try:
            page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
            page.evaluate("""()=>{window.ended=[];document.querySelector('.mios-osk').addEventListener('touchend',
                e=>setTimeout(()=>window.ended.push(e.defaultPrevented),0))}""")
            for _ in range(8):
                page.tap(".mios-osk [data-k=Device]")
                page.wait_for_timeout(60)
                self.assertEqual(page.evaluate("document.activeElement.id"), "kbd", "the phone's field keeps the focus")
                page.evaluate("document.getElementById('oskbtn').click()")
                page.wait_for_selector(".mios-osk", state="visible")
            self.assertEqual(page.evaluate("window.ended"), [True] * 8)
        finally:
            ctx.close()

    def _terminal(self, device, how="term"):
        ctx = self.browser.new_context(**device)
        page = ctx.new_page()
        page.add_init_script("""window.framesSent=[];
        window.WebSocket=class {
            constructor(){this.readyState=0;setTimeout(()=>{this.readyState=1;this.onopen()},0)}
            send(bytes){window.framesSent.push(new TextDecoder().decode(bytes))}
        }""")
        page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/{how}.html")
        return ctx, page

    def test_terminal_keys_resize_grid_and_keep_control_sequences(self):
        ctx, page = self._terminal(self.pw.devices["iPhone 13"])
        try:
            page.wait_for_function("window.framesSent.length", timeout=4000)
            page.set_default_timeout(3000)
            self.assertTrue(page.is_visible(".mios-osk"))
            initial = json.loads(page.evaluate("framesSent[0]"))
            self.assertGreater(initial["rows"], 1)
            self.assertLessEqual(page.locator("#term").bounding_box()["height"],
                                 page.locator(".mios-osk").bounding_box()["y"] + 1)
            for key in ("a", "Shift", "z", "Ctrl", "c", "Up", "Enter"):
                page.tap(".mios-osk [data-k=" + key + "]")
            self.assertEqual(page.evaluate("framesSent.filter(f=>f[0]==='0').map(f=>f.slice(1))"),
                             ["a", "Z", "\x03", "\x1b[A", "\r"])
            page.tap(".mios-osk [data-k=Hide]")
            page.wait_for_function("framesSent.some(f=>f[0]==='1')")
            self.assertGreater(page.evaluate("JSON.parse(framesSent.at(-1).slice(1)).rows"), initial["rows"])
            page.touchscreen.tap(70, 160)
            page.tap(".mios-osk [data-k=Device]")
            self.assertFalse(page.is_visible(".mios-osk"))
            self.assertEqual(page.get_attribute(".xterm-helper-textarea", "inputmode"), "text")
            page.evaluate("""() => {
                Object.defineProperty(visualViewport,'height',{configurable:true,value:315});
                visualViewport.dispatchEvent(new Event('resize'));
            }""")
            self.assertLessEqual(page.locator("#term").bounding_box()["height"], 315)
            self.assertLess(page.evaluate("JSON.parse(framesSent.at(-1).slice(1)).rows"), initial["rows"])
        finally:
            ctx.close()

    def test_short_touch_console_keeps_rows_above_keyboard_after_rotation(self):
        ctx, page = self._terminal(self.pw.devices["iPhone 13"])
        try:
            page.wait_for_function("window.framesSent.length", timeout=4000)
            for width, height in ((780, 360), (640, 200), (360, 780)):
                page.set_viewport_size({"width": width, "height": height})
                page.wait_for_function(
                    "h => Math.abs(document.querySelector('#term').offsetHeight + "
                    "document.querySelector('.mios-osk').offsetHeight - h) <= 1", arg=height, timeout=3000)
                keys = page.locator(".mios-osk").bounding_box()
                self.assertLessEqual(keys["height"], height * self.wide_cfg["osk"]["dvh"][2] / 100 + 1)
                self.assertGreaterEqual(keys["y"], page.locator("#term").bounding_box()["height"] - 1)
                self.assertGreater(page.evaluate("JSON.parse(framesSent.at(-1).slice(1)).rows"), 1)
        finally:
            ctx.close()

    def test_narrow_mouse_terminal_stays_manual(self):
        ctx, page = self._terminal({"viewport":{"width":390,"height":664}})
        try:
            page.wait_for_function("window.framesSent.length", timeout=4000)
            self.assertFalse(page.is_visible(".mios-osk"))
            self.assertEqual(page.locator("#term").bounding_box()["height"], 664)
        finally:
            ctx.close()

    def test_framed_session_resizes_with_the_outer_visual_viewport(self):
        ctx, page = self._terminal(self.pw.devices["iPhone 13"], "home")
        try:
            page.wait_for_selector("#mh-main", timeout=4000)
            page.evaluate("""() => {
                const main=document.getElementById('mh-main');
                main.innerHTML='<div class="mh-frame" data-term><iframe src="/term.html"></iframe></div>';
            }""")
            frame = page.frame_locator("[data-term] iframe")
            frame.locator(".xterm-helper-textarea").wait_for(state="attached", timeout=4000)
            frame.locator(".mios-osk [data-k=Device]").tap(timeout=3000)
            self.assertFalse(frame.locator(".mios-osk").is_visible())
            height = page.locator("[data-term] iframe").bounding_box()["height"]
            for h in (370, 664):
                page.evaluate("""h => {
                    Object.defineProperty(visualViewport,'height',{configurable:true,value:h});
                    visualViewport.dispatchEvent(new Event('resize'));
                }""", h)
                box = page.locator("[data-term] iframe").bounding_box()
                if h == 370:
                    self.assertLess(box["height"], height)
                    self.assertLessEqual(box["y"] + box["height"], h)
                else:
                    self.assertAlmostEqual(box["height"], height, delta=1)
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

    def test_positive_the_glass_keyboard_types_with_modifiers_held_around_the_key(self):
        ctx, page = self._page("draw")
        try:
            page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
            self.assertTrue(page.is_visible(".mios-osk"), "interactive touch sessions show keys by default")
            self.assertEqual(page.get_attribute(".mios-osk", "data-float"), "false", "a phone docks the keyboard")
            self.assertTrue(page.evaluate("document.body.classList.contains('osk-docked')"))
            stream = page.eval_on_selector("#stream", "e=>e.getBoundingClientRect().bottom")
            top = page.eval_on_selector(".mios-osk", "e=>e.getBoundingClientRect().top")
            self.assertLessEqual(stream, top + 1, "the stream is fitted above the docked keyboard")
            page.tap(".mios-osk button[data-k=Ctrl]")
            page.tap(".mios-osk button[data-k=c]")
            page.tap(".mios-osk button[data-k=c]")
            keys = page.frame_locator("#stream").locator("body").evaluate("()=>window.keys")
            self.assertEqual(keys, [[1, 0xFFE3], [1, 0x63], [0, 0x63], [0, 0xFFE3], [1, 0x63], [0, 0x63]])
            self.assertNotEqual(page.evaluate("document.activeElement.tagName"), "BUTTON", "a key never takes the focus")
            page.tap(".mios-osk button[data-k=Hide]")
            self.assertFalse(page.is_visible(".mios-osk"))
            self.assertFalse(page.evaluate("document.body.classList.contains('osk-docked')"))
        finally:
            ctx.close()

    def _wide(self, viewport, **device):
        ctx = self.browser.new_context(viewport=viewport, **device)
        page = ctx.new_page()
        page.goto(f"http://127.0.0.1:{self.httpd.server_address[1]}/wide.html")
        page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
        return ctx, page

    def test_positive_a_wide_screen_shows_every_button_centres_the_bar_and_floats_a_kept_keyboard(self):
        ctx, page = self._wide({"width": 1440, "height": 900})
        try:
            self.assertTrue(page.evaluate("document.body.hasAttribute('data-wide')"))
            self.assertFalse(page.is_visible(".mios-osk"), "a desktop still opens without keys")
            self.assertFalse(page.is_visible("#morebtn"))
            self.assertTrue(page.is_visible("#filesbtn"), "the rarer buttons sit in the bar")
            look = "e=>{var c=getComputedStyle(e);return [c.backgroundImage,c.boxShadow,c.backdropFilter]}"
            self.assertEqual(page.eval_on_selector("#filesbtn", look), page.eval_on_selector("#keys", look),
                             "an unfolded More button wears the bar's glass, not the menu's row")
            left, right = page.eval_on_selector("#bar", "e=>{var r=e.getBoundingClientRect();return [r.left,r.right]}")
            self.assertAlmostEqual((left + right) / 2, 720, delta=2, msg="[portal.app].toolbar = top-center")
            page.click("#keys")
            page.click("#oskbtn")
            self.assertEqual(page.get_attribute(".mios-osk", "data-float"), "true")
            self.assertFalse(page.evaluate("document.body.classList.contains('osk-docked')"))
            box = page.eval_on_selector(".mios-osk", "e=>{var r=e.getBoundingClientRect();return [r.width,r.height]}")
            self.assertAlmostEqual(box[0], self.wide_cfg["osk"]["px"][0], delta=1, msg="[portal.app].osk_px default")
            self.assertAlmostEqual(box[1], 900 * self.wide_cfg["osk"]["dvh"][0] / 100, delta=1, msg="[portal.app].osk_dvh default")
            g = page.eval_on_selector(".mios-osk-grip", "e=>{var r=e.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]}")
            page.mouse.move(*g)
            page.mouse.down()
            page.mouse.move(g[0], g[1] - 90, steps=4)
            page.mouse.up()
            grown = page.eval_on_selector(".mios-osk", "e=>e.getBoundingClientRect().height")
            self.assertAlmostEqual(grown, box[1] + 90, delta=2, msg="the grip resizes the keyboard")
            self.assertIsNotNone(page.evaluate("localStorage.getItem('mios.osk.h')"))
            page.reload()
            page.wait_for_function("document.body.dataset.stage==='ok'", timeout=5000)
            page.click("#keys")
            page.click("#oskbtn")
            kept = page.eval_on_selector(".mios-osk", "e=>e.getBoundingClientRect().height")
            self.assertAlmostEqual(kept, grown, delta=2, msg="the height is kept on this device")
        finally:
            ctx.close()

    def test_negative_a_phone_folds_the_rarer_buttons_and_docks_the_keyboard(self):
        ctx, page = self._wide({"width": 390, "height": 844}, has_touch=True, is_mobile=True, device_scale_factor=3)
        try:
            self.assertFalse(page.evaluate("document.body.hasAttribute('data-wide')"))
            self.assertTrue(page.is_visible("#morebtn"))
            self.assertFalse(page.is_visible("#filesbtn"), "folded into More")
            left = page.eval_on_selector("#bar", "e=>e.getBoundingClientRect().left")
            self.assertLess(left, 40, "top-center applies only to a wide screen")
            page.tap("#morebtn")
            self.assertTrue(page.is_visible("#filesbtn"))
            page.tap("#keys")
            self.assertFalse(page.is_visible(".mios-osk"))
            page.tap("#keys")
            page.tap("#oskbtn")
            self.assertEqual(page.get_attribute(".mios-osk", "data-float"), "false")
            width = page.eval_on_selector(".mios-osk", "e=>e.getBoundingClientRect().width")
            self.assertAlmostEqual(width, 390, delta=1, msg="docked full width")
            self.assertEqual(page.evaluate("getComputedStyle(document.documentElement).getPropertyValue('--mh-device-px').trim()"),
                             str(1 / 3) + "px", "the frost is in device pixels")
        finally:
            ctx.close()

    def test_negative_the_embed_tile_takes_no_input_and_asks_its_page_to_open(self):
        ctx, page = self._page("tile")
        try:
            frame = page.frame_locator("#t")
            frame.locator("body[data-stage=ok]").wait_for(timeout=6000)
            self.assertEqual(frame.locator("#bar, #kbd, .mios-osk, script[src]").count(), 0)
            page.touchscreen.tap(195, 110)
            page.keyboard.type("x")
            inner = page.frames[1].child_frames[0]
            self.assertEqual(inner.evaluate("()=>[window.taps.length, window.keys.length]"), [0, 0], "view only")
            page.wait_for_function("window.msgs.length===1", timeout=3000)
            self.assertEqual(page.evaluate("window.msgs[0]"), {"type": "mios-desktop-open", "href": "/portal/desktop?c=abc"})
        finally:
            ctx.close()


# Every key of the glass keyboard and the X11 keysym it must send (keysymdef.h), independent of the module's own table.
_X11 = {"Esc": 0xFF1B, "Tab": 0xFF09, "Enter": 0xFF0D, "Bksp": 0xFF08, "Del": 0xFFFF, "Ins": 0xFF63, "Home": 0xFF50,
        "End": 0xFF57, "PgUp": 0xFF55, "PgDn": 0xFF56, "Left": 0xFF51, "Up": 0xFF52, "Right": 0xFF53, "Down": 0xFF54,
        "PrtSc": 0xFF61, "Menu": 0xFF67, "Space": 0x20, "Shift": 0xFFE1, "Ctrl": 0xFFE3, "Alt": 0xFFE9, "Super": 0xFFEB,
        **{f"F{i}": 0xFFBE + i - 1 for i in range(1, 13)}}
_LOCAL = {"Caps", "abc", "sym", "fn", "Combo", "Device", "Hide"}


def _osk(script: str, js: str = ""):
    """Run the served module under node (no DOM) with a recording send and fake timers."""
    module = js or portal_app.osk_js(portal_app.app_config({}))
    harness = ("var log=[],timers=[],O=globalThis.MiosOsk;function send(k,p){log.push([p?1:0,k]);}"
               "var opts={setTimeout:function(f,ms){timers.push([f,ms]);return timers.length;},clearTimeout:function(t){timers[t-1]=null;}};"
               "function fire(){var t=timers.filter(Boolean).pop();timers[timers.indexOf(t)]=null;t[0]();return t[1];}\n")
    out = subprocess.run([_NODE, "-e", module + "\n" + harness + script], capture_output=True, text=True, timeout=30)
    if out.returncode:
        raise AssertionError(out.stderr)
    return json.loads(out.stdout)


@unittest.skipUnless(_NODE, "node is required for the keyboard module")
class TestGlassKeyboard(unittest.TestCase):
    def test_positive_every_key_sends_its_x11_keysym(self):
        got = _osk("var o={};Object.keys(O.LAYERS).forEach(function(l){O.LAYERS[l].forEach(function(r){r.forEach(function(c){"
                   "var id=O.cell(c).id;o[id]=O.keysym(id);});});});console.log(JSON.stringify(o))")
        ids = set(got)
        for want in ("a", "z", "0", "9", "!", "~", "\\", "\"", "Ctrl", "Alt", "Super", "Shift", "Caps", "Esc", "Tab", "Enter",
                     "Bksp", "Del", "Home", "End", "PgUp", "PgDn", "Left", "Up", "Right", "Down", "Combo", "Space", "abc", "sym", "fn",
                     *[f"F{i}" for i in range(1, 13)]):
            self.assertIn(want, ids, "the keyboard has " + want)
        for key, sym in got.items():
            if key in _LOCAL:
                self.assertIsNone(sym, key)
            elif key in _X11:
                self.assertEqual(sym, _X11[key], key)
            else:
                self.assertEqual(len(key), 1, key)
                c = ord(key)
                self.assertEqual(sym, c if 0x20 <= c <= 0x7E or 0xA0 <= c <= 0xFF else 0x01000000 | c, key)

    def test_positive_sticky_modifiers_wrap_the_key_in_press_release_order(self):
        got = _osk("var e=O.engine(send,opts);e.tap('Ctrl');e.tap('Alt');e.tap('t');var one=log.slice();log.length=0;"
                   "e.tap('t');var after=log.slice();log.length=0;"
                   "e.tap('Shift');e.tap('Shift');e.tap('a');e.tap('b');var locked=log.slice();log.length=0;e.tap('Shift');e.tap('a');"
                   "var off=log.slice();log.length=0;e.tap('Combo');console.log(JSON.stringify({one:one,after:after,locked:locked,off:off,combo:log}))")
        C, A, S, D = 0xFFE3, 0xFFE9, 0xFFE1, 0xFFFF
        self.assertEqual(got["one"], [[1, C], [1, A], [1, 0x74], [0, 0x74], [0, A], [0, C]])
        self.assertEqual(got["after"], [[1, 0x74], [0, 0x74]], "a latched modifier lasts one key")
        self.assertEqual(got["locked"], [[1, S], [1, 0x41], [0, 0x41], [0, S], [1, S], [1, 0x42], [0, 0x42], [0, S]])
        self.assertEqual(got["off"], [[1, 0x61], [0, 0x61]], "a third tap releases the lock")
        self.assertEqual(got["combo"], [[1, C], [1, A], [1, D], [0, D], [0, A], [0, C]])

    def test_positive_caps_is_local_and_a_held_key_repeats(self):
        got = _osk("var e=O.engine(send,opts);e.tap('Caps');e.tap('q');e.tap('Ctrl');e.tap('q');var caps=log.slice();log.length=0;"
                   "e.down('Bksp');var d=fire(),r=fire();e.up();console.log(JSON.stringify({caps:caps,rep:log,delays:[d,r],left:timers.filter(Boolean).length}))")
        C, B = 0xFFE3, 0xFF08
        self.assertEqual(got["caps"], [[1, 0x51], [0, 0x51], [1, C], [1, 0x71], [0, 0x71], [0, C]])
        self.assertEqual(got["rep"], [[1, B], [0, B], [1, B], [0, B], [1, B], [0, B]])
        self.assertEqual(got["delays"], portal_app.app_config({})["osk"]["repeat"], "[portal.app].repeat_ms")
        self.assertEqual(got["left"], 0, "release stops the repeat")

    def test_negative_a_keyboard_that_releases_out_of_order_or_sends_wrong_keysyms_is_caught(self):
        js = portal_app.osk_js(portal_app.app_config({}))
        backwards = js.replace("h.mods.slice().reverse().forEach", "h.mods.slice().forEach")
        self.assertNotEqual(backwards, js)
        got = _osk("var e=O.engine(send,opts);e.tap('Ctrl');e.tap('Alt');e.tap('t');console.log(JSON.stringify(log))", backwards)
        self.assertNotEqual(got[-2:], [[0, 0xFFE9], [0, 0xFFE3]], "the mutant releases Ctrl first")
        wrong = js.replace("Del:0xFFFF", "Del:0xFF9F")
        got = _osk("console.log(JSON.stringify(O.keysym('Del')))", wrong)
        self.assertNotEqual(got, _X11["Del"])
        unlatched = js.replace("if(e.mods[m]===1)e.mods[m]=0;", "")
        got = _osk("var e=O.engine(send,opts);e.tap('Ctrl');e.tap('t');log.length=0;e.tap('t');console.log(JSON.stringify(log))", unlatched)
        self.assertNotEqual(got, [[1, 0x74], [0, 0x74]])

    def test_ssot_defaults_reach_the_module_and_a_bad_overlay_falls_back(self):
        vendor = portal_app.app_config({})["osk"]
        mine = portal_app.app_config({"portal": {"app": {"osk_dvh": [50, 30, 80], "osk_px": [800, 400, 1200], "repeat_ms": [300, 30],
                                                         "toolbar": "top-center"}, "home": {"phone_max_px": 600}}})
        self.assertEqual((mine["osk"]["dvh"], mine["osk"]["repeat"], mine["toolbar"], mine["phone_max"]),
                         ([50, 30, 80], [300, 30], "top-center", 600))
        got = _osk("console.log(JSON.stringify(O.DEFAULTS))", portal_app.osk_js(mine))
        self.assertEqual(got, {"dvh": [50, 30, 80], "px": [800, 400, 1200], "repeat": [300, 30], "floatAt": 600})
        bad = portal_app.app_config({"portal": {"app": {"osk_dvh": [10, 30, 80], "osk_px": "wide", "repeat_ms": [0, 30, 1],
                                                        "toolbar": "bottom"}}})
        self.assertEqual(bad["osk"], vendor)
        self.assertIn(bad["toolbar"], portal_app._PLACES)
        self.assertIn('data-place="top-center"', portal_app.desktop_html("/x", mine, {}, "d"))


def _literals(css: str) -> list:
    allowed = {"0px", "1px", "50%", "100%", "-50%", "100vw", "100vh", "100dvh", "100lvh"}
    found = re.findall(r"-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt|s|ms)(?![\w-])", css)
    return [m for m in found if m not in allowed] + re.findall(r"blur\(\d|#[0-9a-fA-F]{3,8}\b|\brgba?\(", css)


class TestStreamPage(unittest.TestCase):
    """The page's look comes from the shared SSOT glass; embed is view-only and only for a frame of this origin."""

    def _vendor(self):
        import mios_toml
        return mios_toml.load_vendor()

    def test_positive_no_literal_style_in_the_page_or_the_keyboard(self):
        self.assertEqual(_literals(portal_app._PAGE_CSS), [])
        self.assertEqual(_literals(portal_app._OSK_CSS), [])
        for embed in (False, True):
            page = portal_app.desktop_html("/x", portal_app.app_config({}), {"bg": "#101010"}, "d", embed=embed)
            own = page.split("<style>", 1)[1].split("</style>", 1)[0].replace(":root{--bg:#101010;}", "")
            self.assertEqual(_literals(own), [], embed)

    def test_negative_a_reintroduced_literal_is_found(self):
        for bad in ("transition:opacity .4s", "opacity:.35;blur(12px)", "border-radius:14px", "background:#f55", "gap:8px"):
            self.assertNotEqual(_literals(portal_app._PAGE_CSS + bad), [], bad)

    def test_positive_the_page_is_drawn_with_the_ssot_glass_and_follows_it(self):
        from mios_pipe.routing import portal_glass
        import copy
        merged = self._vendor()
        head = portal_glass.glass_head(merged)
        self.assertIn("--mh-g-filter:blur(", head)
        page = portal_app.desktop_html("/x", portal_app.app_config(merged), {}, "d", glass=head)
        self.assertIn(head, page)
        for rule in ("#bar a,#bar button{", ".menu{", "#state{"):
            body = page.split(rule, 1)[1].split("}", 1)[0]
            self.assertRegex(body, r"background:var\(--mh-raised\)", rule)
            self.assertIn("backdrop-filter:var(--mh-g-filter)", body, rule)
        self.assertIn("--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass)", head)
        self.assertIn("background:var(--mh-raised);",
                      portal_app._OSK_CSS.split(".mios-osk{", 1)[1].split("}", 1)[0])
        for rule in (".mios-osk{", ".mios-osk button{"):
            self.assertIn("var(--mh-g-edge)", portal_app._OSK_CSS.split(rule, 1)[1].split("}", 1)[0], rule)
        changed = copy.deepcopy(merged)
        presets = changed["desktop"]["hyprland"]["hyprglass"]["presets"]
        presets["mios"]["blur_strength"] = (presets["mios"].get("blur_strength") or 1) * 3
        other = portal_glass.glass_head(changed)
        self.assertNotEqual(other, head, "the page follows the desktop's glass")
        self.assertIn(other, portal_app.desktop_html("/x", portal_app.app_config(changed), {}, "d", glass=other))
        changed["theme"]["portal_style"]["fold_opacity_pct"] = 50
        self.assertIn("--mh-fold-opacity:50%;", portal_glass.glass_head(changed))

    def _undefined(self, page: str, head: str) -> set:
        """--* variables the page reads that neither the shared glass head defines nor the page itself sets (its script, or
        its own --mios-* compositions of the shared variables)."""
        # The page CSS is shared by the full page and the tile; the controls' script sets the docked keyboard's height.
        sets = re.findall(r"setProperty\(\"(--[\w-]+)\"", page + portal_app._CONTROLS_JS)
        own = re.findall(r"(--mios-[\w-]+)\s*:", page)  # the page's own composed surfaces
        defined = set(re.findall(r"(--[\w-]+)\s*:", head)) | set(sets) | set(own)
        return set(re.findall(r"var\((--[\w-]+)", page + portal_app._OSK_CSS)) - defined

    def test_positive_every_variable_the_pages_read_is_defined(self):
        from mios_pipe.routing import portal_glass
        merged = self._vendor()
        head = portal_glass.glass_head(merged)
        cfg = portal_app.app_config(merged)
        for embed in (False, True):
            page = portal_app.desktop_html("/x", cfg, {}, "d", glass=head, embed=embed)
            self.assertEqual(self._undefined(page, head), set(), embed)
            # The frost is scaled to device pixels like the Portal home's (app.ts sets the same variable).
            self.assertIn('setProperty("--mh-device-px",1/dpr+"px")', page)
        picker = portal_app.picker_html([("a", "/portal/desktop?c=a")], "/g/", {}, "t", head)
        self.assertEqual(self._undefined(picker, head), set())
        own = picker.split("<style>", 2)[-1].split("</style>", 1)[0]
        self.assertEqual(_literals(own), [], "the picker has no literal size or colour")

    def test_negative_an_undefined_variable_or_a_picker_literal_is_found(self):
        from mios_pipe.routing import portal_glass
        head = portal_glass.glass_head(self._vendor())
        page = portal_app.desktop_html("/x", portal_app.app_config({}), {}, "d", glass=head)
        unscaled = page.replace('document.documentElement.style.setProperty("--mh-device-px",1/dpr+"px");', "")
        self.assertNotEqual(unscaled, page)
        self.assertEqual(self._undefined(unscaled, head), {"--mh-device-px"})
        self.assertEqual(self._undefined(page.replace("var(--mh-g-edge)", "var(--mh-g-edg)", 1), head), {"--mh-g-edg"})
        picker = portal_app.picker_html([], "", {}, "t", head)
        own = picker.split("<style>", 2)[-1].split("</style>", 1)[0]
        self.assertNotEqual(_literals(own.replace("var(--c-text)", "var(--c-text,#fff)")), [])

    def test_positive_a_named_key_label_is_sized_with_its_row_from_the_ssot(self):
        """On a 390px phone the Super key is ~32px wide: its label shrinks with the row (cqi) below fs_sm, never cut."""
        from mios_pipe.routing import portal_glass
        import copy
        merged = self._vendor()
        fluid = merged["theme"]["portal_style"]["osk_label_fluid"]
        self.assertIn(f"--mh-osk-label-fluid:{portal_glass.js_num(fluid)};", portal_glass.glass_head(merged))
        named = portal_app._OSK_CSS.split(".mios-osk-rows button[data-named]{", 1)[1].split("}", 1)[0]
        self.assertIn("font-size:min(var(--mh-fs-sm),calc(var(--mh-osk-label-fluid) * 1cqi))", named)
        self.assertIn("container-type:inline-size", portal_app._OSK_CSS.split(".mios-osk-row{", 1)[1].split("}", 1)[0])
        self.assertNotIn(".mios-osk button[data-named]{", portal_app._OSK_CSS, "the head's pills keep their own size and padding")
        changed = copy.deepcopy(merged)
        changed["theme"]["portal_style"]["osk_label_fluid"] = fluid + 1
        self.assertIn(f"--mh-osk-label-fluid:{portal_glass.js_num(fluid + 1)};", portal_glass.glass_head(changed))
        page = portal_app.desktop_html("/x", portal_app.app_config(merged), {}, "d", glass=portal_glass.glass_head(merged))
        self.assertEqual(self._undefined(page, portal_glass.glass_head(merged)), set())

    def test_negative_without_the_token_the_label_size_is_undefined_and_found(self):
        from mios_pipe.routing import portal_glass
        import copy
        merged = self._vendor()
        del merged["theme"]["portal_style"]["osk_label_fluid"]
        head = portal_glass.glass_head(merged)
        self.assertIn("--mh-osk-label-fluid:", head, "a layer that drops it keeps the vendor's")
        bare = head.replace("--mh-osk-label-fluid:", "--mh-x:")
        page = portal_app.desktop_html("/x", portal_app.app_config(merged), {}, "d", glass=bare)
        self.assertEqual(self._undefined(page, bare), {"--mh-osk-label-fluid"})
        bad = copy.deepcopy(self._vendor())
        bad["theme"]["portal_style"]["osk_label_fluid"] = "big"
        self.assertIn(f"--mh-osk-label-fluid:{portal_glass.js_num(self._vendor()['theme']['portal_style']['osk_label_fluid'])};",
                      portal_glass.glass_head(bad), "a mistyped value is the vendor's")

    def test_the_pages_take_the_ssot_theme(self):
        cfg = portal_app.app_config({})
        for theme, want in (("light", "light"), ("dark", "dark"), ("", "dark"), ('x"><script>', "dark")):
            for page in (portal_app.desktop_html("/x", cfg, {}, "d", theme=theme),
                         portal_app.desktop_html("/x", cfg, {}, "d", theme=theme, embed=True),
                         portal_app.picker_html([], "", {}, "t", theme=theme)):
                self.assertIn(f'<html lang="en" data-theme="{want}">', page, theme)

    def test_negative_embed_has_no_controls_and_the_full_page_has_them(self):
        cfg = portal_app.app_config({})
        full = portal_app.desktop_html("/x", cfg, {}, "d")
        tile = portal_app.desktop_html("/x", cfg, {}, "d", embed=True, open_href="/portal/desktop?c=abc")
        for part in ('id="bar"', 'id="kbd"', 'src="/portal/osk.js"', 'id="keys"', 'id="oskbtn"', 'id="devbtn"', "microphone"):
            self.assertIn(part, full, part)
            self.assertNotIn(part, tile, part)
        self.assertIn('<span id="mic" hidden role="status">' + portal_app.MIC_ACTIVE_GLYPH + ' Microphone</span>', full)
        self.assertNotIn(portal_app.MIC_ACTIVE_GLYPH, tile)
        self.assertIn("<body data-embed>", tile)
        self.assertIn("view.inert=true", tile)
        self.assertIn("},location.origin);", tile, "the open message goes to this origin only")
        self.assertNotIn('"*"', tile)
        self.assertNotIn("view.inert=true", full)
        self.assertIn('"open": "/portal/desktop?c=abc"', tile)
        self.assertIn('"open": ""', portal_app.desktop_html("/x", cfg, {}, "d", embed=True, open_href="https://evil/"))

    def test_embed_only_for_a_frame_of_this_origin(self):
        same = {"sec-fetch-dest": "iframe", "sec-fetch-site": "same-origin"}
        self.assertTrue(portal_app.embedded(_Req(same), "1"))
        for headers, flag in ((same, ""), (same, "0"), ({}, "1"), ({**same, "sec-fetch-dest": "document"}, "1"),
                              ({**same, "sec-fetch-site": "cross-site"}, "1"), ({**same, "sec-fetch-site": "same-site"}, "1")):
            self.assertFalse(portal_app.embedded(_Req(headers), flag), (headers, flag))

    def test_osk_route_serves_the_module_and_revalidates(self):
        import asyncio
        import types
        from unittest import mock
        import mios_pipe.routing as routing
        fake_home = types.ModuleType("mios_pipe.routing.portal_home")
        fake_home._merged = lambda: {}
        with mock.patch.dict(sys.modules, {"mios_pipe.routing.portal_home": fake_home}), \
                mock.patch.object(routing, "portal_home", fake_home, create=True):
            first = asyncio.run(portal_app.portal_osk_js(_Req()))
            again = asyncio.run(portal_app.portal_osk_js(_Req({"if-none-match": first.headers["etag"]})))
        self.assertEqual(first.media_type, "text/javascript")
        self.assertIn("root.MiosOsk=", first.body.decode())
        self.assertNotRegex(first.body.decode(), r"password|token")
        self.assertEqual(again.status_code, 304)
        self.assertIn("/portal/osk.js", {getattr(r, "path", "") for r in portal_app.app_router.routes})


if __name__ == "__main__":
    unittest.main()
