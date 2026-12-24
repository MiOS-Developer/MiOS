#!/usr/bin/env python3
# AI-hint: Tests mios-mcp-gateway through the routes and settings mios-tailscale-sync applies to a stand-in tailscale: the real gateway program between an MCP SDK client and stand-in MCP servers on two machines, with a stand-in Portal and, when this tree has it, the real one.
# AI-related: /usr/libexec/mios/mios-mcp-gateway, /usr/libexec/mios/mios-tailscale-sync, tools/lib/miosd.sh, usr/share/mios/mios.toml, /usr/lib/mios/agent-pipe/test_mios_portal.py
# AI-functions: sync, serve, Tailnet, Machine, GatewayCase, TestGateway, Device, TestOneSignIn, TestRemoteAgentControl
"""WHEN a request reaches https://ai.<tailnet>/mcp THE SYSTEM SHALL serve it only for a person the Portal names."""
import asyncio
import contextlib
import importlib.util
import json
import logging
import os
import posixpath
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parents[3]
SSOT = ROOT / "usr/share/mios/mios.toml"
PIPE = ROOT / "usr/lib/mios/agent-pipe"
# The folder usr/libexec/mios/mcp next to this file is not the SDK: it has no origin.
if getattr(importlib.util.find_spec("mcp"), "origin", None) is None:
    python = tomllib.loads(SSOT.read_text())["mcp"]["python"]
    if python == sys.executable or not os.access(python, os.X_OK):  # both can link to the same file
        raise SystemExit("the MCP SDK ([mcp].python) is required")
    os.execv(python, [python, *sys.argv])

import httpx2  # noqa: E402
import uvicorn  # noqa: E402
from mcp import types  # noqa: E402
from mcp.client import Client  # noqa: E402
from mcp.client.auth import OAuthClientProvider  # noqa: E402
from mcp.client.streamable_http import streamable_http_client  # noqa: E402
from mcp.server import Server  # noqa: E402
from mcp.shared.auth import AuthorizationCodeResult, OAuthClientMetadata  # noqa: E402
from starlette.applications import Starlette  # noqa: E402
from starlette.responses import JSONResponse, StreamingResponse  # noqa: E402
from starlette.routing import Route  # noqa: E402

logging.getLogger("asyncio").setLevel(logging.ERROR)
SUFFIX = "tail0000.ts.net"
HOST = f"ai.{SUFFIX}"
FORGED = {"Tailscale-User-Login": "owner@example.com", "X-Forwarded-User": "owner", "X-Remote-User": "owner",
          "X-Forwarded-For": "127.0.0.1", "Forwarded": "for=127.0.0.1", "X-MiOS-User": "owner"}


TAILSCALE = """#!/bin/sh
case "$*" in
  "status --json") cat status.json ;;
  "serve status --json"|"debug prefs") echo "{}" ;;
  *) echo "$*" >>applied ;;
esac
"""
PORTAL_HOME = Path("/etc/mios/mios.d/66-portal-home.toml")


def sync(folder, service, ports, **settings):
    """{path: target} of the HTTPS routes mios-tailscale-sync gives `tailscale serve` for the bare name of `service`,
    the one service this machine then offers. It writes the gateway's settings to folder/settings.json."""
    # The sync removes this file, whose place no setting moves, when it was generated for a service that is now off.
    if PORTAL_HOME.exists():
        raise AssertionError(f"{PORTAL_HOME} belongs to this machine: run this test where there is none")
    folder, tailscale = Path(folder), tomllib.loads(SSOT.read_text())["tailscale"]
    host = {f"tailscale.services.{name}.enabled": name == service
            for name, value in tailscale["services"].items() if isinstance(value, dict)}
    host.update({f"tailscale.serve.routes.{name}.enabled": False for name in tailscale["serve"]["routes"]})
    host.update({"tailscale.enabled": False, "tailscale.status.wsl_source": "guest", "units.forge": "/",
                 "desktop.portal.gecko.windows.home_service": "none", "paths.var_tailscale_sync_dir": str(folder),
                 "mcp.gateway.settings": f"{folder}/settings.json"})
    # The last category of [ports.categories] wins over every number of [ports].
    host.update({f"ports.categories.zz.pinned.{name}": port for name, port in {"portal_tailnet": 1, **ports}.items()})
    host.update(settings)
    (folder / "host.toml").write_text("".join(f"{key} = {json.dumps(value)}\n" for key, value in host.items()))
    (folder / "status.json").write_text(json.dumps({"BackendState": "Running", "MagicDNSSuffix": SUFFIX, "Self": {
        "DNSName": f"one.{SUFFIX}.", "HostName": "one", "Tags": tailscale["services"]["host_tags"][:1]}}))
    (folder / "bin").mkdir()
    for name, text in (("tailscale", TAILSCALE), ("systemctl", "#!/bin/sh\n")):
        (folder / "bin" / name).write_text(text)
        (folder / "bin" / name).chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k == "MIOS_MIOSD_BIN"}
    env.update(PATH=f"{folder}/bin:/usr/bin:/bin", MIOS_VENDOR_TOML=str(SSOT), MIOS_VENDOR_TOML_D=f"{folder}/none",
               MIOS_HOST_TOML=f"{folder}/host.toml", MIOS_HOST_TOML_D=f"{folder}/none",
               MIOS_USER_TOML=f"{folder}/none.toml", MIOS_USER_TOML_D=f"{folder}/none")
    done = subprocess.run(["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-tailscale-sync"], cwd=folder, env=env,
                          capture_output=True, text=True, timeout=60)
    if done.returncode == 127:      # no miosd is built; the message names the build command
        raise unittest.SkipTest(done.stderr.strip())
    applied = (folder / "applied").read_text() if (folder / "applied").exists() else ""
    routes = dict(re.findall(rf"^serve --bg --service=svc:{service} --https=443 --set-path=(\S+) (\S+)$", applied, re.M))
    if done.returncode or not routes:
        raise AssertionError(f"mios-tailscale-sync published no route of {service}: {done.stdout}{done.stderr}{applied}")
    return routes


class Tailnet(httpx2.AsyncBaseTransport):
    """`tailscale serve` as tailscaled does it (getServeHandler, serveWebHandler, reverseProxy): the closest mount at
    or above the path is cut off, the target's own path takes its place, and Host and an identity header go along."""

    def __init__(self):
        self.names, self.http = {}, httpx2.AsyncHTTPTransport()

    async def handle_async_request(self, request):
        mounts, path = self.names[request.url.host], request.url.path
        mount, up = path if path in mounts else "", posixpath.normpath(path)
        while not mount:
            mount = next((m for m in (up.rstrip("/") + "/", up) if m in mounts), "")
            up = posixpath.dirname(up)
        target = httpx2.URL(mounts[mount])
        out = target.path.rstrip("/") + path.removeprefix(mount.rstrip("/")) or "/"
        headers = httpx2.Headers(request.headers)
        headers.update({"Tailscale-User-Login": "visitor@example.com", "X-Forwarded-For": "100.101.102.103",
                        "X-Forwarded-Host": request.headers["host"], "X-Forwarded-Proto": "https"})
        return await self.http.handle_async_request(httpx2.Request(
            request.method, target.copy_with(path=out, query=request.url.query), headers=headers,
            stream=request.stream, extensions=request.extensions))


def serve(app):
    """(port, stop) of an ASGI app on loopback."""
    sock = socket.create_server(("127.0.0.1", 0))
    server = uvicorn.Server(uvicorn.Config(app, log_level="critical", timeout_graceful_shutdown=1, lifespan="on"))
    thread = threading.Thread(target=server.run, args=([sock],), daemon=True)
    thread.start()

    def stop():
        server.should_exit = True
        thread.join(10)
        sock.close()
    while not server.started:
        time.sleep(0.02)
    return sock.getsockname()[1], stop


def start(argv, port, log, **env):
    """The running program, once it listens on this port."""
    kept = {k: v for k, v in os.environ.items() if k in ("PATH", "MIOS_NATIVE_BIN_DIR", "MIOS_MIOSD_BIN")}
    process = subprocess.Popen([str(arg) for arg in argv], env={**kept, **env}, stdout=log, stderr=subprocess.STDOUT)
    for _ in range(300):
        with contextlib.suppress(OSError), socket.create_connection(("127.0.0.1", port)):
            return process
        if process.poll() is not None:
            break
        time.sleep(0.05)
    process.kill()
    process.wait()
    raise AssertionError(f"{argv[0]} did not start: " + Path(log.name).read_text())


class Machine:
    """One MiOS machine: MiOS-MCP (an SDK server set up as mios-mcp-server does it), a desktop control stand-in that
    answers with the headers it got, and the gateway program."""

    def __init__(self, name, portal, service="ai", **settings):
        self.name, self.seen, self.bodies, self.stops = name, [], [], {}
        self.mcp, self.stops["mcp"] = serve(self.record(self.control()))
        self.computer, self.stops["computer"] = serve(self.record(Starlette(routes=[
            Route("/mcp", self.desktop, methods=["GET", "POST", "DELETE"])])))
        with socket.create_server(("127.0.0.1", 0)) as free:
            self.port = free.getsockname()[1]
        self.dir = tempfile.TemporaryDirectory(prefix="mios-mcp-gateway-")
        self.log = open(f"{self.dir.name}/log", "w+", encoding="utf-8")
        self.process = start([ROOT / "tools/lib/miosd.sh", "mios-mcp-gateway", f"{self.dir.name}/settings.json"],
                             self.port, self.log, MIOS_PORTS_MCP_GATEWAY=str(self.port))
        try:
            # The sync publishes the gateway only when it asks for a sign-in, which it does without its settings too.
            self.routes = sync(self.dir.name, service, {"mcp_gateway": self.port, "mcp": self.mcp, "agent_pipe": portal},
                               **{"computer_use.server_port": self.computer, "mcp.gateway.service": service, **settings})
        except BaseException:
            self.stop()
            raise

    def control(self):
        async def tools(_ctx, _params):
            return types.ListToolsResult(tools=[types.Tool(name="where", inputSchema={"type": "object"})])

        async def call(_ctx, _params):
            return types.CallToolResult(content=[types.TextContent(type="text", text=self.name)])
        return Server(name="control", on_list_tools=tools, on_call_tool=call).streamable_http_app(
            streamable_http_path="/mcp", json_response=True, stateless_http=False, host="127.0.0.1")

    def record(self, app):
        async def recorded(scope, receive, send):
            if scope["type"] == "http":
                self.seen.append((scope["method"], scope["path"],
                                  {k.decode(): v.decode() for k, v in scope["headers"]}))
            await app(scope, receive, send)
        return recorded

    async def desktop(self, request):
        body = (await request.body()).decode()
        self.bodies.append(body)
        if "wait" in body:
            await asyncio.sleep(30)
        if request.method != "GET" and "stream" not in body:
            return JSONResponse({"got": body}, headers={"Set-Cookie": "planted=1", "Mcp-Session-Id": "d1"})

        async def events():
            yield b"data: first\n\n"
            for _ in range(150):
                await asyncio.sleep(0.2)
                yield b"data: more\n\n"
        return StreamingResponse(events(), media_type="text/event-stream")

    def stop(self):
        self.process.terminate()
        self.process.wait(20)
        for stop in self.stops.values():
            stop()
        self.log.close()
        self.dir.cleanup()


class GatewayCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tailnet = Tailnet()
        self.addAsyncCleanup(self.tailnet.http.aclose)

    def publish(self, machine, name=HOST):
        """This machine now answers for the shared name."""
        self.tailnet.names[name] = machine.routes

    async def ask(self, method="POST", path="/mcp", token="", host=HOST, **headers):
        sent = {"Authorization": f"Bearer {token}"} if token else {}
        sent.update({k.replace("_", "-"): v for k, v in headers.items()})
        async with httpx2.AsyncClient(transport=self.tailnet, timeout=20) as client:
            return await client.request(method, f"https://{host}{path}", headers=sent)

    @contextlib.asynccontextmanager
    async def mcp(self, token, mode="legacy", path="/mcp"):
        async with httpx2.AsyncClient(transport=self.tailnet, timeout=20,
                                      headers={"Authorization": f"Bearer {token}"}) as http:
            async with Client(streamable_http_client(f"https://{HOST}{path}", http_client=http), mode=mode) as client:
                yield client

    async def where(self, token, mode="legacy"):
        async with self.mcp(token, mode) as client:
            return (await client.call_tool("where", {})).content[0].text


class TestGateway(GatewayCase):
    """With a stand-in Portal that answers as the sign-in contract says."""

    async def asyncSetUp(self):
        await super().asyncSetUp()
        # The first three stand for a program that the person allowed to use both services.
        self.tokens = {"owner-token": ("owner", HOST), "guest-token": ("guest", HOST), "friend-token": ("friend", HOST),
                       "tools-token": ("owner", f"{HOST}/mcp"), "desktop-token": ("owner", f"{HOST}/mcp/computer"), "agents-token": ("owner", f"{HOST}/mcp/agents"),
                       "forge-token": ("owner", f"forge.{SUFFIX}"), "portal-session": ("owner", "")}
        self.asked, self.portal_answers = [], True

        async def session(request):
            self.asked.append(dict(request.headers))
            if self.portal_answers is None:
                await asyncio.sleep(30)                     # a database that hangs
            if not self.portal_answers:
                return JSONResponse({"signed_in": False}, 503)
            token = request.headers.get("authorization", "").removeprefix("Bearer ")
            user, service = self.tokens.get(token, ("", ""))
            asked = request.query_params.get("host", "")
            good = bool(user) and asked in ([f"{service}/mcp", f"{service}/mcp/computer", f"{service}/mcp/agents"] if service == HOST else [service])
            return JSONResponse({"signed_in": good, **({"user": user, "admin": user != "friend"} if good else {})},
                                200 if good else 401)
        self.portal, self.stop_portal = serve(Starlette(routes=[Route("/portal/session", session)]))
        self.machines = []
        self.one = self.machine("one")
        self.publish(self.one)

    def machine(self, name, **kwargs):
        self.machines.append(Machine(name, self.portal, **kwargs))
        return self.machines[-1]

    async def asyncTearDown(self):
        for machine in self.machines:
            machine.stop()
        self.stop_portal()

    async def test_anonymous_is_401_on_every_method_and_path(self):
        for path in ("/mcp", "/mcp/", "/mcp/computer", "/mcp/agents", "/mcp/other", "/mcp/.well-known/other"):
            for method in ("GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"):
                for headers in ({}, {"Accept": "text/event-stream", "Mcp-Session-Id": "x"}, FORGED,
                                {"Cookie": "mios_portal=owner-token"}, {"Authorization": "Basic b3duZXI6"}):
                    got = await self.ask(method, path, **headers)
                    self.assertEqual(got.status_code, 401, (method, path, headers))
                    self.assertTrue(got.headers["www-authenticate"].startswith("Bearer resource_metadata="))
        self.assertEqual((self.one.seen, self.asked), ([], []), "an anonymous request got past the gateway")

    async def test_remote_policy_and_resource_bearer_forwarding(self):
        settings = Path(self.one.dir.name) / "settings.json"
        data = json.loads(settings.read_text())
        data["backends"]["/mcp/agents"] = f"http://127.0.0.1:{self.one.computer}/mcp"
        data["remote"] = {"enabled": False, "users": ["owner"]}
        settings.write_text(json.dumps(data))
        self.assertEqual((await self.ask(path="/mcp/agents", token="agents-token")).status_code, 403)
        data["remote"]["enabled"] = True
        settings.write_text(json.dumps(data))
        for token, expected in (("tools-token", 401), ("guest-token", 403), ("agents-token", 200)):
            self.assertEqual((await self.ask(path="/mcp/agents", token=token, **FORGED)).status_code, expected)
        self.assertEqual(len(self.one.seen), 1)
        headers = self.one.seen[0][2]
        self.assertEqual(headers.get("authorization"), "Bearer agents-token")
        self.assertFalse(set(k.lower() for k in FORGED) & set(headers))
        self.one.seen.clear()
        self.assertEqual((await self.ask(path="/mcp/computer", token="desktop-token")).status_code, 200)
        self.assertNotIn("authorization", self.one.seen[0][2])

    async def test_the_refusal_tells_an_mcp_client_where_to_sign_in(self):
        for path in ("/mcp", "/mcp/computer"):
            refusal = await self.ask(path=path)
            address = re.search(r'resource_metadata="([^"]+)"', refusal.headers["www-authenticate"])[1]
            self.assertEqual(address, f"https://{HOST}{path}/.well-known/oauth-protected-resource")
            got = await self.ask("GET", urlsplit(address).path)
            self.assertEqual((got.status_code, got.json()), (200, {
                "resource": f"https://{HOST}{path}", "authorization_servers": [f"https://portal.{SUFFIX}"],
                "bearer_methods_supported": ["header"]}))

    async def test_a_signed_in_person_works_with_old_and_new_clients(self):
        self.assertEqual(await self.where("owner-token"), "one")
        self.assertEqual(await self.where("owner-token", "auto"), "one")
        methods = [method for method, path, _headers in self.one.seen if path == "/mcp"]
        self.assertTrue({"GET", "POST", "DELETE"} <= set(methods), methods)
        self.assertTrue(any("mcp-session-id" in headers for _m, _p, headers in self.one.seen))
        self.assertTrue(any("mcp-protocol-version" in headers for _m, _p, headers in self.one.seen))
        self.assertTrue(all(set(h) <= {"authorization", "host"} for h in self.asked), "the Portal got more than the token")
        self.assertGreaterEqual(len(self.asked), len(methods), "a request did not ask the Portal")

    async def test_a_token_works_on_its_own_host_only_and_until_it_is_revoked(self):
        for token in ("wrong", "forge-token", "portal-session"):
            got = await self.ask(token=token)
            self.assertEqual((got.status_code, 'error="invalid_token"' in got.headers["www-authenticate"]), (401, True), token)
        # The same token at a gateway that answers for another name.
        other = self.machine("other", service="forge", **{"tailscale.services.forge.routes": ["mcp_gateway"]})
        self.publish(other, f"forge.{SUFFIX}")
        self.assertEqual((await self.ask(token="owner-token", host=f"forge.{SUFFIX}")).status_code, 401)
        self.assertEqual((await self.ask(path="/mcp/computer", token="friend-token")).status_code, 403,
                         "signed in, but no administrator")
        self.assertEqual((await self.ask(path="/mcp/computer", token="owner-token")).status_code, 200)
        del self.tokens["owner-token"]                      # expired, or the user was disabled
        self.assertEqual((await self.ask(path="/mcp/computer", token="owner-token")).status_code, 401)
        self.assertEqual([seen[1] for seen in self.one.seen + other.seen], ["/mcp"])

    async def test_a_program_that_may_use_the_tools_cannot_operate_the_desktop(self):
        for token, opens, closed in (("tools-token", "/mcp", "/mcp/computer"), ("desktop-token", "/mcp/computer", "/mcp")):
            self.one.seen.clear()
            for method in ("POST", "GET", "DELETE"):
                for path in (closed, closed + "/"):
                    got = await self.ask(method, path, token)
                    self.assertEqual((got.status_code, 'error="invalid_token"' in got.headers["www-authenticate"]), (401, True))
                    self.assertIn(f'resource_metadata="https://{HOST}{closed}/.well-known', got.headers["www-authenticate"],
                                  "the program must learn how to ask the person for this one")
            self.assertEqual(self.one.seen, [], "a token reached the other service")
            self.assertNotEqual((await self.ask(path=opens, token=token)).status_code, 401)
            self.assertEqual(len(self.one.seen), 1)
        self.assertEqual(await self.where("tools-token"), "one")
        async with httpx2.AsyncClient(transport=self.tailnet, timeout=10) as client, client.stream(
                "GET", f"https://{HOST}/mcp/computer", headers={"Authorization": "Bearer desktop-token"}) as got:
            chunks, began = got.aiter_raw(), time.monotonic()
            while time.monotonic() - began < 5:         # the Portal is asked again for the same service
                self.assertTrue(await anext(chunks))

    async def test_no_answer_from_the_portal_refuses(self):
        self.portal_answers = False
        self.assertEqual((await self.ask(token="owner-token")).status_code, 503)
        self.stop_portal()
        self.assertEqual((await self.ask(token="owner-token")).status_code, 503)
        self.assertEqual(self.one.seen, [])

    async def test_the_mcp_servers_never_see_who_called_or_the_token(self):
        for _ in range(2):      # the second request would carry a cookie the first answer planted
            got = await self.ask(path="/mcp/computer", token="owner-token", Cookie="mios_portal=x", Mios_Without="", **FORGED)
            self.assertNotIn("set-cookie", got.headers)
        for method, path, headers in self.one.seen:
            self.assertEqual((method, path), ("POST", "/mcp"))
            self.assertLessEqual(set(headers), {"host", "accept", "content-type", "content-length", "mios-without"})
            self.assertEqual(headers["mios-without"], "desktop", "a program with the tools' token may operate the desktop")
            self.assertTrue(headers["host"].startswith("127.0.0.1:"))

    async def test_only_the_exact_host_and_origin_are_served(self):
        good = {"Host": f"{HOST}:443"}, {"Origin": f"https://{HOST}"}
        wrong = [(421, {"Host": h}) for h in (f"one.{SUFFIX}", f"x.{HOST}", f"{HOST}.evil.example", f"{HOST}:8443", "127.0.0.1")]
        wrong += [(403, {"Origin": o}) for o in (f"https://portal.{SUFFIX}", f"http://{HOST}", f"https://{HOST}.evil.example", "null")]
        for status, headers in [(200, h) for h in good] + wrong:
            got = await self.ask(path="/mcp/computer", token="owner-token", **headers)
            self.assertEqual(got.status_code, status, headers)
        self.assertEqual(len(self.one.seen), len(good))
        self.assertEqual((await self.ask(path="/mcp/other", token="owner-token")).status_code, 404)

    async def test_a_missing_server_does_not_break_the_other(self):
        self.one.stops.pop("computer")()
        self.assertEqual((await self.ask(path="/mcp/computer", token="owner-token")).status_code, 503)
        self.assertEqual(await self.where("owner-token"), "one")
        self.one.stops.pop("mcp")()
        self.assertEqual((await self.ask(token="owner-token")).status_code, 503)
        self.assertEqual((await self.ask()).status_code, 401, "the probe of the name must keep its sign-in answer")

    async def test_events_arrive_while_the_stream_is_open(self):
        async with httpx2.AsyncClient(transport=self.tailnet, timeout=10) as client, client.stream(
                "GET", f"https://{HOST}/mcp/computer", headers={"Authorization": "Bearer owner-token"}) as got:
            self.assertEqual((got.status_code, got.headers["content-type"].partition(";")[0]), (200, "text/event-stream"))
            self.assertEqual(await anext(got.aiter_raw()), b"data: first\n\n")

    async def start_session(self, token):
        body = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}
        headers = {"Authorization": f"Bearer {token}", "Accept": "application/json, text/event-stream"}
        async with httpx2.AsyncClient(transport=self.tailnet, timeout=20) as client:
            return (await client.post(f"https://{HOST}/mcp", json=body, headers=headers)).headers["mcp-session-id"]

    async def test_a_session_stays_with_its_machine_and_its_user(self):
        session = await self.start_session("owner-token")
        listen = {"Mcp-Session-Id": session, "Accept": "application/json, text/event-stream"}
        reached = len(self.one.seen)
        for method in ("POST", "GET", "DELETE"):            # GET is the event stream
            self.assertEqual((await self.ask(method, token="guest-token", **listen)).status_code, 404, "another user's session")
            self.assertEqual((await self.ask(method, **listen)).status_code, 401, "nobody signed in")
            self.assertEqual((await self.ask(method, "/mcp/computer", "owner-token", **listen)).status_code, 404)
        self.assertEqual(len(self.one.seen), reached, "a stolen session id reached an MCP server")
        two = self.machine("two")
        self.publish(two)                                   # the first machine went away
        for method in ("POST", "GET", "DELETE"):
            got = await self.ask(method, token="owner-token", **listen)
            self.assertEqual((got.status_code, got.json()["error"]["message"]), (404, "Session not found: start a new one"))
        self.assertEqual(two.seen, [], "a session of another machine reached an MCP server")
        self.assertEqual(await self.where("owner-token"), "two", "the same sign-in starts a new session on the new machine")
        self.publish(self.one)
        self.assertEqual((await self.ask("DELETE", token="owner-token", **listen)).status_code, 200)

    async def test_an_open_request_ends_soon_after_the_person_loses_access(self):
        session = (await self.ask(path="/mcp/computer", token="owner-token")).headers["mcp-session-id"]
        headers = {"Authorization": "Bearer owner-token", "Mcp-Session-Id": session}
        settings = Path(self.one.dir.name, "settings.json")
        hosted = settings.read_text()
        events = {"logged out": lambda: self.tokens.pop("owner-token"),
                  "switched off": lambda: self.tokens.update({"owner-token": ("friend", HOST)}),
                  "the database is down": lambda: setattr(self, "portal_answers", False),
                  "the database hangs": lambda: setattr(self, "portal_answers", None),
                  "another machine took over": lambda: settings.write_text(hosted.replace('"hosted": true', '"hosted": false'))}
        for method, body in (("GET", ""), ("POST", '{"id": 7, "method": "stream"}'), ("POST", '{"id": 8, "method": "wait"}')):
            for label, event in events.items():
                self.tokens["owner-token"], self.portal_answers = ("owner", HOST), True
                settings.write_text(hosted)
                self.one.bodies.clear()
                async with httpx2.AsyncClient(transport=self.tailnet, timeout=20) as client:
                    if "wait" in body:                      # a tool that has not answered yet
                        asyncio.get_running_loop().call_later(0.5, event)
                        began = time.monotonic()
                        got = await client.request(method, f"https://{HOST}/mcp/computer", headers=headers, content=body)
                        self.assertEqual(got.status_code, 401)
                    else:
                        async with client.stream(method, f"https://{HOST}/mcp/computer", headers=headers, content=body) as got:
                            chunks = got.aiter_raw()
                            self.assertEqual(await anext(chunks), b"data: first\n\n")
                            event()
                            began = time.monotonic()
                            async for _chunk in chunks:
                                self.assertLess(time.monotonic() - began, 5, (method, label))
                self.assertLess(time.monotonic() - began, 5.5, (method, label))
                if method == "POST":
                    await asyncio.sleep(0.5)                # the server hears of it after the person's stream has ended
                    cancelled = [json.loads(b) for b in self.one.bodies if "notifications/cancelled" in b]
                    self.assertEqual([c["params"]["requestId"] for c in cancelled], [json.loads(body)["id"]], label)

    async def upload(self, pieces, event=None, length=0):
        """A tool call whose body arrives in pieces, half a second apart. event() comes after the first piece. Returns
        the answer's status (0: none), the seconds it took since the event, and how many requests reached the server."""
        session = (await self.ask(path="/mcp/computer", token="owner-token")).headers["mcp-session-id"]
        self.one.seen.clear()
        reader, writer = await asyncio.open_connection("127.0.0.1", self.one.port)
        writer.write((f"POST /mcp/computer HTTP/1.1\r\nHost: {HOST}\r\nAuthorization: Bearer owner-token\r\n"
                      f"Mcp-Session-Id: {session}\r\nContent-Length: {length or len(b''.join(pieces))}\r\n\r\n").encode())
        answer, began = asyncio.create_task(reader.readline()), time.monotonic()
        for number, piece in enumerate(pieces):
            if number == 1 and event:
                event()
                began = time.monotonic()
            writer.write(piece)
            await asyncio.wait({answer}, timeout=0.5)
            if answer.done():
                break
        await asyncio.wait({answer}, timeout=15)
        took, status = time.monotonic() - began, int(answer.result().split()[1]) if answer.done() else 0
        await asyncio.sleep(0.5)                            # a cancel message would follow the answer
        answer.cancel()
        writer.close()
        return status, took, len(self.one.seen)

    async def assert_access_ends(self, pieces):
        for label, event in {"logged out": lambda: self.tokens.pop("owner-token"),
                             "the database hangs": lambda: setattr(self, "portal_answers", None)}.items():
            self.tokens["owner-token"], self.portal_answers = ("owner", HOST), True
            status, took, reached = await self.upload(pieces, event)
            self.assertEqual((status, reached), (401, 0), label)
            self.assertLess(took, 5, label)

    async def test_an_upload_ends_when_the_person_loses_access(self):
        call = b'{"id": 7, "method": "tools/call"}'
        pieces = [call[i:i + 3] for i in range(0, len(call), 3)]        # five seconds
        status, _took, reached = await self.upload(pieces)
        self.assertEqual((status, reached), (200, 1), "a slow upload of a person who may use this")
        await self.assert_access_ends(pieces)

    async def test_access_is_asked_again_right_before_a_request_is_sent_on(self):
        await self.assert_access_ends([b'{"id": 7,', b' "method": "tools/call"}'])     # over before the watch looks

    async def test_an_upload_that_stalls_is_ended(self):
        status, took, reached = await self.upload([b'{"id": 7,'], length=40)
        self.assertEqual((status, reached), (408, 0))
        self.assertLess(took, 12)

    async def test_a_request_may_be_as_long_as_the_mcp_sdk_takes(self):
        longest = b"x" * 4 * 1024 * 1024
        for body, expected in ((longest, (200, 1)), (longest + b"x", (413, 0))):
            status, _took, reached = await self.upload([body])
            self.assertEqual((status, reached), expected)

    async def test_the_log_has_no_credentials(self):
        await self.where("owner-token")
        self.one.stops.pop("computer")()
        for headers in ({}, {"Host": "wrong"}, {"Origin": "null"}):
            await self.ask(path="/mcp/computer?token=owner-token", token="owner-token", Cookie="owner-token", **headers)
        self.one.process.terminate()
        self.one.process.wait(20)
        self.assertNotIn("owner-token", Path(self.one.log.name).read_text())

    async def test_without_its_settings_the_gateway_refuses_everything(self):
        os.unlink(f"{self.one.dir.name}/settings.json")
        self.assertEqual((await self.ask()).status_code, 401)
        self.assertEqual((await self.ask(token="owner-token")).status_code, 421)

    def test_the_shipped_unit_reads_the_settings_the_sync_writes(self):
        data = tomllib.loads(SSOT.read_text())
        unit = data["units"]["mios-mcp-gateway.service"]["Service"]
        self.assertEqual(unit["ExecStart"].split(), [
            "/usr/libexec/mios/mios-mcp-gateway", data["mcp"]["gateway"]["settings"].replace("/run", "%t", 1)])
        self.assertEqual((unit["DynamicUser"], unit["IPAddressDeny"], unit["IPAddressAllow"]), ("yes", "any", "localhost"))


class Device:
    """The person's device: a browser with its cookies, and the MCP program's token store."""

    def __init__(self, tailnet):
        self.browser = httpx2.AsyncClient(transport=tailnet, timeout=20)
        self.back, self.tokens, self.info, self.pages = None, None, None, []

    async def open(self, address):
        page = await self.browser.get(address)
        self.pages.append((page.status_code, page.headers.get("location", "")))
        if page.status_code == 303:         # not signed in: the one login
            login = f"https://portal.{SUFFIX}/portal/login"
            answer = await self.browser.post(login, data={"password": "planted login"})
            address = f"https://portal.{SUFFIX}{answer.headers['location']}"
        self.back = parse_qs(urlsplit((await self.browser.post(address)).headers["location"]).query)

    async def code(self):
        return AuthorizationCodeResult(**{name: self.back[name][0] for name in ("code", "state", "iss")})

    async def get_tokens(self): return self.tokens
    async def set_tokens(self, tokens): self.tokens = tokens
    async def get_client_info(self): return self.info
    async def set_client_info(self, info): self.info = info


@unittest.skipUnless("class _Store" in (PIPE / "test_mios_portal.py").read_text() and importlib.util.find_spec("fastapi"),
                     "needs the Portal's sign-in for other services, and agent-pipe's interpreter")
class TestOneSignIn(GatewayCase):
    """With the real Portal: one login and one question per service, through the standard MCP authorization flow."""

    async def test_one_login_covers_both_names_and_no_token_works_on_another_host(self):
        sys.path.insert(0, str(PIPE))
        import test_mios_portal as live
        with live._LiveAgentPipe() as pipe:
            machines = [Machine(name, pipe.local) for name in ("one", "two")]
            self.addCleanup(lambda: [m.stop() for m in machines])
            self.publish(machines[0])
            with tempfile.TemporaryDirectory() as folder:
                self.tailnet.names[f"portal.{SUFFIX}"] = sync(folder, "portal", {"portal_tailnet": pipe.tailnet})
            device, tokens = Device(self.tailnet), {}
            for path, machine in (("/mcp", machines[0]), ("/mcp/computer", machines[0]), ("/mcp", machines[1])):
                self.publish(machine)
                device.tokens = tokens.get(path)        # the second machine takes the token of the first
                auth = OAuthClientProvider(f"https://{HOST}{path}", OAuthClientMetadata(
                    redirect_uris=["http://127.0.0.1:5999/callback"]), device, device.open, device.code)
                async with httpx2.AsyncClient(transport=self.tailnet, timeout=20, auth=auth) as http:
                    if path == "/mcp":
                        async with Client(streamable_http_client(f"https://{HOST}{path}", http_client=http)) as client:
                            self.assertEqual((await client.call_tool("where", {})).content[0].text, machine.name)
                    else:
                        self.assertEqual((await http.post(f"https://{HOST}{path}", json={})).status_code, 200)
                tokens[path] = device.tokens
            self.assertEqual(device.pages, [(303, "/login"), (200, "")], "a second login, or a question after the takeover")
            token = tokens["/mcp/computer"].access_token
            for path in tokens:
                got = [(await self.ask(path=path, token=tokens[other].access_token)).status_code == 401 for other in tokens]
                self.assertEqual(got, [other != path for other in tokens], f"{path} opened with the other service's token")
            cookies = {c.domain for c in device.browser.cookies.jar}
            self.assertEqual({d.lstrip(".") for d in cookies}, {f"portal.{SUFFIX}"}, "a cookie left the Portal's own name")
            session = "; ".join(f"{c.name}={c.value}" for c in device.browser.cookies.jar)
            value = next(c.value for c in device.browser.cookies.jar if c.name == "__Host-mios_portal")
            self.assertEqual((await self.ask(path="/mcp/computer", token=token)).status_code, 200)
            for label, got in (
                    ("the Portal's cookie at ai", await self.ask(Cookie=session)),
                    ("the Portal's session as a token at ai", await self.ask(token=value)),
                    ("the ai token at the Portal", await self.ask("GET", "/v1", token=token, host=f"portal.{SUFFIX}"))):
                self.assertEqual(got.status_code, 401, label)
            async with httpx2.AsyncClient(transport=self.tailnet, timeout=20) as client, client.stream(
                    "GET", f"https://{HOST}/mcp/computer", headers={"Authorization": f"Bearer {token}"}) as got:
                chunks = got.aiter_raw()
                await anext(chunks)
                pipe.store.run("UPDATE account SET enabled = 0 WHERE name = 'owner'")
                began = time.monotonic()
                async for _chunk in chunks:
                    self.assertLess(time.monotonic() - began, 5, "PostgreSQL switched the person off")
            await device.browser.aclose()


class TestRemoteAgentControl(unittest.IsolatedAsyncioTestCase):
    """Real HTTP SDK, resource-token validation and native relay in a private fixture."""

    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-remote-control-")
        self.addCleanup(self.tmp.cleanup)
        self.directory = Path(self.tmp.name) / "relay"
        # [mcp.agents].binary names one file, so a wrapper starts the built program.
        relay = Path(self.tmp.name) / "mios-agent-relay"
        relay.write_text(f'#!/bin/sh\nexec "{ROOT}/tools/lib/native.sh" mios-agent-relay "$@"\n')
        relay.chmod(0o755)
        self.config = tomllib.loads(SSOT.read_text())["mcp"]["agents"]
        self.config["binary"] = str(relay)
        self.config["remote"].update(enabled=True, users=["owner"], head_agent_id="test-head",
            lanes=[{"name": "one", "agent_id": "test-one", "supervisor": "test-head"},
                   {"name": "two", "agent_id": "test-two", "supervisor": "test-head"}])
        for agent in ("test-head", "test-one", "test-two"):
            self.native("register", agent_id=agent, kind="codex", token="test-fixture-lease-not-a-credential")
        self.portal_requests = []

        async def session(request):
            self.portal_requests.append(request.query_params.get("host"))
            token = request.headers.get("authorization", "").removeprefix("Bearer ")
            user = {"fixture-owner": "owner", "fixture-other": "other"}.get(token)
            valid = bool(user) and request.query_params.get("host") == f"{HOST}/mcp/agents"
            return JSONResponse({"signed_in": valid, "user": user, "admin": True}, 200 if valid else 401)

        portal, stop = serve(Starlette(routes=[Route("/portal/session", session)]))
        self.addCleanup(stop)
        settings = Path(self.tmp.name) / "gateway.json"
        settings.write_text(json.dumps({"host": HOST, "portal": f"http://127.0.0.1:{portal}", "hosted": True}))
        self.url = self.server(settings)

    def server(self, settings):
        """The address of remote control on an MCP server that starts with the present self.config."""
        remote = self.config["remote"]
        lanes = ", ".join("{%s}" % ", ".join(f"{k} = {json.dumps(v)}" for k, v in lane.items()) for lane in remote["lanes"])
        host = Path(self.tmp.name) / "host.toml"
        host.write_text(f'[mcp.gateway]\nsettings = "{settings}"\n[mcp.agents]\nbinary = "{self.config["binary"]}"\n'
                        f'[mcp.agents.remote]\nenabled = {json.dumps(remote["enabled"])}\nusers = {json.dumps(remote["users"])}\n'
                        f'head_agent_id = "{remote["head_agent_id"]}"\nlanes = [{lanes}]\n')
        with socket.create_server(("127.0.0.1", 0)) as free:
            port = free.getsockname()[1]
        log = open(f"{self.tmp.name}/log", "a+", encoding="utf-8")
        self.addCleanup(log.close)
        process = start([ROOT / "tools/lib/native.sh", "mios-agent-relay", "run", "mios-mcp-server", "--http", "--port", port],
                        port, log, HOME=self.tmp.name, MIOS_TOML=str(SSOT), MIOS_HOST_TOML=str(host),
                        MIOS_AGENT_RELAY_STATE=str(self.directory), MIOS_MCP_TOOLS_CACHE=f"{self.tmp.name}/tools")
        self.addCleanup(process.wait, 20)
        self.addCleanup(process.terminate)
        return f"http://127.0.0.1:{port}/mcp/agents"

    def native(self, action, **fields):
        proc = subprocess.run([self.config["binary"], "--state", str(self.directory)],
            input=json.dumps({"action": action, "config": self.config, **fields}),
            text=True, capture_output=True, timeout=10)
        self.assertEqual(proc.returncode, 0, "native fixture command failed")
        reply = json.loads(proc.stdout)
        self.assertTrue(reply["ok"], "native fixture command refused")
        return reply["result"]

    @contextlib.asynccontextmanager
    async def client(self):
        async with httpx2.AsyncClient(headers={"Authorization": "Bearer fixture-owner"}, timeout=10) as http:
            async with Client(streamable_http_client(self.url, http_client=http), mode="legacy") as client:
                yield client

    async def test_http_auth_and_forged_identity(self):
        async with httpx2.AsyncClient() as http:
            for headers, status in (({}, 401), (FORGED, 401),
                    ({"Authorization": "Bearer fixture-invalid"}, 401),
                    ({"Authorization": "Bearer fixture-other", **FORGED}, 403)):
                reply = await http.post(self.url, headers=headers)
                self.assertEqual(reply.status_code, status)
            self.config["remote"]["enabled"] = False
            url = self.server(Path(self.tmp.name) / "gateway.json")
            reply = await http.post(url, headers={"Authorization": "Bearer fixture-owner"})
            self.assertEqual(reply.status_code, 403)

    async def test_catalog_and_unlisted_tool(self):
        async with self.client() as client:
            result = await client.list_tools()
            self.assertEqual({t.name for t in result.tools}, set(self.config["remote"]["tools"]))
            denied = await client.call_tool("execute_command", {"command": "true"})
            self.assertTrue(denied.is_error)
        self.assertTrue(self.portal_requests)
        self.assertEqual(set(self.portal_requests), {f"{HOST}/mcp/agents"})

    async def test_send_reaches_only_selected_lane_and_head(self):
        async with self.client() as client:
            sent = await client.call_tool("lane_send", {"lane": "one", "text": "fixture task", "request_id": "fixture-request"})
            self.assertFalse(sent.is_error, sent.content)
        messages = {}
        for agent in ("test-one", "test-two", "test-head"):
            messages[agent] = self.native("receive", agent_id=agent, token="test-fixture-lease-not-a-credential")["messages"]
        self.assertEqual(len(messages["test-one"]), 1)
        self.assertEqual(messages["test-two"], [])
        self.assertEqual(len(messages["test-head"]), 1)
        self.assertEqual(messages["test-one"][0]["authorization"], "remote-policy")
        envelope = json.loads(messages["test-one"][0]["message"])
        self.assertEqual(envelope["text"], "fixture task")
        self.assertEqual(envelope["agent_id"], "test-one")


if __name__ == "__main__":
    unittest.main()
