# AI-hint: ADR-0033 D1.4, owner 5 December 04:50: code-server and Guacamole are reached from the tailnet only behind the Portal's sign-in with its second factor. tailscale serve hands their routes (through_portal = true) to the Portal's tailnet listener under /portal/gate/<route>; auth.TailnetSignIn asks the sign-in there and then this module passes the request, websockets included, on to the service on loopback, unchanged. Their own logins are then the machine's.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py (TailnetSignIn._gated), usr/libexec/mios/mios-tailscale-sync (_render_endpoint), usr/share/mios/mios.toml [tailscale.serve.routes.code_server] [tailscale.serve.routes.guacamole], tests/test-portal-gate.py
# AI-functions: upstream, split, proxy
"""The Portal in front of a service of this machine that has a login of its own.

A route with through_portal = true still listens on the tailnet at its own port, so every link stays the same, but
tailscale serve gives each request to the Portal as /portal/gate/<route><path>. TailnetSignIn (auth.py) takes the prefix
off and then:
  * the Portal's own sign-in pages (/portal/login, /portal/second-step, /portal/device, ...) are the Portal's, under the
    service's own name, so the Portal's cookie is set for exactly that name (a shared Tailscale name included);
  * everything else needs a Portal session of the owner or an administrator, as the Portal's own pages do: the password
    and, once [security.sign_in] asks for it, the second factor. Then it goes to the service unchanged, and a stream or
    websocket ends within seconds when the session ends.
Requests from this machine itself never come here: the service's own login is the machine's.

Nothing a client sends chooses where a request goes: the route name picks a [tailscale.serve.routes] entry that says
through_portal = true, and its upstream is a [ports] number on [network].loopback."""

from __future__ import annotations

import logging
import re
import time
from contextlib import suppress

log = logging.getLogger("mios-agent-pipe")
PREFIX = "/portal/gate/"
_HOP = frozenset({"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailers",
                  "transfer-encoding", "upgrade", "host", "content-length"})
# The Portal's own cookies never reach the service, and the service can never set or clear them.
_PORTAL_COOKIES = re.compile(r"^(?:__Host-)?mios_(?:portal|device|step|next)$")
_CACHE: dict = {"at": 0.0, "value": {}}


def upstreams() -> dict:
    """{route: (loopback, port, tls)} of the routes that say through_portal = true, from the vendor and host settings.
    {} when they do not load: nothing is passed on then."""
    now = time.monotonic()
    if now - _CACHE["at"] < 10:
        return _CACHE["value"]
    import mios_toml
    out = {}
    try:
        view = mios_toml.base_view()
        loop = str((view.get("network") or {}).get("loopback") or "")
        ports = view.get("ports") or {}
        routes = ((view.get("tailscale") or {}).get("serve") or {}).get("routes") or {}
        for name, r in routes.items():
            if isinstance(r, dict) and r.get("through_portal") is True and r.get("proto") == "https":
                port = ports.get(str(r.get("upstream", "")))
                if isinstance(port, int) and not isinstance(port, bool) and 0 < port < 65536 and loop:
                    out[name] = (loop, port, r.get("tls") is True)
    except Exception as exc:  # noqa: BLE001 -- settings that do not load gate nothing
        log.error("gate: the routes behind the Portal do not load (%s); nothing is passed on", type(exc).__name__)
        out = {}
    _CACHE.update(at=now, value=out)
    return out


def split(path: str):
    """(route, the service's own path) of a gate path, or None."""
    if not path.startswith(PREFIX):
        return None
    name, slash, rest = path[len(PREFIX):].partition("/")
    if not re.fullmatch(r"[a-z0-9_]+", name):
        return None
    rest = slash + rest or "/"
    if "\x00" in rest or "\\" in rest or ".." in rest.split("/"):
        return None
    return name, rest


def _headers(scope, host, scheme):
    """The client's headers for the service: no hop-by-hop ones, no Portal cookie, no forwarding headers, and Host and
    Origin as the service on loopback sees itself (code-server refuses a websocket whose Origin is another host)."""
    out = []
    for raw_k, raw_v in scope.get("headers") or []:
        k = raw_k.decode("latin-1").lower()
        if k in _HOP or k.startswith(("x-forwarded-", "tailscale-")) or k == "forwarded":
            continue
        if k == "cookie":
            kept = [c.strip() for c in raw_v.decode("latin-1").split(";")
                    if c.strip() and not _PORTAL_COOKIES.match(c.split("=", 1)[0].strip())]
            if kept:
                out.append(("cookie", "; ".join(kept)))
            continue
        if k == "origin":
            out.append(("origin", f"{scheme}://{host}"))
            continue
        if k.startswith("sec-websocket-"):
            continue                # the websocket library makes its own handshake
        out.append((k, raw_v.decode("latin-1")))
    out.append(("host", host))
    return out


def _answer_headers(items, host):
    """The service's answer headers for the browser: an address of loopback becomes the service's own path, and no
    Portal cookie can be set or cleared, nor the Portal's site data."""
    out = []
    for k, v in items:
        kl = k.lower()
        if kl in _HOP or kl in ("clear-site-data", "service-worker-allowed"):
            continue                # Content-Encoding stays: the body goes on as the service sent it (aiter_raw)
        if kl == "location":
            v = re.sub(rf"^https?://{re.escape(host)}(?=/|$)", "", v) or "/"
        elif kl == "set-cookie":
            if _PORTAL_COOKIES.match(v.split("=", 1)[0].strip()):
                continue
            v = "; ".join(p for p in v.split(";") if not p.strip().lower().startswith("domain="))
        out.append((k.encode("latin-1"), v.encode("latin-1")))
    return out


async def proxy(scope, receive, send, target):
    """Pass one request (or websocket) on to target = (loopback, port, tls), as the person's browser sent it."""
    loop, port, tls = target
    host = f"[{loop}]:{port}" if ":" in loop else f"{loop}:{port}"
    scheme = "https" if tls else "http"
    query = scope.get("query_string") or b""
    # The path as the browser escaped it: a decoded %23 or %3F would end the path at a fragment or a query.
    path = (scope.get("raw_path") or scope["path"].encode()).decode("latin-1")
    url = f"{scheme}://{host}{path}" + (f"?{query.decode('latin-1')}" if query else "")
    if scope["type"] == "websocket":
        return await _websocket(scope, receive, send, ("wss" if tls else "ws") + url[len(scheme):], host, scheme)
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
    client = httpx.AsyncClient(verify=False if tls else True, timeout=httpx.Timeout(30.0, read=None),  # noqa: S501 -- loopback
                               follow_redirects=False)
    try:
        request = client.build_request(scope["method"], url, headers=_headers(scope, host, scheme), content=body())
        try:
            answer = await client.send(request, stream=True)
        except httpx.HTTPError as exc:
            log.warning("gate: %s:%s does not answer (%s)", loop, port, type(exc).__name__)
            await send({"type": "http.response.start", "status": 502, "headers": [(b"content-type", b"text/plain")]})
            await send({"type": "http.response.body", "body": b"The service does not answer.\n"})
            return
        try:
            await send({"type": "http.response.start", "status": answer.status_code,
                        "headers": _answer_headers(answer.headers.multi_items(), host)})
            async for chunk in answer.aiter_raw():
                await send({"type": "http.response.body", "body": chunk, "more_body": True})
            await send({"type": "http.response.body", "body": b""})
        finally:
            await answer.aclose()
    finally:
        await client.aclose()


async def _websocket(scope, receive, send, url, host, scheme):
    import websockets
    from starlette.websockets import WebSocket
    from mios_pipe.routing.portal_proxy import bridge_ws
    ws = WebSocket(scope, receive, send)
    asked = [p.strip() for p in dict(scope.get("headers") or []).get(b"sec-websocket-protocol", b"").decode(
        "latin-1").split(",") if p.strip()]
    headers = [(k, v) for k, v in _headers(scope, host, scheme) if k not in ("host", "user-agent")]
    try:
        upstream = await websockets.connect(url, additional_headers=headers, subprotocols=asked or None,
                                            max_size=None, open_timeout=10,
                                            **({"ssl": _insecure()} if url.startswith("wss:") else {}))
    except Exception as exc:  # noqa: BLE001 -- the service refused or does not answer
        log.warning("gate: websocket to %s refused (%s)", host, type(exc).__name__)
        with suppress(Exception):
            await ws.close(code=1011)
        return
    await ws.accept(subprotocol=upstream.subprotocol)
    await bridge_ws(ws, upstream)


def _insecure():
    import ssl
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname, ctx.verify_mode = False, ssl.CERT_NONE      # the service's own certificate, on loopback
    return ctx

