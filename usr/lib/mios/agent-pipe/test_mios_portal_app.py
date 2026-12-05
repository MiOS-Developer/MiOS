# AI-hint: Sibling unit test for portal_app: manifest from [portal.app]/[colors], the edge-to-edge page (viewport-fit=cover, apple tags, insets only on its control), the size it asks for under node, the sign-in it needs, its probe path, and the proxy's <base>.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/share/mios/mios.toml [portal.app] [guacamole] [tailscale.serve.routes.portal]
# AI-functions: TestPortalApp

import asyncio
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_LIB = os.path.normpath(os.path.join(_HERE, ".."))
_TREE = os.path.normpath(os.path.join(_HERE, "..", "..", "..", ".."))
for _p in (_HERE, _LIB):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import mios_toml  # noqa: E402
from mios_pipe.routing import portal_app, portal_home, portal_proxy  # noqa: E402

CID = "bWlvc0BtaW9zLTEAYwBkZWZhdWx0"


def _vendor():
    return mios_toml.vendor_tree(_TREE)


class _Url:
    def __init__(self, path):
        self.path = path


class _Req:
    """A Request stand-in: no cookie, no bearer -- an anonymous tailnet client."""
    def __init__(self, path="/"):
        self.cookies = {}
        self.headers = {}
        self.url = _Url(path)
        self.scope = {}


def _page(merged=None, cid=CID):
    cfg = portal_app.app_config(merged or _vendor())
    return portal_app.desktop_html(portal_app.stream_src(merged or _vendor(), cid), cfg, mios_toml.colors(merged or _vendor()), "MiOS desktop")


class TestPortalApp(unittest.TestCase):
    def _as(self, uid, token=""):
        """The person the page sees, and what Guacamole answers the Portal's sign-in with."""
        person, sign_in = portal_app._person, portal_app.guacamole_token

        async def who(_request):
            return uid

        async def guac(merged, user, password, timeout):
            self.signed_in_with = (user, password)
            return token
        portal_app._person, portal_app.guacamole_token = who, guac
        self.addCleanup(setattr, portal_app, "_person", person)
        self.addCleanup(setattr, portal_app, "guacamole_token", sign_in)

    def test_manifest_is_made_from_the_ssot(self):
        v = _vendor()
        m = json.loads(portal_app.manifest_json(v))
        a = v["portal"]["app"]
        self.assertEqual((m["name"], m["short_name"], m["display"], m["orientation"]), (a["name"], a["short_name"], a["display"], a["orientation"]))
        self.assertEqual(m["display"], "fullscreen", "the owner's phones: no status or navigation bar")
        self.assertEqual(m["display_override"], ["fullscreen", "standalone"])
        self.assertEqual(m["theme_color"], mios_toml.colors(v)[a["theme_color"]])
        self.assertEqual(m["background_color"], mios_toml.colors(v)[a["background_color"]])
        self.assertEqual((m["start_url"], m["scope"], m["id"]), ("/", "/", "/"))
        self.assertTrue({"192x192", "512x512"} <= {i["sizes"] for i in m["icons"] if i["type"] == "image/png"})

    def test_a_missing_or_unknown_value_hides_nothing(self):
        v = _vendor()
        bad = {**v, "portal": {**v["portal"], "app": {"display": "kiosk", "orientation": "sideways", "theme_color": "nope",
                                                      "stream_max_width_px": -1, "stream_max_height_px": True}}}
        cfg = portal_app.app_config(bad)
        self.assertEqual((cfg["display"], cfg["orientation"], cfg["max_width"], cfg["max_height"]), ("standalone", "any", 0, 0))
        self.assertEqual(cfg["theme_color"], mios_toml.colors(bad)["bg"])
        self.assertNotIn("display_override", json.loads(portal_app.manifest_json(bad)))
        self.assertEqual(portal_app.app_config({})["name"], "MiOS")

    def test_the_page_is_drawn_edge_to_edge(self):
        page = _page()
        self.assertIn('<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-visual">', page)
        self.assertIn('<link rel="manifest" href="/portal/manifest.webmanifest">', page)
        self.assertIn('<meta name="apple-mobile-web-app-capable" content="yes">', page)
        self.assertIn('<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">', page)
        self.assertIn('<meta name="mobile-web-app-capable" content="yes">', page)
        # The stream covers the screen from its very corner; only the control keeps out of the island and the home bar.
        self.assertRegex(page, r"#stream\{position:fixed;left:0;top:0;width:100vw;height:100vh;")
        insets = re.findall(r"([#\w]+)\{[^}]*env\(safe-area-inset", page)
        self.assertEqual(insets, ["#bar"], "safe-area insets only where a control must stay tappable")
        cfg = json.loads(re.search(r'<script type="application/json" id="cfg">(.*?)</script>', page).group(1))
        v = _vendor()
        a = v["portal"]["app"]
        self.assertEqual(cfg, {"src": f"{v['guacamole']['portal_proxy']}/{v['ports']['guacamole_web']}{v['guacamole']['url_path']}/#/client/{CID}",
                               "maxW": a["stream_max_width_px"], "maxH": a["stream_max_height_px"], "hideMs": a["toolbar_hide_ms"],
                               "mode": a["touch_mode"], "reconnectS": a["reconnect_s"], "signedIn": False})
        self.assertIn('href="/#/desktops"', page)

    def test_only_a_guacamole_client_id_reaches_the_page(self):
        v = _vendor()
        for bad in ("", "a b", "x\"onload=\"y", "<script>", "a/../../b", "a#b", "a?b", "x" * 513):
            self.assertIsNone(portal_app.stream_src(v, bad), bad)
        self.assertIsNone(portal_app.stream_src({**v, "ports": {}}, CID), "no Guacamole port, no stream")
        # The query string arrives decoded: base64's '+', '/' and '=' are encoded again in the frame's address.
        self.assertEqual(portal_app.stream_src(v, "Z2+v/w=="), f"/portal/proxy/{v['ports']['guacamole_web']}/guacamole/#/client/Z2%2Bv%2Fw%3D%3D")
        for bad in ("Z25v%3D%3D", "a=b", "Z25v==="):
            self.assertIsNone(portal_app.stream_src(v, bad), bad)

    def test_a_padded_client_id_opens_over_http_and_only_from_the_portal_itself(self):
        try:
            from fastapi import FastAPI
            from fastapi.testclient import TestClient
        except ImportError:
            self.skipTest("fastapi is not installed")
        import mios_portal
        saved, merged = mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged
        self._as(1000)
        try:
            mios_portal.PORTAL_REQUIRE_LOGIN = False
            portal_home._merged = _vendor
            app = FastAPI()
            app.include_router(portal_app.app_router)
            client = TestClient(app)
            # The link desktops.ts makes from Guacamole's own (gnome@b550, one '=' of padding).
            r = client.get("/portal/desktop?c=Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D", headers={"sec-fetch-site": "same-origin"})
            self.assertEqual(r.status_code, 200)
            self.assertIn("/guacamole/#/client/Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D", r.text)
            self.assertEqual(client.get("/portal/desktop?c=" + CID).status_code, 200, "typed, bookmarked or the Home Screen")
            for site in ("cross-site", "same-site"):
                r = client.get("/portal/desktop?c=" + CID, headers={"sec-fetch-site": site, "sec-fetch-mode": "navigate"},
                               follow_redirects=False)
                self.assertEqual((r.status_code, r.headers.get("location")), (303, "/#/desktops"), site)
        finally:
            mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged = saved, merged

    def test_the_size_follows_the_screen_in_device_pixels_and_rotation(self):
        node = shutil.which("node")
        if not node:
            self.skipTest("node is not installed")
        cases = [
            # iPhone portrait and landscape (430 x 932 points, 3x): the whole screen, no limit reached.
            [430, 932, 3, 4096, 4096], [932, 430, 3, 4096, 4096],
            # Android 412 x 915 at 2.625.
            [412, 915, 2.625, 4096, 4096],
            # A limit smaller than the screen: asks for less, the same shape, stretched over the screen.
            [430, 932, 3, 2000, 2000], [932, 430, 3, 2000, 1200],
            # No limit.
            [1366, 1024, 2, 0, 0],
        ]
        js = portal_app._FIT_JS + "\nconsole.log(JSON.stringify(" + json.dumps(cases) + ".map(function(c){return fit.apply(null,c);})));"
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as d:
            path = os.path.join(d, "fit.js")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(js)
            out = json.loads(subprocess.run([node, path], capture_output=True, text=True, timeout=30, check=True).stdout)
        self.assertEqual(out[0]["pixels"], [1290, 2796])
        self.assertEqual(out[1]["pixels"], [2796, 1290], "rotation swaps the desktop's sides")
        self.assertEqual(out[2]["pixels"], [1082, 2402])
        self.assertEqual(out[5]["pixels"], [2732, 2048])
        for (w, h, dpr, mw, mh), r in zip(cases, out):
            if mw:
                self.assertLessEqual(r["pixels"][0], mw)
                self.assertLessEqual(r["pixels"][1], mh)
            self.assertAlmostEqual(r["width"] * r["sx"], w, places=6)
            self.assertAlmostEqual(r["height"] * r["sy"], h, places=6)
            self.assertAlmostEqual(r["pixels"][0] / r["pixels"][1], w / h, delta=0.01)
        self.assertEqual((out[0]["sx"], out[0]["sy"]), (1, 1), "nothing is stretched below the limit")
        self.assertGreater(out[3]["sx"], 1.39, "a desktop at the limit is stretched over the screen")

    def test_sign_in_stays_required(self):
        import mios_portal
        self._as(1000)
        saved, merged = mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged
        try:
            mios_portal.PORTAL_REQUIRE_LOGIN = True
            r = asyncio.run(portal_app.portal_desktop(_Req("/portal/desktop"), c=CID))
            self.assertEqual((r.status_code, r.headers.get("location")), (303, "/login"))
            mios_portal.PORTAL_REQUIRE_LOGIN = False
            portal_home._merged = _vendor
            r = asyncio.run(portal_app.portal_desktop(_Req("/portal/desktop"), c=CID))
            self.assertEqual(r.status_code, 200)
            self.assertIn("viewport-fit=cover", bytes(r.body).decode())
            self.assertEqual(r.headers.get("content-security-policy"), "frame-ancestors 'self'")
            self.assertEqual(asyncio.run(portal_app.portal_desktop(_Req("/portal/desktop"), c="a b")).status_code, 404)
        finally:
            mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged = saved, merged
        # Through the tailnet the Portal's own probe proves the sign-in on this page too.
        self.assertIn("/portal/desktop", _vendor()["tailscale"]["serve"]["routes"]["portal"]["auth_probe_paths"])
        # The stream itself only goes through the signed-in proxy.
        self.assertTrue(_page().count("/portal/proxy/") == 1)

    def test_the_proxy_gives_an_app_under_a_path_its_own_folder(self):
        page = "<html><head></head><body></body></html>"
        self.assertIn('<base href="/portal/proxy/8220/guacamole/">', portal_proxy._rewrite_html(page, 8220, "/guacamole/"))
        self.assertIn('<base href="/portal/proxy/8220/guacamole/">', portal_proxy._rewrite_html(page, 8220, "/guacamole/index.html"))
        self.assertIn('<base href="/portal/proxy/8220/">', portal_proxy._rewrite_html(page, 8220, "/index.html"))
        self.assertIn('<base href="/portal/proxy/8220/">', portal_proxy._rewrite_html(page, 8220))
        # The path arrives decoded: whatever it holds stays inside the attribute.
        out = portal_proxy._rewrite_html(page, 8220, '/"><script>alert(1)</script>/x')
        self.assertNotIn("<script>", out)
        self.assertIn('<base href="/portal/proxy/8220/%22%3E%3Cscript%3Ealert%281%29%3C/script%3E/">', out)

    # ---- owner 15:40: the full-screen page opens the session without a second Guacamole login
    def _desktop(self, uid, token):
        import mios_portal
        self._as(uid, token)
        saved = (mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged, mios_portal.PORTAL_USER, mios_portal.PORTAL_PASSWORD)
        try:
            mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged = False, _vendor
            mios_portal.PORTAL_USER, mios_portal.PORTAL_PASSWORD = "user", "fixture-portal-pass"
            return asyncio.run(portal_app.portal_desktop(_Req("/portal/desktop"), c=CID))
        finally:
            mios_portal.PORTAL_REQUIRE_LOGIN, portal_home._merged, mios_portal.PORTAL_USER, mios_portal.PORTAL_PASSWORD = saved

    def test_the_portal_signs_the_owner_in_to_guacamole(self):
        token = "A" * 64
        r = self._desktop(1000, token)
        page = bytes(r.body).decode()
        self.assertEqual(r.status_code, 200)
        self.assertEqual(self.signed_in_with, ("user", "fixture-portal-pass"), "the Portal's own login: the SSOT username and password")
        cfg = json.loads(re.search(r'<script type="application/json" id="cfg">(.*?)</script>', page).group(1))
        self.assertTrue(cfg["src"].endswith(f"/#/client/{CID}?token={token}"))
        self.assertTrue(cfg["signedIn"])
        self.assertNotIn("fixture-portal-pass", page, "only the token reaches the browser")
        self.assertEqual(r.headers.get("referrer-policy"), "no-referrer")
        # Without a token (no login rendered yet, another password) the page still opens and Guacamole asks.
        page = bytes(self._desktop(1000, "").body).decode()
        self.assertNotIn("?token=", page)

    def test_nobody_but_the_owner_gets_the_owners_guacamole(self):
        for uid in (0, 1001):
            r = self._desktop(uid, "A" * 64)
            self.assertEqual(r.status_code, 403, uid)
            self.assertNotIn("token", bytes(r.body).decode())
            self.assertIn("owner only", bytes(r.body).decode())

    def test_guacamoles_sign_in_is_its_own_login_api_on_loopback(self):
        import http.server
        import threading
        seen = []

        class H(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"])).decode()
                seen.append((self.path, body))
                ok = "password=right" in body
                self.send_response(200 if ok else 403)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({"authToken": "B" * 64} if ok else {"message": "no"}).encode())

            def log_message(self, *a):
                pass
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        v = {**_vendor(), "ports": {**_vendor()["ports"], "guacamole_web": srv.server_address[1]}}
        self.assertEqual(asyncio.run(portal_app.guacamole_token(v, "user", "right", 5)), "B" * 64)
        self.assertEqual(seen[0][0], v["guacamole"]["url_path"].rstrip("/") + "/api/tokens")
        self.assertEqual(asyncio.run(portal_app.guacamole_token(v, "user", "wrong", 5)), "")
        self.assertEqual(asyncio.run(portal_app.guacamole_token(v, "", "", 5)), "", "no login, no question")
        far = {**v, "network": {"loopback": "192.0.2.1"}}
        self.assertEqual(asyncio.run(portal_app.guacamole_token(far, "user", "right", 5)), "", "the password never leaves the machine")

    def test_the_session_of_a_client_id(self):
        import base64
        cid = lambda s: base64.b64encode(s.encode()).decode()  # noqa: E731
        self.assertEqual(portal_app.session_of(cid("mios-live@mios-b550\0c\0default")), "mios-live")
        self.assertEqual(portal_app.session_of(CID), "mios")
        for bad in ("", "!!", cid("mios-live"), cid("a@b\0x\0default")):
            self.assertEqual(portal_app.session_of(bad), "", bad)

    def test_the_page_has_its_toolbar_microphone_and_keyboard(self):
        page = _page()
        for control in ('id="handle"', 'id="keys"', 'id="mode"', 'id="filesbtn"', 'id="menu"', 'id="again"', 'id="full"', 'id="mic"', 'id="kbd"'):
            self.assertIn(control, page)
        allow = re.search(r'<iframe id="stream"[^>]* allow="([^"]*)"', page).group(1)
        self.assertIn("microphone", allow, "Guacamole asks for the microphone when the remote app records")
        self.assertIn("autoplay", allow, "the desktop's sound plays")
        self.assertNotIn("camera", allow, "no camera reaches a page that cannot pass it on")
        node = shutil.which("node")
        if not node:
            self.skipTest("node is not installed")
        js = portal_app._KEYS_JS + "\nconsole.log(JSON.stringify([..." + json.dumps(["a", "Z", " ", "~", "\u00e9", "\u20ac", "\n", "\t"]) + ".map(keysymOf),nextMode('touchpad'),nextMode('direct')]));"
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as d:
            path = os.path.join(d, "keys.js")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(js)
            out = json.loads(subprocess.run([node, path], capture_output=True, text=True, timeout=30, check=True).stdout)
        self.assertEqual(out, [0x61, 0x5A, 0x20, 0x7E, 0xE9, 0x010020AC, 0xFF0D, 0xFF09, "direct", "touchpad"])

    def test_the_app_settings_come_from_the_ssot(self):
        v = _vendor()
        cfg = portal_app.app_config(v)
        self.assertEqual(cfg["owner_only"], ["mios-live"], "owner, 04:40: the screen of the machine is the owner's alone")
        self.assertIn(cfg["touch_mode"], ("touchpad", "direct"))
        self.assertGreater(cfg["toolbar_hide_ms"], 0)
        bad = {**v, "portal": {**v["portal"], "app": {"touch_mode": "mouse", "owner_only_sessions": "mios-live"}}}
        self.assertEqual((portal_app.app_config(bad)["touch_mode"], portal_app.app_config(bad)["owner_only"]), ("touchpad", []))
        self.assertEqual(portal_app.stream_src({**v, "guacamole": {**v["guacamole"], "portal_proxy": "/p x"}}, CID)[:14], "/portal/proxy/")


if __name__ == "__main__":
    unittest.main()
