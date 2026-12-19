# AI-hint: The per-person MiOS Portal ([desktop.portal.person]). A signed-in person who is not an administrator gets the whole Portal (apps, terminals, agents, settings) from a Portal process that runs as their OWN Linux account (mios-portal-person@<name>.service, socket-activated on a private socket only they and the owner's Portal process may open), so the kernel, not the Portal, keeps them to their own rights and files. The owner's Portal (auth.TailnetSignIn) checks the sign-in and forwards the request (HTTP and websocket) to that socket; the person's Portal (PersonGate) admits only its own account and the owner's Portal process, by SO_PEERCRED, and signs every request in as its own account. Its web terminal is the person's own ttyd (mios-ttyd-person@<name>.service). mios-account-sync starts and stops each person's socket.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/auth.py (TailnetSignIn._gate, person_home), /usr/lib/mios/agent-pipe/server.py (main), /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_terminal_socket), /usr/lib/systemd/system/mios-portal-person@.socket, /usr/lib/systemd/system/mios-portal-person@.service, /usr/lib/systemd/system/mios-ttyd-person@.service, /usr/libexec/mios/mios-ttyd-launch, /usr/libexec/mios/mios-account-sync, /usr/share/mios/mios.toml [desktop.portal.person], /usr/lib/mios/agent-pipe/test_mios_portal_person.py
# AI-functions: settings, person_mode, own_name, socket_for, forward_for, terminal_socket, visible, nav, pins, Forward, doors, PersonGate, guard_protocol, person_home

"""The per-person Portal: one Portal process per person, running as that person.

The owner's Portal runs as the service account and acts with the owner's rights, so a person who is not an
administrator never gets its pages (auth._operates). Instead each person has a Portal of their own, the same program,
started by systemd as their Linux account. The owner's Portal still does the sign-in and the device check, and only
forwards; whatever the person's Portal does, it does with the person's rights."""

from __future__ import annotations

import asyncio
import html
import json
import os
from mios_pipe.kernel.config import env_str
import pwd
import re
import socket
from contextlib import suppress
from typing import Any

PERSON_ENV = "MIOS_PORTAL_PERSON"         # set by mios-portal-person@.service: this process is a person's Portal
_NAME = re.compile(r"[a-z_][a-z0-9_-]{0,31}")
# Hop-by-hop headers (RFC 9110 7.6.1) and those a websocket handshake makes anew.
_HOP = frozenset({b"connection", b"keep-alive", b"proxy-authenticate", b"proxy-authorization", b"te", b"trailer",
                  b"transfer-encoding", b"upgrade", b"host", b"sec-websocket-key", b"sec-websocket-version",
                  b"sec-websocket-extensions", b"sec-websocket-accept", b"sec-websocket-protocol"})


def settings() -> dict:
    """[desktop.portal.person] from the layered mios.toml; {} when it is missing or switched off."""
    from mios_pipe.kernel.config import _toml_section
    cfg = (((_toml_section("desktop") or {}).get("portal") or {}).get("person")) or {}
    return cfg if isinstance(cfg, dict) and cfg.get("enable") is True else {}


def person_mode() -> bool:
    """Whether this process is a person's Portal (mios-portal-person@.service sets PERSON_ENV)."""
    return env_str(PERSON_ENV) == "1"


def own_name() -> str:
    """The login of the account this process runs as."""
    return pwd.getpwuid(os.getuid()).pw_name


def _path(template: Any, user: str, variant: str = "") -> str:
    path = str(template or "").replace("{user}", user).replace("{variant}", variant)
    return path if path.startswith("/") and "{" not in path and ".." not in path.split("/") else ""


def socket_for(session: dict, cfg: dict | None = None) -> str:
    """The socket of this signed-in person's own Portal, or "" when they have none here: the per-person Portal is off,
    the person is an administrator (they use the owner's Portal), the login database gives them no "portal", this
    machine has no Linux login of that name with that number, or the socket does not exist (mios-account-sync has not
    started it). "" keeps the list page (auth.person_home)."""
    cfg = settings() if cfg is None else cfg
    name = str((session or {}).get("username") or "")
    if not cfg or not _NAME.fullmatch(name) or (session or {}).get("is_admin"):
        return ""
    if "portal" not in ((session.get("meta") or {}).get("services") or ()):
        return ""
    try:
        if pwd.getpwnam(name).pw_uid != session.get("uid"):
            return ""
    except KeyError:
        return ""
    path = _path(cfg.get("socket"), name)
    return path if path and os.path.exists(path) else ""


def forward_for(conn, scope: dict, session: dict, signed_in) -> tuple | None:
    """(still, app) for auth.TailnetSignIn._while_signed_in when this signed-in person has a Portal of their own here:
    app forwards to it; still holds while the same login does (signed_in: auth._signed_in). None: the list page."""
    path = socket_for(session)
    if not path:
        return None

    async def still():
        again = await signed_in(conn)
        return None if again is None else bool(again) and again.get("id") == session.get("id")
    scope["mios_portal_username"] = session.get("username")
    return still, Forward(path)


def terminal_socket(variant: str) -> str:
    """In a person's Portal: the socket of the person's own web terminal ([desktop.portal.person].terminal_socket),
    never the owner's. Elsewhere "" (the owner's [ttyd].socket applies)."""
    if not person_mode():
        return ""
    cfg = settings()
    return _path(cfg.get("terminal_socket"), own_name(), variant) or "/nonexistent"   # never fall back to the owner's


def visible(services: list[dict]) -> list[dict]:
    """The Portal's apps and terminals a person's Portal shows and proxies: only the containers
    [desktop.portal.person].apps names and the person's own terminals ([desktop.portal.person].terminals). Everything
    else (Cockpit, Code Server, the owner's admin tools) stays the owner's. Elsewhere the list as it is."""
    if not person_mode():
        return services
    cfg = settings()
    apps = {str(a) for a in cfg.get("apps") or ()}
    try:
        import mios_toml
        ports = mios_toml.section(mios_toml.load_merged(), "ports")
    except Exception:  # noqa: BLE001 -- no ports: no terminal
        ports = {}
    terminals = {int(ports[f"ttyd_{v}"]) for v in cfg.get("terminals") or () if str(ports.get(f"ttyd_{v}", "")).isdigit()}
    return [s for s in services if (s.get("kind") == "terminal" and int(s["port"]) in terminals)
            or (s.get("kind") != "terminal" and s.get("container_name") in apps)]


def nav(pages: list[dict]) -> list[dict]:
    """In a person's Portal: only the sidebar pages [desktop.portal.person].nav names, each listing only its services
    the person may open ([desktop.portal.person].services, [ports] keys). The owner's System pages (containers,
    storage, accounts, updates) are left out: they run as the person and would only fail. Elsewhere the list as it is."""
    if not person_mode():
        return pages
    cfg = settings()
    keep, open_ = {str(p) for p in cfg.get("nav") or ()}, {str(s) for s in cfg.get("services") or ()}
    return [{**p, "cockpit": "", "services": [s for s in p.get("services") or () if s in open_]}
            for p in pages if p.get("id") in keep]


def pins(keys: list[str]) -> list[str]:
    """In a person's Portal: the default pins, without a service the person may not open."""
    if not person_mode():
        return keys
    allowed = {str(s) for s in settings().get("services") or ()}
    return [k for k in keys if k in allowed]


def _forward_headers(scope: dict) -> list[tuple[bytes, bytes]]:
    """The request's headers without hop-by-hop ones, the Portal's login (cookie and bearer) and any X-Forwarded-*
    the browser sent. The person's Portal never sees the login token."""
    from mios_pipe.routing import portal
    secret = {portal.PORTAL_COOKIE, f"__Host-{portal.PORTAL_COOKIE}"}
    out = []
    for name, value in scope.get("headers") or ():
        name = name.lower()
        if name in _HOP or name == b"authorization" or name.startswith(b"x-forwarded-"):
            continue
        if name == b"cookie":
            kept = [c for c in value.decode("latin-1").split(";")
                    if c.strip() and c.strip().partition("=")[0] not in secret]
            if not kept:
                continue
            value = ";".join(kept).strip().encode("latin-1")
        out.append((name, value))
    host = dict(scope.get("headers") or ()).get(b"host", b"localhost")
    out += [(b"x-forwarded-host", host), (b"x-forwarded-proto", {"wss": b"https", "ws": b"http"}.get(
        scope.get("scheme", "http"), str(scope.get("scheme", "http")).encode()))]
    return out


class Forward:
    """ASGI app: the request, as it came, to the person's own Portal (or another service, `what`) on its unix socket."""

    def __init__(self, path: str, what: str = "your Portal"):
        self.path, self.what = path, what

    async def __call__(self, scope, receive, send):
        if scope["type"] == "websocket":
            return await self._websocket(scope, receive, send)
        return await self._http(scope, receive, send)

    @staticmethod
    def _target(scope) -> str:
        path = (scope.get("raw_path") or scope["path"].encode()).decode("latin-1")
        query = (scope.get("query_string") or b"").decode("latin-1")
        return path + ("?" + query if query else "")

    async def _http(self, scope, receive, send):
        import httpx

        async def body():
            while True:
                message = await receive()
                if message["type"] == "http.disconnect":
                    return
                if message.get("body"):
                    yield message["body"]
                if not message.get("more_body"):
                    return
        transport = httpx.AsyncHTTPTransport(uds=self.path)
        async with httpx.AsyncClient(transport=transport, timeout=httpx.Timeout(30.0, read=None)) as client:
            try:
                request = client.build_request(scope["method"], "http://person-portal" + self._target(scope),
                                               headers=_forward_headers(scope),
                                               content=body() if scope["method"] not in ("GET", "HEAD") else None)
                response = await client.send(request, stream=True)
            except (httpx.HTTPError, OSError):
                return await _unavailable(scope, send, self.what)
            try:
                headers = [(k.lower(), v) for k, v in response.headers.raw if k.lower() not in _HOP]
                await send({"type": "http.response.start", "status": response.status_code, "headers": headers})
                async for chunk in response.aiter_raw():
                    await send({"type": "http.response.body", "body": chunk, "more_body": True})
                await send({"type": "http.response.body", "body": b"", "more_body": False})
            finally:
                await response.aclose()

    async def _websocket(self, scope, receive, send):
        import websockets
        if (await receive())["type"] != "websocket.connect":
            return
        asked = [p.strip() for p in dict(scope.get("headers") or ()).get(b"sec-websocket-protocol", b"").decode(
            "latin-1").split(",") if p.strip()]
        headers = [(k.decode("latin-1"), v.decode("latin-1")) for k, v in _forward_headers(scope)
                   if k not in (b"origin",)]
        try:
            upstream = await websockets.unix_connect(self.path, "ws://person-portal" + self._target(scope),
                                                     additional_headers=headers, subprotocols=asked or None,
                                                     max_size=None, open_timeout=10, compression=None)
        except Exception as exc:  # noqa: BLE001 -- it is not there: the browser sees a refused socket
            import logging
            logging.getLogger("mios-agent-pipe").warning("%s: websocket %s: %r", self.what, scope["path"], exc)
            return await send({"type": "websocket.close", "code": 1011})
        await send({"type": "websocket.accept", "subprotocol": upstream.subprotocol})

        async def browser_to_portal():
            while True:
                message = await receive()
                if message["type"] == "websocket.disconnect":
                    return
                data = message.get("bytes") if message.get("bytes") is not None else message.get("text")
                if data is not None:
                    await upstream.send(data)

        async def portal_to_browser():
            with suppress(websockets.ConnectionClosed):
                async for data in upstream:
                    await send({"type": "websocket.send", **({"bytes": data} if isinstance(data, bytes) else {"text": data})})
            with suppress(Exception):
                await send({"type": "websocket.close", "code": upstream.close_code or 1000})
        tasks = [asyncio.ensure_future(browser_to_portal()), asyncio.ensure_future(portal_to_browser())]
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in tasks:
                task.cancel()
            with suppress(Exception):
                await upstream.close()


async def _unavailable(scope, send, what):
    text = f"{what} is starting or not available; try again in a moment"
    page = b"text/html" in dict(scope.get("headers") or ()).get(b"accept", b"")
    body = (f'<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width">'
            f'<meta http-equiv="refresh" content="5"><title>MiOS</title><p>{html.escape(text[0].upper() + text[1:])}.</p>'
            if page else json.dumps({"error": text})).encode()
    await send({"type": "http.response.start", "status": 503, "headers": [
        (b"content-type", b"text/html; charset=utf-8" if page else b"application/json"), (b"retry-after", b"2"),
        (b"cache-control", b"no-store")]})
    await send({"type": "http.response.body", "body": body})


def doors() -> dict:
    """{port: app} of auth.TailnetSignIn: the IDE ([ide]) has no login of its own. It listens only on a socket of the
    operator that this process may open ([ide].web_dir), and [ports].code_server (mios-ide-web.socket) leads to it."""
    from mios_pipe.kernel.config import _toml_section
    ide = _toml_section("ide") or {}
    port = env_str("MIOS_PORTS_CODE_SERVER", "") or str((_toml_section("ports") or {}).get("code_server") or "")
    if ide.get("enabled") is not True or not port.isdigit() or not str(ide.get("web_dir") or "").startswith("/"):
        return {}
    return {int(port): Forward(os.path.join(ide["web_dir"], "code-server.sock"), "the IDE")}


def _allowed_uids(cfg: dict) -> frozenset[int]:
    """This person, and the account of the owner's Portal ([desktop.portal.person].front_user): no one else."""
    uids = {os.getuid()}
    with suppress(KeyError):
        uids.add(pwd.getpwnam(str(cfg.get("front_user") or "")).pw_uid)
    return frozenset(uids)


class PersonGate:
    """Outermost ASGI app of a person's Portal: it listens only on its unix socket (guard_protocol refuses every other
    account there), and every request it serves is signed in as this process's own account."""

    def __init__(self, app):
        self.app, self.name = app, own_name()

    async def __call__(self, scope, receive, send):
        if scope["type"] == "lifespan":
            return await self.app(scope, receive, send)
        if scope.get("server") and scope["server"][1] is not None:      # TCP: a person's Portal has no port
            if scope["type"] == "http":
                await send({"type": "http.response.start", "status": 403, "headers": []})
                return await send({"type": "http.response.body", "body": b""})
            return await send({"type": "websocket.close", "code": 1008})
        if scope["type"] == "http" and scope["path"] == "/portal/session":      # who is signed in: this person, never an admin
            body = json.dumps({"signed_in": True, "user": self.name, "admin": False}).encode()
            await send({"type": "http.response.start", "status": 200, "headers": [
                (b"content-type", b"application/json"), (b"cache-control", b"no-store")]})
            return await send({"type": "http.response.body", "body": body})
        scope = {**scope, "mios_tailnet": True, "mios_signed_in": True, "mios_portal_username": self.name,
                 "mios_person": self.name}
        return await self.app(scope, receive, send)


def guard_protocol(base: Any, cfg: dict | None = None) -> Any:
    """The uvicorn HTTP protocol of a person's Portal: a connection whose peer (SO_PEERCRED) is neither this person nor
    the owner's Portal process is closed before a byte is read, websockets included (they start on this connection)."""
    allowed = _allowed_uids(settings() if cfg is None else cfg)
    if isinstance(base, str):
        from uvicorn.protocols.http.h11_impl import H11Protocol as base

    class _Guarded(base):
        def connection_made(self, transport):
            sock = transport.get_extra_info("socket")
            uid = None
            if sock is not None and getattr(sock, "family", None) == socket.AF_UNIX:
                with suppress(OSError):
                    import struct
                    creds = sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
                    uid = struct.unpack("3i", creds)[1]
            super().connection_made(transport)
            if uid not in allowed:
                transport.close()
    return _Guarded


def person_home(session, host_header, status=403):
    """Without a Portal of their own (socket_for gives ""): the page of a signed-in person who is not an administrator: the [tailscale.services] names account.meta gives them
    ([users.<name>].services), each at <name>.<MagicDNS suffix>. Wording and how each name opens: [desktop.portal.person_home]."""
    from mios_pipe.auth import _page
    from mios_pipe.kernel.config import _toml_section
    from mios_pipe.routing import portal_home
    cfg = ((_toml_section("desktop") or {}).get("portal") or {}).get("person_home") or {}
    ways = cfg.get("services") or {}
    user = str(session.get("username") or "")
    suffix = next((x for x in sorted(portal_home.mesh_suffixes(host_header)) if not x.startswith("=")), "")
    skip = set(cfg.get("skip") or ())
    names = [str(n) for n in ((session.get("meta") or {}).get("services") or []) if str(n) not in skip]
    rows = []
    for name in names:
        way = ways.get(name) or {}
        label = html.escape(str(way.get("label") or name))
        address = f"{name}.{suffix}" if suffix else name
        if suffix and str(way.get("scheme") or "https") == "https":
            rows.append(f'<li><a href="https://{html.escape(address)}/">{label}</a></li>')
        else:
            rows.append(f"<li>{label}: <code>{html.escape(address)}</code></li>")
    text = lambda key: html.escape(str(cfg.get(key) or "").replace("{user}", user))     # noqa: E731
    body = (f"<h1>{text('title')}</h1><p>{text('intro')}</p><ul>{''.join(rows)}</ul>" if rows else
            f"<h1>{text('title')}</h1><p>{text('none')}</p>")
    return _page(f"{body}<p>{text('note')}</p><p><a href=\"/portal/logout\">{text('sign_out')}</a></p>", status)
