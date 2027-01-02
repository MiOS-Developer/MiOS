#!/usr/bin/env python3
# AI-hint: Standalone unit test for mios_portal, mios_pipe.portal_status and mios_pipe.portal_spec -- portal logic with stubs and no network/DB, plus the /portal/status aggregate against planted snapshots.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit test for mios_portal: auth round-trip + stats/asset shapes + swarm probe."""

import asyncio
import html
import json
import sys
import traceback as _traceback
import types
from urllib.parse import urlencode

import mios_portal

_fails = 0
_failed = []

try:
    import pytest
except ImportError:         # run as a script: main() counts
    pytest = None
else:
    @pytest.fixture(autouse=True)
    def _a_failed_check_fails_its_case():
        """check() reports and goes on, so every check of a case is seen; the case itself still fails."""
        before = len(_failed)
        yield
        assert not _failed[before:], f"{len(_failed) - before} failed checks: " + "; ".join(_failed[before:])

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
        _failed.append(name)
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _body(resp):
    """Decode a fastapi JSONResponse rendered body into a dict."""
    return json.loads(bytes(resp.body).decode("utf-8"))

class _FakeResp:
    def __init__(self, status_code=200, payload=None):
        self.status_code = status_code
        self._payload = payload or {}

    def json(self):
        return self._payload

class _FakeClient:
    """Minimal stand-in for an httpx.AsyncClient: returns a canned /models list
    on the first GET (MiOS is /v1-only; there is no legacy fallback path)."""
    def __init__(self, payload):
        self._payload = payload

    async def get(self, url, headers=None):
        return _FakeResp(200, self._payload)

class _FakeAsyncClient:
    """httpx.AsyncClient stand-in usable as ``async with AsyncClient(...) as c``
    -- the moved route logic opens its own client, so the test patches
    mios_portal.httpx.AsyncClient to return this."""
    def __init__(self, payload=None, status=200):
        self._payload = payload or {}
        self._status = status

    async def __aenter__(self):
        return self

    async def __aexit__(self, *_a):
        return False

    async def get(self, url, headers=None):
        return _FakeResp(self._status, self._payload)

class _FakeWS:
    """Minimal Starlette WebSocket stand-in: records the close code + whether the
    socket was ever accepted, so the term-bridge auth/port gates are observable
    without a live ttyd."""
    def __init__(self, cookie=None, headers=None):
        self.cookies = {} if cookie is None else {mios_portal.PORTAL_COOKIE: cookie}
        self.headers = {} if headers is None else headers
        self.closed = None
        self.accepted = "UNSET"

    async def close(self, code=1000):
        self.closed = code

    async def accept(self, subprotocol=None):
        self.accepted = subprotocol

class _ReqBody:
    """Request stand-in exposing an async .body() (login POST) + cookies."""
    def __init__(self, body=b"", cookie=None, headers=None):
        self._body = body
        self.cookies = {} if cookie is None else {mios_portal.PORTAL_COOKIE: cookie}
        self.headers = {} if headers is None else headers

    async def body(self):
        return self._body

def test_token_roundtrip():
    tok = mios_portal._portal_make_token("alice")
    check("token round-trips (valid)", mios_portal._portal_token_ok(tok) is True)
    check("tampered token rejected",
          mios_portal._portal_token_ok(tok + "x") is False)
    check("garbage token rejected",
          mios_portal._portal_token_ok("not-a-token") is False)
    check("empty token rejected", mios_portal._portal_token_ok("") is False)

class _Req:
    def __init__(self, cookie=None, headers=None):
        self.cookies = {} if cookie is None else {mios_portal.PORTAL_COOKIE: cookie}
        self.headers = {} if headers is None else headers

def test_authed_flag():
    saved = mios_portal.PORTAL_REQUIRE_LOGIN
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        good = mios_portal._portal_make_token(mios_portal.PORTAL_USER)
        check("authed True with valid cookie",
              mios_portal._portal_authed(_Req(good)) is True)
        check("authed False with no cookie",
              mios_portal._portal_authed(_Req(None)) is False)
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        check("authed True when login disabled",
              mios_portal._portal_authed(_Req(None)) is True)
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN = saved

def test_manifest_shape():
    m = json.loads(mios_portal._PORTAL_MANIFEST)
    check("manifest has name/start_url/display",
          m.get("name") and m.get("start_url") == "/" and m.get("display") == "standalone")
    pngs = [i for i in m.get("icons", []) if i.get("type") == "image/png"]
    check("manifest declares PNG icons (192+512)",
          {i.get("sizes") for i in pngs} >= {"192x192", "512x512"})
    check("service worker is a JS string",
          isinstance(mios_portal._PORTAL_SW, str) and "addEventListener" in mios_portal._PORTAL_SW)
    check("svg icon string present",
          isinstance(mios_portal._PORTAL_ICON, str) and mios_portal._PORTAL_ICON.startswith("<svg"))

def test_read_asset_missing():
    check("missing asset degrades to b''",
          mios_portal._read_portal_asset("does-not-exist-xyz.bin") == b"")

def test_portal_assets_reexport():
    """The PWA assets live in mios_pipe.routing.portal_assets; the routes,
    server.py and the checks above read them as mios_portal.<name>. Pin that the
    re-export hands over the very same objects."""
    from mios_pipe.routing import portal_assets
    names = ("_PORTAL_ICON", "_read_portal_asset", "_PORTAL_ICON_192", "_PORTAL_ICON_512",
             "_PORTAL_MANIFEST", "_PORTAL_SW", "_PORTAL_LOGIN_HTML", "_IOSTEST_HTML")
    stale = [n for n in names if getattr(mios_portal, n, None) is not getattr(portal_assets, n)]
    check("assets: mios_portal re-exports portal_assets' own objects", not stale, str(stale))
    check("assets: the PNG icons are bytes (b'' when not baked)",
          isinstance(portal_assets._PORTAL_ICON_192, bytes)
          and isinstance(portal_assets._PORTAL_ICON_512, bytes))

def test_host_stats_shape():
    s = mios_portal._host_stats()
    check("host stats is a dict with cpu key",
          isinstance(s, dict) and "cpu" in s)

def test_swarm_probe():
    mios_portal.configure(
        probe_auth_headers=lambda ep: {},
        agent_lane=lambda cfg: "light")
    cfg = {"role": "council", "endpoint": "http://x:1/v1", "model": "m",
           "default": True, "fanout": True, "strengths": ["a"]}
    client = _FakeClient({"data": [{"id": "m1"}, {"id": "m2"}]})
    out = asyncio.run(mios_portal._portal_swarm_probe("node1", cfg, client))
    check("probe reports reachable", out.get("reachable") is True)
    check("probe lists live models", out.get("live_models") == ["m1", "m2"])
    check("probe carries name + lane",
          out.get("name") == "node1" and out.get("lane") == "light")
    check("probe surfaces role/model/default",
          out.get("role") == "council" and out.get("model") == "m" and out.get("default") is True)

def test_portal_stats_logic():
    saved = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES,
             mios_portal._podman_ps, mios_portal.httpx)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        denied = asyncio.run(mios_portal.portal_stats_logic(_Req(None)))
        check("stats logic 401 without auth",
              getattr(denied, "status_code", None) == 401)

        mios_portal.PORTAL_REQUIRE_LOGIN = False
        mios_portal._PORTAL_SERVICES = [
            {"name": "OWUI", "port": 3030, "path": "/", "container_name": "owui",
             "kind": "", "local": "http://127.0.0.1:3030/"}]

        async def _fake_ps():
            return {"port": {3030: {"container": "owui", "state": "running",
                                    "image": "img"}}, "name": {}}
        mios_portal._podman_ps = _fake_ps
        mios_portal.httpx = types.SimpleNamespace(
            AsyncClient=lambda *a, **k: _FakeAsyncClient({"ok": 1}))
        body = _body(asyncio.run(mios_portal.portal_stats_logic(_Req(None))))
        check("stats logic returns host+services+ts",
              "host" in body and isinstance(body.get("services"), list)
              and "ts" in body)
        svc0 = (body.get("services") or [{}])[0]
        check("stats logic service is up + carries container state",
              svc0.get("ok") is True and svc0.get("container") == "owui"
              and svc0.get("state") == "running"
              and svc0.get("url", "").endswith(":3030/"))
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES,
         mios_portal._podman_ps, mios_portal.httpx) = saved

def test_portal_service_detail_logic():
    saved = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES,
             mios_portal._podman_ps, mios_portal.httpx,
             mios_portal._sanitize_tool_text)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        mios_portal._sanitize_tool_text = lambda s: s
        mios_portal._PORTAL_SERVICES = [
            {"name": "OWUI", "port": 3030, "path": "/", "container_name": "",
             "kind": "", "local": "http://127.0.0.1:3030/"}]

        async def _fake_ps():
            return {"port": {}, "name": {}}
        mios_portal._podman_ps = _fake_ps
        mios_portal.httpx = types.SimpleNamespace(
            AsyncClient=lambda *a, **k: _FakeAsyncClient({}))
        miss = asyncio.run(mios_portal.portal_service_detail_logic(9999, _Req(None)))
        check("service-detail 404 for unknown port",
              getattr(miss, "status_code", None) == 404)
        body = _body(asyncio.run(
            mios_portal.portal_service_detail_logic(3030, _Req(None))))
        check("service-detail returns shape (up, no logs)",
              body.get("name") == "OWUI" and body.get("port") == 3030
              and body.get("ok") is True and body.get("logs") == "")
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES,
         mios_portal._podman_ps, mios_portal.httpx,
         mios_portal._sanitize_tool_text) = saved

def test_portal_swarm_logic():
    saved = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._AGENT_REGISTRY,
             mios_portal.httpx)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        mios_portal.configure(probe_auth_headers=lambda ep: {},
                              agent_lane=lambda cfg: "light")
        mios_portal._AGENT_REGISTRY = {
            "n1": {"role": "council", "endpoint": "http://x:1/v1", "model": "m",
                   "default": True}}
        mios_portal.httpx = types.SimpleNamespace(
            AsyncClient=lambda *a, **k: _FakeAsyncClient({"data": [{"id": "m1"}]}))
        body = _body(asyncio.run(mios_portal.portal_swarm_logic(_Req(None))))
        check("swarm logic returns probed roster",
              body.get("total") == 1 and body.get("up") == 1
              and body["agents"][0]["name"] == "n1"
              and body["agents"][0]["reachable"] is True)
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._AGENT_REGISTRY,
         mios_portal.httpx) = saved

def test_portal_term_ws_logic():
    saved = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        mios_portal._PORTAL_SERVICES = [
            {"name": "Bash", "port": 7681, "kind": "terminal"}]
        ws = _FakeWS(None)
        asyncio.run(mios_portal.portal_term_ws_logic(ws, 7681))
        check("term ws closes 1008 without auth",
              ws.closed == 1008 and ws.accepted == "UNSET")
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        ws2 = _FakeWS(None)
        asyncio.run(mios_portal.portal_term_ws_logic(ws2, 9999))
        check("term ws closes 1008 for unknown/non-terminal port",
              ws2.closed == 1008 and ws2.accepted == "UNSET")
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES) = saved

def test_portal_login_logic():
    saved = mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER
    try:
        # a machine with an applied login; the test host may have none
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER = True, "fixture-applied", "fixop"
        bad = asyncio.run(mios_portal.portal_login_logic(
            _ReqBody(b"password=definitely-wrong")))
        check("login wrong pw -> /login?e=1",
              getattr(bad, "status_code", None) == 303
              and bad.headers.get("location") == "/login?e=1")
        good_body = urlencode({"password": mios_portal.PORTAL_PASSWORD}).encode()
        good = asyncio.run(mios_portal.portal_login_logic(_ReqBody(good_body)))
        check("login correct pw -> / + sets session cookie",
              getattr(good, "status_code", None) == 303
              and good.headers.get("location") == "/"
              and mios_portal.PORTAL_COOKIE in good.headers.get("set-cookie", ""))
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER = saved

def test_portal_local_login_uses_shared_database():
    """The dock signs in on this machine's own address. Images bake no owner password, so with a shared login database
    the local sign-in must take an administrator's password from there, as the tailnet sign-in does."""
    from unittest import mock
    from mios_pipe import auth, shared_login
    admin = {"uid": 1000, "is_admin": False, "meta": {}, "password_hash": "$6$fixture"}
    person = {"uid": 2000, "is_admin": False, "meta": {"services": ["portal"]}, "password_hash": "$6$fixture"}
    saved = mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER
    asked = []
    def login(rows, shared=True, ok=True, form=None):
        async def db(sql, params=None):
            asked.append((params or {}).get("user"))
            return rows
        auth._ATTEMPTS.pop("local-sign-in", None)
        with mock.patch.object(shared_login, "enabled", return_value=shared), mock.patch.object(auth, "_db", db), \
                mock.patch.object(auth, "_password_ok", return_value=ok):
            body = urlencode(form or {"password": "fixture-shared"}).encode()
            return asyncio.run(mios_portal.portal_login_logic(_ReqBody(body, headers={"accept": "application/json"})))
    try:
        # no applied login leaves both empty (mios_credentials.portal_login)
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER = True, "", ""
        got = login([admin])
        owner = mios_portal._pcfg("identity", "username")
        check("local sign-in: a password alone asks for the owner's name, never for an empty one",
              bool(owner) and asked == [owner] and _body(got).get("user") == owner, asked)
        check("local sign-in: the owner's shared-database password gives a token",
              got.status_code == 200 and mios_portal._portal_token_ok(_body(got).get("token")))
        check("local sign-in: a wrong shared password is refused", login([admin], ok=False).status_code == 401)
        check("local sign-in: a regular person is refused (this address has the owner's rights)",
              login([person]).status_code == 401)
        check("local sign-in: no such account is refused", login([]).status_code == 401)
        check("local sign-in: no database answer says so", login(None).status_code == 503)
        check("local sign-in: without a shared database nothing but the machine's own password counts",
              login([admin], shared=False).status_code == 401)
        check("local sign-in: an empty password never asks the database", login([admin], form={"password": ""}).status_code == 401)
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_USER = saved
        auth._ATTEMPTS.pop("local-sign-in", None)

def test_portal_unicode_login_logic():
    saved = mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        mios_portal.PORTAL_PASSWORD = "fixture-café-猫-🔑"
        for json_login in (False, True):
            headers = {"accept": "application/json"} if json_login else {}
            for password, accepted in (("fixture-café-猫-🔑", True), ("fixture-cafè-猫-🔑", False)):
                form = urlencode({"password": password}).encode("utf-8")
                response = asyncio.run(mios_portal.portal_login_logic(_ReqBody(form, headers=headers)))
                if accepted and json_login:
                    result = _body(response)
                    ok = response.status_code == 200 and mios_portal._portal_token_ok(result.get("token"))
                elif accepted:
                    ok = (response.status_code == 303 and response.headers.get("location") == "/"
                          and mios_portal.PORTAL_COOKIE in response.headers.get("set-cookie", ""))
                elif json_login:
                    ok = response.status_code == 401 and _body(response) == {"error": "incorrect password"}
                else:
                    ok = response.status_code == 303 and response.headers.get("location") == "/login?e=1"
                check(f"Unicode login ({'JSON' if json_login else 'form'}): {'matches' if accepted else 'mismatch refused'}", ok)
        mios_portal.PORTAL_PASSWORD = "fixture-ascii-login"
        for form in (b"password=fixture-\xff", b"password=fixture-%FF", b"unrelated=field"):
            response = asyncio.run(mios_portal.portal_login_logic(_ReqBody(form, headers={"accept": "application/json"})))
            check("malformed or missing form password remains an auth failure",
                  response.status_code == 401 and _body(response) == {"error": "incorrect password"})
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD = saved

def test_portal_unencodable_login_logic():
    from unittest import mock
    # JSON decoding can produce a surrogate that valid UTF-8 form decoding cannot.
    malformed = json.loads(r'{"password":"\ud800"}')["password"]
    check("constant-time comparison accepts matching UTF-8 credentials",
          mios_portal._cteq("fixture-café", "fixture-café"))
    for left, right in ((malformed, "fixture-login"), ("fixture-login", malformed), (malformed, malformed)):
        check("unencodable credential input never matches", mios_portal._cteq(left, right) is False)
    saved = mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        for submitted, configured in ((malformed, "fixture-login"), ("fixture-login", malformed)):
            mios_portal.PORTAL_PASSWORD = configured
            # Exercise the real handler at its parsed-password boundary without changing its form API.
            with mock.patch("urllib.parse.parse_qs", return_value={"password": [submitted]}):
                response = asyncio.run(mios_portal.portal_login_logic(
                    _ReqBody(b"password=fixture-login", headers={"accept": "application/json"})))
            check("JSON-decoded unencodable request/config credential returns 401",
                  response.status_code == 401 and _body(response) == {"error": "incorrect password"})
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal.PORTAL_PASSWORD = saved

def test_portal_login_page_logic():
    saved = mios_portal.PORTAL_REQUIRE_LOGIN
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        page = asyncio.run(mios_portal.portal_login_page_logic(_Req(None), 1))
        html = bytes(page.body).decode("utf-8")
        check("login page renders form + error when e=1",
              'action="/portal/login"' in html and "Incorrect password" in html)
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        red = asyncio.run(mios_portal.portal_login_page_logic(_Req("x"), 0))
        check("login page when already authed -> /",
              getattr(red, "status_code", None) == 303
              and red.headers.get("location") == "/")
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN = saved

def test_portal_page():
    saved = mios_portal.PORTAL_REQUIRE_LOGIN
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        red = asyncio.run(mios_portal.portal_page(_Req(None)))
        check("portal page unauthed -> /login",
              getattr(red, "status_code", None) == 303
              and red.headers.get("location") == "/login")
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        page = asyncio.run(mios_portal.portal_page(_Req(None)))
        html = bytes(page.body).decode("utf-8")
        check("portal page authed -> the Portal's HTML",
              getattr(page, "status_code", 200) == 200
              and "<!DOCTYPE html>" in html)
    finally:
        mios_portal.PORTAL_REQUIRE_LOGIN = saved

def test_portal_v1_chat_page():
    page = asyncio.run(mios_portal.portal_v1_chat_page(_Req(None)))
    html = bytes(page.body).decode("utf-8")
    check("v1 chat page -> HTTP 200", getattr(page, "status_code", 200) == 200)
    check("v1 chat page -> contains SSOT colors",
          all(str(mios_portal._pcfg("colors", k)) in html for k in ("fg", "bg", "cursor")))
    out = _run_v1_chat_page(html)
    if out is None:
        print("[SKIP] v1 chat page behaviour: node is not installed")
        return
    advertised = mios_portal._pcfg("owui", "model_id")
    check("v1 chat page -> asks the advertised model, streamed",
          bool(advertised) and [r["model"] for r in out["sent"]] == [advertised] * 2
          and all(r["stream"] is True for r in out["sent"]), str(out["sent"]))
    check("v1 chat page -> shows the answer, not the progress text", out["shown"][-1] == "Oslo.", str(out["shown"]))
    check("v1 chat page -> the second question carries the conversation",
          [m["role"] for m in out["sent"][1]["messages"]] == ["user", "assistant", "user"], str(out["sent"][1]))

def _run_v1_chat_page(html):
    """Run the page's own script in node with a stub DOM and a canned event stream; ask two questions."""
    import shutil
    import subprocess
    if not shutil.which("node"):
        return None
    script = html.split("<script>", 1)[1].split("</script>", 1)[0]
    stub = """
const sent = [], els = {}, children = [];
const el = () => ({ textContent: "", value: "", on: {}, addEventListener(n, f) { this.on[n] = f; }, focus() {},
  appendChild(c) { children.push(c); }, remove() { children.splice(children.indexOf(this), 1); } });
globalThis.document = { getElementById: (id) => (els[id] = els[id] || el()), createElement: el };
globalThis.fetch = async (url, o) => {
  sent.push(JSON.parse(o.body));
  const line = (delta) => "data: " + JSON.stringify({ choices: [{ delta }] }) + "\\n\\n";
  const raw = line({ reasoning_content: "refining" }) + line({ content: "Os" }) + line({ content: "lo." }) + "data: [DONE]\\n\\n";
  const cut = raw.indexOf("content\\":\\"lo") + 4;   // an event split across two reads
  return new Response(new ReadableStream({ start(c) { const e = new TextEncoder();
    c.enqueue(e.encode(raw.slice(0, cut))); c.enqueue(e.encode(raw.slice(cut))); c.close(); } }));
};
"""
    drive = """
(async () => {
  for (const q of ["capital of Norway?", "and its river?"]) {
    els["mios-chat-input"].value = q;
    await els["mios-chat-form"].on.submit({ preventDefault() {} });
  }
  console.log(JSON.stringify({ sent, shown: children.map((c) => c.textContent) }));
})();
"""
    done = subprocess.run(["node", "-"], input=stub + script + drive, capture_output=True, text=True, timeout=30)
    check("v1 chat page -> script runs", done.returncode == 0, done.stderr[-400:])
    return json.loads(done.stdout) if done.returncode == 0 else {"sent": [{"model": "", "stream": False, "messages": []}] * 2, "shown": [""]}

def test_portal_login_reads_the_applied_operator_credential():
    """POSITIVE: the credstore value mios-credential apply writes is the login. NEGATIVE:
    nothing resolvable means no literal 'mios' and an empty form never logs in."""
    import os
    import tempfile
    from unittest import mock
    with tempfile.TemporaryDirectory(prefix="mios-portal-cred-") as d:
        for name, text in (("mios.portal.password", "fixture-mios-html-pass"),
                           ("mios.portal.user", "fixop")):
            with open(os.path.join(d, name), "w", encoding="utf-8") as fh:
                fh.write(text)
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_PORTAL_")}
        env["CREDENTIALS_DIRECTORY"] = d
        with mock.patch.dict(os.environ, env, clear=True):
            got = mios_portal._portal_login()
        check("portal login = the applied operator credential", got == ("fixture-mios-html-pass", "fixop"), str(got[1]))
    empty = {k: v for k, v in os.environ.items()
             if not k.startswith("MIOS_PORTAL_") and k != "CREDENTIALS_DIRECTORY"}
    with mock.patch.dict(os.environ, empty, clear=True), \
         mock.patch.object(sys.modules["mios_pipe.routing.portal"], "_PORTAL_TOML", {}):
        got = mios_portal._portal_login()
    check("no SSOT credential -> no literal fallback", got == ("", ""))
    saved = (mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_REQUIRE_LOGIN)
    try:
        mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_REQUIRE_LOGIN = "", True
        resp = asyncio.run(mios_portal.portal_login_logic(
            _ReqBody(urlencode({"password": ""}).encode(), headers={"accept": "application/json"})))
        check("empty credential refuses an empty login", getattr(resp, "status_code", 0) == 401)
    finally:
        mios_portal.PORTAL_PASSWORD, mios_portal.PORTAL_REQUIRE_LOGIN = saved

class _Store:
    """The statements and tables of the sign-in on SQLite, because the tests have no PostgreSQL. Not a database test."""

    def __init__(self, path):
        import re
        import sqlite3
        self.path, self.down, self.hangs, self.asked = path, False, 0, []
        tables = re.findall(r"CREATE TABLE IF NOT EXISTS portal_\w+ \(.*?\n\);",
                            (_ROOT / "usr/share/mios/postgres/schema-init.sql").read_text(), re.S)
        with sqlite3.connect(path) as con:
            con.executescript("\n".join(tables) + """
                CREATE TABLE account (name text, kind text, enabled integer, uid integer, meta text, password_hash text, is_admin integer DEFAULT 0);
                INSERT INTO account (name, kind, enabled, uid, meta, password_hash) VALUES ('owner', 'user', 1, 1000, NULL, 'x'), ('off', 'user', 0, 1000, NULL, 'x'),
                  ('program', 'user', 1, 1000, NULL, NULL), ('chats', 'user', 1, 1005, '{"services": ["open-webui"]}', 'x'),
                  ('anna', 'user', 1, 1006, '{"services": ["portal"]}', 'x');
                UPDATE account SET is_admin = 1 WHERE uid = 1000;""")

    def run(self, sql, params=None):
        import re
        import sqlite3
        con = sqlite3.connect(self.path, timeout=20, isolation_level=None)
        con.row_factory = sqlite3.Row
        try:
            return [{k: json.loads(r[k]) if k == "meta" and r[k] else r[k] for k in r.keys()}
                    for r in con.execute(re.sub(r"%\((\w+)\)s", r":\1", sql), params or {})]
        finally:
            con.close()

    async def answer(self, sql, params=None):
        self.asked.append(sql)
        await asyncio.sleep(self.hangs)
        return None if self.down else await asyncio.to_thread(self.run, sql, params)

class _LiveAgentPipe:
    """server.main() over the two TCP listeners systemd hands it: [ports].agent_pipe and [ports].portal_tailnet."""
    AI, PORTAL = "ai.tail0000.ts.net", "https://portal.tail0000.ts.net"

    def __init__(self, shared=False):
        self.shared = shared        # the store is the login database of all machines

    def __enter__(self):
        import functools
        import socket
        import threading
        import time
        from unittest import mock

        import uvicorn
        from mios_pipe import auth, shared_login
        from mios_pipe.kernel import config
        from test_server_import import _resolve_toml
        _resolve_toml()
        import server
        self.tmp = _tempfile.TemporaryDirectory()
        self.store, self.apply = _Store(self.tmp.name + "/db"), []
        settings = _Path(self.tmp.name, "mcp-gateway.json")      # as mios-tailscale-sync writes it
        settings.write_text(json.dumps({"host": self.AI, "sign_in": self.PORTAL, "portal": "", "backends": {"/mcp": "", "/mcp/computer": ""}}))
        real = config._toml_section
        listeners = [socket.create_server(("127.0.0.1", 0)) for _ in range(2)]
        self.local, self.tailnet = [s.getsockname()[1] for s in listeners]
        started = []

        class Server(uvicorn.Server):
            def __init__(self, config):
                super().__init__(config)
                started.append(self)
        from mios_pipe.routing import portal
        self.patches = [
            mock.patch.object(server, "PORT", self.local),
            mock.patch.object(server, "_systemd_listen_sockets", lambda: listeners),
            mock.patch.object(uvicorn, "Config", functools.partial(uvicorn.Config, lifespan="off")),
            mock.patch.object(uvicorn, "Server", Server),
            mock.patch.object(portal, "PORTAL_PASSWORD", "planted login"),
            mock.patch.object(portal, "PORTAL_USER", "owner"),
            mock.patch.object(shared_login, "SERVERS", ["one"] if self.shared else []),
            mock.patch.object(*((shared_login, "ask") if self.shared else (auth, "_db")), self.store.answer),
            mock.patch.object(auth, "RECHECK_S", 0.2),
            mock.patch("mios_callers.counted_as", lambda _scope, client: client),     # these tests are tailscaled, which is root
            mock.patch.object(config, "_toml_section", lambda name: {"gateway": {"settings": str(settings)}} if name == "mcp"
                              else {"apply": self.apply} if name == "accounts" else real(name))]
        for patch in self.patches:
            patch.start()
        auth._ATTEMPTS.clear()
        self.thread = threading.Thread(target=server.main, daemon=True)
        self.thread.start()
        deadline = time.time() + 30
        while not (started and started[0].started) and time.time() < deadline:
            time.sleep(0.05)
        self.uvicorn = started[0]
        return self

    def __exit__(self, *_exc):
        self.uvicorn.should_exit = self.uvicorn.force_exit = True
        self.thread.join(10)
        for patch in self.patches:
            patch.stop()
        self.tmp.cleanup()

    def ask(self, port, path, method="GET", body=None, **headers):
        """(status, headers, body) of one request; a "ws:" path is a websocket handshake (101 = accepted)."""
        import http.client
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
        try:
            self.send(conn, path, method, body, **headers)
            resp = conn.getresponse()
            headers = dict(reversed(resp.getheaders()))        # the first of a repeated one: a sign-in sets its cookie first
            headers["cookies"] = [v for k, v in resp.getheaders() if k == "set-cookie"]
            return resp.status, headers, b"" if resp.status == 101 else resp.read()
        finally:
            conn.close()

    @staticmethod
    def send(conn, path, method="GET", body=None, **headers):
        hdrs = {k.replace("_", "-"): v for k, v in headers.items()}
        if path.startswith("ws:"):
            path = path[3:]
            hdrs.update({"Connection": "Upgrade", "Upgrade": "websocket", "Sec-WebSocket-Version": "13",
                         "Sec-WebSocket-Key": "bWlvcy1wb3J0YWwtdGVzdA=="})
        conn.request(method, path, body=body, headers=hdrs)

    def sign_in(self, password="planted login", user="", **headers):
        """The Cookie header after a login through the tailnet, or "" when it was refused."""
        got = self.ask(self.tailnet, "/portal/login", "POST", urlencode({"password": password, "username": user}),
                       **{"X_Forwarded_Proto": "https", **headers})         # `tailscale serve` says so
        return got[1].get("set-cookie", "").partition(";")[0] if got[0] == 303 else ""

_TAILSCALE = """#!/bin/sh
case "$*" in
  "status --json") echo '{"BackendState": "Running", "MagicDNSSuffix": "tail0000.ts.net", "Self": {"HostName": "blade",
    "DNSName": "blade.tail0000.ts.net.", "Tags": ["TAG"]}}' ;;
  "serve status --json" | "debug prefs") echo '{}' ;;
  *) exit 1 ;;
esac
"""

def _published(agent_pipe, portal_tailnet):
    """What mios-tailscale-sync would publish with the shipped settings and these listeners: (exit code, {service:
    {port: target}}, log). It only plans, on a node of its own that has nothing published yet."""
    with _tempfile.TemporaryDirectory() as tmp:
        cli, host, none = _Path(tmp, "bin/tailscale"), _Path(tmp, "host.toml"), tmp + "/none"
        cli.parent.mkdir()
        cli.write_text(_TAILSCALE.replace("TAG", _VENDOR["tailscale"]["services"]["host_tags"][0]))
        cli.chmod(0o755)
        # A port comes from its category; the last one by name wins.
        host.write_text(f"[ports.categories.zz.pinned]\nagent_pipe = {agent_pipe}\nportal_tailnet = {portal_tailnet}\n"
                        f"[paths]\nvar_tailscale_sync_dir = {json.dumps(none)}\n")
        env = {k: v for k, v in _os.environ.items() if k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        env.update(HOME=tmp, PATH=f"{cli.parent}:/usr/bin:/bin", MIOS_VENDOR_TOML=str(_ROOT / "usr/share/mios/mios.toml"),
                   MIOS_VENDOR_TOML_D=none, MIOS_HOST_TOML=str(host), MIOS_HOST_TOML_D=none, MIOS_USER_TOML=none,
                   MIOS_USER_TOML_D=none)
        done = _subprocess.run([str(_ROOT / "tools/lib/miosd.sh"), "mios-tailscale-sync", "--dry-run"], env=env,
                               capture_output=True, text=True, timeout=100)
    if done.returncode == 127:
        raise _unittest.SkipTest(done.stderr.strip())
    services = {}
    for svc, port, target in _re.findall(r"^\S*tailscale serve --bg --service=svc:(\S+) --https=(\d+) \S+ (\S+)$",
                                         done.stdout, _re.M):
        services.setdefault(svc, {})[int(port)] = target
    return done.returncode, services, done.stdout + done.stderr

def test_the_tailnet_signs_in_and_this_machine_does_not():
    """The tailnet listener refuses every anonymous request, websockets included, and the vendor route publishes it;
    the local one keeps serving programs on this machine without a login."""
    from unittest import mock

    reported = ("/v1", "/skills/list", "/dci/schema", "/kg/lookup", "/iostest", "/portal/app/webresearch", "ws:/v1/events/ws")
    local_open = ("/v1", "/dci/schema", "/iostest", "ws:/v1/events/ws")     # no database and no model behind them
    from mios_pipe.routing import portal
    with _LiveAgentPipe() as pipe:
        code, services, log = _published(pipe.local, pipe.tailnet)
        check("the Portal has its own tailnet name", code == 0 and list(services.get("portal", ())) == [443], log)
        check("every probed path of the published Portal asks for a login",
              services.get("portal") == {443: f"http://127.0.0.1:{pipe.tailnet}"} and "svc:portal: refused" not in log, log)
        _code, services, log = _published(pipe.local, pipe.local)
        check("negative control: the local listener would be refused", "portal" not in services
              and _re.search(r"svc:portal: refused: portal: .* without a login$", log, _re.M), log)

        session = pipe.sign_in()
        for path in reported:
            got = pipe.ask(pipe.tailnet, path)[0]
            check(f"anonymous tailnet request to {path} is refused", got == (403 if path.startswith("ws:") else 401), got)
            got = pipe.ask(pipe.tailnet, path, X_Forwarded_For="127.0.0.1", X_Real_IP="127.0.0.1", Host="localhost",
                           Forwarded="for=127.0.0.1", Tailscale_User_Login="owner@example.com",
                           Authorization="Bearer forged", Cookie="mios_portal=forged.0")[0]
            check(f"forged headers do not open {path}", got in (401, 403), got)
            got = pipe.ask(pipe.local, path, X_Forwarded_For="100.101.102.103")[0]
            check(f"an older forward to the local port does not open {path}", got in (401, 403), got)
        for path in local_open:
            opens = (101, 403) if path.startswith("ws:") else (200, 401)        # (served, refused)
            anonymous = pipe.ask(pipe.tailnet, path)[0]
            got = pipe.ask(pipe.local, path)[0], anonymous
            check(f"a program on this machine needs no login for {path}, the tailnet does", got == opens, got)
            got = pipe.ask(pipe.tailnet, path, Cookie=session)[0], anonymous
            check(f"{path} works through the tailnet once signed in, not before", got == opens, got)
            got = tuple(pipe.ask(pipe.tailnet, path, Cookie=session, Origin=origin, Host="portal.tail0000.ts.net",
                                 X_Forwarded_Proto="https")[0] for origin in (pipe.PORTAL, "https://other.tail0000.ts.net",
                                                                              "http://portal.tail0000.ts.net"))
            check(f"only the Portal's own https page can use the session on {path}", got == (*opens, opens[1]), got)

        got = pipe.ask(pipe.tailnet, "/", Accept="text/html")
        check("a browser is sent to the login page", got[0] == 303 and got[1].get("location") == "/login", got)
        for off in (False, True):      # [portal].require_login = false opens the Portal to this machine only
            with mock.patch.object(portal, "PORTAL_REQUIRE_LOGIN", not off):
                label = "off" if off else "on"
                check(f"the login page loads (require_login {label})", pipe.ask(pipe.tailnet, "/login")[0] == 200)
                check(f"a wrong password signs nobody in (require_login {label})", pipe.sign_in("wrong") == "")
                check(f"the Portal login signs in (require_login {label})",
                      pipe.ask(pipe.tailnet, "/v1", Cookie=pipe.sign_in())[0] == 200)

def ai_ports():
    """Every port of the tailnet name ai that leads to the Portal, as the shipped settings render it, with the answers to an
    anonymous and a signed-in request: (port, what was asked, anonymous, signed in)."""
    rows = []
    with _LiveAgentPipe() as pipe:
        for port, target in _published(pipe.local, pipe.tailnet)[1].get("ai", {}).items():
            if target != f"http://127.0.0.1:{pipe.tailnet}":
                continue            # /mcp: mios-tests mcp_and_agents/gateway.rs
            host = f"{pipe.AI}" + ("" if port == 443 else f":{port}")
            via = {"Host": host, "X_Forwarded_For": "100.101.102.103", "X_Forwarded_Proto": "https", "X_Forwarded_Host": host}
            session = pipe.sign_in(**via, Origin=f"https://{host}")
            for path, method in (("/", "GET"), ("/v1", "GET"), ("/v1/chat/completions", "POST"), ("/search", "GET"),
                                 ("/inference", "POST"), ("ws:/v1/events/ws", "GET")):
                rows.append((port, f"{method} {path}", pipe.ask(pipe.tailnet, path, method, **via)[0],
                             pipe.ask(pipe.tailnet, path, method, Cookie=session, Origin=f"https://{host}", **via)[0]))
    return rows


def test_every_port_of_the_name_ai_asks_for_the_portal_login():
    rows = ai_ports()
    check("the name ai has all the ports the tailnet declares for it", {r[0] for r in rows} == {443, 8178, 8179, 8510, 8800}, rows)
    opened = [r for r in rows if r[2] not in (401, 403)]
    check("no port of ai answers an anonymous request", opened == [], opened)
    refused = [r for r in rows if r[1] in ("GET /v1", "GET ws:/v1/events/ws") and r[3] not in (200, 101)]
    check("every port of ai works once signed in", refused == [], refused)

def test_a_session_lasts_only_while_postgresql_says_so():
    """Every request, event stream and websocket asks: an ended login, a disabled user, a new password or no answer refuses."""
    import http.client
    import time
    from unittest import mock

    from mios_pipe import auth
    from mios_pipe.memory import pg
    from mios_pipe.routing import portal
    with _LiveAgentPipe() as pipe:
        paths = "/v1", "ws:/v1/events/ws"

        def opened(session):
            return tuple(pipe.ask(pipe.tailnet, p, Cookie=session)[0] for p in paths)
        check("a signed cookie without its login signs nobody in",
              opened("mios_portal=" + portal._portal_make_token("owner")) == (401, 403))

        for label, undo, change in (
                ("the user is disabled", "UPDATE account SET enabled = 1 WHERE name = 'owner'", "UPDATE account SET enabled = 0 WHERE name = 'owner'"),
                ("the user has a new password", "UPDATE account SET password_hash = 'x' WHERE name = 'owner'", "UPDATE account SET password_hash = 'y' WHERE name = 'owner'"),
                ("the user is deleted", "UPDATE account SET name = 'owner' WHERE name = 'gone'", "UPDATE account SET name = 'gone' WHERE name = 'owner'")):
            session = pipe.sign_in()
            before = opened(session)
            pipe.store.run(change)
            got = before, opened(session)
            check(f"a session ends when {label}", got == ((200, 101), (401, 403)), got)
            pipe.store.run(undo)

        session = pipe.sign_in()
        pipe.store.down = True
        got = opened(session), pipe.ask(pipe.tailnet, "/v1", Cookie=session, Accept="text/html")
        check("no answer from PostgreSQL refuses, and says so", got[0] == (503, 403) and got[1][0] == 503 and b"database" in got[1][2], got)
        pipe.store.down = False
        check("the session works again after that", opened(session) == (200, 101))

        pipe.store.hangs, start = 8, time.time()
        got = pipe.ask(pipe.tailnet, "/v1", Cookie=session, Authorization="Bearer " + session.partition("=")[2])[0], time.time() - start
        pipe.store.hangs = 0
        check("a PostgreSQL that hangs counts as no answer after 2 seconds", got[0] == 503 and got[1] < 4
              and auth.ANSWER_S + 3 == 5, got)

        # a terminal and an event stream that are already open
        conn = http.client.HTTPConnection("127.0.0.1", pipe.tailnet, timeout=10)
        pipe.send(conn, "ws:/v1/events/ws", Cookie=session)
        sock = conn.sock
        head = sock.recv(4096)
        pipe.store.run("UPDATE account SET enabled = 0 WHERE name = 'owner'")
        start = time.time()
        try:
            rest = sock.recv(4096)              # a close frame (0x88), or the end
        except OSError:
            rest = None
        check("an open websocket ends with its session", b" 101 " in head and rest is not None and (not rest or rest[0] == 0x88)
              and time.time() - start < 5, (head[:20], rest))
        conn.close()
        pipe.store.run("UPDATE account SET enabled = 1 WHERE name = 'owner'")

        async def stream(blip=0.0):
            """An event stream that never ends by itself, behind the gate: what it sent, and whether it was cut off.
            With blip, PostgreSQL gives no answer for that long first, as while the login database restarts."""
            sent, cut = [], []

            async def events(_scope, _receive, send):
                await send({"type": "http.response.start", "status": 200, "headers": []})
                try:
                    while True:
                        await send({"type": "http.response.body", "body": b"data", "more_body": True})
                        await asyncio.sleep(0.05)
                except asyncio.CancelledError:
                    cut.append(True)
                    raise

            async def send(message):
                sent.append(message["type"])
            gate = auth.TailnetSignIn(events, local_port=1, tailnet=[])
            scope = {"type": "http", "method": "GET", "path": "/v1", "scheme": "https", "server": ("127.0.0.1", 2), "client": ("100.64.0.9", 5),
                     "query_string": b"", "headers": [(b"cookie", pipe.sign_in().encode()), (b"host", b"portal.tail0000.ts.net")]}
            task = asyncio.ensure_future(gate(scope, None, send))
            await asyncio.sleep(0.5)
            alive = not task.done() and len(sent) > 5
            if blip:
                pipe.store.down = True
                await asyncio.sleep(blip)
                pipe.store.down = False
                alive = alive and not task.done()
            pipe.store.run("DELETE FROM portal_session")
            await asyncio.wait({task}, timeout=5)
            done = task.done()
            task.cancel()
            return alive, done, bool(cut)
        got = asyncio.run(stream())
        check("an open event stream ends with its session", got == (True, True, True), got)
        got = asyncio.run(stream(blip=1.0))
        check("a login database that gives no answer for a while does not cut an open stream", got == (True, True, True), got)
        with mock.patch.object(auth, "NO_ANSWER_GRACE_S", 0.5):
            got = asyncio.run(stream(blip=1.5))
        check("... but a stream ends once nobody can say for longer than the grace", got[0] is False, got)

        # logging out
        session = pipe.sign_in()
        other = pipe.sign_in()
        pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session, Sec_Fetch_Site="same-site")
        check("another machine's page cannot log out the owner", opened(session) == (200, 101))
        pipe.store.down = True
        got = pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session)
        pipe.store.down = False
        check("logging out without PostgreSQL says so and keeps the cookie", got[0] == 503 and "set-cookie" not in got[1]
              and opened(session) == (200, 101), got)
        third = pipe.sign_in()
        pipe.store.run("UPDATE account SET enabled = 0 WHERE name = 'owner'")
        pipe.ask(pipe.tailnet, "/portal/logout", Cookie=third)
        pipe.store.run("UPDATE account SET enabled = 1 WHERE name = 'owner'")
        check("a login that was ended while the user was disabled does not come back", opened(third) == (401, 403))
        got = pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session)
        check("a copy of the cookie is worth nothing after logging out", got[0] == 303 and opened(session) == (401, 403), got[0])
        check("another device stays signed in", opened(other) == (200, 101))

        # the cookie, and the login on the machine itself
        got = pipe.ask(pipe.tailnet, "/portal/login", "POST", urlencode({"password": "planted login"}), X_Forwarded_Proto="https")
        check("the cookie of the tailnet is for https only", "; Secure" in got[1].get("set-cookie", ""), got)
        pipe.store.down = True
        got = pipe.ask(pipe.local, "/portal/login", "POST", urlencode({"password": "planted login"}))
        cookie = got[1].get("set-cookie", "")
        check("the http login on the machine itself works, even without PostgreSQL", got[0] == 303 and "Secure" not in cookie
              and pipe.ask(pipe.local, "/portal/stats", Cookie=cookie.partition(";")[0])[0] == 200, got)
        pipe.store.down = False
        check("that cookie opens nothing through the tailnet", opened(cookie.partition(";")[0]) == (401, 403))
    asked = asyncio.run(auth._db("SELECT 1"))
    check("a question PostgreSQL cannot answer does not pause it for others", asked is None and not pg._pg_skip(), asked)

def test_who_may_sign_in_through_the_tailnet():
    """The operator's password; with [accounts].apply naming "portal" everyone's own from PostgreSQL. Five tries."""
    import mios_credentials
    with _LiveAgentPipe() as pipe:
        own = mios_credentials._sha512_crypt("own password")
        pipe.store.run("UPDATE account SET password_hash = :h WHERE password_hash IS NOT NULL", {"h": own})
        got = [bool(pipe.sign_in(pw, user)) for pw, user in (("planted login", ""), ("own password", ""), ("own password", "anna"), ("planted login", "anna"))]
        check("until the owner decides, only the operator's password signs in", got == [True, False, False, False], got)
        pipe.sign_in()
        pipe.apply.append("portal")
        got = [bool(pipe.sign_in(pw, user, X_Forwarded_For=f"100.64.1.{i}")) for i, (pw, user) in enumerate((
            ("own password", ""), ("own password", "anna"), ("planted login", ""), ("own password", "chats"),
            ("own password", "off"), ("own password", "program"), ("own password", "nobody"), ("own password", "a\0b")))]
        check("then everyone signs in with their own, if PostgreSQL gives them the Portal",
              got == [True, True, False, False, False, False, False, False], got)
        pipe.store.run("UPDATE account SET password_hash = :h", {"h": mios_credentials._sha512_crypt("mios")})
        check("a published default password never signs in", pipe.sign_in("mios", X_Forwarded_For="100.64.1.20") == "")
        pipe.apply.clear()

        wrong = [pipe.ask(pipe.tailnet, "/portal/login", "POST", urlencode({"password": "no"}), X_Forwarded_For="100.64.2.1")[0] for _ in range(6)]
        got = wrong, pipe.sign_in(X_Forwarded_For="100.64.2.1"), bool(pipe.sign_in(X_Forwarded_For="100.64.2.2"))
        check("the sixth attempt from one address is refused, the right password too; others go on",
              got == ([303] * 5 + [429], "", True), got)
        for _ in range(8):
            pipe.ask(pipe.tailnet, "/portal/login", X_Forwarded_For="100.64.2.3")
        check("opening the login address is no attempt", bool(pipe.sign_in(X_Forwarded_For="100.64.2.3")))

def test_the_portal_is_the_login_of_other_services():
    """/portal/session names the signed-in PostgreSQL user, and the MCP authorization flow makes a token for one service."""
    import base64
    import hashlib
    import importlib.util
    from concurrent.futures import ThreadPoolExecutor
    from unittest import mock
    from urllib.parse import parse_qs, urlsplit

    from mios_pipe import auth
    from starlette.requests import Request
    verifier = "v" * 43
    local, hosted = "http://127.0.0.1:5999/callback", "https://app.example.com/callback?a=1"

    def proof(text):
        return base64.urlsafe_b64encode(hashlib.sha256(text.encode()).digest()).rstrip(b"=").decode()
    with _LiveAgentPipe() as pipe:
        ai, store = pipe.AI, pipe.store
        resource, session = f"https://{ai}/mcp", pipe.sign_in()
        tools, desktop = f"{ai}/mcp", f"{ai}/mcp/computer"

        def asked(host="", bearer="", **headers):
            path = "/portal/session" + (f"?host={host}" if host else "")
            return pipe.ask(pipe.local, path, **({"Authorization": f"Bearer {bearer}"} if bearer else {}), **headers)

        def register(*redirects):
            got = pipe.ask(pipe.tailnet, "/portal/register", "POST", json.dumps({"redirect_uris": redirects}))
            return got[0], json.loads(got[2]).get("client_id", "")

        def page(client, back=local, **changes):
            return "/portal/authorize?" + urlencode({
                "response_type": "code", "client_id": client, "redirect_uri": back, "state": "s1", "resource": resource,
                "code_challenge_method": "S256", "code_challenge": proof(verifier), **changes})

        def allow(client, back=local, cookie="", **changes):
            got = pipe.ask(pipe.tailnet, page(client, back, **changes), "POST", Cookie=cookie or session)
            return got[0], {k: v[0] for k, v in parse_qs(urlsplit(got[1].get("location", "")).query).items()}

        def form(client, code, **changes):
            return urlencode({"grant_type": "authorization_code", "code": code, "client_id": client, "redirect_uri": local,
                              "resource": resource, "code_verifier": verifier, **changes})

        def exchange(client, code, **changes):
            got = pipe.ask(pipe.tailnet, "/portal/token", "POST", form(client, code, **changes))
            return got[0], json.loads(got[2])

        # who is signed in
        got = asked(Cookie=session)
        check("a service learns who is signed in", got[0] == 200 and json.loads(got[2]) == {"signed_in": True, "user": "owner", "admin": True}, got)
        check("nobody signed in is refused", asked()[0] == 401)
        check("the check answers this machine only", pipe.ask(pipe.tailnet, "/portal/session", Cookie=session)[0] == 404)

        # registration
        (made, client), (_, other) = register(local, hosted), register("http://127.0.0.1:5999/other")
        check("every program gets its own client_id", made == 201 and client and client != other, (client, other))
        for bad in ("http://app.example.com/cb", "https://app.example.com/cb#x", "javascript:alert(1)", "https://",
                    "https://app.example.com@evil.example/cb", "http://user@127.0.0.1:5999/cb", "http://127.0.0.1:99999/cb",
                    "https://app.example.com:0/cb", "https://app.example.com:x/cb"):
            check(f"a callback to {bad} cannot be registered", register(bad)[0] == 400)

        # the request
        got = pipe.ask(pipe.tailnet, page(client))
        cookie = next((c for c in got[1]["cookies"] if c.startswith("mios_next=")), "").partition(";")[0]
        check("a program's request sends the person to the login", (got[0], got[1].get("location")) == (303, "/login"), got)
        got = pipe.ask(pipe.tailnet, "/portal/login", "POST", urlencode({"password": "planted login"}), Cookie=cookie)
        check("the login returns to that request", got[1].get("location") == page(client), got)
        got = pipe.ask(pipe.tailnet, page(client, hosted), Cookie=session)
        check("the person sees who asks for what", got[0] == 200 and f"<b>{tools}</b>".encode() in got[2] and b"app.example.com" in got[2]
              and "frame-ancestors 'none'" in got[1].get("content-security-policy", ""), got)
        got = pipe.ask(pipe.tailnet, page(client), "POST", Cookie=session, Host="portal.tail0000.ts.net", Origin="https://other.tail0000.ts.net")
        check("another machine's page cannot allow it", got[0] != 303, got)
        got = pipe.ask(pipe.tailnet, page("0" * 32), Cookie=session)
        check("a program registered on another machine gets a clear answer", got[0] == 400 and b"does not know this program" in got[2], got)
        for label, status in (("an unknown client", allow("0" * 32)[0]), ("no client", allow("")[0]),
                              ("another client's callback", allow(other)[0]),
                              ("another path on this device", allow(client, "http://127.0.0.1:5999/else")[0]),
                              ("a name before the address", allow(client, "http://x@127.0.0.1:5999/callback")[0]),
                              ("an impossible port", allow(client, "http://127.0.0.1:99999/callback")[0]),
                              ("a changed website callback", allow(client, hosted + "1")[0]),
                              ("another website port", allow(client, hosted.replace(".com", ".com:8443"))[0]),
                              ("a short challenge", allow(client, code_challenge="x")[0]),
                              *((f"the resource {r}", allow(client, resource=r)[0]) for r in (
                                  "", f"ftp://{ai}/mcp", f"http://{ai}/mcp", f"https://{ai}/", f"https://{ai}/v1", f"https://{ai}/mcp/x",
                                  f"https://{ai}/mcp#x", f"https://x@{ai}/mcp", "https://forge.tail0000.ts.net/mcp"))):
            check(f"a request with {label} is refused", status == 400, status)
        store.asked.clear()
        got = allow("\0")[0], len(store.asked)
        check("a character PostgreSQL refuses never reaches it", got == (400, 0), got)
        status, answer = allow(client, "http://127.0.0.1:6001/callback")
        check("a program may use any port on the person's own device", status == 303 and "code" in answer, (status, answer))
        status, answer = allow(client, resource=resource + "/computer")
        check("desktop control can be asked for", status == 303 and exchange(
            client, answer.get("code", ""), resource=resource + "/computer")[0] == 200, (status, answer))
        status, answer = allow(client, hosted)
        check("a website signs in with its registered callback", status == 303 and exchange(
            client, answer.get("code", ""), redirect_uri=hosted)[0] == 200, (status, answer))
        issuer = "/.well-known/oauth-authorization-server"
        check("a Host that is not this machine's is refused", pipe.ask(pipe.tailnet, issuer, Host="evil.example")[0] == 403)
        here = json.loads(pipe.ask(pipe.tailnet, issuer, Host="other.tail0000.ts.net")[2])
        check("the issuer is the configured address, whatever Host the caller sends", here.get("issuer") == pipe.PORTAL
              and here["token_endpoint"] == pipe.PORTAL + "/portal/token" and allow(client)[1].get("iss") == pipe.PORTAL, here)
        got = pipe.ask(pipe.tailnet, "/.well-known/oauth-authorization-server", Host="evil.example")
        check("a Host outside the tailnet gets no answer at all", got[0] == 403 and b"issuer" not in got[2], got)

        # the exchange
        def code(**changes):
            return allow(client, **changes)[1].get("code", "")
        once = code()
        first, second = exchange(client, once), exchange(client, once)
        check("a handoff code works once", (first[0], second[0]) == (200, 400), (first[0], second))
        for label, changes in (("another client", {"client_id": other}), ("no client", {"client_id": ""}),
                               ("another resource", {"resource": resource + "/computer"}), ("no resource", {"resource": ""}),
                               ("another callback", {"redirect_uri": hosted}), ("a wrong proof", {"code_verifier": "x" * 43})):
            once = code()
            got = exchange(client, once, **changes)[0], exchange(client, once)[0]
            check(f"an exchange with {label} is refused and spends the code", got == (400, 400), got)
        got = {len(v) if set(v) == {"v"} else v[:1]: exchange(client, code(code_challenge=proof(v)), code_verifier=v)[0]
               for v in ("v", "v" * 42, "v" * 43, "v" * 128, "v" * 129, "+" * 43)}
        check("a proof has 43 to 128 of the allowed characters", got == {1: 400, 42: 400, 43: 200, 128: 200, 129: 400, "+": 400}, got)
        once = code()
        with mock.patch.object(auth.time, "time", lambda now=__import__("time").time(): now + 61):
            late = exchange(client, once)[0]
        check("a code expires after a minute", late == 400, late)
        once = code()
        with ThreadPoolExecutor(8) as pool:
            got = sorted(pool.map(lambda _i: exchange(client, once)[0], range(8)))
        check("of eight exchanges at once exactly one succeeds", got == [200] + [400] * 7, got)

        spec = importlib.util.spec_from_file_location("second_worker", auth.__file__)
        second_worker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(second_worker)
        second_worker._db = store.answer
        body = form(client, code()).encode()

        async def receive():
            return {"type": "http.request", "body": body, "more_body": False}
        got = asyncio.run(second_worker.oauth_token(Request({"type": "http", "method": "POST", "headers": []}, receive)))
        check("another process finishes the login", got.status_code == 200, got.status_code)

        store.down, once = True, code()
        got = asked(Cookie=session)[0], register(local)[0], allow(client)[0], exchange(client, once)[0]
        check("no answer from PostgreSQL refuses everything", got == (503, 503, 503, 503), got)
        store.down = False

        # one service
        made = first[1].get("access_token", "")
        status, answer = allow(client, resource=resource + "/computer")
        operates = exchange(client, answer.get("code", ""), resource=resource + "/computer")[1].get("access_token", "")
        got = [[asked(service, token)[0] for service in (tools, desktop)] for token in (made, operates)]
        check("a program that may use the tools cannot operate the desktop, nor the other way round", got == [[200, 401], [401, 200]], got)
        store.run("UPDATE portal_session SET host = :host WHERE id = :id", {"host": desktop, "id": auth._hash(made)})
        got = asked(desktop, made)[0]
        check("a program that writes to the database cannot change what a token is for", got == 401, got)
        store.run("UPDATE portal_session SET host = :host WHERE id = :id", {"host": tools, "id": auth._hash(made)})
        for label, got in (("another host", asked("forge.tail0000.ts.net", made)), ("its whole host", asked(ai, made)),
                           ("an address below its own", asked(f"{tools}/x", made)), ("the Portal check", asked("", made)),
                           ("the Portal", pipe.ask(pipe.tailnet, "/v1", Authorization=f"Bearer {made}")),
                           ("the Portal as a cookie", pipe.ask(pipe.tailnet, "/v1", Cookie=f"mios_portal={made}"))):
            check(f"a token for {tools} is refused by {label}", got[0] == 401, got[0])
        check("the Portal's own session is refused on another host",
              (asked(tools, session.partition("=")[2])[0], asked(tools, Cookie=session)[0]) == (401, 401))
        store.run("INSERT INTO portal_session SELECT :id, login, :host, username, password, expires, device FROM portal_session"
                  " WHERE id = login LIMIT 1", {"id": auth._hash("text.signature"), "host": tools})
        check("a row in the database without the signature signs nobody in", asked(tools, "text.signature")[0] == 401)

        # the end of a token
        for label, end in (
                ("the person logs out", lambda: pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session)),
                ("the user is disabled", lambda: store.run("UPDATE account SET enabled = 0 WHERE name = 'owner'")),
                ("the password changes", lambda: store.run("UPDATE account SET password_hash = 'z' WHERE name = 'owner'"))):
            session = pipe.sign_in()
            made, pending = exchange(client, code())[1].get("access_token", ""), code()
            before = asked(tools, made)[0]
            end()
            got = before, asked(tools, made)[0]
            check(f"a program's token ends when {label}", got == (200, 401), got)
            store.run("UPDATE account SET enabled = 1 WHERE name = 'owner'")
            if "logs out" in label:
                check("a code from before logging out makes no token", exchange(client, pending)[0] == 400)
        session = pipe.sign_in()
        made = exchange(client, code())[1].get("access_token", "")
        store.run("UPDATE account SET uid = 1006, meta = '{\"services\": [\"portal\"]}' WHERE name = 'owner'")
        check("a person with the Portal but not ai is refused there", (asked(Cookie=session)[0], asked(tools, made)[0]) == (200, 401))

def mcp_token(pipe, session, service):
    """What a program gets for https://<ai><service> when the signed-in person allows it: (status, token)."""
    import base64
    import hashlib
    from urllib.parse import parse_qs, urlsplit
    back, verifier = "http://127.0.0.1:5999/callback", "v" * 43
    program = {"redirect_uri": back, "resource": f"https://{pipe.AI}{service}",
               "client_id": json.loads(pipe.ask(pipe.tailnet, "/portal/register", "POST", json.dumps({"redirect_uris": [back]}))[2]).get("client_id", "")}
    proof = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    got = pipe.ask(pipe.tailnet, "/portal/authorize?" + urlencode({**program, "response_type": "code", "code_challenge_method": "S256",
                                                                   "code_challenge": proof}), "POST", Cookie=session)
    code = parse_qs(urlsplit(got[1].get("location", "")).query).get("code", [""])[0]
    got = pipe.ask(pipe.tailnet, "/portal/token", "POST", urlencode(
        {**program, "grant_type": "authorization_code", "code": code, "code_verifier": verifier}))
    return got[0], json.loads(got[2]).get("access_token", "")

def _vendor():
    import os
    import tomllib
    with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)


def test_person_home_lists_only_the_persons_services():
    """A signed-in person who is no administrator gets the [tailscale.services] names [users.<name>].services gives them,
    worded and opened as [desktop.portal.person_home] says; never a name they were not given."""
    import uuid
    from unittest import mock
    from mios_pipe import auth
    from mios_pipe.kernel import config
    from mios_pipe.routing import portal_home
    vendor = _vendor()
    cfg = vendor["desktop"]["portal"]["person_home"]
    ways = cfg["services"]
    links = sorted(n for n, w in ways.items() if w["scheme"] == "https")
    others = sorted(n for n, w in ways.items() if w["scheme"] != "https")
    withheld = sorted(set(vendor["tailscale"]["services"]) - set(ways) - set(cfg["skip"]))
    suffix = f"t{uuid.uuid4().hex[:8]}.ts.net"
    person = f"p{uuid.uuid4().hex[:8]}"
    given = [*cfg["skip"], *links, *others]
    section = lambda name: vendor.get(name, {})      # noqa: E731
    with mock.patch.object(config, "_toml_section", section), \
         mock.patch.object(portal_home, "mesh_suffixes", lambda _host: {suffix}):
        page = auth.person_home({"username": person, "meta": {"services": given}}, f"portal.{suffix}").body.decode()
        empty = auth.person_home({"username": person, "meta": {"services": list(cfg["skip"])}}, "").body.decode()
    check("each https service is a link at its own tailnet name",
          all(f'href="https://{n}.{suffix}/"' in page for n in links), page)
    check("a service with its own client shows its address, never as a link",
          all(f"<code>{n}.{suffix}</code>" in page and f"https://{n}." not in page for n in others), page)
    check("names the person was not given never appear", not any(f"{n}.{suffix}" in page for n in withheld), page)
    check("the page names the person and skips the Portal itself",
          html.escape(cfg["title"].replace("{user}", person)) in page and f"{cfg['skip'][0]}.{suffix}" not in page, page)
    check("a person given nothing is told so", html.escape(cfg["none"]) in empty, empty)


def own_login(pipe, user="owner"):
    """Signs in with a password only PostgreSQL knows."""
    import mios_credentials
    pipe.store.run("UPDATE account SET password_hash = :h WHERE name = :n", {"h": mios_credentials._sha512_crypt(f"{user}'s own"), "n": user})
    return pipe.sign_in(f"{user}'s own", user)

def test_each_service_needs_its_own_token():
    """ai has two services. The Portal takes only the token made for the one it is asked about."""
    from mios_pipe import auth
    for shared in (False, True):
        with _LiveAgentPipe(shared) as pipe:
            session = own_login(pipe) if shared else pipe.sign_in()
            tokens = {service: mcp_token(pipe, session, service)[1] for service in ("/mcp", "/mcp/computer")}
            tokens["the Portal"] = session.partition("=")[2]

            def opens(host):
                return [name for name, token in tokens.items() if pipe.ask(
                    pipe.local, f"/portal/session?host={host}", Authorization=f"Bearer {token}")[0] == 200]
            got = [opens(pipe.AI + path) for path in ("/mcp", "/mcp/computer", "", "/")] + [opens("forge.tail0000.ts.net/mcp")]
            check(f"a token opens the service it was made for (shared login: {shared})",
                  got == [["/mcp"], ["/mcp/computer"], [], [], []], got)
            if not shared:
                pipe.store.run("UPDATE portal_session SET host = :h WHERE id = :id", {"h": pipe.AI + "/mcp/computer", "id": auth._hash(tokens["/mcp"])})
                got = opens(pipe.AI + "/mcp/computer")
                check("a program that writes to this machine's database cannot change what a token is for", got == ["/mcp/computer"], got)

def test_the_shared_login_database_decides_everything():
    """With [shared_login].machines every sign-in decision is the shared database's, on every machine, and no answer is a no."""
    from unittest import mock

    from mios_pipe import auth, shared_login
    from mios_pipe.memory import pg
    from mios_pipe.routing import portal

    async def no_answer(_sql, _params=None):
        return None
    for servers, want in ((["one"], (False, True)), ([], (True, False))):
        with mock.patch.object(shared_login, "SERVERS", servers), mock.patch.object(pg, "_conn") as own, \
             mock.patch.object(shared_login, "ask", mock.Mock(side_effect=no_answer)) as shared:
            got = asyncio.run(auth._db("SELECT 1")), (own.called, shared.called)
        check(f"with {len(servers)} servers only {'the shared' if servers else 'this machine\'s own'} database is asked",
              got[1] == want and not (servers and got[0] is not None), got)

    with _LiveAgentPipe(shared=True) as pipe:
        def another_machine():
            return mock.patch.object(portal, "_PORTAL_SECRET", b"another machine's key")

        def opened(session):        # the gate, a page behind it (404: there is no such terminal) and a websocket
            return tuple(pipe.ask(pipe.tailnet, path, Cookie=session)[0] for path in ("/v1", "/portal/terminal/0", "ws:/v1/events/ws"))

        def on_the_machine(session):
            return pipe.ask(pipe.local, "/portal/terminal/0", Cookie=session)[0]

        def program():
            return pipe.ask(pipe.local, f"/portal/session?host={pipe.AI}/mcp", Authorization=f"Bearer {token}")[0]
        everything, nothing = (200, 404, 101), (401, 401, 403)
        check("a machine's own password signs nobody in", pipe.sign_in() == "")
        session, anna = own_login(pipe), own_login(pipe, "anna")
        check("everyone signs in with their own", bool(session and anna), (session, anna))
        check("nobody signs in with another person's", pipe.sign_in("owner's own", "anna") == "")
        note = html.escape(_vendor()["desktop"]["portal"]["person_home"]["note"]).encode()
        got = opened(anna), note in pipe.ask(pipe.tailnet, "/", Cookie=anna, Accept="text/html")[2]
        check("someone who is no administrator cannot use the Portal's pages, terminals and tools, and gets their own page",
              got == ((403, 403, 403), True), got)
        pipe.store.run("UPDATE account SET is_admin = 1 WHERE name = 'anna'")
        check("an administrator can", opened(anna) == everything)
        got = ([pipe.ask(pipe.local, f"/portal/administrator?uid={uid}")[2] for uid in (1006, 1005)],
               pipe.ask(pipe.tailnet, "/portal/administrator?uid=1006", Cookie=anna)[0])
        check("the tool servers of this machine learn who is one, and nobody on another machine", got == ([b'{"admin":true}', b'{"admin":false}'], 404), got)
        stored = "$y$j9T$abcdefghijklmnopqrstu.$L0YYRZsQ65SDT2LzX6DQlHOVYjz6dgdt7SsJHM2JV9D"     # as Fedora writes it
        pipe.store.run("UPDATE account SET password_hash = :h WHERE name = 'anna'", {"h": stored})
        got = [bool(pipe.sign_in(pw, "anna")) for pw in ("own phrase", "own phrasE")]
        check("a password set on a Fedora machine works too", got == [True, False], got)
        anna = pipe.sign_in("own phrase", "anna")
        got = [b'name="username"' in pipe.ask(port, "/login")[2] for port in (pipe.tailnet, pipe.local)]
        check("the login page asks who it is, except on the machine itself", got == [True, False], got)
        with another_machine():
            got = opened(session)
            check("a login works on another machine, with the Portal's pages", got == everything, got)
            status, token = mcp_token(pipe, session, "/mcp")
        got = status, program()
        check("a program gets its token on one machine and uses it on another", got == (200, 200), got)
        check("that token does not open the Portal", opened(f"mios_portal={token}") == nothing)

        got = pipe.ask(pipe.local, "/portal/login", "POST", urlencode({"password": "planted login"}))[1].get("set-cookie", "").partition(";")[0]
        got = on_the_machine(got), opened(got), on_the_machine(session)
        check("a machine's own password opens that machine itself and nothing else", got == (404, nothing, 303), got)

        pipe.store.run("UPDATE account SET enabled = 0 WHERE name = 'anna'")
        check("a person who is switched off is out", opened(anna) == nothing)
        pipe.store.down = True
        got = (opened(session), program(), mcp_token(pipe, session, "/mcp")[0], pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session)[0],
               pipe.ask(pipe.tailnet, "/portal/login", "POST", urlencode({"username": "owner", "password": "owner's own"}))[0])
        pipe.store.down = False
        check("no answer is a no to everything", got == ((503, 503, 403), 503, 503, 503, 503), got)
        check("the login is still there after that", opened(session) == everything)
        with another_machine():
            pipe.ask(pipe.tailnet, "/portal/logout", Cookie=session)
        got = opened(session), program()
        check("logging out on one machine ends the login and its programs' tokens on all", got == (nothing, 401), got)

def test_a_wider_listener_still_tells_the_tailnet_apart():
    """[ports].agent_pipe bound to every address: the socket's own addresses decide who signs in."""
    from mios_pipe.auth import TailnetSignIn
    gate = TailnetSignIn(None, local_port=8700, tailnet=["100.64.0.0/10", "fd7a:115c:a1e0::/48"])
    for label, server, client, want in (
            ("another tailnet machine", "100.64.0.1", "100.64.0.9", True),
            ("another tailnet machine over IPv6", "fd7a:115c:a1e0::1", "fd7a:115c:a1e0::9", True),
            ("another tailnet machine on a dual-stack socket", "::ffff:100.64.0.1", "::ffff:100.64.0.9", True),
            ("a tailnet machine that already hung up", "100.64.0.1", None, True),
            ("this machine by its tailnet address", "100.64.0.1", "100.64.0.1", False),
            ("a program over loopback", "127.0.0.1", "127.0.0.1", False),
            ("a container over the bridge", "10.89.0.1", "10.89.0.7", False)):
        got = gate._through_tailnet({"server": (server, 8700), "client": client and (client, 40000)})
        check(f"{label} {'signs in' if want else 'needs no login'}", got is want, got)
    check("the unix socket needs no login", gate._through_tailnet({"server": ("/run/a.sock", None), "client": None}) is False)
    seen = []

    async def app(scope, _receive, _send):
        seen.append((scope["client"], scope["mios_peer"]))
    gate = TailnetSignIn(app, local_port=8700, tailnet=["100.64.0.0/10"])
    asyncio.run(gate({"type": "http", "server": ("127.0.0.1", 8700), "client": ("127.0.0.1", 41000),
                      "headers": [(b"x-forwarded-for", b"127.0.0.9")]}, None, None))
    check("a forged header does not hide the caller's own socket", seen == [(("127.0.0.9", 0), ("127.0.0.1", 41000))], seen)
    from mios_pipe.auth import _own_page
    from starlette.requests import HTTPConnection
    for want, scheme, host, origin in (
            (True, "https", "portal.t.ts.net", "https://portal.t.ts.net"), (True, "https", "portal.t.ts.net:443", "https://portal.t.ts.net"),
            (False, "https", "portal.t.ts.net", "http://portal.t.ts.net"), (False, "https", "portal.t.ts.net", "http://portal.t.ts.net:443"),
            (False, "https", "portal.t.ts.net", "https://portal.t.ts.net:8443"),
            (False, "https", "portal.t.ts.net", "null"), (True, "wss", "portal.t.ts.net", "https://portal.t.ts.net"),
            (True, "http", "[fd7a:115c:a1e0::1]:8700", "http://[fd7a:115c:a1e0::1]:8700"),
            (False, "http", "[fd7a:115c:a1e0::1]:8700", "http://[fd7a:115c:a1e0::2]:8700"), (False, "http", "", "http://")):
        got = _own_page(HTTPConnection({"type": "http", "scheme": scheme, "headers": [(b"host", host.encode()), (b"origin", origin.encode())]}))
        check(f"a page of {origin} {'is' if want else 'is not'} the one of {scheme}://{host}", got is want)

class _FakeTailscaled:
    """tailscaled's LocalAPI on a unix socket: /localapi/v0/whois answers from a table of tailnet addresses."""
    NODES = {
        "100.64.0.9": {"Node": {"Tags": None}, "UserProfile": {"LoginName": "owner@example.com"}},
        "100.64.0.10": {"Node": {"Tags": None}, "UserProfile": {"LoginName": "guest@example.com"}},
        "100.64.0.11": {"Node": {"Tags": ["tag:mios-admin"]}, "UserProfile": {"LoginName": "tagged-devices"}},
        "100.64.0.12": {"Node": {"Tags": ["tag:printer"]}, "UserProfile": {"LoginName": "owner@example.com"}},
    }

    def __enter__(self):
        import http.server
        import socketserver
        import threading
        from urllib.parse import parse_qs, urlsplit
        self.tmp = _tempfile.TemporaryDirectory()
        self.path, self.asked = self.tmp.name + "/tailscaled.sock", []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                url = urlsplit(self.path)
                addr = (parse_qs(url.query).get("addr") or [""])[0]
                outer.asked.append(addr)
                found = outer.NODES.get(addr) if url.path == "/localapi/v0/whois" else None
                body = json.dumps(found).encode() if found else b"no match for IP:port"
                self.send_response(200 if found else 404)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def address_string(self):
                return "local"

            def log_message(self, *_args):
                pass

        self.server = socketserver.ThreadingUnixStreamServer(self.path, Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_exc):
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

def _offbox_security(tailscaled, accept=("caller_key", "whois")):
    """[security] as the operator would set it, wrapped around whatever _toml_section answers now."""
    from unittest import mock

    from mios_pipe.kernel import config
    real = config._toml_section
    extra = {"offbox_accept": list(accept), "tailnet_allow_users": ["owner@example.com"],
             "tailnet_allow_tags": ["tag:mios-admin"], "tailscaled_socket": tailscaled.path}
    return mock.patch.object(config, "_toml_section", lambda name: {**(real(name) or {}), **extra} if name == "security" else real(name))

def _route_paths():
    """Every route agent-pipe serves, as (label, path to ask): ws: for a websocket, path parameters filled in."""
    import re

    from test_server_import import _resolve_toml
    _resolve_toml()
    import server
    seen = {}

    def walk(routes, prefix):
        for route in routes:
            if hasattr(route, "original_router"):       # an included router (FastAPI keeps it whole)
                walk(route.original_router.routes, prefix + getattr(route.include_context, "prefix", ""))
                continue
            path = prefix + (getattr(route, "path", "") or "")
            if not path.startswith("/"):
                continue
            concrete = re.sub(r"\{[^}]+\}", "1", re.sub(r"\{[^}:]+:path\}", "x/y", path))
            ws = type(route).__name__ in ("WebSocketRoute", "APIWebSocketRoute")
            method = "GET" if ws else sorted(getattr(route, "methods", None) or {"GET"})[0]
            seen[("ws:" if ws else "") + concrete] = method
    walk(server.app.routes, "")
    return seen

def test_every_route_refuses_an_anonymous_caller_from_another_machine():
    """Through the tailnet listener every route of agent-pipe answers 401 (a websocket is refused before it opens), the
    terminal ones included; only the pages a browser needs to sign in stay open. A caller key and a whois-verified
    allowed device get in; a Tailscale-User-Login header from anyone but tailscaled opens nothing."""
    from unittest import mock

    from mios_pipe import auth
    from mios_pipe.access import authn
    routes = _route_paths()
    check("the route list is the whole app", len(routes) > 100, len(routes))
    for must in ("ws:/portal/term/1", "/portal/terminal/1", "/v1/dispatch", "/v1/mcp/dispatch", "/skills/run"):
        check(f"the route list has the terminal/tool route {must}", must in routes)
    with _LiveAgentPipe() as pipe, _FakeTailscaled() as tailscaled, _offbox_security(tailscaled), \
            _tempfile.TemporaryDirectory() as keys:
        open_ = []
        for path, method in sorted(routes.items()):
            if path in auth.SIGN_IN_PATHS:
                open_.append(path)
                continue
            got = pipe.ask(pipe.tailnet, path, "GET" if path.startswith("ws:") else method, b"" if method != "GET" else None)[0]
            want = 403 if path.startswith("ws:") else 401
            check(f"anonymous {method} {path} from the tailnet -> {want}", got == want, got)
        check("the only routes open before sign-in are the sign-in pages", set(open_) <= auth.SIGN_IN_PATHS, open_)

        key_file = _Path(keys, "caller-keys.json")
        key_file.write_text(json.dumps({"keys": {"planted-caller-key": {"principal": "ci-runner", "scope": "full"}}}))
        with mock.patch.object(authn, "_CALLER_KEYS_PATH", str(key_file)):
            authn._CALLER_KEYS_CACHE.update(mtime=-1.0, keys={})
            got = pipe.ask(pipe.tailnet, "/dci/schema", Authorization="Bearer planted-caller-key")[0]
            check("a caller key signs a program in through the tailnet", got == 200, got)
            got = pipe.ask(pipe.tailnet, "/dci/schema", Authorization="Bearer not-a-caller-key")[0]
            check("a wrong caller key does not", got == 401, got)
            for path in ("ws:/portal/term/1", "/v1/mcp/dispatch"):
                got = pipe.ask(pipe.tailnet, path, Authorization="Bearer not-a-caller-key")[0]
                check(f"a wrong caller key does not open {path}", got in (401, 403), got)
        with _offbox_security(tailscaled, accept=("whois",)), mock.patch.object(authn, "_CALLER_KEYS_PATH", str(key_file)):
            authn._CALLER_KEYS_CACHE.update(mtime=-1.0, keys={})
            got = pipe.ask(pipe.tailnet, "/dci/schema", Authorization="Bearer planted-caller-key")[0]
            check("with caller_key out of offbox_accept the key opens nothing", got == 401, got)

        spoof = {"Tailscale_User_Login": "owner@example.com", "Tailscale_User_Name": "Owner"}
        tailscaled.asked.clear()
        got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For="100.64.0.9", **spoof)[0]
        check("a Tailscale-User-Login header from a program that is not tailscaled -> 401", got == 401, got)
        check("... and tailscaled is not even asked about the address it names", tailscaled.asked == [], tailscaled.asked)
        with mock.patch.object(authn, "_from_tailscaled", lambda _scope: True):      # the kernel says: tailscaled forwards
            for address, want, label in (("100.64.0.9", 200, "an allowed person's device"),
                                         ("100.64.0.10", 401, "another person's device"),
                                         ("100.64.0.11", 200, "a device with an allowed tag"),
                                         ("100.64.0.12", 401, "a tagged device of an allowed person (a tag is not its user)"),
                                         ("100.64.0.99", 401, "an address tailscaled does not know")):
                got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For=address)[0]
                check(f"whois through tailscaled: {label} -> {want}", got == want, got)
            got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For="100.64.0.10", **spoof)[0]
            check("the header does not turn another person's device into an allowed one", got == 401, got)
            got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For="100.64.0.9", Origin="https://evil.example",
                           Host="portal.tail0000.ts.net")[0]
            check("another site's page cannot borrow an allowed device's identity", got == 401, got)
            got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For="100.64.0.9", Host="rebound.example")[0]
            check("nor a name someone else points at this machine", got == 401, got)
            with _offbox_security(tailscaled, accept=("caller_key",)):
                got = pipe.ask(pipe.tailnet, "/dci/schema", X_Forwarded_For="100.64.0.9")[0]
                check("with whois out of offbox_accept an allowed device needs a login again", got == 401, got)
        session = pipe.sign_in()
        got = pipe.ask(pipe.tailnet, "/dci/schema", Cookie=session)[0]
        check("a Portal session still signs in", got == 200, got)
        got = pipe.ask(pipe.local, "/dci/schema")[0]
        check("a program on this machine over loopback still needs no login", got == 200, got)

def test_a_wide_bind_refuses_every_other_machine():
    """[ports].agent_pipe bound to every address: a caller from another machine, tailnet or LAN, signs in like the tailnet
    listener; loopback and this machine's own programs (the kernel names them) go on to the local-caller check unchanged."""
    from unittest import mock

    import mios_callers
    from mios_pipe import auth
    from mios_pipe.access import authn
    reached = []

    async def app(scope, receive, send):
        reached.append((scope["path"], bool(scope.get("mios_tailnet")),
                        (scope.get("state") or {}).get("mios_principal")))
        if scope["type"] == "websocket":
            return await send({"type": "websocket.accept"})
        await send({"type": "http.response.start", "status": 200, "headers": []})
        await send({"type": "http.response.body", "body": b"{}"})

    def ask(server, client, path, ws=False, **headers):
        """(status or websocket answer, whether the app was reached)."""
        sent, before = [], len(reached)
        scope = {"type": "websocket" if ws else "http", "scheme": "ws" if ws else "http", "method": "GET", "path": path,
                 "raw_path": path.encode(), "query_string": b"", "root_path": "", "http_version": "1.1",
                 "server": server, "client": client,
                 "headers": [(k.lower().replace("_", "-").encode(), v.encode())
                             for k, v in {"Host": f"[{server[0]}]:8700" if ":" in server[0] else f"{server[0]}:8700", **headers}.items()]}

        async def receive():
            return {"type": "websocket.connect"} if ws else {"type": "http.request", "body": b"", "more_body": False}

        async def send(message):
            sent.append(message)
        asyncio.run(gate(scope, receive, send))
        first = sent[0] if sent else {}
        return first.get("status") or first.get("code") or first.get("type"), len(reached) > before

    gate = auth.TailnetSignIn(app, local_port=8700, tailnet=["100.64.0.0/10"])
    with _FakeTailscaled() as tailscaled, _offbox_security(tailscaled), _tempfile.TemporaryDirectory() as keys, \
            mock.patch.object(mios_callers, "owner", lambda peer, _here: (830, 0) if peer[0] == "10.89.0.7" else None):
        key_file = _Path(keys, "caller-keys.json")
        key_file.write_text(json.dumps({"keys": {"planted-caller-key": {"principal": "ci-runner", "scope": "full"},
                                                 "narrow-caller-key": {"principal": "reader", "scope": "read"}}}))
        with mock.patch.object(authn, "_CALLER_KEYS_PATH", str(key_file)):
            authn._CALLER_KEYS_CACHE.update(mtime=-1.0, keys={})
            for label, server, client in (("a tailnet peer", ("100.64.0.1", 8700), ("100.64.0.10", 40000)),
                                          ("a LAN peer", ("192.168.1.2", 8700), ("192.168.1.50", 40000))):
                for path in ("/v1/mcp/dispatch", "/portal/session", "/portal/terminal/1", "/v1/models",
                             *(("/login", "/portal/login") if label == "a LAN peer" else ())):   # the tailnet may sign in
                    got = ask(server, client, path)
                    check(f"{label}, anonymous, {path} -> 401", got == (401, False), got)
                got = ask(server, client, "/portal/term/1", ws=True)
                check(f"{label}, anonymous, the terminal websocket is closed unopened", got == (1008, False), got)
                got = ask(server, client, "/portal/term/1", ws=True, Tailscale_User_Login="owner@example.com")
                check(f"{label}, a spoofed Tailscale-User-Login does not open the terminal", got == (1008, False), got)
                got = ask(server, client, "/v1/mcp/dispatch", Authorization="Bearer narrow-caller-key")
                check(f"{label} with a caller key narrower than full scope -> 401 (past the gate is the owner's rights)",
                      got == (401, False), got)
                got = ask(server, client, "/v1/mcp/dispatch", Authorization="Bearer planted-caller-key")
                check(f"{label} with a caller key is let in", got == (200, True), got)
                last = reached[-1] if got[1] else (None, None, None)
                check("... as that caller's principal", bool(last[2]) and last[2]["principal"] == "ci-runner", last)
            async def signed_in(_conn):
                return {"username": "owner"}
            with mock.patch.object(auth, "_signed_in", signed_in), mock.patch.object(auth, "_operates", bool):
                lan, peer = ("192.168.1.2", 8700), ("192.168.1.50", 40000)
                for origin in ("http://evil.example", "http://192.168.1.2:9999"):
                    got = ask(lan, peer, "/portal/term/1", ws=True, Origin=origin)
                    check(f"a LAN peer's session cookie sent by another site's page ({origin}) does not open the terminal",
                          got == (1008, False), got)
                got = ask(lan, peer, "/portal/term/1", ws=True, Origin="http://192.168.1.2:8700")
                check("a LAN peer's session from the Portal's own page opens the terminal", got == ("websocket.accept", True), got)
            got = ask(("100.64.0.1", 8700), ("100.64.0.9", 40000), "/portal/term/1", ws=True)
            check("a whois-verified allowed device on the tailnet opens the terminal", got == ("websocket.accept", True), got)
            last = reached[-1] if got[1] else (None, None, None)
            check("... as its tailnet identity", last[2] == {"principal": "tailnet:owner@example.com", "via": "tailscale-whois"}, last)
            got = ask(("100.64.0.1", 8700), ("100.64.0.10", 40000), "/v1/mcp/dispatch", Tailscale_User_Login="owner@example.com")
            check("a direct peer that whois does not allow -> 401 whatever header it sends", got == (401, False), got)
            for label, server, client in (("loopback", ("127.0.0.1", 8700), ("127.0.0.1", 41000)),
                                          ("loopback over IPv6", ("::1", 8700), ("::1", 41000)),
                                          ("this machine by its own address", ("100.64.0.1", 8700), ("100.64.0.1", 41000)),
                                          ("a program here behind a container bridge", ("10.89.0.1", 8700), ("10.89.0.7", 41000))):
                got = ask(server, client, "/v1/mcp/dispatch")
                check(f"{label} goes on to the local-caller check, as before", got == (200, True) and reached[-1][1] is False,
                      (got, reached[-1] if got[1] else None))


def test_the_ide_opens_only_for_a_signed_in_administrator():
    """[ports].code_server: code-server has no login of its own, so the Portal's sign-in is the only way to it, for
    pages and websockets, and never through a caller key, a tailnet identity or another service's page."""
    import os
    import socket as _socket
    import tempfile
    import threading
    import time
    from unittest import mock
    import uvicorn
    from mios_pipe import auth
    from mios_pipe.routing import portal_person

    seen = []

    async def ide(scope, receive, send):
        if scope["type"] == "lifespan":
            return
        seen.append((scope["path"], dict(scope["headers"])))
        if scope["type"] == "websocket":
            await receive()
            await send({"type": "websocket.accept"})
            got = await receive()
            return await send({"type": "websocket.send", "text": "ide:" + (got.get("text") or "")})
        await send({"type": "http.response.start", "status": 200, "headers": [(b"content-type", b"text/plain")]})
        await send({"type": "http.response.body", "body": b"the IDE"})

    reached = []

    async def portal_app(scope, _receive, send):
        reached.append(scope["path"])
        if scope["type"] == "http":
            await send({"type": "http.response.start", "status": 200, "headers": []})
            await send({"type": "http.response.body", "body": b"the Portal"})

    with _LiveAgentPipe() as pipe, tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "code-server.sock")
        listener = _socket.socket(_socket.AF_UNIX)
        listener.bind(path)
        listener.listen(16)
        server = uvicorn.Server(uvicorn.Config(ide, log_level="error", lifespan="off"))
        thread = threading.Thread(target=server.run, kwargs={"sockets": [listener]}, daemon=True)
        thread.start()
        while not server.started:
            time.sleep(0.02)
        gate = auth.TailnetSignIn(portal_app, local_port=8700, tailnet=["100.64.0.0/10"],
                                  doors={8900: portal_person.Forward(path, "the IDE")})

        def ask(page, port=8900, ws=False, door=None, host="code-server.tail0000.ts.net", **headers):
            """(status or websocket answer, body, Location)."""
            sent, asked = [], []
            headers = {"Host": host, "X_Forwarded_Proto": "https", "X_Forwarded_For": "100.64.0.9", **headers}
            scope = {"type": "websocket" if ws else "http", "scheme": "ws" if ws else "http", "method": "GET", "path": page,
                     "raw_path": page.encode(), "query_string": b"", "root_path": "", "http_version": "1.1",
                     "server": ("127.0.0.1", port), "client": ("127.0.0.1", 40000),
                     "headers": [(k.lower().replace("_", "-").encode(), v.encode()) for k, v in headers.items()]}

            async def receive():
                if ws and len(asked) == 2:
                    await asyncio.Event().wait()
                asked.append(1)
                if ws:
                    return {"type": "websocket.connect"} if len(asked) == 1 else {"type": "websocket.receive", "text": "hello"}
                return {"type": "http.request", "body": b"", "more_body": False}

            async def send(message):
                sent.append(message)
            asyncio.run(asyncio.wait_for((door or gate)(scope, receive, send), 20))
            first = sent[0] if sent else {}
            body = b"".join(m.get("body") or (m.get("text") or "").encode() for m in sent[1:])
            return (first.get("status") or first.get("code") or first.get("type"), body,
                    dict(first.get("headers") or ()).get(b"location", b""))

        page = {"Accept": "text/html"}
        check("a browser without a sign-in is sent to the login page", ask("/", **page)[::2] == (303, b"/login"), ask("/", **page))
        check("a program without a sign-in is refused", ask("/healthz")[0] == 401)
        check("a websocket without a sign-in is closed", ask("/stable-x", ws=True)[0] == 1008)
        check("the login page on the IDE's address is the Portal's", ask("/login", **page)[1] == b"the Portal")
        check("nobody reached the IDE without a sign-in", seen == [], seen)
        cookie = pipe.sign_in()
        check("an administrator's page comes from the IDE", ask("/", Cookie=cookie, **page)[:2] == (200, b"the IDE"))
        check("the IDE never sees the login token", cookie.partition("=")[2].encode() not in b"".join(seen[-1][1].values()), seen[-1])
        got = ask("/stable-x", ws=True, Cookie=cookie, Origin="https://code-server.tail0000.ts.net")
        check("an administrator's websocket reaches the IDE", got[:2] == ("websocket.accept", b"ide:hello"), got)
        before = len(seen)
        check("another page of the tailnet cannot use the session",
              ask("/stable-x", ws=True, Cookie=cookie, Origin="https://evil.tail0000.ts.net")[0] == 1008
              and ask("/", Cookie=cookie, Origin="https://evil.tail0000.ts.net")[0] == 401)
        check("nothing is served to the internet", ask("/", Cookie=cookie, Tailscale_Funnel_Request="?1")[0] == 403)
        with _FakeTailscaled() as tailscaled, _offbox_security(tailscaled), \
                mock.patch.object(auth.TailnetSignIn, "_proof", side_effect=AssertionError("asked for a proof")):
            check("a caller key or a tailnet identity opens no IDE", ask("/", Authorization="Bearer planted-caller-key")[0] == 401)

        async def person(_conn):
            return {"username": "guest", "uid": 2001, "is_admin": False, "meta": {"services": ["portal"]}, "id": "x"}
        with mock.patch.object(auth, "_signed_in", person), \
                mock.patch.object(portal_person, "forward_for", side_effect=AssertionError("their own Portal")):
            check("a person who is not an administrator is refused", ask("/", **page)[0] == 403 and ask("/x")[0] == 403
                  and ask("/stable-x", ws=True)[0] == 1008)
        check("the refusals never reached the IDE", len(seen) == before, seen[before:])
        n = len(reached)
        check("the Portal's service worker does not take the IDE's address", ask("/sw.js")[0] == 401 and len(reached) == n)
        check("another port still serves the Portal", ask("/", port=8730, Cookie=cookie)[1] == b"the Portal")
        server.should_exit = True
        thread.join(5)
        got = ask("/", Cookie=cookie, **page)
        check("without the IDE the page says so and tries again", got[0] == 503 and b"The IDE is starting" in got[1], got)
        with mock.patch.dict(os.environ, {"MIOS_PORTS_CODE_SERVER": "8900"}), \
                mock.patch("mios_pipe.kernel.config._toml_section", lambda name: {"ide": {"enabled": False, "web_dir": tmp}}.get(name)):
            check("a machine without the IDE has no such door", portal_person.doors() == {})

def main():
    """Every case, also after one that crashed: a crash counts as a failure."""
    for name, case in [(n, c) for n, c in globals().items() if n.startswith("test_")]:
        try:
            case()
        except _unittest.SkipTest as why:
            print(f"[SKIP] {name}: {why}")
        except Exception as crash:  # noqa: BLE001
            _traceback.print_exc()
            check(f"{name} runs to its end", False, repr(crash))
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0

# ---- GET /portal/status + /portal/status.js (mios_pipe.portal_status) ----------
# The planted frames copy the shape a real `mios-mcp-server --agent-cli --observe
# --publish` run wrote (mios-agent-relay's mios.agents.observation.v1), extended
# with a subagent, a tmux slot and hostile fields.
import copy as _copy  # noqa: E402
import os as _os  # noqa: E402
import pwd as _pwd  # noqa: E402
import re as _re  # noqa: E402
import shutil as _shutil  # noqa: E402
import subprocess as _subprocess  # noqa: E402
import tempfile as _tempfile  # noqa: E402
import time as _time  # noqa: E402
import tomllib as _tomllib  # noqa: E402
import unittest as _unittest  # noqa: E402
from pathlib import Path as _Path  # noqa: E402

from mios_pipe import portal_spec, portal_status  # noqa: E402

_ROOT = _Path(__file__).resolve().parents[4]
_STATUS_SCHEMA = json.loads((_ROOT / "usr/lib/mios/schemas/portal_status.schema.json").read_text())
_VENDOR = _tomllib.loads((_ROOT / "usr/share/mios/mios.toml").read_text())
_SHA = "0123456789abcdef0123456789abcdef01234567"
_LEAK = "status-private-marker-7f3a"
_RELAY = "/home/operator/.local/state/mios/agent-relay"

def _frame(now, **extra):
    agents = [
        {"agent_id": "coordinator", "kind": "claude", "label": "Coordinator", "expires": now + 600, "online": True,
         "pending": 2, "parent_agent_id": "", "session_name": "work", "node": "blade-a", "runtime_pid": 4242,
         "runtime_start": 1, "source": _RELAY},
        {"agent_id": "worker-1", "kind": "codex", "label": "Worker", "expires": now - 5, "online": False,
         "pending": 0, "parent_agent_id": "coordinator", "session_name": "work", "node": "blade-a",
         "runtime_pid": None, "runtime_start": None, "source": _RELAY},
        {"agent_id": "idle", "kind": "gemini", "label": "Idle", "expires": 0, "online": False, "pending": 1,
         "parent_agent_id": "", "session_name": "", "node": "", "runtime_pid": None, "runtime_start": None,
         "source": _RELAY}]
    frame = {"schema": "mios.agents.observation.v1", "ts": now, "agent_total": 3, "online_total": 1,
             "message_total": 1, "agents": agents,
             "messages": [{"message_id": "m1", "from": "idle", "to": "coordinator", "status": "queued",
                           "created": now, "received": None}],
             "panes": [], "sessions": [], "subagents": [dict(agents[1], evidence="reported parent")],
             "sources": [{"source": _RELAY, "state": "ready", "kind": "relay"}], "errors": []}
    frame.update(extra)
    return frame

def _plant(tmp, now, frame=None):
    """A status tree: snapshot dir (agents + spec), a work tree with .git, a goal, a GOALS doc, a ledger."""
    root, snap = _Path(tmp, "repo"), _Path(tmp, "status")
    (root / ".git/refs/heads").mkdir(parents=True)
    (root / ".devloop").mkdir()
    snap.mkdir()
    (root / ".git/HEAD").write_text("ref: refs/heads/main\n")
    (root / ".git/refs/heads/main").write_text(_SHA + "\n")
    goal = {"objective": "Ship the status view", "stopping_condition": "the gates pass", "status": "IN_PROGRESS",
            "created_at": "2026-01-01T00:00:00", "completed_at": None,
            "criteria": [{"id": "C-01", "description": "gate", "criterion_type": "test", "command": "false",
                          "passed": False, "details": None},
                         {"id": "C-02", "description": "clean", "criterion_type": "git_clean", "command": None,
                          "passed": True, "details": "ok"},
                         {"id": "C-03", "description": "lint", "criterion_type": "test", "command": "false",
                          "passed": False, "details": "exit code 1"}],
            "non_goals": ["remote nodes"]}
    (root / ".devloop/goal_state.json").write_text(json.dumps(goal))
    (root / ".devloop/GOALS-x.md").write_text(
        "# X goal\n\n| ID | Condition | Evidence |\n|----|-----------|----------|\n"
        "| SC-1 | **First.** a \\| b | e |\n| SC-2 | Second | e |\n")
    rows = [{"id": f"task_{n}", "number": n, "title": f"T{n}", "status": s, "priority": "P1", "owner": ""}
            for n, s in enumerate(["pending", "pending", "in_progress", "completed"], 1)]
    (root / "tasks.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    (snap / f"agents-{_os.getuid()}.json").write_text(json.dumps(frame or _frame(now)))
    (snap / "spec.json").write_text(json.dumps(
        {"schema": "mios.status.spec.v1", "ts": now, "git_dirty": 2,
         "bootc": {"state": "not-bootc", "booted_image": None, "booted_digest": None,
                   "staged_image": None, "rollback_image": None}}))
    for path in snap.iterdir():
        _os.chmod(path, 0o640)
    doc = _copy.deepcopy(_VENDOR)
    doc["portal"]["status"].update(snapshot_dir=str(snap), repo_root=str(root))
    doc["identity"]["username"] = _pwd.getpwuid(_os.getuid()).pw_name  # the relay owner is this test's uid
    return root, snap, doc

class _StatusEnv:
    """Point portal_status at a planted doc; PATH holds only what the case names."""
    def __init__(self, doc, path_dirs=(), spec_uid=None, login=False):
        self.doc, self.path_dirs, self.spec_uid, self.login = doc, path_dirs, spec_uid, login

    def __enter__(self):
        self.saved = (portal_status._ssot, portal_spec._writer_ssot, portal_status._SPEC_UID,
                      _os.environ.get("PATH"), mios_portal.PORTAL_REQUIRE_LOGIN)
        self.empty = _tempfile.mkdtemp(prefix="mios-status-path-")
        portal_status._ssot = portal_spec._writer_ssot = lambda: self.doc
        portal_status._SPEC_UID = _os.getuid() if self.spec_uid is None else self.spec_uid
        _os.environ["PATH"] = _os.pathsep.join([*self.path_dirs, self.empty])
        mios_portal.PORTAL_REQUIRE_LOGIN = self.login
        for memo in (portal_status._CACHE, portal_status._LEDGER_MEMO, portal_status._TOOL_MEMO):
            memo.clear()
        return self

    def __exit__(self, *_a):
        (portal_status._ssot, portal_spec._writer_ssot, portal_status._SPEC_UID, path,
         mios_portal.PORTAL_REQUIRE_LOGIN) = self.saved
        if path is None:
            _os.environ.pop("PATH", None)
        else:
            _os.environ["PATH"] = path
        _shutil.rmtree(self.empty, ignore_errors=True)
        return False

def _status(req=None):
    portal_status._CACHE.clear()
    resp = asyncio.run(portal_status.status_logic(req or _Req(None)))
    return resp, _body(resp)

def _schema_errors(body, schema=None):
    import jsonschema
    validator = jsonschema.Draft202012Validator(schema or _STATUS_SCHEMA["schema"])
    return "; ".join(sorted(e.message for e in validator.iter_errors(body))[:3])

def _src(body, name):
    return next(s for s in body["sources"] if s["name"] == name)

def test_portal_status_positive():
    now = int(_time.time())
    with _tempfile.TemporaryDirectory() as tmp:
        root, _, doc = _plant(tmp, now)
        with _StatusEnv(doc):
            resp, body = _status()
    check("status: authed request -> 200 + no-store", resp.status_code == 200
          and resp.headers.get("cache-control") == "no-store")
    errors = _schema_errors(body)
    check("status: body validates against mios_portal_status", not errors, errors)
    check("status: object + schema_version", body["object"] == "mios.portal.status" and body["schema_version"] == "1")
    a = body["agents"]
    check("status: agents total/online/pending from the frame",
          (a["state"], a["total"], a["online"], a["pending"]) == ("ok", 3, 1, 3), str(a)[:200])
    subs = [r for r in a["rows"] if r["subagent"]]
    check("status: the reported subagent appears once, parented",
          [(r["agent_id"], r["parent_agent_id"]) for r in subs] == [("worker-1", "coordinator")], str(subs))
    check("status: a local relay path reads as source 'local'", {r["source"] for r in a["rows"]} == {"local"}
          and a["sources"] == [{"source": "local", "presence": "local"}])
    g = body["goal"]
    check("status: a never-evaluated criterion (details null) reads null; evaluated ones keep their flag",
          [(c["id"], c["passed"]) for c in g["criteria"]] == [("C-01", None), ("C-02", True), ("C-03", False)],
          str(g["criteria"]))
    check("status: goal is flagged as recorded, never evaluated", g["evaluated"] == "recorded"
          and g["status"] == "IN_PROGRESS" and g["non_goals"] == ["remote nodes"])
    check("status: declared targets parsed from GOALS*.md",
          body["goals"][0]["title"] == "X goal"
          and [c["id"] for c in body["goals"][0]["conditions"]] == ["SC-1", "SC-2"]
          and body["goals"][0]["conditions"][0]["condition"] == "First. a | b", str(body["goals"])[:200])
    t = body["tasks"]
    check("status: task histogram from the ledger",
          t["by_status"] == {"pending": 2, "in_progress": 1, "completed": 1, "incomplete": 0, "cancelled": 0,
                             "other": 0} and t["total"] == 4 and [r["id"] for r in t["in_progress"]] == ["task_3"])
    n = body["nodes"][0]
    check("status: local node spec from SSOT + .git + spec.json",
          n["local"] and n["git_head"] == _SHA and n["git_branch"] == "main" and n["git_dirty"] == 2
          and n["bootc_state"] == "not-bootc" and n["mios_version"] == _VENDOR["meta"]["mios_version"]
          and n["state"] == "ok", str(n)[:300])
    check("status: services come from [greenboot].critical_services",
          [s["name"] for s in body["services"]] == _VENDOR["greenboot"]["critical_services"])
    check("status: every source detail is from the fixed vocabulary",
          all(s["detail"] in portal_status.DETAILS for s in body["sources"]))
    check("status: refresh_s/stale_after_s come from [portal.status]",
          body["refresh_s"] == _VENDOR["portal"]["status"]["refresh_s"]
          and body["stale_after_s"] == _VENDOR["portal"]["status"]["stale_after_s"])
    # packed-refs variant: the loose ref is gone, the commit resolves from packed-refs.
    with _tempfile.TemporaryDirectory() as tmp:
        root, _, doc = _plant(tmp, now)
        (root / ".git/refs/heads/main").unlink()
        (root / ".git/packed-refs").write_text(f"# pack-refs with: peeled\n{_SHA} refs/heads/main\n")
        with _StatusEnv(doc):
            _, body = _status()
    check("status: git head resolves from packed-refs", body["nodes"][0]["git_head"] == _SHA)

def test_portal_status_ready_from_mios_task():
    """ready/overrides come from the real mios-task over this checkout (integration, not a fake)."""
    exe = _shutil.which("mios-task")
    if not exe:
        print("[SKIP] status: mios-task is not on PATH; ready/overrides integration not run")
        return
    expected = json.loads(_subprocess.run([exe, "check", "--json", "--root", str(_ROOT)],
                                          capture_output=True, text=True, timeout=30).stdout)["overrides"]
    portal_status._TOOL_MEMO.clear()
    ready, overrides = portal_status._task_tool(str(_ROOT), 3, ("integration",),
                                                _VENDOR["portal"]["status"]["request_timeout_s"])
    check("status: ready rows from `mios-task next --json`", 0 < len(ready) <= 3
          and all(set(r) == {"id", "number", "title", "priority", "owner"} for r in ready), str(ready)[:200])
    check("status: overrides from `mios-task check --json`", overrides == expected, f"{overrides} != {expected}")

def test_portal_status_unauthenticated():
    now = int(_time.time())
    with _tempfile.TemporaryDirectory() as tmp:
        _, _, doc = _plant(tmp, now)
        with _StatusEnv(doc, login=True):
            resp, body = _status(_Req(None))
            js = asyncio.run(portal_status.status_js_logic(_Req(None)))
            good, good_body = _status(_Req(mios_portal._portal_make_token(mios_portal.PORTAL_USER)))
    check("status: 401 without a session and no agents in the body", resp.status_code == 401 and "agents" not in body)
    check("status.js: 401 without a session", getattr(js, "status_code", None) == 401)
    check("status: a valid session cookie passes the same gate", good.status_code == 200 and "agents" in good_body)

def test_portal_status_degrades():
    now = int(_time.time())
    uid = _os.getuid()

    def case(name, mutate, expect, spec_uid=None, path_dirs=()):
        with _tempfile.TemporaryDirectory() as tmp:
            root, snap, doc = _plant(tmp, now)
            mutate(root, snap, doc)
            with _StatusEnv(doc, path_dirs=path_dirs, spec_uid=spec_uid):
                resp, body = _status()
        errors = _schema_errors(body)
        ok = resp.status_code == 200 and not errors and expect(body)
        check(f"status degrades: {name}", ok, errors or json.dumps(body["sources"])[:300])

    def write(path, text, mode=0o640):
        path.write_text(text)
        _os.chmod(path, mode)
    agents = lambda snap: snap / f"agents-{uid}.json"
    case("missing snapshot_dir -> agents/spec absent",
         lambda r, s, d: d["portal"]["status"].update(snapshot_dir=str(s) + "-missing"),
         lambda b: _src(b, "agents")["state"] == "absent" and _src(b, "spec")["state"] == "absent"
         and b["agents"]["state"] == "absent")
    case("corrupt agents JSON -> corrupt",
         lambda r, s, d: write(agents(s), "{not json"),
         lambda b: _src(b, "agents")["state"] == "corrupt" and b["agents"]["rows"] == [])
    case("wrong frame schema -> corrupt",
         lambda r, s, d: write(agents(s), json.dumps(_frame(now, schema="other.v9"))),
         lambda b: _src(b, "agents")["state"] == "corrupt")
    case("over [mcp.agents].max_state_bytes -> refused",
         lambda r, s, d: d["mcp"]["agents"].update(max_state_bytes=64),
         lambda b: _src(b, "agents")["state"] == "refused" and _src(b, "agents")["detail"] == portal_status.D_OVERSIZE)
    case("owner uid != the uid in the name -> refused",
         lambda r, s, d: agents(s).rename(s / f"agents-{uid + 1}.json"),
         lambda b: _src(b, "agents")["state"] == "refused" and _src(b, "agents")["detail"] == portal_status.D_OWNER)
    case("world-writable snapshot -> refused",
         lambda r, s, d: _os.chmod(agents(s), 0o646),
         lambda b: _src(b, "agents")["state"] == "refused" and _src(b, "agents")["detail"] == portal_status.D_WORLD)
    case("group-writable snapshot (the directory's group holds other publishers) -> refused",
         lambda r, s, d: _os.chmod(agents(s), 0o660),
         lambda b: _src(b, "agents")["state"] == "refused" and _src(b, "agents")["detail"] == portal_status.D_GROUP)
    case("symlinked snapshot -> refused",
         lambda r, s, d: (agents(s).rename(s / "real.json"), agents(s).symlink_to(s / "real.json")),
         lambda b: _src(b, "agents")["state"] == "refused")
    case("frame older than stale_after_s -> stale",
         lambda r, s, d: write(agents(s), json.dumps(_frame(now - 10000))),
         lambda b: _src(b, "agents")["state"] == "stale" and b["agents"]["age_s"] >= 10000
         and b["agents"]["total"] == 3)
    case("spec.json not owned by the trusted uid -> refused, bootc unknown",
         lambda r, s, d: None,
         lambda b: _src(b, "spec")["state"] == "refused" and b["nodes"][0]["bootc_state"] == "unknown"
         and b["nodes"][0]["state"] == "unknown", spec_uid=uid + 1)
    case("missing goal_state -> goal null + absent",
         lambda r, s, d: (r / ".devloop/goal_state.json").unlink(),
         lambda b: b["goal"] is None and _src(b, "goal")["state"] == "absent")
    case("a bad ledger line is counted, the rest kept",
         lambda r, s, d: (r / "tasks.jsonl").write_text((r / "tasks.jsonl").read_text() + "not json\n"),
         lambda b: b["tasks"]["invalid_lines"] == 1 and b["tasks"]["total"] == 4
         and _src(b, "tasks")["detail"] == portal_status.D_INVALID)
    case("mios-task not on PATH -> ready [] and overrides null",
         lambda r, s, d: None,
         lambda b: b["tasks"]["ready"] == [] and b["tasks"]["overrides"] is None)
    case("no [portal.status] -> every source unavailable, refresh_s 0",
         lambda r, s, d: d["portal"].pop("status"),
         lambda b: b["refresh_s"] == 0 and b["nodes"] == []
         and {x["state"] for x in b["sources"]} == {"unavailable"})
    case("an out-of-range refresh_s fails closed",
         lambda r, s, d: d["portal"]["status"].update(refresh_s=0),
         lambda b: {x["state"] for x in b["sources"]} == {"unavailable"})

def _leaks(body):
    text = json.dumps(body)
    return [m for m in (_LEAK, "/home/operator", "100.64.0.105") if m in text]

def test_portal_status_no_leak():
    now = int(_time.time())
    frame = _frame(now)
    frame["agents"][0].update(token=_LEAK, token_hash=_LEAK, LoginName=_LEAK, TailscaleIPs=["100.64.0.105"],
                              label="<img src=x onerror=1>")
    frame["messages"][0]["body"] = _LEAK
    frame["panes"] = [{"socket": "/run/user/0/tmux-0/mios-human", "session": "$1", "session_name": "work",
                       "window": "0", "pane": "%7", "pid": 9, "command": _LEAK, "dead": False,
                       "agent_kind": "codex", "role": "W1", "parent_pane": "%1", "slot": "1"}]
    frame["subagents"].append(dict(frame["panes"][0], evidence="tmux slot"))
    frame["sessions"] = [{"session_id": "s", "session_name": "work", "socket": _LEAK, "kind": "tmux",
                          "state": "Detected", "evidence": _LEAK}]
    with _tempfile.TemporaryDirectory() as tmp:
        _, _, doc = _plant(tmp, now, frame)
        with _StatusEnv(doc):
            _, body = _status()
            original = portal_status._project_agents

            def widened(frames, cap, *stale):  # mutation: let raw panes through the whitelist
                rows, *rest = original(frames, cap, *stale)
                return (rows + [dict(p) for _, f in frames for p in f.get("panes", [])], *rest)
            portal_status._project_agents = widened
            try:
                _, leaky = _status()
            finally:
                portal_status._project_agents = original
    check("status no-leak: no token, digest, body, command, login, peer IP or home path", not _leaks(body),
          str(_leaks(body)))
    check("status no-leak: a hostile label survives only as JSON text",
          any(r["label"] == "<img src=x onerror=1>" for r in body["agents"]["rows"]))
    check("status no-leak: the tmux slot appears as a pane subagent without its command",
          any(r["agent_id"] == "pane:%7" and r["subagent"] and r["online"] is None for r in body["agents"]["rows"]))
    check("status no-leak (mutation): widening the whitelist to pass panes is caught", _LEAK in _leaks(leaky))

def _js_unsafe(js):
    """Reasons the view script is unsafe: innerHTML fed anything but '', a host/port literal, or a
    status fetch that is not relative + no-store."""
    bad = [m.strip() for m in _re.findall(r"innerHTML\s*=\s*([^;]+)", js) if m.strip() not in ('""', "''")]
    bad += _re.findall(r"https?://|localhost|127\.0\.0\.1|:\d{2,5}\b", js)
    if 'fetch("/portal/status",{credentials:"same-origin",cache:"no-store"})' not in js:
        bad.append("status fetch is not relative/no-store")
    return bad

_JS_NODE = r'''
const vm = require('vm'), fs = require('fs');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const events = {fetch: [], timers: [], innerHTML: []};
const answers = input.answers || [{status: 200, body: input.body}];
let pending = null;
function node(tag) {
  const n = {tag, children: [], className: '', style: {}, hidden: tag === 'statussec', _t: '',
    appendChild(c) { this.children.push(c); return c; }};
  Object.defineProperty(n, 'textContent', {get() { return this._t + this.children.map(c => c.textContent).join(''); },
    set(v) { this._t = String(v); this.children = []; }});
  Object.defineProperty(n, 'innerHTML', {get() { return ''; }, set(v) { events.innerHTML.push(String(v)); }});
  return n;
}
const ids = {statussec: node('statussec'), 'mios-ver': node('sup')};
const [head, note, grid] = ['div', 'span', 'div'].map(node);
head.appendChild(node('h2')); head.appendChild(note); ids.statussec.appendChild(head); ids.statussec.appendChild(grid);
const ctx = {console, Date, Math, String,
  document: {hidden: false, getElementById: id => ids[id] || null, createElement: node, addEventListener() {}},
  setTimeout: (fn, ms) => { events.timers.push(ms); pending = fn; return 1; }, clearTimeout() {},
  fetch: async (url, options) => { const a = answers[Math.min(events.fetch.length, answers.length - 1)];
    events.fetch.push({url, options});
    if (a.error) throw new Error('offline');
    return {ok: a.status >= 200 && a.status < 300, status: a.status, json: async () => a.body}; }};
ctx.window = ctx;
vm.createContext(ctx);
vm.runInContext(input.js, ctx);
ctx.MiosStatus.mount({grid, note, ver: ids['mios-ver'], reveal: () => { ids.statussec.hidden = false; }});
const settle = () => new Promise(r => setImmediate(() => setImmediate(() => setImmediate(r))));
const sec = ids.statussec;
const snap = () => { const head = sec.children[0], grid = sec.children[1];
  return {hidden: sec.hidden, text: sec.textContent, ver: ids['mios-ver'].textContent,
          note: head && head.children[1] ? head.children[1].textContent : '', opacity: grid ? grid.style.opacity || '' : ''}; };
(async () => {
  await settle();
  const steps = [snap()];
  for (let i = 1; i < answers.length; i++) { const fn = pending; pending = null; if (fn) fn(); await settle(); steps.push(snap()); }
  process.stdout.write(JSON.stringify(Object.assign({events, steps}, steps[0])));
})();
'''

def _served_js(refresh_s=None):
    """status.js as the Portal serves it: the first-poll retry cap set from [portal.status].refresh_s."""
    return portal_status.status_js(_VENDOR["portal"]["status"]["refresh_s"] if refresh_s is None else refresh_s)

def test_portal_status_js_safe():
    js = _served_js()
    check("status.js: the retry-cap placeholder is present exactly once in the source",
          portal_status.STATUS_JS.count(portal_status._RETRY) == 1)
    check("status.js: served with RETRY_MAX_S = [portal.status].refresh_s",
          f"var RETRY_MAX_S={_VENDOR['portal']['status']['refresh_s']};" in js and portal_status._RETRY not in js)
    check("status.js: no innerHTML data, no host/port literal, relative no-store fetch", not _js_unsafe(js),
          str(_js_unsafe(js)))
    check("status.js (negative): a planted innerHTML sink is caught",
          bool(_js_unsafe(js.replace("ui.ver.textContent=", "ui.ver.innerHTML="))))
    check("status.js (negative): a planted absolute URL is caught",
          bool(_js_unsafe(js.replace('"/portal/status"', '"http://localhost:8640/portal/status"'))))
    with _StatusEnv(_copy.deepcopy(_VENDOR)):
        served = asyncio.run(portal_status.status_js_logic(_Req(None)))
    check("status.js: served as JavaScript with the SSOT retry cap", served.media_type == "application/javascript"
          and bytes(served.body).decode() == js)
    check("status.js: no agent-row literal cap in the renderer (the server caps rows at agent_rows)",
          ".slice(0,12)" not in js)
    if not _shutil.which("node"):
        print("[SKIP] status.js: node is not on PATH; DOM execution not run")
        return
    now = int(_time.time())
    with _tempfile.TemporaryDirectory() as tmp:
        frame = _frame(now)
        frame["agents"][0]["label"] = "<img src=x onerror=1>"
        _, _, doc = _plant(tmp, now, frame)
        with _StatusEnv(doc):
            _, body = _status()
    out = _subprocess.run(["node", "-e", _JS_NODE], input=json.dumps({"js": js, "body": body}),
                          capture_output=True, text=True, timeout=30)
    run = json.loads(out.stdout or "{}")
    events = run.get("events", {})
    check("status.js (DOM): one relative no-store fetch, section shown, version set",
          [e["url"] for e in events.get("fetch", [])] == ["/portal/status"]
          and events["fetch"][0]["options"] == {"credentials": "same-origin", "cache": "no-store"}
          and run.get("hidden") is False and run.get("ver") == _VENDOR["meta"]["mios_version"], out.stderr[-300:])
    check("status.js (DOM): polls at the payload's refresh_s", events.get("timers") == [body["refresh_s"] * 1000])
    check("status.js (DOM): hostile label rendered as text, innerHTML never written",
          "<img src=x onerror=1>" in run.get("text", "") and events.get("innerHTML") == [])
    check("status.js (DOM): a null criterion reads 'not evaluated', a false one 'fail'",
          "C-01not evaluated · gate" in run.get("text", "") and "C-03fail · lint" in run.get("text", ""),
          run.get("text", "")[:400])
    check("status.js (DOM): a fresh payload is not marked stale",
          "stale since" not in run.get("note", "") and run.get("opacity") == "" and body["node"] in run.get("note", ""))
    _status_js_staleness(js, body)

def _portal_lines(text):
    return len(text.splitlines())

def test_portal_page_status_mount():
    html = (_ROOT / "usr/share/mios/portal/home.js").read_text()
    check("portal page: loads /portal/status.js and mounts it on its own classes",
          'status.src = "/portal/status.js"' in html and "api.mount({" in html and "data-status-grid" in html)
    check("portal page: the build18 literal is gone", "build18" not in html)
    text = (_ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py").read_text()
    listed = [row["lines"] for row in _VENDOR["refactor"]["oversize"] if row["path"] == "mios_pipe/routing/portal.py"]
    check("portal.py is below the SSOT submodule ceiling and no longer in the oversize register",
          _portal_lines(text) <= _VENDOR["refactor"]["max_lines"] and not listed, f"{_portal_lines(text)} {listed}")
    assets = (_ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py").read_text()
    check("portal assets remain below the SSOT submodule ceiling",
          _portal_lines(assets) <= _VENDOR["refactor"]["max_lines"], str(_portal_lines(assets)))

def _git_fixture_readable(repo):
    """Only synthetic repos: the throwaway account must read them even under an inherited umask 077."""
    for path in (repo, *repo.rglob("*")):
        if path.is_symlink():
            raise AssertionError("synthetic Git fixture contains a symlink")
        _os.chmod(path, 0o755 if path.is_dir() or path.stat().st_mode & 0o111 else 0o644)

def test_portal_status_write_spec():
    git = _shutil.which("git")
    with _tempfile.TemporaryDirectory() as tmp:
        _os.chmod(tmp, 0o755)  # under root, git runs as the throwaway account, which must reach the repo
        repo, snap, stubs = _Path(tmp, "repo"), _Path(tmp, "status"), _Path(tmp, "bin")
        for d in (repo, snap, stubs):
            d.mkdir()
        doc = _copy.deepcopy(_VENDOR)
        doc["portal"]["status"].update(snapshot_dir=str(snap), repo_root=str(repo))
        if git:
            g = [git, "-c", "user.name=t", "-c", "user.email=t@t", "-C", str(repo)]
            _subprocess.run(g + ["init", "-q"], check=True)
            (repo / "a").write_text("1")
            _subprocess.run(g + ["add", "a"], check=True)
            _subprocess.run(g + ["commit", "-qm", "a"], check=True)
            (repo / "a").write_text("2")
            _git_fixture_readable(repo)
        tools = [str(_Path(git).parent)] if git else []
        with _StatusEnv(doc, path_dirs=tools):
            rc = portal_spec.main(["--write-spec"])
            spec_path = snap / "spec.json"
            spec = json.loads(spec_path.read_text()) if spec_path.exists() else {}
            mode = spec_path.stat().st_mode & 0o777 if spec_path.exists() else None
            # a bootc on PATH answering a booted host, then one that fails
            (stubs / "bootc").write_text("#!/bin/sh\ncat <<'EOF'\n" + json.dumps(
                {"apiVersion": "org.containers.bootc/v1", "kind": "BootcHost", "status": {
                    "booted": {"image": {"image": {"image": "ghcr.io/example/mios:latest", "transport": "registry"},
                                         "imageDigest": "sha256:" + "a" * 64}},
                    "staged": None, "rollback": {"image": {"image": {"image": "ghcr.io/example/mios:prev"}}}}})
                + "\nEOF\n")
            _os.chmod(stubs / "bootc", 0o755)
            _os.environ["PATH"] = _os.pathsep.join([str(stubs), *tools])
            booted = portal_spec._bootc_probe(doc["portal"]["status"]["probe_timeout_s"])
            (stubs / "bootc").write_text("#!/bin/sh\nexit 1\n")
            failing = portal_spec._bootc_probe(doc["portal"]["status"]["probe_timeout_s"])
            doc["portal"]["status"]["snapshot_dir"] = str(snap / "missing")
            bad_rc = portal_spec.main(["--write-spec"])
            usage_rc = portal_spec.main([])
        strays = [p.name for p in snap.iterdir() if p.name != "spec.json"]
    errors = _schema_errors(spec, _STATUS_SCHEMA["schema"]["$defs"]["spec_snapshot"])
    check("write-spec: exit 0, spec.json mode 0640, mios.status.spec.v1", rc == 0 and mode == 0o640
          and spec.get("schema") == "mios.status.spec.v1" and not errors, errors or str(spec))
    check("write-spec: no bootc on PATH -> not-bootc", spec.get("bootc", {}).get("state") == "not-bootc")
    if git:
        check("write-spec: git_dirty counts the modified tracked file", spec.get("git_dirty") == 1, str(spec))
    check("write-spec: a booted host's images are parsed",
          booted["state"] == "booted" and booted["booted_image"] == "ghcr.io/example/mios:latest"
          and booted["booted_digest"] == "sha256:" + "a" * 64 and booted["staged_image"] is None
          and booted["rollback_image"] == "ghcr.io/example/mios:prev", str(booted))
    check("write-spec: a failing bootc -> unavailable", failing["state"] == "unavailable")
    check("write-spec (negative): an unwritable snapshot_dir exits non-zero, no stray tmp",
          bad_rc == 1 and strays == [], f"{bad_rc} {strays}")
    check("write-spec: unknown arguments -> usage exit 2", usage_rc == 2)

def test_portal_status_bootc_cache():
    from unittest import mock as _mock
    """bootc status is cached outside snapshot_dir for 300s, invalidated by boot_id or /ostree/deploy mtime,
    never caches unavailable, and fails open on symlink/corrupt/unwritable cache."""
    with _tempfile.TemporaryDirectory() as tmp:
        _os.chmod(tmp, 0o755)
        tmp_p = _Path(tmp)
        repo, snap, stubs = tmp_p / "repo", tmp_p / "status", tmp_p / "bin"
        boot_id_file, ostree_dir, calls_file = tmp_p / "boot_id", tmp_p / "ostree_deploy", tmp_p / "bootc.calls"
        for d in (repo, snap, stubs, ostree_dir):
            d.mkdir()
        boot_id_file.write_text("boot-uuid-1\n")
        ostree_ns_1 = 1_700_000_000_000_000_000
        ostree_ns_2 = 1_700_000_001_000_000_000
        _os.utime(ostree_dir, ns=(ostree_ns_1, ostree_ns_1))
        booted_json = json.dumps({
            "apiVersion": "org.containers.bootc/v1",
            "kind": "BootcHost",
            "status": {
                "booted": {"image": {"image": {"image": "ghcr.io/example/mios:latest"}, "imageDigest": "sha256:" + "a" * 64}},
                "staged": None,
                "rollback": None,
            },
        })
        good_stub = f"#!/bin/sh\necho 1 >> {calls_file}\nprintf '%s\\n' '{booted_json}'\n"
        bad_stub = f"#!/bin/sh\necho 1 >> {calls_file}\nexit 1\n"
        (stubs / "bootc").write_text(good_stub)
        _os.chmod(stubs / "bootc", 0o755)

        doc = _copy.deepcopy(_VENDOR)
        doc["portal"]["status"].update(snapshot_dir=str(snap), repo_root=str(repo))
        cache_path = tmp_p / "bootc-cache.json"

        def calls():
            return len(calls_file.read_text().splitlines()) if calls_file.exists() else 0

        saved_paths = (portal_spec._BOOT_ID_PATH, portal_spec._OSTREE_DEPLOY_PATH)
        portal_spec._BOOT_ID_PATH = str(boot_id_file)
        portal_spec._OSTREE_DEPLOY_PATH = str(ostree_dir)
        try:
            with _StatusEnv(doc, path_dirs=[str(stubs)]):
                cfg = portal_spec._cfg(doc)
                spec_path = _Path(portal_spec.write_spec(cfg, now=1000))
                snap_names_1 = [p.name for p in snap.iterdir()]
                c1 = calls()
                cache_mode = cache_path.stat().st_mode & 0o777 if cache_path.exists() else None
                cache_doc = json.loads(cache_path.read_text()) if cache_path.exists() else {}

                portal_spec.write_spec(cfg, now=1299)
                snap_names_2 = [p.name for p in snap.iterdir()]
                c2 = calls()

                portal_spec.write_spec(cfg, now=1300)
                c3 = calls()

                portal_spec.write_spec(cfg, now=1299)
                c4 = calls()

                boot_id_file.write_text("boot-uuid-2\n")
                portal_spec.write_spec(cfg, now=1310)
                c5 = calls()

                _os.utime(ostree_dir, ns=(ostree_ns_2, ostree_ns_2))
                portal_spec.write_spec(cfg, now=1320)
                c6 = calls()

                cache_path.unlink()
                (stubs / "bootc").write_text(bad_stub)
                portal_spec.write_spec(cfg, now=2000)
                unavail_spec = json.loads(spec_path.read_text())
                unavail_cached = cache_path.exists()
                c7 = calls()

                crafted = {
                    "ts": 2000,
                    "boot_id": "boot-uuid-2",
                    "ostree_mtime_ns": ostree_ns_2,
                    "bootc": unavail_spec["bootc"],
                }
                cache_path.write_text(json.dumps(crafted))
                (stubs / "bootc").write_text(good_stub)
                portal_spec.write_spec(cfg, now=2010)
                after_crafted = json.loads(spec_path.read_text())
                c8 = calls()

                cache_path.write_text("{corrupt-json")
                portal_spec.write_spec(cfg, now=2020)
                c9 = calls()
                repaired = json.loads(cache_path.read_text()).get("bootc", {}).get("state")

                target = tmp_p / "target.txt"
                target.write_text("keep")
                cache_path.unlink()
                cache_path.symlink_to(target)
                portal_spec.write_spec(cfg, now=2030)
                c10 = calls()
                target_intact = target.read_text() == "keep"
                replaced_regular = (not cache_path.is_symlink()) and cache_path.is_file()

                ro_parent = tmp_p / "ro_parent"
                ro_snap = ro_parent / "snap"
                ro_parent.mkdir()
                ro_snap.mkdir()
                ro_cfg = dict(cfg, snapshot_dir=str(ro_snap))
                with _mock.patch.object(_os, "geteuid", return_value=65534):
                    portal_spec.write_spec(ro_cfg, now=2040)
                unowned_skipped = (ro_snap / "spec.json").is_file() and not (ro_parent / "bootc-cache.json").exists()
                if _os.geteuid() != 0:
                    _os.chmod(ro_parent, 0o555)
                    try:
                        ro_spec = _Path(portal_spec.write_spec(ro_cfg, now=2050))
                        ro_ok = ro_spec.is_file() and not (ro_parent / "bootc-cache.json").exists()
                    finally:
                        _os.chmod(ro_parent, 0o755)
                else:
                    ro_ok = True
        finally:
            portal_spec._BOOT_ID_PATH, portal_spec._OSTREE_DEPLOY_PATH = saved_paths

    check("bootc cache: first write probes once, writes 0600 cache outside snapshot_dir",
          c1 == 1 and cache_mode == 0o600 and snap_names_1 == ["spec.json"]
          and cache_doc.get("boot_id") == "boot-uuid-1" and cache_doc.get("ostree_mtime_ns") == ostree_ns_1,
          f"c1={c1} mode={cache_mode} snap={snap_names_1} doc={cache_doc}")
    check("bootc cache: second write within 300s TTL hits cache and keeps snapshot_dir clean",
          c2 == 1 and snap_names_2 == ["spec.json"], f"c2={c2} snap={snap_names_2}")
    check("bootc cache: TTL expiry (>=300s) and backward clock skew miss cache",
          c3 == 2 and c4 == 3, f"c3={c3} c4={c4}")
    check("bootc cache: boot_id change invalidates cache", c5 == 4, f"c5={c5}")
    check("bootc cache: /ostree/deploy mtime change invalidates cache", c6 == 5, f"c6={c6}")
    check("bootc cache: unavailable is never cached and crafted unavailable cache is ignored",
          unavail_spec["bootc"]["state"] == "unavailable" and not unavail_cached
          and c7 == 6 and after_crafted["bootc"]["state"] == "booted" and c8 == 7,
          f"c7={c7} c8={c8} cached={unavail_cached}")
    check("bootc cache: corrupt JSON and symlink cache fail open and replace safely",
          c9 == 8 and repaired == "booted" and c10 == 9 and target_intact and replaced_regular,
          f"c9={c9} c10={c10} intact={target_intact} reg={replaced_regular}")
    check("bootc cache: unowned or read-only cache parent fails open without writing cache",
          unowned_skipped and ro_ok, f"unowned={unowned_skipped} ro={ro_ok}")

def _status_js_run(js, answers):
    out = _subprocess.run(["node", "-e", _JS_NODE], input=json.dumps({"js": js, "answers": answers}),
                          capture_output=True, text=True, timeout=30)
    return json.loads(out.stdout or "{}"), out.stderr[-300:]

def _status_js_staleness(js, body):
    """A failed poll after a good one, and a payload older than stale_after_s, both read 'stale since'."""
    run, err = _status_js_run(js, [{"status": 200, "body": body}, {"status": 502, "body": None},
                                   {"status": 200, "body": body}])
    steps = run.get("steps") or [{}, {}, {}]
    check("status.js (DOM): a failed poll after a good one dims the cards and reads 'stale since'",
          "stale since" in steps[1].get("note", "") and steps[1].get("opacity") == "0.5"
          and run.get("events", {}).get("timers") == [body["refresh_s"] * 1000] * 3, err or json.dumps(steps[1])[:300])
    check("status.js (DOM): the next good poll clears the stale mark",
          "stale since" not in steps[2].get("note", "") and steps[2].get("opacity") == "", json.dumps(steps[2])[:300])
    refresh = _VENDOR["portal"]["status"]["refresh_s"]
    answers = [{"error": True}, {"status": 502, "body": None}, {"error": True}, {"error": True}, {"error": True},
               {"error": True}, {"status": 200, "body": body}]
    run, err = _status_js_run(js, answers)
    steps = run.get("steps") or [{}] * len(answers)
    backoff = [min(2 ** n, refresh) * 1000 for n in range(6)]
    check("status.js (DOM): a first poll that fails stays hidden and retries with a backoff capped at refresh_s",
          run.get("events", {}).get("timers") == backoff + [refresh * 1000]
          and all(s.get("hidden") is True for s in steps[:6]), err or json.dumps(run.get("events", {}).get("timers")))
    check("status.js (DOM): the first good poll after failures shows the section", steps[6].get("hidden") is False
          and "stale since" not in steps[6].get("note", ""), json.dumps(steps[6])[:300])
    run, err = _status_js_run(portal_status.STATUS_JS, [{"error": True}])
    check("status.js (negative): unserved, RETRY_MAX_S=0 retries nothing (the cap comes from the server)",
          run.get("hidden") is True and run.get("events", {}).get("timers") == [], err)
    failed = portal_status._degraded(body["ts"], body["node"], portal_status.D_FAILED, refresh)
    run, err = _status_js_run(js, [{"status": 200, "body": failed}, {"status": 200, "body": body}])
    steps = run.get("steps") or [{}, {}]
    check("status.js (DOM): a failed-aggregate body keeps polling and the next good body replaces it",
          run.get("events", {}).get("timers") == [refresh * 1000] * 2 and "collector failed" in steps[0].get("text", "")
          and "collector failed" not in steps[1].get("text", ""), err or json.dumps(steps)[:300])
    config = portal_status._degraded(body["ts"], body["node"], portal_status.D_CONFIG)
    run, err = _status_js_run(js, [{"status": 200, "body": config}])
    check("status.js (DOM): a configuration-error body (refresh_s 0) stops polling",
          run.get("events", {}).get("timers") == [], err)
    old = dict(body, ts=body["ts"] - 10 * body["stale_after_s"])
    run, err = _status_js_run(js, [{"status": 200, "body": old}])
    check("status.js (DOM): a payload older than stale_after_s reads 'stale since'",
          "stale since" in run.get("note", "") and run.get("opacity") == "0.5", err or str(run.get("note")))

_GIT_OWNER = 12345  # a repo owner that is neither root nor the throwaway account

def _git_probe(mode, identity=None):
    """Run _git_dirty as root over a repo whose config runs a clean filter; return what the filter saw
    ([uid, gid, *groups]), whether core.fsmonitor ran, and the dirty count. 'gid': repo and .git owned
    by another uid, group root. 'cfg': .git root-owned; config, attributes and filter another uid's.
    identity overrides the drop target (a mutation)."""
    git = _shutil.which("git")
    with _tempfile.TemporaryDirectory() as tmp:
        _os.chmod(tmp, 0o755)
        repo, marks = _Path(tmp, "repo"), _Path(tmp, "marks")
        repo.mkdir()
        marks.mkdir()
        _os.chmod(marks, 0o777)
        g = [git, "-c", "user.name=t", "-c", "user.email=t@t", "-C", str(repo)]
        _subprocess.run(g + ["init", "-q"], check=True)
        for name in ("a", "b"):
            (repo / name).write_text("1")
        _subprocess.run(g + ["add", "a", "b"], check=True)
        _subprocess.run(g + ["commit", "-qm", "c"], check=True)
        marker, fsmon = marks / "filter", marks / "fsmonitor-ran"
        hook, filt = repo / ".git/fsmon-hook", repo / ".git/clean-filter"
        hook.write_text(f"#!/bin/sh\ntouch {fsmon}\n")
        filt.write_text(f"#!/bin/sh\n{{ id -u; id -g; id -G; }} > {marker}\ncat\n")
        for path in (hook, filt):
            _os.chmod(path, 0o755)
        _subprocess.run(g + ["config", "filter.x.clean", str(filt)], check=True)
        _subprocess.run(g + ["config", "core.fsmonitor", str(hook)], check=True)
        (repo / ".git/info").mkdir(exist_ok=True)
        (repo / ".git/info/attributes").write_text("a filter=x\n")
        (repo / "b").write_text("22")
        _os.utime(repo / "a", (1, 1))  # stat-dirty only: git re-hashes it through the clean filter
        _git_fixture_readable(repo)
        if mode == "gid":
            for path in [repo, *repo.rglob("*")]:
                _os.lchown(path, _GIT_OWNER, 0)
        else:
            for path in (repo / ".git/config", repo / ".git/info/attributes", filt):
                _os.lchown(path, _GIT_OWNER, _GIT_OWNER)
        saved = portal_spec._git_identity
        if identity is not None:
            portal_spec._git_identity = lambda: identity
        try:
            dirty = portal_spec._git_dirty(str(repo), _VENDOR["portal"]["status"]["probe_timeout_s"])
        finally:
            portal_spec._git_identity = saved
        seen = marker.read_text().split() if marker.exists() else []
        return seen, fsmon.exists(), dirty

def test_portal_status_git_dirty_runs_as_owner():
    """git_dirty never runs repo-controlled config with root's uid or group: under root it runs git as the
    throwaway account, whoever owns <root>/.git or the config files git reads."""
    if not _shutil.which("git") or _os.geteuid() != 0:
        print("[SKIP] git_dirty: needs git and root to prove the privilege drop; not run")
        return
    try:
        nobody = _pwd.getpwnam(portal_spec._GIT_USER)
    except KeyError:
        print("[SKIP] git_dirty: the throwaway account is not on this host; not run")
        return
    want = [str(nobody.pw_uid), str(nobody.pw_gid), str(nobody.pw_gid)]
    for mode in ("gid", "cfg"):
        seen, fsmonitor_ran, dirty = _git_probe(mode)
        check(f"git_dirty ({mode}): repo config runs as the throwaway account, no root uid or group, no owner",
              seen == want, f"filter saw {seen}, want {want}")
        check(f"git_dirty ({mode}): core.fsmonitor is forced off", not fsmonitor_ran)
        check(f"git_dirty ({mode}): the modified tracked file is counted", dirty == 1, str(dirty))
    seen, _, _ = _git_probe("gid", identity=(_GIT_OWNER, 0))
    check("git_dirty (negative): a drop to the owner with the directory's group 0 is caught",
          seen[1:2] == ["0"], str(seen))
    seen, _, _ = _git_probe("cfg", identity=(0, 0))
    check("git_dirty (negative): git run as root over another uid's config is caught", seen[:1] == ["0"], str(seen))

def test_portal_status_git_dirty_skips_unreadable():
    """A 0600 root file that is only stat-dirty (what a deployment leaves) does not make a clean tree dirty:
    git as the throwaway account cannot read it to compare. A readable modified file still counts."""
    if not _shutil.which("git") or _os.geteuid() != 0 or portal_spec._git_identity() is None:
        print("[SKIP] git_dirty (unreadable): needs git, root and the throwaway account; not run")
        return
    g = [_shutil.which("git"), "-c", "user.name=t", "-c", "user.email=t@t", "-c", "maintenance.auto=false", "-C"]
    timeout = _VENDOR["portal"]["status"]["probe_timeout_s"]
    with _tempfile.TemporaryDirectory() as tmp:
        _os.chmod(tmp, 0o755)
        repo = _Path(tmp, "repo")
        repo.mkdir()
        _subprocess.run(g + [str(repo), "init", "-q"], check=True)
        for name in ("private", "open"):
            (repo / name).write_text("1")
        _subprocess.run(g + [str(repo), "add", "private", "open"], check=True)
        _subprocess.run(g + [str(repo), "commit", "-qm", "c"], check=True)
        _git_fixture_readable(repo)
        _os.chmod(repo / "private", 0o600)
        _os.utime(repo / "private", (1, 1))
        clean = portal_spec._git_dirty(str(repo), timeout)
        (repo / "open").write_text("2")
        one = portal_spec._git_dirty(str(repo), timeout)
        saved = portal_spec._probe_reads
        portal_spec._probe_reads = lambda *_a: True
        try:
            raw = portal_spec._git_dirty(str(repo), timeout)
        finally:
            portal_spec._probe_reads = saved
    check("git_dirty: a clean tree with a stat-dirty 0600 file is not dirty", clean == 0, str(clean))
    check("git_dirty: a readable modified file beside it still counts", one == 1, str(one))
    check("git_dirty (negative): git itself reports the unreadable file, so the filter is what drops it",
          raw == 2, str(raw))

def test_portal_status_user_tier_pins():
    """Writer and reader take [units.*] from the vendor tier (what boots) and snapshot_dir/repo_root from
    vendor+host: a user layer moving them is ignored, so a 2x probe budget the unit cannot hold fails closed."""
    import mios_toml
    keys = ("MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D",
            "MIOS_USER_TOML_D", "MIOS_RESOLVER_NATIVE", "MIOS_DB_AUTHORITATIVE", "MIOS_TOML_ROOT", "MIOS_TOML")
    saved = {k: _os.environ.get(k) for k in keys}
    with _tempfile.TemporaryDirectory() as tmp:
        host, user, host_dir = _Path(tmp, "host.toml"), _Path(tmp, "user.toml"), _Path(tmp, "host-dir")
        host.write_text(f'[portal.status]\nsnapshot_dir = "{host_dir}"\n')
        user.write_text('[portal.status]\nsnapshot_dir = "/nonexistent/user-dir"\nrepo_root = "/nonexistent/user-root"\n'
                        'probe_timeout_s = 100\n[units."mios-podman-ps.service".Service]\nTimeoutStopSec = "600s"\n')
        for k in ("MIOS_TOML_ROOT", "MIOS_TOML"):
            _os.environ.pop(k, None)
        _os.environ.update(MIOS_VENDOR_TOML=str(_ROOT / "usr/share/mios/mios.toml"), MIOS_HOST_TOML=str(host),
                           MIOS_USER_TOML=str(user), MIOS_VENDOR_TOML_D=str(_Path(tmp, "v.d")),
                           MIOS_HOST_TOML_D=str(_Path(tmp, "h.d")), MIOS_USER_TOML_D=str(_Path(tmp, "u.d")),
                           MIOS_RESOLVER_NATIVE="0", MIOS_DB_AUTHORITATIVE="0")
        try:
            portal_status._SSOT_MEMO.clear()
            mios_toml.clear_cache()
            views = {"writer": portal_spec._writer_ssot(), "reader": portal_status._ssot()}
            raw = mios_toml.load_merged(layers=mios_toml.layer_paths())
        finally:
            for k, v in saved.items():
                if v is None:
                    _os.environ.pop(k, None)
                else:
                    _os.environ[k] = v
            portal_status._SSOT_MEMO.clear()
            mios_toml.clear_cache()
    want = (str(host_dir), _VENDOR["portal"]["status"]["repo_root"],
            _VENDOR["units"]["mios-podman-ps.service"]["Service"]["TimeoutStopSec"])
    for name, doc in views.items():
        got = (doc["portal"]["status"]["snapshot_dir"], doc["portal"]["status"]["repo_root"],
               doc["units"]["mios-podman-ps.service"]["Service"]["TimeoutStopSec"])
        check(f"pins ({name}): snapshot_dir/repo_root from vendor+host, [units.*] from vendor", got == want, str(got))
    check("pins (writer): probe_timeout_s=100 against the vendor 60s TimeoutStopSec fails closed",
          views["writer"]["portal"]["status"]["probe_timeout_s"] == 100 and portal_status._cfg(views["writer"]) is None)
    check("pins (reader): probe_timeout_s is root's ([settings_page].fixed), a user layer does not change it",
          views["reader"]["portal"]["status"]["probe_timeout_s"] == _VENDOR["portal"]["status"]["probe_timeout_s"]
          and portal_status._cfg(views["reader"]) is not None)
    check("pins (negative): unpinned, the user layer moves both and the 600s budget is accepted",
          raw["portal"]["status"]["snapshot_dir"] == "/nonexistent/user-dir"
          and raw["units"]["mios-podman-ps.service"]["Service"]["TimeoutStopSec"] == "600s"
          and portal_status._cfg(raw) is not None)

def test_portal_status_ssot_reloads():
    """_ssot() re-reads a changed or newly present layer instead of the process-lifetime merge."""
    import mios_toml
    keys = ("MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D",
            "MIOS_USER_TOML_D", "MIOS_RESOLVER_NATIVE", "MIOS_DB_AUTHORITATIVE", "MIOS_TOML_ROOT", "MIOS_TOML")
    saved = {k: _os.environ.get(k) for k in keys}
    with _tempfile.TemporaryDirectory() as tmp:
        vendor, user = _Path(tmp, "vendor.toml"), _Path(tmp, "user.toml")
        vendor.write_text('[meta]\nmios_version = "1.0.0"\n')
        for k in ("MIOS_TOML_ROOT", "MIOS_TOML"):
            _os.environ.pop(k, None)
        _os.environ.update(MIOS_VENDOR_TOML=str(vendor), MIOS_HOST_TOML=str(_Path(tmp, "host.toml")),
                           MIOS_USER_TOML=str(user), MIOS_VENDOR_TOML_D=str(_Path(tmp, "v.d")),
                           MIOS_HOST_TOML_D=str(_Path(tmp, "h.d")), MIOS_USER_TOML_D=str(_Path(tmp, "u.d")),
                           MIOS_RESOLVER_NATIVE="0", MIOS_DB_AUTHORITATIVE="0")
        try:
            portal_status._SSOT_MEMO.clear()
            mios_toml.clear_cache()
            first = portal_status._ssot()["meta"]["mios_version"]
            vendor.write_text('[meta]\nmios_version = "1.0.10"\n')
            second = portal_status._ssot()["meta"]["mios_version"]
            user.write_text('[meta]\nmios_version = "2.0.0"\n')
            third = portal_status._ssot()["meta"]["mios_version"]
        finally:
            for k, v in saved.items():
                if v is None:
                    _os.environ.pop(k, None)
                else:
                    _os.environ[k] = v
            portal_status._SSOT_MEMO.clear()
            mios_toml.clear_cache()
    check("ssot: a changed vendor layer is re-read, not served from the process cache",
          (first, second) == ("1.0.0", "1.0.10"), f"{first} -> {second}")
    check("ssot: a user layer that appears later is merged", third == "2.0.0", str(third))

def test_portal_status_federation_peers():
    now = int(_time.time())
    frame = _frame(now)
    frame["sources"] += [{"source": "blender_lab", "kind": "mcp", "state": "unsupported"},
                         {"source": "peer-b", "kind": "mcp", "state": "ready"},
                         {"source": "peer-c", "kind": "mcp", "state": "ready"},
                         {"source": "peer-p", "kind": "mcp", "state": "pending"},
                         {"source": "peer-u", "kind": "mcp", "state": "unavailable"},
                         {"source": "peer-x", "kind": "mcp", "state": "partial"}]
    remote = {"kind": "claude", "online": True, "pending": 0, "parent_agent_id": "", "session_name": "", "node": ""}
    frame["agents"] += [dict(remote, agent_id="remote-1", label="Remote", node="peer-b", source="peer-b/agent-relay"),
                        dict(remote, agent_id="cached-1", label="Cached", stale=True, source="peer-u/agent-relay"),
                        dict(remote, agent_id="ghost-1", label="Ghost", source="ghost/agent-relay")]
    with _tempfile.TemporaryDirectory() as tmp:
        _, _, doc = _plant(tmp, now, frame)
        with _StatusEnv(doc):
            _, body = _status()
    names = [n["name"] for n in body["nodes"] if not n["local"]]
    peers = {s["source"]: s["presence"] for s in body["agents"]["sources"]}
    rows = {r["agent_id"]: r for r in body["agents"]["rows"]}
    check("federation: a plain MCP server (state unsupported) is neither a peer nor a node",
          "blender_lab" not in names and "blender_lab" not in peers, f"nodes={names} peers={peers}")
    check("federation: only a peer that contributed agent rows becomes a node",
          names == ["peer-b", "peer-u"], f"nodes={names}")
    check("federation: presence only for ready/partial members or members with rows (never pending/unavailable alone)",
          peers == {"local": "local", "peer-b": "reachable", "peer-c": "reachable", "peer-x": "unknown",
                    "peer-u": "unknown"}, str(peers))
    check("federation: a row whose source is no declared member reads 'unknown', presence unknown, and makes no node",
          rows.get("ghost-1", {}).get("source") == "unknown" and rows["ghost-1"]["online"] is None
          and "ghost" not in names and "ghost" not in peers, str(rows.get("ghost-1")))

def test_portal_status_one_live_frame_never_masks_a_dead_one():
    if _os.geteuid() != 0:
        print("[SKIP] status: a second publisher uid needs root to plant; not run")
        return
    now, dead_uid = int(_time.time()), 65534
    with _tempfile.TemporaryDirectory() as tmp:
        _, snap, doc = _plant(tmp, now)
        dead = _frame(now - 7200)
        for row in dead["agents"]:
            row.update(agent_id="dead-" + row["agent_id"], online=True)
        dead["subagents"] = []
        path = snap / f"agents-{dead_uid}.json"
        path.write_text(json.dumps(dead))
        _os.chmod(path, 0o640)
        _os.chown(path, dead_uid, -1)
        with _StatusEnv(doc):
            _, body = _status()
    a, src = body["agents"], _src(body, "agents")
    rows = {r["agent_id"]: r["online"] for r in a["rows"]}
    check("status: rows of a dead publisher's frame lose their recorded online flag",
          all(rows.get(k) is None for k in ("dead-coordinator", "dead-worker-1", "dead-idle"))
          and rows.get("coordinator") is True and a["online"] == 1, str(rows))
    check("status: the oldest frame sets the age and the source reads partial",
          a["age_s"] >= 7200 and src["state"] == "stale" and src["detail"] == portal_status.D_PARTIAL, json.dumps(src))

def test_portal_status_services_need_an_answer_per_unit():
    now = int(_time.time())
    cases = (("no bus: nothing on stdout", "echo 'Failed to connect to bus' >&2; exit 1", "unavailable"),
             ("one answer short", "echo active", "unavailable"),
             ("one answer per unit", 'shift; for u in "$@"; do echo active; done', "ok"))
    for name, script, want in cases:
        with _tempfile.TemporaryDirectory() as tmp:
            _, _, doc = _plant(tmp, now)
            stubs = _Path(tmp, "bin")
            stubs.mkdir()
            (stubs / "systemctl").write_text("#!/bin/sh\n" + script + "\n")
            _os.chmod(stubs / "systemctl", 0o755)
            with _StatusEnv(doc, path_dirs=[str(stubs), "/usr/bin", "/bin"]):
                _, body = _status()
        src = _src(body, "services")
        active = {s["active"] for s in body["services"]}
        ok = src["state"] == want and (src["detail"] == portal_status.D_NO_SYSTEMCTL if want != "ok"
                                       else active == {"active"})
        check(f"services: {name} -> {want}", ok, json.dumps(src) + " " + str(sorted(active)))

_SPAN = {"s": 1, "sec": 1, "min": 60, "h": 3600}

def _span_s(text):
    match = _re.fullmatch(r"(\d+)\s*(s|sec|min|h)", str(text).strip())
    return int(match.group(1)) * _SPAN[match.group(2)] if match else None

def _unit(path):
    """{section: {key: [values]}} of a rendered unit file."""
    out, section = {}, None
    for line in path.read_text().splitlines():
        line = line.strip()
        if line.startswith("[") and line.endswith("]"):
            section = out.setdefault(line[1:-1], {})
        elif "=" in line and section is not None and not line.startswith("#"):
            key, _, value = line.partition("=")
            section.setdefault(key, []).append(value)
    return out

def _stop_writer(service):
    """The spec writer lines of a [Service] table: an ExecStopPost=- (it runs whatever ExecStart returned)
    and never an ExecStartPost (which is skipped when podman ps fails)."""
    stop = [v for v in service.get("ExecStopPost", []) if "miosd portal-spec" in v]
    start = [v for v in service.get("ExecStartPost", []) if "miosd portal-spec" in v]
    return stop if len(stop) == 1 and stop[0].startswith("-") and not start else []

def test_portal_status_producer_units():
    """The spec writer rides mios-podman-ps (15s) as ExecStopPost=-, fits its stop budget, is the static miosd verb, the unit is
    declared in [units.*] (so its budget sits in the SSOT), and snapshot_dir binds everywhere."""
    st, system = _VENDOR["portal"]["status"], _ROOT / "usr/lib/systemd/system"
    path = system / "mios-podman-ps.service"
    host = _unit(path).get("Service", {})
    timer = _unit(system / "mios-podman-ps.timer").get("Timer", {})
    writer = _stop_writer(host)
    check("producer units: the spec writer is the one ExecStopPost=- of mios-podman-ps.service", len(writer) == 1,
          str(host)[:300])
    with _tempfile.TemporaryDirectory() as tmp:
        planted = _Path(tmp, "planted.service")
        planted.write_text(path.read_text().replace("ExecStopPost=-", "ExecStartPost=-"))
        check("producer units (negative): a writer planted back as ExecStartPost is caught",
              _stop_writer(_unit(planted).get("Service", {})) == [])
    check("producer units: the root writer is the static miosd (no interpreter reads the / work tree)",
          writer == ["-/usr/bin/miosd portal-spec"], str(writer))
    declared = _VENDOR["units"]["mios-podman-ps.service"]["Service"]
    check("producer units: [units.\"mios-podman-ps.service\"] declares the writer and its TimeoutStopSec",
          bool(writer) and declared.get("ExecStopPost") == writer[0]
          and [declared.get("TimeoutStopSec")] == host.get("TimeoutStopSec"), str(declared)[:300])
    gen = _os.path.join(_os.environ.get("MIOS_NATIVE_BIN_DIR", ""), "mios-unit-gen")
    gen = gen if _os.access(gen, _os.X_OK) else _shutil.which("mios-unit-gen")
    if gen:
        rendered = _subprocess.run([gen, "--root", str(_ROOT), "--render", "mios-podman-ps.service"],
                                   capture_output=True, text=True, timeout=60).stdout
        check("producer units: mios-podman-ps.service is the mios-unit-gen render of its [units.*] declaration",
              rendered == path.read_text(), rendered[:200])
    else:
        print("[SKIP] producer units: mios-unit-gen is not available; render equality not run")
    cadence = _span_s((timer.get("OnUnitActiveSec") or [""])[0])
    check("producer units: the spec cadence (mios-podman-ps.timer) is under [portal.status].stale_after_s",
          cadence is not None and cadence < st["stale_after_s"], f"{cadence} vs {st['stale_after_s']}")
    budget = _span_s((host.get("TimeoutStopSec") or [""])[0])
    check("producer units: both writer probes fit inside mios-podman-ps.service TimeoutStopSec",
          budget is not None and 2 * st["probe_timeout_s"] < budget, f"2 x {st['probe_timeout_s']} vs {budget}")
    check("producer units: the retired mios-status-spec units are gone",
          not any((system / n).exists() for n in ("mios-status-spec.service", "mios-status-spec.timer"))
          and not any(n.startswith("mios-status-spec") for n in _VENDOR["units"]))
    tmpfiles = [line.split() for line in (_ROOT / "usr/lib/tmpfiles.d/50-mios.conf").read_text().splitlines()
                if line.startswith("d ") and "/status" in line]
    check("snapshot_dir: [portal.status].snapshot_dir is the one tmpfiles status directory",
          [row[1] for row in tmpfiles] == [st["snapshot_dir"]], str(tmpfiles))
    for path in (system / "mios-podman-ps.service", _ROOT / "usr/lib/systemd/user/mios-status-agents.service"):
        svc = _unit(path).get("Service", {})
        grants = " ".join(svc.get("ReadWritePaths", [])).split()
        check(f"snapshot_dir: {path.name} may write {st['snapshot_dir']}",
              (svc.get("ProtectSystem") or [""])[-1] != "strict" or st["snapshot_dir"] in grants,
              f"ProtectSystem=strict without ReadWritePaths={st['snapshot_dir']} (grants {grants})")
    if not _shutil.which("node"):
        print("[SKIP] the settings page: node is not installed")
        return
    sys.path.insert(0, str(_ROOT / "tests"))
    from settings_page import fields
    offered = fields(*(f"portal.status.{k}" for k in ("snapshot_dir", "repo_root", "probe_timeout_s", "request_timeout_s", "refresh_s")))
    check("snapshot_dir/repo_root/probe_timeout_s/request_timeout_s: the settings page does not offer the host constants",
          list(offered) == ["portal.status.refresh_s"], str(offered))

_SW_NODE = r'''
const vm = require('vm'), fs = require('fs');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const handlers = {}, events = {respond: [], put: [], match: [], deleted: []};
const ctx = {URL, location: {origin: 'https://portal.invalid'},
  self: {addEventListener: (type, fn) => { handlers[type] = fn; }, skipWaiting() {}, clients: {claim() {}}},
  caches: {open: async () => ({put: req => events.put.push(new URL(req.url).pathname), addAll: async () => {}}),
           match: async (req, opts) => { events.match.push([String(req.url || req), opts?.cacheName]); return null; }, keys: async () => ["mios-portal-v21", "mios-portal-v22", "mios-portal-v23", "mios-portal-v24", "mios-portal-v25", "mios-portal-v26", "other-app"], delete: async k => events.deleted.push(k)},
  fetch: async req => { if (req.url?.endsWith("?offline")) throw Error("offline"); return {status: 200, redirected: false, clone() { return this; }}; }};
vm.createContext(ctx);
vm.runInContext(input.js, ctx);
(async () => {
  let activated;
  handlers.activate({waitUntil: p => { activated = p; }});
  await activated;
  for (const path of input.paths) {
    const request = {method: 'GET', mode: ['/?offline','/portal/home/wallpaper?offline'].includes(path) ? 'navigate' : 'cors', url: 'https://portal.invalid' + path};
    handlers.fetch({request, respondWith: p => { events.respond.push(path); return p; }});
  }
  await new Promise(r => setImmediate(() => setImmediate(r)));
  process.stdout.write(JSON.stringify(events));
})();
'''

def test_portal_sw_never_caches_status():
    if not _shutil.which("node"):
        print("[SKIP] sw: node is not on PATH; service worker not run")
        return
    paths = ["/portal/status", "/portal/status.js", "/portal/icon.svg", "/portal/glass.css?offline", "/?offline", "/portal/home/wallpaper?offline"]
    out = _subprocess.run(["node", "-e", _SW_NODE], input=json.dumps({"js": mios_portal._PORTAL_SW, "paths": paths}),
                          capture_output=True, text=True, timeout=30)
    events = json.loads(out.stdout or "{}")
    check("sw: /portal/status* is never answered, cached or replayed by the service worker",
          events.get("respond") == ["/portal/icon.svg", "/portal/glass.css?offline", "/?offline"] and events.get("put") == ["/portal/icon.svg"],
          out.stderr[-300:] or json.dumps(events))
    check("sw: retiring stale glass caches preserves other applications' caches",
          events.get("deleted") == ["mios-portal-v21", "mios-portal-v22", "mios-portal-v23", "mios-portal-v24", "mios-portal-v25"], out.stderr[-300:] or json.dumps(events))
    check("sw: offline fallbacks never read unrelated or stale glass caches",
          sorted(events.get("match", [])) == [["/portal/offline", "mios-portal-v26"],
                                              ["https://portal.invalid/portal/glass.css?offline", "mios-portal-v26"]],
          out.stderr[-300:] or json.dumps(events))


def test_portal_status_cadence_relations():
    """_cfg fails closed (reader and writer) when a cadence relation breaks, at any tier, not only vendor."""
    now = int(_time.time())
    st = lambda d: d["portal"]["status"]  # noqa: E731
    cases = (
        ("vendor values hold", lambda d: None, True),
        ("boundary values still hold",
         lambda d: st(d).update(cache_s=14, request_timeout_s=4, probe_timeout_s=29, stale_after_s=16), True),
        ("[mcp.agents.observation].refresh_s >= stale_after_s",
         lambda d: d["mcp"]["agents"]["observation"].update(refresh_s=600), False),
        ("mios-podman-ps.timer OnUnitActiveSec >= stale_after_s",
         lambda d: d["units"]["mios-podman-ps.timer"]["Timer"].update(OnUnitActiveSec="5min"), False),
        ("cache_s >= refresh_s", lambda d: st(d).update(cache_s=3600), False),
        ("3 x request_timeout_s >= refresh_s", lambda d: st(d).update(request_timeout_s=5), False),
        ("2 x probe_timeout_s >= mios-podman-ps.service TimeoutStopSec", lambda d: st(d).update(probe_timeout_s=30), False),
        ("an unparseable TimeoutStopSec", lambda d: d["units"]["mios-podman-ps.service"]["Service"].update(
            TimeoutStopSec="1min 30s"), False),
        ("mios-podman-ps.service undeclared in [units]", lambda d: d["units"].pop("mios-podman-ps.service"), False),
    )
    for name, mutate, holds in cases:
        with _tempfile.TemporaryDirectory() as tmp:
            _, snap, doc = _plant(tmp, now)
            mutate(doc)
            (snap / "spec.json").unlink()
            with _StatusEnv(doc):
                _, body = _status()
                rc = portal_spec.main(["--write-spec"])
            written = (snap / "spec.json").exists()
        closed = body["refresh_s"] == 0 and {s["state"] for s in body["sources"]} == {"unavailable"}
        if holds:
            ok = portal_status._cfg(doc) is not None and not closed and rc == 0 and written
        else:
            ok = portal_status._cfg(doc) is None and closed and rc == 1 and not written
        check(f"cadence relations: {name} -> {'accepted' if holds else 'fail closed (view and writer)'}", ok,
              f"rc={rc} written={written} refresh_s={body['refresh_s']}")

_WRITER_DRIVER = r"""
import json, runpy, sys, time
mode = sys.argv[1]
t0 = time.process_time()
code = None
if mode == "writer":
    sys.argv = ["portal_status", "--write-spec"]
    try:
        runpy.run_module("mios_pipe.portal_spec", run_name="__main__")
    except SystemExit as stop:
        code = stop.code
else:  # the server path: the router and the full SSOT loader
    from mios_pipe import portal_status
    portal_status.status_router
    portal_status._ssot()
print(json.dumps({"code": code, "fastapi": "fastapi" in sys.modules, "db": "mios_db_config" in sys.modules,
                  "cpu_s": round(time.process_time() - t0, 3)}))
"""

def test_portal_status_writer_stays_off_fastapi():
    """The root writer (python3 -P -m mios_pipe.portal_spec --write-spec) imports no fastapi and skips the
    native resolver and DB overlay; the server path still gets its router lazily."""
    with _tempfile.TemporaryDirectory() as tmp:
        snap, repo = _Path(tmp, "status"), _Path(tmp, "repo")
        snap.mkdir()
        repo.mkdir()
        text = (_ROOT / "usr/share/mios/mios.toml").read_text()
        text = _re.sub(r'(?m)^snapshot_dir  = "[^"]*"', f'snapshot_dir  = "{snap}"', text, count=1)
        text = _re.sub(r'(?m)^repo_root     = "[^"]*"', f'repo_root     = "{repo}"', text, count=1)
        vendor = _Path(tmp, "vendor.toml")
        vendor.write_text(text)
        here = _Path(__file__).resolve().parent
        env = {"PATH": "/usr/bin:/bin", "PYTHONPATH": f"{here}:{here.parent}", "MIOS_VENDOR_TOML": str(vendor),
               "MIOS_HOST_TOML": str(_Path(tmp, "none-host.toml")), "MIOS_USER_TOML": str(_Path(tmp, "none-user.toml")),
               "MIOS_VENDOR_TOML_D": str(_Path(tmp, "v.d")), "MIOS_HOST_TOML_D": str(_Path(tmp, "h.d")),
               "MIOS_USER_TOML_D": str(_Path(tmp, "u.d")), "HOME": tmp}
        runs = {}
        for mode in ("writer", "server"):
            out = _subprocess.run([sys.executable, "-P", "-c", _WRITER_DRIVER, mode], env=env, capture_output=True,
                                  text=True, timeout=120)
            lines = out.stdout.strip().splitlines()
            runs[mode] = json.loads(lines[-1]) if lines else {"error": out.stderr[-300:]}
        written = (snap / "spec.json").exists()
    writer, server = runs["writer"], runs["server"]
    check("writer: --write-spec exits 0, writes spec.json, never imports fastapi or the DB overlay",
          writer.get("code") == 0 and written and writer.get("fastapi") is False and writer.get("db") is False,
          json.dumps(runs))
    check("writer (negative): the server path (router + full SSOT) is seen importing both",
          server.get("fastapi") is True and server.get("db") is True, json.dumps(server))
    print(f"[INFO] writer CPU {writer.get('cpu_s')}s per run vs the server path {server.get('cpu_s')}s")

def test_portal_status_failed_aggregate_keeps_polling():
    """A failed aggregate answers the configured refresh_s (clients recover); only a configuration error says 0."""
    now = int(_time.time())
    with _tempfile.TemporaryDirectory() as tmp:
        _, _, doc = _plant(tmp, now)
        saved = portal_status._cached_status

        def boom():
            raise RuntimeError("aggregate exploded")
        portal_status._cached_status = boom
        try:
            with _StatusEnv(doc) as env:
                _, failed = _status()
                env.doc = _copy.deepcopy(doc)
                env.doc["portal"].pop("status")
                _, config = _status()
        finally:
            portal_status._cached_status = saved
    errors = _schema_errors(failed)
    check("status: a failed aggregate keeps [portal.status].refresh_s and reads 'collector failed' everywhere",
          not errors and failed["refresh_s"] == _VENDOR["portal"]["status"]["refresh_s"]
          and {(s["state"], s["detail"]) for s in failed["sources"]} == {("unavailable", portal_status.D_FAILED)},
          errors or json.dumps(failed["sources"])[:200])
    check("status (negative): a failed aggregate under a configuration error still says refresh_s 0",
          config["refresh_s"] == 0, str(config["refresh_s"]))

def test_portal_status_poll_off_the_loop():
    """_poll_s (an SSOT reload: native resolver subprocess, DB overlay) runs off the event-loop thread, for the
    served script and on the failed-aggregate path."""
    import threading
    seen = []

    def poll():
        seen.append(threading.current_thread() is threading.main_thread())
        return 15
    saved = (portal_status._poll_s, portal_status._cached_status)
    portal_status._poll_s = poll
    try:
        with _tempfile.TemporaryDirectory() as tmp:
            _, _, doc = _plant(tmp, int(_time.time()))
            with _StatusEnv(doc):
                asyncio.run(portal_status.status_js_logic(_Req(None)))
                portal_status._cached_status = lambda: 1 // 0
                asyncio.run(portal_status.status_logic(_Req(None)))
    finally:
        portal_status._poll_s, portal_status._cached_status = saved
    check("status: _poll_s runs off the event-loop thread (status.js, then the failed aggregate)",
          seen == [False, False], str(seen))

def test_portal_status_agent_rows_cap():
    """Rows are capped server-side at [portal.status].agent_rows (online first); totals count every agent."""
    now = int(_time.time())
    frame = _frame(now)
    frame["agents"] += [{"agent_id": f"extra-{i:02d}", "kind": "claude", "label": f"Extra {i:02d}", "online": i % 2 == 0,
                         "pending": 0, "parent_agent_id": "", "session_name": "", "node": "", "source": _RELAY}
                        for i in range(20)]
    bodies = {}
    for rows in (_VENDOR["portal"]["status"]["agent_rows"], 40):
        with _tempfile.TemporaryDirectory() as tmp:
            _, _, doc = _plant(tmp, now, frame)
            doc["portal"]["status"]["agent_rows"] = rows
            with _StatusEnv(doc):
                _, bodies[rows] = _status()
    capped, wide = bodies[_VENDOR["portal"]["status"]["agent_rows"]], bodies[40]
    a = capped["agents"]
    check("status: rows capped at agent_rows, online first, totals uncapped",
          len(a["rows"]) == _VENDOR["portal"]["status"]["agent_rows"] and a["total"] == 23 and a["online"] == 11
          and all(r["online"] is True for r in a["rows"][:11]), f"{len(a['rows'])} rows, total {a['total']}")
    check("status (negative): a wider agent_rows shows every row, so the cap is the SSOT value",
          len(wide["agents"]["rows"]) == 23, str(len(wide["agents"]["rows"])))
    if _shutil.which("node"):
        run, err = _status_js_run(_served_js(), [{"status": 200, "body": wide}])
        check("status.js (DOM): the renderer draws every row it is given (no literal cap)",
              "Extra 19" in run.get("text", "") and "Extra 00" in run.get("text", ""), err)

def test_portal_status_request_timeout_from_ssot():
    """The request-path probes use [portal.status].request_timeout_s, not a literal."""
    now = int(_time.time())
    elapsed = {}
    for timeout in (1, 3):
        with _tempfile.TemporaryDirectory() as tmp:
            _, _, doc = _plant(tmp, now)
            doc["portal"]["status"]["request_timeout_s"] = timeout
            stubs = _Path(tmp, "bin")
            stubs.mkdir()
            (stubs / "systemctl").write_text("#!/bin/sh\nexec /bin/sleep 8\n")
            _os.chmod(stubs / "systemctl", 0o755)
            with _StatusEnv(doc, path_dirs=[str(stubs)]):
                started = _time.monotonic()
                _, body = _status()
                elapsed[timeout] = _time.monotonic() - started
        src = _src(body, "services")
        check(f"status: a hung systemctl is cut at request_timeout_s={timeout}",
              src["state"] == "unavailable" and src["detail"] == portal_status.D_NO_SYSTEMCTL
              and timeout <= elapsed[timeout] < timeout + 2.5, f"{elapsed[timeout]:.2f}s {json.dumps(src)}")
    check("status (negative): the cut moves with the SSOT value", elapsed[3] - elapsed[1] > 1.5, str(elapsed))

def _hostile_frame(now):
    frame = _frame(now)
    frame["sources"] = [{"source": "/srv/other/state", "state": "ready", "kind": "relay"},
                        {"source": "100.64.0.105:8443", "kind": "mcp", "state": "ready"}]
    row = {"kind": "claude", "online": True, "pending": 0, "parent_agent_id": "", "session_name": "",
           "node": "100.64.0.105"}
    frame["agents"] = [dict(row, agent_id="forged", label="Forged", source="100.64.0.105:8443/relay"),
                       dict(row, agent_id="local-forged", label="Coordinator", source="/srv/other/state")]
    frame["subagents"] = []
    return frame

def test_portal_status_untrusted_publisher_invents_no_peers():
    """A frame from a mios-ai member that is not the relay owner shows its own agents, never peers or nodes."""
    if _os.geteuid() != 0:
        print("[SKIP] status: a second publisher uid needs root to plant; not run")
        return
    now, other = int(_time.time()), 65534
    bodies = {}
    for who in ("untrusted", "trusted"):
        with _tempfile.TemporaryDirectory() as tmp:
            _, snap, doc = _plant(tmp, now)
            uid = other if who == "untrusted" else _os.getuid()
            path = snap / f"agents-{uid}.json"
            path.write_text(json.dumps(_hostile_frame(now)))
            _os.chmod(path, 0o640)
            _os.chown(path, uid, -1)
            with _StatusEnv(doc):
                _, bodies[who] = _status()
    body = bodies["untrusted"]
    names = [n["name"] for n in body["nodes"] if not n["local"]]
    peers = {s["source"] for s in body["agents"]["sources"]}
    forged = next((r for r in body["agents"]["rows"] if r["agent_id"] == "forged"), {})
    check("status: an untrusted publisher's self-declared peer makes no node card and no peer presence",
          "100.64.0.105:8443" not in names and "100.64.0.105:8443" not in peers, f"nodes={names} peers={sorted(peers)}")
    check("status: the forged remote row reads source 'unknown' with presence unknown",
          forged.get("source") == "unknown" and forged.get("online") is None, str(forged))
    check("status: the untrusted frame's rows are still counted, the relay owner's rows untouched",
          {r["agent_id"] for r in body["agents"]["rows"]} >= {"forged", "local-forged", "coordinator"},
          str(body["agents"]["rows"])[:200])
    local = next((r for r in body["agents"]["rows"] if r["agent_id"] == "local-forged"), {})
    check("status: an untrusted publisher's own 'local' row has no vouched online flag or node",
          local.get("source") == "local" and local.get("online") is None and local.get("node") is None
          and forged.get("node") is None and body["agents"]["online"] == 1, f"{local} online={body['agents']['online']}")
    trusted = [n["name"] for n in bodies["trusted"]["nodes"] if not n["local"]]
    check("status (negative): the same frame from the relay owner does make the node, so trust is what blocks it",
          trusted == ["100.64.0.105:8443"], str(trusted))
    mine = next((r for r in bodies["trusted"]["agents"]["rows"] if r["agent_id"] == "local-forged"), {})
    check("status (negative): from the relay owner the same row keeps online and node",
          mine.get("online") is True and mine.get("node") == "100.64.0.105", str(mine))

def test_portal_status_same_agent_id_under_two_publishers():
    """Rows are keyed by (publisher uid, source, agent id): two relay owners' 'coordinator' are two rows."""
    if _os.geteuid() != 0:
        print("[SKIP] status: a second publisher uid needs root to plant; not run")
        return
    now, other = int(_time.time()), 65534
    with _tempfile.TemporaryDirectory() as tmp:
        _, snap, doc = _plant(tmp, now)
        path = snap / f"agents-{other}.json"
        stale = _frame(now - 7200)
        stale["subagents"] = []
        path.write_text(json.dumps(stale))
        _os.chmod(path, 0o640)
        _os.chown(path, other, -1)
        with _StatusEnv(doc):
            _, body = _status()
        own = snap / f"agents-{_os.getuid()}.json"
        frame = _frame(now)
        frame["agents"].append(dict(frame["agents"][0]))
        own.write_text(json.dumps(frame))
        path.unlink()
        with _StatusEnv(doc):
            _, single = _status()
    rows = [r for r in body["agents"]["rows"] if r["agent_id"] == "coordinator"]
    check("status: the same agent id under two publishers is two rows; the stale one's flag is unknown",
          sorted(str(r["online"]) for r in rows) == ["None", "True"], str(rows))
    check("status (negative): a duplicate inside one publisher's frame still collapses to one row",
          [r["agent_id"] for r in single["agents"]["rows"]].count("coordinator") == 1)

def test_portal_proxy_and_new_routes():
    """Verify F27b: resolve_public_url, /mios.html, /portal/terminal/{port}, /portal/proxy, /portal/search, ttyd Basic auth, hermes_dashboard."""
    from fastapi.testclient import TestClient
    from fastapi import FastAPI
    from mios_pipe.routing import portal_proxy
    import base64
    import unittest.mock as _mock

    # 1. resolve_public_url + embed_metadata
    svc_owui = {"name": "Open WebUI", "port": 9301, "path": "/", "container_name": "mios-open-webui", "kind": "", "local": "http://127.0.0.1:9301/"}
    svc_forge = {"name": "Forge", "port": 9302, "path": "/", "container_name": "mios-forge", "kind": "", "local": "http://127.0.0.1:9302/"}
    svc_crawl = {"name": "Crawl4ai", "port": 9303, "path": "/healthz", "container_name": "mios-webtools-crawl4ai", "kind": "", "local": "http://127.0.0.1:9303/healthz"}
    req_local = types.SimpleNamespace(headers={"host": "localhost:8700"}, url=types.SimpleNamespace(scheme="http"))
    req_ipv6 = types.SimpleNamespace(headers={"x-forwarded-host": "[fd7a:115c::1]:8700", "x-forwarded-proto": "https"}, url=types.SimpleNamespace(scheme="http"))
    req_bad_proto = types.SimpleNamespace(headers={"host": "localhost:8700", "x-forwarded-proto": "javascript"}, url=types.SimpleNamespace(scheme="http"))
    req_bad_host = types.SimpleNamespace(headers={"host": "evil@localhost:8700"}, url=types.SimpleNamespace(scheme="http"))
    req_slash_host = types.SimpleNamespace(headers={"host": "localhost/evil"}, url=types.SimpleNamespace(scheme="http"))
    with _mock.patch.dict(_os.environ, {"MIOS_PUBLIC_HOST": ""}):
        u_local = portal_proxy.resolve_public_url(req_local, svc_owui, "fallback-host")
        u_ipv6 = portal_proxy.resolve_public_url(req_ipv6, svc_forge, "fallback-host")
        u_fallback = portal_proxy.resolve_public_url(_Req(None), svc_owui, "fallback-host")
        u_cfg = portal_proxy.resolve_public_url(req_local, svc_owui, "fallback-host", "custom.tail.ts.net")
        u_bad_proto = portal_proxy.resolve_public_url(req_bad_proto, svc_owui, "localhost")
        u_bad_host = portal_proxy.resolve_public_url(req_bad_host, svc_owui, "localhost")
        u_slash_host = portal_proxy.resolve_public_url(req_slash_host, svc_owui, "localhost")
    check("resolve_public_url uses request Host+scheme", u_local == "http://localhost:9301/", u_local)
    check("resolve_public_url preserves [IPv6] + x-forwarded-proto", u_ipv6 == "https://[fd7a:115c::1]:9302/", u_ipv6)
    check("resolve_public_url falls back for headerless _Req", u_fallback == "http://fallback-host:9301/", u_fallback)
    check("resolve_public_url honors public_host_cfg", u_cfg == "https://custom.tail.ts.net:9301/", u_cfg)
    check("resolve_public_url ignores non-http/https x-forwarded-proto", u_bad_proto == "http://localhost:9301/", u_bad_proto)
    check("resolve_public_url ignores malformed @ host", u_bad_host == "http://localhost:9301/", u_bad_host)
    check("resolve_public_url ignores malformed / host", u_slash_host == "http://localhost:9301/", u_slash_host)
    check("PORTAL_PUBLIC_HOST does not leak socket.gethostname()", mios_portal.PORTAL_PUBLIC_HOST == "localhost", mios_portal.PORTAL_PUBLIC_HOST)
    check("embed_metadata: HTTP OWUI uses direct url", portal_proxy.embed_metadata(req_local, svc_owui, u_local) == (True, u_local))
    check("embed_metadata: Forge uses /portal/proxy", portal_proxy.embed_metadata(req_local, svc_forge, u_local) == (True, "/portal/proxy/9302/"))
    check("embed_metadata: crawl4ai healthz not embeddable", portal_proxy.embed_metadata(req_local, svc_crawl, u_local) == (False, ""))

    # Headerless portal_stats_logic(_Req(None)) emits http://localhost:... and never socket.gethostname()
    import socket as _socket
    saved_stats = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES, mios_portal._podman_ps, mios_portal.httpx)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = False
        mios_portal._PORTAL_SERVICES = [svc_owui]
        async def _fake_ps2():
            return {"port": {}, "name": {}}
        mios_portal._podman_ps = _fake_ps2
        mios_portal.httpx = types.SimpleNamespace(AsyncClient=lambda *a, **k: _FakeAsyncClient({"ok": 1}))
        with _mock.patch.dict(_os.environ, {"MIOS_PUBLIC_HOST": ""}):
            st_body = _body(asyncio.run(mios_portal.portal_stats_logic(_Req(None))))
        st_url = (st_body.get("services") or [{}])[0].get("url", "")
        check("headerless portal_stats_logic emits http://localhost:9301/", st_url == "http://localhost:9301/", st_url)
        check("headerless portal_stats_logic never leaks hostname", _socket.gethostname() not in st_url, st_url)
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES, mios_portal._podman_ps, mios_portal.httpx) = saved_stats

    # 2. _discover_portal_services includes hermes_dashboard and http cockpit
    discovered = mios_portal._discover_portal_services()
    hd_port = _VENDOR["ports"]["hermes_dashboard"]
    ck_port = _VENDOR["ports"]["cockpit"]
    hd = next((s for s in discovered if s["port"] == hd_port), None)
    ck = next((s for s in discovered if s["port"] == ck_port), None)
    check("discovered hermes_dashboard service", hd is not None and hd["local"] == f"http://127.0.0.1:{hd_port}/", str(hd))
    check("discovered cockpit uses http scheme", ck is not None and ck["local"].startswith("http://"), str(ck))

    # 3. Routes + SSRF rejection + HTML/header rewriting + ttyd auth
    app = FastAPI()
    app.include_router(mios_portal.portal_router)
    client = TestClient(app)
    saved = (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES, mios_portal.websockets)
    try:
        mios_portal.PORTAL_REQUIRE_LOGIN = True
        mios_portal._PORTAL_SERVICES = [
            {"name": "Forge", "port": 9302, "path": "/", "container_name": "mios-forge", "kind": "", "local": "http://127.0.0.1:9302/"},
            {"name": "Terminal Bash", "port": 9305, "path": "/", "container_name": "", "kind": "terminal", "local": "http://127.0.0.1:9305/"},
        ]
        # Unauthed gates
        check("/mios.html unauthed -> 303 /login", client.get("/mios.html", follow_redirects=False).headers.get("location") == "/login")
        check("/portal/terminal/9305 unauthed -> 303 /login", client.get("/portal/terminal/9305", follow_redirects=False).headers.get("location") == "/login")
        check("/portal/search unauthed -> 303 /login", client.get("/portal/search?q=test", follow_redirects=False).headers.get("location") == "/login")
        check("/portal/proxy/9302/ unauthed -> 401", client.get("/portal/proxy/9302/", follow_redirects=False).status_code == 401)

        mios_portal.PORTAL_REQUIRE_LOGIN = False
        r_html = client.get("/mios.html", follow_redirects=False)
        check("/mios.html authed -> 303 /configure", r_html.status_code == 303 and r_html.headers.get("location") == "/configure")
        r_term = client.get("/portal/terminal/9305")
        check("/portal/terminal/9305 serves xterm page", r_term.status_code == 200 and "/portal/xterm.js" in r_term.text and "/portal/term/9305" in r_term.text)
        check("/portal/terminal/9302 (non-terminal) -> 404", client.get("/portal/terminal/9302").status_code == 404)
        check("SSRF unregistered port -> 404", client.get("/portal/proxy/9999/").status_code == 404)
        check("traversal %2e%2e rejected -> 400", client.get("/portal/proxy/9302/%2e%2e/b").status_code == 400)
        http_up_hits = []
        class _CountingHttpClient:
            def __init__(self, *a, **kw): pass
            async def __aenter__(self): return self
            async def __aexit__(self, *a): return False
            async def request(self, method, target, headers=None, content=b""):
                http_up_hits.append((target, dict(headers or {})))
                return types.SimpleNamespace(status_code=200, content=b"ok", headers={})
        for trav_p in ("a/../b", "%25252e%25252e/secret", "..%5csecret", "a/..%2fb"):
            trav_resp = asyncio.run(portal_proxy.proxy_http(
                types.SimpleNamespace(headers={}, url=types.SimpleNamespace(scheme="http", query="")),
                9302, trav_p, {9302: {"port": 9302, "local": "http://127.0.0.1:9302/"}},
                client_factory=_CountingHttpClient))
            check(f"HTTP traversal {trav_p!r} rejected -> 400", trav_resp.status_code == 400)
        check("HTTP traversal produces zero upstream calls", len(http_up_hits) == 0, str(http_up_hits))

        # Cookie stripping: mios_portal session cookie is never leaked upstream
        async def _empty_body():
            return b""
        req_ck_mixed = types.SimpleNamespace(
            method="GET", headers={"cookie": "mios_portal=abc.sig; keep=1"},
            url=types.SimpleNamespace(scheme="http", query=""), body=_empty_body)
        req_ck_only = types.SimpleNamespace(
            method="GET", headers={"cookie": "mios_portal=abc.sig"},
            url=types.SimpleNamespace(scheme="http", query=""), body=_empty_body)
        asyncio.run(portal_proxy.proxy_http(req_ck_mixed, 9302, "ok", {9302: {"port": 9302, "local": "http://127.0.0.1:9302/"}}, client_factory=_CountingHttpClient))
        asyncio.run(portal_proxy.proxy_http(req_ck_only, 9302, "ok", {9302: {"port": 9302, "local": "http://127.0.0.1:9302/"}}, client_factory=_CountingHttpClient))
        check("Cookie: mios_portal=abc; keep=1 forwards only keep=1",
              http_up_hits[0][1].get("cookie") == "keep=1", str(http_up_hits[0][1]))
        check("Cookie: mios_portal=abc omits Cookie header entirely",
              "cookie" not in {k.lower() for k in http_up_hits[1][1]}, str(http_up_hits[1][1]))

        # Proxy HTTP header & HTML rewriting
        class _MockUpResp:
            status_code = 200
            content = b'<html><head></head><body><a href="/repo">r</a><img src="/logo.png"></body></html>'
            headers = httpx_hdrs = None
        import httpx as _httpx
        _hdrs = _httpx.Headers([
            ("content-type", "text/html; charset=utf-8"),
            ("x-frame-options", "SAMEORIGIN"),
            ("content-security-policy", "default-src 'self' http://127.0.0.1:9302; frame-ancestors 'none'"),
            ("location", "http://127.0.0.1:9302/login"),
            ("set-cookie", "sid=abc; Path=/; Domain=127.0.0.1; Secure; HttpOnly"),
        ])
        class _FakeProxyClient:
            def __init__(self, *a, **kw): pass
            async def __aenter__(self): return self
            async def __aexit__(self, *a): return False
            async def request(self, method, target, headers=None, content=b""):
                return types.SimpleNamespace(status_code=200, content=_MockUpResp.content, headers=_hdrs)
        with _mock.patch.object(portal_proxy.httpx, "AsyncClient", _FakeProxyClient):
            pr = client.get("/portal/proxy/9302/index.html", follow_redirects=False)
        check("proxy strips x-frame-options", "x-frame-options" not in pr.headers)
        check("proxy rewrites CSP frame-ancestors", "frame-ancestors 'self'" in pr.headers.get("content-security-policy", "") and "127.0.0.1:9302" not in pr.headers.get("content-security-policy", ""))
        check("proxy rewrites Location", pr.headers.get("location") == "/portal/proxy/9302/login", pr.headers.get("location", ""))
        sc = pr.headers.get("set-cookie", "")
        check("proxy rewrites Set-Cookie Path & strips Domain/Secure on HTTP", "Path=/portal/proxy/9302/" in sc and "Domain=" not in sc and "Secure" not in sc, sc)
        check("proxy rewrites HTML base & root-relative attrs", '<base href="/portal/proxy/9302/">' in pr.text and 'href="/portal/proxy/9302/repo"' in pr.text and 'src="/portal/proxy/9302/logo.png"' in pr.text)

        # /portal/search proxies to SearXNG SSOT port
        captured_targets = []
        class _FakeSearchClient:
            def __init__(self, *a, **kw): pass
            async def __aenter__(self): return self
            async def __aexit__(self, *a): return False
            async def request(self, method, target, headers=None, content=b""):
                captured_targets.append(target)
                return types.SimpleNamespace(status_code=200, content=b"search ok", headers=_httpx.Headers([("content-type", "text/plain")]))
        with _mock.patch.object(portal_proxy.httpx, "AsyncClient", _FakeSearchClient):
            sr = client.get("/portal/search?q=linux")
        sx_port = _VENDOR["ports"]["searxng"]
        check("/portal/search targets SSOT SearXNG port", sr.status_code == 200 and captured_targets == [f"http://127.0.0.1:{sx_port}/search?q=linux"], str(captured_targets))

        # The web terminal has no login of its own and no port: the Portal opens its private socket ([ttyd].socket)
        ws_calls = []
        class _FakeUpWS:
            async def send(self, d): pass
            async def close(self): pass
            def __aiter__(self): return self
            async def __anext__(self): raise StopAsyncIteration
        async def _fake_unix_connect(path, uri=None, **kwargs):
            ws_calls.append((path, uri, kwargs))
            return _FakeUpWS()
        mios_portal.websockets = types.SimpleNamespace(unix_connect=_fake_unix_connect)
        class _DoneWS(_FakeWS):
            async def receive(self): return {"type": "websocket.disconnect"}
            async def send_bytes(self, b): pass
            async def send_text(self, t): pass
        with _mock.patch.dict(_os.environ, {"MIOS_PORTS_TTYD_BASH": "9305"}):
            asyncio.run(mios_portal.portal_term_ws_logic(_DoneWS(None), 9305))
        check("the terminal bridge opens the private socket, with no password anywhere",
              ws_calls and ws_calls[0][0].endswith("/mios-ttyd-bash/ttyd.sock") and "additional_headers" not in ws_calls[0][2]
              and "extra_headers" not in ws_calls[0][2], str(ws_calls))

        # proxy_ws: valid path, unknown port (1008), ws_connect=None (1011), and traversal payloads (1008)
        class _ProbeWS:
            def __init__(self):
                self.headers = {}
                self.url = types.SimpleNamespace(query="")
                self.accepted = False
                self.closed = None
            async def accept(self, subprotocol=None):
                self.accepted = True
            async def close(self, code=1000):
                self.closed = code
            async def receive(self):
                return {"type": "websocket.disconnect"}
            async def send_bytes(self, b): pass
            async def send_text(self, t): pass

        ws_svc_map = {9302: {"port": 9302, "local": "http://127.0.0.1:9302/"}}
        pws_calls = []
        async def _fake_proxy_ws_connect(url, max_size=None, open_timeout=None, additional_headers=None, subprotocols=None):
            pws_calls.append(url)
            return _FakeUpWS()

        ws_ok = _ProbeWS()
        asyncio.run(portal_proxy.proxy_ws(ws_ok, 9302, "ws/events", ws_svc_map, ws_connect=_fake_proxy_ws_connect))
        check("proxy_ws connects valid path", ws_ok.accepted and pws_calls == ["ws://127.0.0.1:9302/ws/events"], str(pws_calls))

        class _ClosedPhone(_ProbeWS):
            async def receive(self):
                return {"type": "websocket.disconnect", "code": 1006, "reason": "never-log-this"}

        with _mock.patch.object(portal_proxy.log, "info") as trace:
            asyncio.run(portal_proxy.proxy_ws(_ClosedPhone(), 9302, "guacamole/websocket-tunnel",
                                               ws_svc_map, ws_connect=_fake_proxy_ws_connect))
            args = trace.call_args.args if trace.call_args else ()
            check("Guacamole traces browser-side close once without reasons or payloads",
                  trace.call_count == 1 and args[1:3] == ("browser", 1006)
                  and "never-log-this" not in str(args))

        with _mock.patch.object(portal_proxy.log, "info") as trace:
            asyncio.run(portal_proxy.proxy_ws(_ClosedPhone(), 9302, "another/websocket-tunnel",
                                               ws_svc_map, ws_connect=_fake_proxy_ws_connect))
            check("other WebSocket routes do not log Guacamole statistics", trace.call_count == 0)

        class _ClosingDesktop:
            close_code = 1011

            def __aiter__(self):
                return self

            async def __anext__(self):
                if getattr(self, "sent", False):
                    raise StopAsyncIteration()
                self.sent = True
                return "fake-desktop-frame-must-not-appear-in-logs"

            async def close(self):
                pass

        async def _desktop_first():
            ended = asyncio.Event()

            class _WaitingPhone(_ProbeWS):
                async def receive(self):
                    await ended.wait()
                    return {"type": "websocket.disconnect", "code": 1000}

                async def close(self, code=1000):
                    ended.set()

            await portal_proxy.bridge_ws(_WaitingPhone(), _ClosingDesktop(), trace_desktop=True)

        with _mock.patch.object(portal_proxy.log, "info") as trace:
            asyncio.run(_desktop_first())
            args = trace.call_args.args if trace.call_args else ()
            check("Guacamole traces desktop close and counts successful forwarded frames",
                  trace.call_count == 1 and args[1:3] == ("desktop", 1011)
                  and args[4:6] == (0, 1)
                  and args[8:10] == (0, len("fake-desktop-frame-must-not-appear-in-logs"))
                  and args[10] == 0 and args[11] >= 0
                  and args[12:14] == (0, 0)
                  and "fake-desktop-frame" not in str(args))

        async def _terminal_end_without_browser_disconnect():
            waiting = asyncio.Event()
            cancelled = False

            class _UnresponsivePhone(_ProbeWS):
                async def receive(self):
                    nonlocal cancelled
                    waiting.set()
                    try:
                        await asyncio.Event().wait()
                    finally:
                        cancelled = True

            class _EndedTtyd(_ClosingDesktop):
                async def __anext__(self):
                    await waiting.wait()
                    raise StopAsyncIteration()

            browser = _UnresponsivePhone()
            try:
                await asyncio.wait_for(portal_proxy.bridge_ws(browser, _EndedTtyd(),
                                                               encode_text=True), timeout=0.5)
            except TimeoutError:
                return False
            return cancelled and browser.closed == 1000

        check("terminal bridge ends when ttyd closes even without an ASGI disconnect",
              asyncio.run(_terminal_end_without_browser_disconnect()))

        pws_calls.clear()
        ws_unk = _ProbeWS()
        asyncio.run(portal_proxy.proxy_ws(ws_unk, 9999, "ws", ws_svc_map, ws_connect=_fake_proxy_ws_connect))
        check("proxy_ws unknown port -> 1008, no connect", ws_unk.closed == 1008 and not ws_unk.accepted and not pws_calls)

        ws_none = _ProbeWS()
        asyncio.run(portal_proxy.proxy_ws(ws_none, 9302, "ws", ws_svc_map, ws_connect=None))
        check("proxy_ws missing ws_connect -> 1011", ws_none.closed == 1011 and not ws_none.accepted)

        for ws_trav in ("..", "%2e%2e/b", "..%2fb", "a/..%2fb", "%252e%252e/secret", "..%5csecret"):
            ws_t = _ProbeWS()
            asyncio.run(portal_proxy.proxy_ws(ws_t, 9302, ws_trav, ws_svc_map, ws_connect=_fake_proxy_ws_connect))
            check(f"proxy_ws traversal {ws_trav!r} -> 1008, not accepted",
                  ws_t.closed == 1008 and not ws_t.accepted, f"closed={ws_t.closed} accepted={ws_t.accepted}")
        check("proxy_ws traversal makes zero upstream calls", len(pws_calls) == 0, str(pws_calls))
    finally:
        (mios_portal.PORTAL_REQUIRE_LOGIN, mios_portal._PORTAL_SERVICES, mios_portal.websockets) = saved

if __name__ == "__main__":
    sys.exit(main())
