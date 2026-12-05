#!/usr/bin/env python3
# AI-hint: ADR-0033 D1.4 (owner, 5 December 04:50): code-server and Guacamole are reached from the tailnet only behind the Portal's sign-in with its second factor. Drives auth.TailnetSignIn and mios_pipe/gate.py against a real loopback service (HTTP and websocket) and checks what mios-tailscale-sync makes of the routes. Unprivileged; no tailscale, no PostgreSQL (the session check is a stand-in).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/gate.py, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/mios.toml [tailscale.serve.routes.code_server] [tailscale.serve.routes.guacamole]
"""usage: /usr/lib/mios/agents/.venv/bin/python3 tests/test-portal-gate.py"""
import asyncio
import http.server
import importlib.machinery
import importlib.util
import os
import pathlib
import socketserver
import sys
import threading
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "usr/lib/mios/agent-pipe"), str(ROOT / "usr/lib/mios")]
if os.geteuid() == 0:
    sys.exit("refusing to run as root")
os.environ.setdefault("MIOS_VENDOR_TOML", str(ROOT / "usr/share/mios/mios.toml"))

from fastapi import FastAPI  # noqa: E402
from fastapi.responses import HTMLResponse, JSONResponse  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

from mios_pipe import auth, gate  # noqa: E402

VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
failed = 0


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + ("" if ok else f" -- {detail!r}"))


class Service:
    """code-server on loopback, as far as the gate can tell: it records every request it gets."""

    def __init__(self):
        self.seen = []
        service = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_GET(self):
                service.seen.append((self.path, {k.lower(): v for k, v in self.headers.items()}))
                if self.path == "/redirect":
                    self.send_response(302)
                    self.send_header("Location", f"http://127.0.0.1:{service.port}/next")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                raw = b"<html>the IDE</html>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                if self.path == "/packed" and "gzip" in self.headers.get("Accept-Encoding", ""):
                    import gzip
                    raw = gzip.compress(raw)
                    self.send_header("Content-Encoding", "gzip")
                if self.path == "/cookies":
                    self.send_header("Set-Cookie", "mios_portal=from-the-service; Path=/")
                    self.send_header("Set-Cookie", "__Host-mios_portal=x; Path=/; Secure")
                    self.send_header("Set-Cookie", "code-server-session=abc; Domain=127.0.0.1; Path=/")
                    self.send_header("Clear-Site-Data", '"cookies"')
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_POST = do_GET

        class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True
        self.server = Server(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


class Echo:
    """A websocket of the service (code-server's are how the editor talks)."""

    def __init__(self):
        import websockets
        self.origins, ready = [], threading.Event()

        async def echo(ws):
            self.origins.append(ws.request.headers.get("Origin"))
            async for message in ws:
                await ws.send("echo " + message)

        async def main():
            async with websockets.serve(echo, "127.0.0.1", 0) as server:
                self.port = server.sockets[0].getsockname()[1]
                ready.set()
                await asyncio.Future()
        threading.Thread(target=lambda: asyncio.run(main()), daemon=True).start()
        ready.wait(10)


def portal_app():
    app = FastAPI()

    @app.get("/login")
    async def login_page():
        return HTMLResponse("the Portal's sign-in page")

    @app.api_route("/{path:path}", methods=["GET", "POST"])
    async def anything(path: str):
        return JSONResponse({"portal": path}, status_code=404)
    return app


SESSIONS = {"owner": {"uid": 1000, "is_admin": True, "id": "o"}, "guest": {"uid": 1001, "is_admin": False, "id": "g"}}


async def signed_in(conn):
    return SESSIONS.get(conn.cookies.get("mios_portal", ""), {})


def run():
    svc, echo = Service(), Echo()
    targets = {"code_server": ("127.0.0.1", svc.port, False), "ws": ("127.0.0.1", echo.port, False)}
    gate.upstreams = lambda: targets
    auth._signed_in = signed_in
    served = auth.TailnetSignIn(portal_app(), local_port=8700, tailnet=["100.64.0.0/10"])
    tailnet = TestClient(served, base_url="http://mios-b550.example:8900")
    html = {"Accept": "text/html"}

    r = tailnet.get("/portal/gate/code_server/", headers=html, follow_redirects=False)
    check("not signed in: a browser goes to the Portal's sign-in under the service's own name",
          r.status_code == 303 and r.headers["location"] == "/portal/login", (r.status_code, r.headers))
    r = tailnet.get("/portal/gate/code_server/api/data")
    check("not signed in: a program is refused", r.status_code == 401, r.status_code)
    r = tailnet.post("/portal/gate/code_server/login", data={"password": "the service's own"})
    check("not signed in: the service's own login cannot be reached from the tailnet", r.status_code == 401, r.status_code)
    check("not signed in: nothing reached the service", svc.seen == [], svc.seen)
    try:
        with tailnet.websocket_connect("/portal/gate/ws/socket") as ws:
            ws.send_text("hello")
            ws.receive_text()
        check("not signed in: no websocket", False)
    except Exception:  # noqa: BLE001 -- the gate closes it
        check("not signed in: no websocket", echo.origins == [], echo.origins)
    r = tailnet.get("/portal/gate/code_server/portal/login", headers=html)
    check("the Portal's sign-in page is served under the service's own name", r.status_code == 200
          and r.text == "the Portal's sign-in page", r.text)
    r = tailnet.get("/portal/gate/code_server/login?e=1", headers=html)
    check("after a wrong password the Portal's page says why, not the service's", r.text == "the Portal's sign-in page", r.text)

    tailnet.cookies.set("mios_portal", "guest")
    r = tailnet.get("/portal/gate/code_server/", headers=html)
    check("signed in as someone who may not use the Portal: refused", r.status_code == 403 and svc.seen == [], r.status_code)

    tailnet.cookies.set("mios_portal", "owner")
    tailnet.cookies.set("other", "kept")
    r = tailnet.get("/portal/gate/code_server/some/path?x=1", headers={**html, "Origin": "http://mios-b550.example:8900",
                                                                       "X-Forwarded-For": "100.64.0.9"})
    path, headers = svc.seen[-1] if svc.seen else ("", {})
    check("signed in with the second factor: the request reaches the service, path and query as asked",
          r.status_code == 200 and r.text == "<html>the IDE</html>" and path == "/some/path?x=1", (r.status_code, path))
    check("the service never sees the Portal's cookie, and keeps its own", "mios_portal" not in headers.get("cookie", "")
          and "other=kept" in headers.get("cookie", ""), headers.get("cookie"))
    check("the service sees itself as on loopback (Host, Origin) and no forwarding headers",
          headers.get("host") == f"127.0.0.1:{svc.port}" and headers.get("origin") == f"http://127.0.0.1:{svc.port}"
          and "x-forwarded-for" not in headers, headers)
    r = tailnet.get("/portal/gate/code_server/redirect", follow_redirects=False)
    check("a redirect to loopback becomes the service's own path", r.status_code == 302 and r.headers["location"] == "/next",
          r.headers.get("location"))
    r = tailnet.get("/portal/gate/code_server/cookies")
    cookies = r.headers.get_list("set-cookie")
    check("the service can neither set nor clear the Portal's cookie or site data",
          not any("mios_portal" in c for c in cookies) and "clear-site-data" not in r.headers, cookies)
    check("the service's own cookie stays, without a Domain", any(c.startswith("code-server-session=abc") and "Domain" not in c
                                                                  for c in cookies), cookies)
    with tailnet.websocket_connect("/portal/gate/ws/socket", headers={"Origin": "http://testserver"}) as ws:  # its Host
        ws.send_text("hello")
        said = ws.receive_text()
    check("signed in: a websocket reaches the service, with the Origin it knows", said == "echo hello"
          and echo.origins[-1] == f"http://127.0.0.1:{echo.port}", (said, echo.origins))

    r = tailnet.get("/portal/gate/code_server/packed", headers={"Accept-Encoding": "gzip"})
    check("a compressed answer of the service reaches the browser readable", r.status_code == 200
          and r.text == "<html>the IDE</html>", (r.status_code, r.headers.get("content-encoding"), r.content[:20]))
    r = tailnet.get("/portal/gate/code_server/a%23b/c%3Fd%20e?x=%26")
    check("a path keeps its escaped characters on the way to the service", svc.seen[-1][0] == "/a%23b/c%3Fd%20e?x=%26",
          svc.seen[-1][0])

    seen = len(svc.seen)
    r = tailnet.get("/portal/gate/forge_http/", headers=html)
    check("a route that is not behind the Portal is no gate", r.status_code == 404 and len(svc.seen) == seen, r.status_code)
    r = tailnet.get("/portal/gate/code_server/a/%2e%2e/b")
    check("no way out of the service's own paths", r.status_code in (200, 404) and all(".." not in p for p, _ in svc.seen),
          svc.seen[-1:])
    seen, sent = len(svc.seen), []

    async def send(message):
        sent.append(message.get("status"))

    async def receive():
        return {"type": "http.request", "body": b""}
    asyncio.run(served({"type": "http", "method": "GET", "path": "/portal/gate/code_server/", "scheme": "http",
                        "query_string": b"", "headers": [(b"host", b"127.0.0.1:8700"), (b"cookie", b"mios_portal=owner")],
                        "server": ("127.0.0.1", 8700), "client": ("127.0.0.1", 40000)}, receive, send))
    check("on the machine itself the gate does not exist: the service's own login is the machine's",
          404 in sent and len(svc.seen) == seen, sent)


def routes():
    loader = importlib.machinery.SourceFileLoader("mios_tailscale_sync", str(ROOT / "usr/libexec/mios/mios-tailscale-sync"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    sync = importlib.util.module_from_spec(spec)
    loader.exec_module(sync)
    ports, routes_ = VENDOR["ports"], VENDOR["tailscale"]["serve"]["routes"]
    for name in ("code_server", "guacamole"):
        ep, why = sync._render_endpoint(name, routes_[name], ports, "127.0.0.1")
        upstream = ports[routes_[name]["upstream"]]
        check(f"{name}: tailscale serve hands it to the Portal's tailnet listener under its gate",
              ep and ep["target"] == f"http://127.0.0.1:{ports['portal_tailnet']}/portal/gate/{name}", (ep, why))
        check(f"{name}: it still listens at its own port, so every link stays the same", ep and ep["upstream"] == upstream)
        check(f"{name}: the sign-in probes ask the gate, never the service itself",
              ep and ep["probes"] and all(p.startswith(f"http://127.0.0.1:{ports['portal_tailnet']}/portal/gate/{name}/")
                                          for p in ep["probes"]), ep and ep["probes"])
    bad = {**routes_["code_server"], "require_auth": False}
    check("through_portal needs require_auth", sync._render_endpoint("code_server", bad, ports, "127.0.0.1")[0] is None)
    bad = {**routes_["code_server"], "path": "/ide/"}
    check("through_portal covers the whole service (path /)", sync._render_endpoint("code_server", bad, ports, "127.0.0.1")[0] is None)
    plain = {k: v for k, v in routes_["code_server"].items() if k != "through_portal"}
    ep, _ = sync._render_endpoint("code_server", plain, ports, "127.0.0.1")
    check("a route without it proxies to its service as before", ep["target"] == f"http://127.0.0.1:{ports['code_server']}")
    import mios_toml
    view = mios_toml.base_view()
    names = {n for n, r in view["tailscale"]["serve"]["routes"].items() if r.get("through_portal") is True}
    check("the vendor puts exactly code-server and Guacamole behind the Portal", names == {"code_server", "guacamole"}, names)


def upstreams_from_settings():
    import importlib
    fresh = importlib.reload(gate)
    got = fresh.upstreams()
    check("the gate takes its services from the vendor and host settings only",
          got.get("code_server") == ("127.0.0.1", VENDOR["ports"]["code_server"], False)
          and got.get("guacamole") == ("127.0.0.1", VENDOR["ports"]["guacamole_web"], False) and "portal" not in got, got)
    check("a gate path names a route and the service's own path", fresh.split("/portal/gate/code_server/a/b") == ("code_server", "/a/b")
          and fresh.split("/portal/gate/code_server") == ("code_server", "/") and fresh.split("/portal/gate/x/../y") is None
          and fresh.split("/portal/gate/Bad/") is None)


if __name__ == "__main__":
    upstreams_from_settings()
    routes()
    run()
    print("FAILED" if failed else "OK")
    sys.exit(1 if failed else 0)
