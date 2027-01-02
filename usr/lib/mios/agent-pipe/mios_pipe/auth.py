# AI-hint: Extracted module for auth.py.
"""Auth and Usage Middleware."""

from __future__ import annotations

import asyncio
import base64
import functools
import hashlib
import hmac
import html
import ipaddress
import json
import re
import secrets
import socket
import time
import uuid
from contextlib import suppress
from urllib.parse import parse_qsl, urlencode, urlsplit

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response
from starlette.requests import HTTPConnection

from mios_pipe import shared_login
from mios_pipe.access import authn
from mios_pipe.routing import portal_person
from mios_pipe.routing.portal_person import person_home  # noqa: F401 -- auth.person_home, its old home

_loads_lenient = None
_usage_estimate = None
_council_mode_var = None
_API_REQUIRE_AUTH = False
_AUTH_OPEN_PATHS = ()
_AUTH_GATED_PREFIXES = ()
_check_inbound_principal = None

def configure(*, loads_lenient=None, usage_estimate=None, council_mode_var=None,
              api_require_auth=None, auth_open_paths=None, auth_gated_prefixes=None,
              check_inbound_principal=None):
    global _loads_lenient, _usage_estimate, _council_mode_var, _API_REQUIRE_AUTH
    global _AUTH_OPEN_PATHS, _AUTH_GATED_PREFIXES, _check_inbound_principal
    if loads_lenient is not None: _loads_lenient = loads_lenient
    if usage_estimate is not None: _usage_estimate = usage_estimate
    if council_mode_var is not None: _council_mode_var = council_mode_var
    if api_require_auth is not None: _API_REQUIRE_AUTH = api_require_auth
    if auth_open_paths is not None: _AUTH_OPEN_PATHS = auth_open_paths
    if auth_gated_prefixes is not None: _AUTH_GATED_PREFIXES = auth_gated_prefixes
    if check_inbound_principal is not None: _check_inbound_principal = check_inbound_principal

async def usage_completeness_mw(request, call_next):
    """Tier-0 conformance: guarantee EVERY non-streaming /v1/chat/completions JSON
    response carries a `usage` object."""
    response = await call_next(request)
    if (request.url.path != "/v1/chat/completions"
            or "application/json" not in response.headers.get("content-type", "")):
        return response
    body = b""
    try:
        async for chunk in response.body_iterator:
            body += chunk
    except Exception:
        return response
    out = body
    try:
        data = _loads_lenient(body.decode("utf-8", "replace")) if _loads_lenient else None
        if isinstance(data, dict) and data.get("object") == "chat.completion":
            _changed = False
            from mios_tokenize import _normalize_usage
            _usage = data.get("usage")
            _ans = ((data.get("choices") or [{}])[0].get("message") or {}).get("content") or ""
            _normalized = _normalize_usage(_usage or (_usage_estimate("", _ans) if _usage_estimate else {}))
            if _usage != _normalized:
                data["usage"] = _normalized
                _changed = True
            if "mios_mode" not in data and _council_mode_var:
                try:
                    data["mios_mode"] = _council_mode_var.get()
                    _changed = True
                except Exception:
                    pass
            if _changed:
                out = json.dumps(data).encode()
    except Exception:
        out = body
    _hdrs = {k: v for k, v in response.headers.items() if k.lower() != "content-length"}
    return Response(content=out, status_code=response.status_code,
                    headers=_hdrs, media_type="application/json")

async def inbound_auth_mw(request, call_next):
    """FED-G1: gate /v1/* + /a2a with a credential when [security].api_require_auth is ON."""
    if getattr(getattr(request, "state", None), "mios_principal", None) is not None:
        return await call_next(request)
    if not _API_REQUIRE_AUTH:
        return await call_next(request)
    path = request.url.path
    if (path in _AUTH_OPEN_PATHS
            or not any(path.startswith(p) for p in _AUTH_GATED_PREFIXES)):
        return await call_next(request)
    try:
        _tok = (request.headers.get("authorization") or "").removeprefix("Bearer ").strip()
        princ = _check_inbound_principal(_tok) if _check_inbound_principal else None
    except Exception:
        princ = None
    if princ is None:
        return JSONResponse(
            content={"error": {"message": "unauthorized: a valid credential is required",
                               "type": "invalid_request_error", "code": "unauthorized"}},
            status_code=401)
    try:
        request.state.mios_principal = princ
    except Exception:
        pass
    return await call_next(request)


# Local uids the agent-pipe unix socket admits: root, mios-ai (usr/lib/sysusers.d/50-mios.conf) and the operator.
ALLOWED_LOCAL_UIDS = frozenset((0, 850, 1000))


async def peercred_auth_mw(request, call_next):
    """SO_PEERCRED on the unix socket: an allowed uid becomes a principal, others get 401.
    Only the transport's scope marks a unix-socket request, never a header."""
    scope = getattr(request, "scope", None) or {}
    if scope.get("is_unix_socket") is not True:
        return await call_next(request)
    peercred = scope.get("peercred")
    if peercred and len(peercred) >= 2 and (peercred[1] in ALLOWED_LOCAL_UIDS or portal_person.person_mode()):     # guard_protocol
        try:
            request.state.is_unix_socket = True
            request.state.peercred = peercred
            request.state.mios_principal = f"peercred:uid={peercred[1]}"
        except Exception:
            pass
        return await call_next(request)
    caller_uid = peercred[1] if peercred and len(peercred) >= 2 else "unknown"
    return JSONResponse(
        status_code=401,
        content={"error": {
            "message": f"unauthorized caller: uid {caller_uid} not permitted on unix domain socket",
            "type": "peercred_auth_error", "code": 401}})


# What a browser loads before it can sign in, and the style and keyboard modules other MiOS surfaces load before theirs
# (glass.css, osk.js: no secret in either), the installed app's icons and the static offline page its service worker
# shows without a network. Everything else behind the Portal needs the session.
SIGN_IN_PATHS = frozenset({
    "/login", "/portal/login", "/portal/logout", "/portal/device", "/portal/devices", "/sw.js", "/portal/manifest.webmanifest",
    "/portal/icon.svg", "/portal/icon-192.png", "/portal/icon-512.png", "/portal/icon-maskable.svg",
    "/portal/icon-monochrome.svg", "/portal/offline", "/portal/glass.css", "/portal/osk.js", "/portal/second-step",
    "/.well-known/oauth-authorization-server", "/portal/register", "/portal/authorize", "/portal/token"})
# Read-only counts a page of another machine's Portal (same tailnet, https) reads with the person's session here: the
# Overview of every Portal shows every machine (portal_home.portal_home_stats, origin_allowed). Nothing else is.
MESH_READS = frozenset({"/portal/home/stats"})
# Pages that services write and the Portal shows as its own: no other page may send the browser there.
SERVICE_PAGES = ("/portal/proxy/", "/portal/search")
# A stream or terminal that is already open outlives its session by at most these two together, 5 seconds.
RECHECK_S, ANSWER_S = 3, 2      # between two checks, and for one check
# A check that gets NO answer (the login database restarting, failing over) is not a "signed out": an open stream
# keeps going while nobody can say, for at most this long. A sign-out can't be saved then either.
NO_ANSWER_GRACE_S = 60


async def _db(sql, params=None):
    """The rows PostgreSQL answers ([] for a statement without any), or None without an answer. Not pg.execute: after
    anyone's failed statement that gives no answers for a while, which here would sign everybody out.
    Once the machines share a login database, only that one is asked."""
    if shared_login.enabled():
        return await shared_login.ask(sql, params)
    from mios_pipe.memory import pg
    try:
        from psycopg.rows import dict_row
        async with pg._conn() as conn, conn.cursor(row_factory=dict_row) as cur:
            await cur.execute(sql, params or {})
            return await cur.fetchall() if cur.description else []
    except Exception as exc:  # noqa: BLE001 -- whatever went wrong, nobody can be checked
        pg.log.warning("sign-in: PostgreSQL gave no answer (%s)", type(exc).__name__)
        return None


def _url(text):
    try:
        url = urlsplit(text)
        return url if url.port is None or url.port else urlsplit("")
    except ValueError:
        return urlsplit("")


def _own_page(conn):
    """Not sent by another site's page. To a browser every machine of a tailnet is one site, so a page on another
    machine sends the Portal's cookie too. A page cannot choose its own Origin, nor the Host it asks."""
    origin = conn.headers.get("origin")
    if origin is None:      # a link from another page is fine, a picture or script it loads from here is not
        return conn.headers.get("sec-fetch-site", "none") in ("none", "same-origin") or (
            conn.headers.get("sec-fetch-mode") == "navigate" and not conn.scope["path"].startswith(SERVICE_PAGES))
    scheme = {"ws": "http", "wss": "https"}.get(conn.scope["scheme"], conn.scope["scheme"])

    def address(url):
        u = _url(url)
        return u.scheme, u.hostname, u.port or {"http": 80, "https": 443}.get(u.scheme)
    return bool(_url(origin).hostname) and address(origin) == address(f"{scheme}://{conn.headers.get('host')}")


def _mesh_read(conn):
    """A GET (or its preflight) of a MESH_READS path from a page portal_home.origin_allowed admits: its session counts."""
    if not (conn.scope.get("type") == "http" and conn.scope["path"] in MESH_READS and conn.scope.get("method") in ("GET", "OPTIONS")):
        return False
    from mios_pipe.routing import portal_home
    return portal_home.origin_allowed(conn.headers.get("origin", ""), conn.headers.get("host", ""))


def own_cookie(conn, name):
    """The name of a cookie only the Portal itself can have set: a page on another machine of the tailnet can give the
    browser a cookie for all of them, but none with this prefix. Browsers know it on https alone."""
    return f"__Host-{name}" if conn.scope["scheme"] in ("https", "wss") else name


def _website(conn):
    """Whether a page in a browser on this machine sent this, and not the Portal's own. The kernel takes it for the person
    who runs the browser. But a page cannot hide its Origin, and a name its owner points at this machine is none of ours."""
    from mios_pipe.kernel.config import _toml_section
    if not _own_page(conn) and _url(conn.headers.get("origin", "")).scheme in ("", "http", "https"):    # else the browser itself
        return True
    host = _url(f"//{conn.headers.get('host') or '[::]'}").hostname or ""
    try:
        ipaddress.ip_address(host)
        return False            # only a name can be pointed at another machine
    except ValueError:
        return host not in {socket.gethostname().lower(), *((_toml_section("security") or {}).get("allowlist_hosts") or ())}


def _page(text, status=200):
    """A plain page for the person in front of the browser."""
    return HTMLResponse(f"""<!doctype html><html lang="en"><head><meta charset="utf-8"><title>MiOS sign-in</title>
<meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="light dark">
<style>body{{font:18px/1.5 system-ui,sans-serif;max-width:34em;margin:2em auto;padding:0 1em}}button,input{{font:inherit;padding:.4em 1em}}
li{{margin:.8em 0}}</style></head><body>{text}</body></html>""", status,
                        {"Cache-Control": "no-store", "Content-Security-Policy": "frame-ancestors 'none'"})


# On the login page (devices.py).
WITHOUT_PASSWORD = '<button class="other" formaction="/portal/device" formnovalidate>Sign in without a password</button>'
NO_ANSWER = "<p>MiOS cannot check your sign-in: its database does not answer. Try again in a minute.</p>"


class TailnetSignIn:
    """Outermost ASGI app: a request that comes through the tailnet needs a Portal session, websockets included.

    The accepted socket decides, so no header takes the sign-in away. The [ports].agent_pipe listener and the unix
    socket serve this machine; any other listener is the one `tailscale serve` forwards to. A tailnet address on
    [ports].agent_pipe signs in too: a host that binds it wider, or an older forward that names its caller.
    scope["mios_peer"] keeps the caller's own socket address, which X-Forwarded-For replaces in scope["client"].
    doors {port: app}: listeners of another service that has no login of its own (the IDE). The same sign-in guards
    them, for administrators only: no caller key, no tailnet identity and no person's own Portal opens one."""

    def __init__(self, app, *, local_port, tailnet, doors=None):
        from uvicorn.middleware.proxy_headers import ProxyHeadersMiddleware
        self.app, self.local_port, self.forwarded = app, local_port, ProxyHeadersMiddleware(self._gate)
        self.doors = {port: door for port, door in (doors or {}).items() if port != local_port}
        self.tailnet = [ipaddress.ip_network(cidr) for cidr in tailnet or ("0.0.0.0/0", "::/0")]

    def _on_tailnet(self, address):
        try:
            ip = ipaddress.ip_address(address)
        except ValueError:
            return True
        return any((getattr(ip, "ipv4_mapped", None) or ip) in net for net in self.tailnet)

    def _through_tailnet(self, scope):
        here, port = scope.get("server") or ("", None)
        if port != self.local_port:
            return port is not None         # None: the unix socket, which checks the caller's uid
        peer = scope["client"][0] if scope.get("client") else None
        return peer != here and any(self._on_tailnet(a) for a in (here, peer) if a)

    def _wide(self, scope):
        """A caller on [ports].agent_pipe that is neither loopback nor this machine's own address."""
        here, peer = scope.get("server") or ("", None), scope.get("mios_peer")
        return here[1] == self.local_port and bool(peer) and not authn._loopback(peer[0]) and peer[0] != here[0]

    async def _off_box(self, scope):
        """[ports].agent_pipe bound wider than loopback: a caller that is neither loopback, this machine's own address,
        nor a socket of a program here (the kernel answers) is another machine, tailnet or not."""
        import mios_callers
        if not self._wide(scope):
            return False
        return await asyncio.to_thread(mios_callers.owner, scope["mios_peer"], scope["server"]) is None

    async def _proof(self, conn, scope, own):
        """(principal, a recheck) from a caller key or an allowed tailnet identity; (None, None) without one. Past this
        gate a caller has the owner's rights (no LocalCallers), so only a key of scope "full" counts: a narrower one
        must not become a terminal."""
        policy = authn._offbox_policy()
        token = conn.headers.get("authorization", "").removeprefix("Bearer ").strip()
        if token and "caller_key" in policy["accept"]:
            check = _check_inbound_principal or authn._check_inbound_principal

            def full():
                with suppress(Exception):
                    principal = check(token)
                    return principal if isinstance(principal, dict) and principal.get("scope") == "full" else None
            principal = full()
            if principal is not None:
                async def key_still():
                    return full() is not None
                return principal, key_still
        if "whois" not in policy["accept"] or not (policy["users"] or policy["tags"]) or not own or not authn._named_by_us(conn):
            return None, None
        peer = scope.get("mios_peer")
        if not peer:
            return None, None
        if authn._loopback(peer[0]):      # a proxy: its X-Forwarded-For counts only when the kernel says it is tailscaled
            if not await asyncio.to_thread(authn._from_tailscaled, scope):
                return None, None
            address = conn.client.host if conn.client else ""
        else:
            address = peer[0]
        who = authn._whois_identity(await authn._whois(address, policy["socket"]), policy)
        if not who:
            return None, None

        async def whois_still():
            return authn._whois_identity(await authn._whois(address, policy["socket"]), authn._offbox_policy()) == who
        return {"principal": who, "via": "tailscale-whois"}, whois_still

    async def _admit(self, conn, scope, receive, send, principal, still):
        """Serve a request a caller key or tailnet identity signed in, as long as that proof still holds."""
        name = principal.get("principal") if isinstance(principal, dict) else str(principal)
        scope = {**scope, "mios_tailnet": True, "mios_signed_in": True, "mios_portal_username": name,
                 "state": {**(scope.get("state") or {}), "mios_principal": principal}}
        return await self._while_signed_in(conn, scope, receive, send, still)

    async def __call__(self, scope, receive, send):
        scope["mios_peer"] = scope.get("client")
        await self.forwarded(scope, receive, send)

    async def _gate(self, scope, receive, send):
        if scope["type"] == "lifespan":
            return await self.app(scope, receive, send)
        conn, http = HTTPConnection(scope), scope["type"] == "http"

        async def refuse(why):
            await (_refuse(why, 403)(scope, receive, send) if http else send({"type": "websocket.close", "code": 1008}))
        scope["mios_offer"] = WITHOUT_PASSWORD
        if not self._through_tailnet(scope) and await self._off_box(scope):
            # Another machine, not through the tailnet: no sign-in pages, only a session or a proof it already holds.
            scope["mios_tailnet"] = True        # past this gate LocalCallers does not ask again; a session stays on its device
            own = _own_page(conn)       # another site's page carries the cookie too: only the Portal's own page uses it
            session = await _signed_in(conn) if own else {}
            if _operates(session):
                scope["mios_signed_in"], scope["mios_portal_username"] = True, session.get("username")
                return await self._while_signed_in(conn, scope, receive, send)
            principal, still = await self._proof(conn, scope, own)
            if principal is not None:
                return await self._admit(conn, scope, receive, send, principal, still)
            if not http:
                return await send({"type": "websocket.close", "code": 1008})
            return await JSONResponse({"error": "sign in to the MiOS Portal first"}, status_code=401,
                                      headers={"WWW-Authenticate": "Bearer"})(scope, receive, send)
        if not self._through_tailnet(scope):
            if (scope.get("server") or ("", None))[1] and _website(conn):       # no browser opens the unix socket
                return await refuse("a website may not use this")
            return await self.app(scope, receive, send)
        scope["mios_tailnet"] = True        # [portal].require_login = false never applies here (portal.py)
        scope["mios_people"] = shared_login.enabled()       # the login page asks for a name
        scope["mios_offer"] += '<div class="hint">You then allow this device where you are already signed in.</div>'
        if scope["path"] == "/login" and scope.get("method") == "GET":
            from mios_pipe.devices import COOKIE
            if conn.cookies.get(own_cookie(conn, COOKIE)):
                scope["mios_offer"] += '<p><a href="/portal/device">Resume device sign-in</a></p>'
        if "tailscale-funnel-request" in conn.headers:      # published to the internet: not even the login page
            return await refuse("tailnet only")
        own, path = _own_page(conn), scope["path"]
        door = self.doors.get((scope.get("server") or ("", None))[1])
        mesh = door is None and not own and _mesh_read(conn)
        if mesh and scope["method"] == "OPTIONS":       # a preflight carries no session and gets no data
            return await self.app(scope, receive, send)
        # The Portal's service worker must not take over another service's address.
        if own and http and path in SIGN_IN_PATHS and not (door and path == "/sw.js"):
            if path == "/portal/login" and scope["method"] == "POST":
                return await (await tailnet_login(Request(scope, receive)))(scope, receive, send)
            if path == "/portal/logout" and conn.headers.get("sec-fetch-site", "none") in ("none", "same-origin"):
                if not await _log_out(conn):        # keep the cookie: the person can try again
                    return await _page(NO_ANSWER, 503)(scope, receive, send)
            return await self.app(scope, receive, send)
        session = await _signed_in(conn) if own or mesh else {}
        if _operates(session):
            scope["mios_signed_in"] = True
            scope["mios_portal_username"] = session.get("username")
            if conn.headers.get("authorization") and session["id"] == _hash(_tokens(conn)[-1]):     # the Portal passes headers on
                scope = {**scope, "headers": [(k, v) for k, v in scope["headers"] if k != b"authorization"]}
            return await self._while_signed_in(conn, scope, receive, send, app=door)
        if session and own and door is None and (person := portal_person.forward_for(conn, scope, session, _signed_in)):     # not an administrator:
            return await self._while_signed_in(conn, scope, receive, send, *person)       # their own Portal, as their account
        principal, still = await self._proof(conn, scope, own) if door is None else (None, None)
        if principal is not None:
            return await self._admit(conn, scope, receive, send, principal, still)
        if not http:
            return await send({"type": "websocket.close", "code": 1008})
        browser = scope["method"] == "GET" and "text/html" in conn.headers.get("accept", "")
        if session is None:
            response = _page(NO_ANSWER, 503) if browser else _refuse("temporarily_unavailable", 503)
        elif session:
            response = person_home(session, conn.headers.get("host", ""), 403) if browser else _refuse("administrators only", 403)
        elif browser and own:       # another page must not sign the person out either
            response = RedirectResponse("/login", status_code=303)
            _forget(response, conn)
        else:
            response = JSONResponse({"error": "sign in to the MiOS Portal first"}, status_code=401)
        if mesh:        # the other Portal's page can tell "sign in here" from "does not answer"
            from mios_pipe.routing import portal_home
            response.headers.update(portal_home.cors_headers(conn.headers.get("origin", "")))
        await response(scope, receive, send)

    async def _while_signed_in(self, conn, scope, receive, send, still=None, app=None):
        """Serve the request, and end it within 5 seconds when its session (or other proof) ends: a terminal can stay
        open for days."""
        async def session_still():
            session = await _signed_in(conn)
            return None if session is None else _operates(session)    # None: the database gave no answer
        still = still or session_still
        app = asyncio.ensure_future((app or self.app)(scope, receive, send))
        unanswered_since = None
        try:
            while not (await asyncio.wait({app}, timeout=RECHECK_S))[0]:
                try:
                    async with asyncio.timeout(ANSWER_S):
                        held = await still()
                except Exception:  # noqa: BLE001 -- an answer that does not come is not a yes
                    held = None
                if held is None:
                    # No answer is not a no: keep the stream for NO_ANSWER_GRACE_S, then treat it as one.
                    now = asyncio.get_running_loop().time()
                    unanswered_since = unanswered_since if unanswered_since is not None else now
                    held = now - unanswered_since < NO_ANSWER_GRACE_S
                else:
                    unanswered_since = None
                if not held:
                    app.cancel()
                    await asyncio.wait({app})
                    if scope["type"] == "websocket":
                        with suppress(RuntimeError):        # already closed
                            await send({"type": "websocket.close", "code": 1008})
                    return
            await app
        finally:
            app.cancel()


# Who is signed in. A token is signed, and PostgreSQL must still have its login (portal_session) and its enabled user:
# a row without the signature, or a signature without the row, signs nobody in. Any program can write to this machine's
# own database. The shared one opens only with a machine's certificate, so there a token is just a random text, which
# works on every machine.
OWNER_UID = 1000                        # the owner's login on every machine, as in mios_access
MAX_ATTEMPTS, ATTEMPTS_S = 5, 900       # wrong passwords from one address, and for how long they count
_ATTEMPTS: dict[str, list[float]] = {}


def _hash(text):
    return hashlib.sha256((text or "").encode()).hexdigest()


def _signature(text, host):
    from mios_pipe.routing import portal
    return hmac.new(portal._PORTAL_SECRET, f"{text}|{host}".encode(), hashlib.sha256).hexdigest()


async def _session(token, host=""):
    """The login a token belongs to: one made for exactly this service (its address without https://), or the Portal's
    own without it. {} when it does not count (any more), None when PostgreSQL gives no answer."""
    from mios_pipe.routing import portal
    text, _, signature = (token or "").partition(".")
    if not token or not token.isascii() or not (shared_login.enabled() or (
            hmac.compare_digest(signature, _signature(text, host)) if host else portal._portal_token_ok(token))):
        return {}
    # The machine's own login names its user. A browser gives that cookie to every program on localhost, so it opens nothing else.
    if not host and _text(token) == portal.PORTAL_USER:
        return {}
    rows = await _db("SELECT l.id, l.username, l.password, t.expires, t.host, a.uid, a.is_admin, a.meta,"
                 " a.password_hash"
                     " FROM portal_session t JOIN portal_session l ON l.id = t.login JOIN account a ON a.name = l.username"
                     " WHERE t.id = %(id)s AND a.kind = 'user' AND a.enabled AND a.password_hash IS NOT NULL",
                     {"id": _hash(token)})
    if not rows:
        return None if rows is None else {}
    row = rows[0]
    return row if (row["host"] == host and row["expires"] > time.time() and row["password"] == _hash(row["password_hash"])
                   and _may_use(row, host.partition(".")[0] or "portal")) else {}


def _text(token):
    """The text a login of the Portal was made with."""
    return token if shared_login.enabled() else base64.urlsafe_b64decode(token.partition(".")[0] + "==").decode("utf-8", "replace").partition("|")[0]


def random_text(addresses):
    """A random text that only the device with these addresses can use. A browser gives the Portal's cookie to every service
    under the same name, whatever its port."""
    return secrets.token_urlsafe(32) + "".join(f"~{_hash(address)[:12]}" for address in addresses)


async def for_this_device(conn, text):
    """Whether the device behind a request may use this text. Only root forwards for Tailscale: anyone else who connects here
    speaks for nobody, whatever address they claim."""
    from mios_callers import owner
    codes, peer = text.split("~")[1:], conn.scope.get("mios_peer")
    if not codes:
        return True         # Tailscale did not know the device
    caller = await asyncio.to_thread(owner, peer, conn.scope["server"]) if peer else None
    return not (caller and caller[0]) and _hash(conn.client.host if conn.client else "")[:12] in codes


def _may_use(person, service):
    """The owner, or someone PostgreSQL gives this [tailscale.services] name (account.meta, see mios_access)."""
    return person["uid"] == OWNER_UID or service in ((person["meta"] or {}).get("services") or [])


def _tokens(conn):
    """The Portal's cookie, and the same token as a bearer. A service on this machine passes on the cookie of an https page."""
    from mios_pipe.routing import portal
    names = dict.fromkeys((f"__Host-{portal.PORTAL_COOKIE}", own_cookie(conn, portal.PORTAL_COOKIE)))
    return [t for t in (*map(conn.cookies.get, names), conn.headers.get("authorization", "")[len("Bearer "):].strip()) if t]


def _forget(response, conn):
    """Take an ended login's cookie away, so the login page does not trust it."""
    from mios_pipe.routing import portal
    response.delete_cookie(own_cookie(conn, portal.PORTAL_COOKIE), path="/", secure=conn.scope["scheme"] == "https")


async def _signed_in(conn):
    """The login behind a request to the Portal; None, too, when PostgreSQL takes longer than ANSWER_S."""
    with suppress(TimeoutError):
        async with asyncio.timeout(ANSWER_S):
            for token in _tokens(conn):
                session = await _session(token)
                if session is None or session and ("mios_tailnet" not in conn.scope or await for_this_device(conn, _text(token))):
                    return session
            return {}
    return None


def _operates(session):
    """Whether this person may use the Portal itself: its settings, terminals and tools all have the owner's rights."""
    return bool(session) and (session["uid"] == OWNER_UID or bool(session["is_admin"]))


async def _log_out(conn):
    """End the login, and with it every token that was made under it, even while the user is disabled. False when
    PostgreSQL gives no answer."""
    for token in _tokens(conn):
        if await _db("DELETE FROM portal_session WHERE id = %(id)s", {"id": _hash(token)}) is None:
            return False
    return True


@functools.lru_cache(maxsize=1)
def _published_passwords():
    import mios_credentials
    return mios_credentials.published_defaults("portal") | set(mios_credentials._RETIRED_PASSWORDS)


def _password_ok(user, password, stored):
    """The operator's own password, or, once [accounts].apply names "portal", the one PostgreSQL has for the user. Any
    program on the machine can write to a database that asks for no password, so that is the owner's decision. In the
    shared database one machine's password would open every machine, so there it is always the person's own."""
    import mios_credentials
    from mios_pipe.kernel.config import _toml_section
    from mios_pipe.routing import portal
    if not password or password in _published_passwords():
        return False
    if shared_login.enabled() or "portal" in (_toml_section("accounts").get("apply") or []):
        return mios_credentials.crypt_accepts(password, stored)
    return user == portal.PORTAL_USER and bool(portal.PORTAL_PASSWORD) and portal._cteq(password, portal.PORTAL_PASSWORD)


def _too_many_attempts(address):
    now = time.monotonic()      # a wrong clock blocks nobody for longer
    for old in [a for a, tries in _ATTEMPTS.items() if tries[-1] < now - ATTEMPTS_S]:
        del _ATTEMPTS[old]
    tries = [t for t in _ATTEMPTS.get(address, []) if t > now - ATTEMPTS_S]
    if len(tries) < MAX_ATTEMPTS:
        _ATTEMPTS[address] = tries + [now]      # before the password is checked: attempts at once count too
    return len(tries) >= MAX_ATTEMPTS


async def local_admin_login(user, password):
    """The sign-in on this machine's own address (the dock's Portal client, a page on localhost) once the machines share
    a login database: an administrator's password there, as on the tailnet. The machine's own credential store has no
    owner password any more (images bake none), so that check alone refused everybody. The user name for a match, ""
    for a wrong password, too many tries or no administrator, None when PostgreSQL gives no answer."""
    if not shared_login.enabled() or _too_many_attempts("local-sign-in"):
        return ""
    rows = await _db("SELECT uid, is_admin, meta, password_hash FROM account WHERE name = %(user)s AND kind = 'user'"
                     " AND enabled AND password_hash IS NOT NULL", {"user": user})
    if rows is None:
        return None
    if rows and _operates(rows[0]) and _may_use(rows[0], "portal") \
            and await asyncio.to_thread(_password_ok, user, password, rows[0]["password_hash"]):
        _ATTEMPTS.pop("local-sign-in", None)
        return user
    return ""


async def tailnet_login(request):
    """The Portal login for a request from the tailnet: a user PostgreSQL has, with their password."""
    from mios_pipe.routing import portal
    from mios_callers import counted_as
    wants_json = "application/json" in request.headers.get("accept", "")
    address = await asyncio.to_thread(counted_as, request.scope, request.client.host if request.client else "")
    if _too_many_attempts(address):
        return _refuse("too_many_attempts", 429) if wants_json else _page(
            f"<p>Too many attempts. Try again in {ATTEMPTS_S // 60} minutes.</p>", 429)
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace")))
    user, password = form.get("username") or portal.PORTAL_USER, form.get("password", "")
    rows = await _db("SELECT uid, meta, password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                     " AND password_hash IS NOT NULL", {"user": user})
    if rows is None:
        return _refuse("temporarily_unavailable", 503) if wants_json else _page(NO_ANSWER, 503)
    if not (rows and _may_use(rows[0], "portal")
            and await asyncio.to_thread(_password_ok, user, password, rows[0]["password_hash"])):
        return _refuse("incorrect password", 401) if wants_json else RedirectResponse("/login?e=1", status_code=303)
    where, addresses = await device(address)
    # ADR-0033 D2: with [security.sign_in] listing "portal" and mode not "off", the password alone is not enough. A
    # browser gets a second step; a program sends `code` with it. Mode "off" (the vendor default) asks the password alone.
    from mios_pipe import approvals
    need = approvals.portal_needs_second_factor()
    if need is None:
        return _refuse("temporarily_unavailable", 503) if wants_json else _page(
            "<p>MiOS cannot check your sign-in: the sign-in settings of this machine do not load.</p>", 503)
    if need and not wants_json:
        step = await approvals.start_step(user, rows[0]["password_hash"], where, [_hash(address)])
        if step is None:
            return _page(NO_ANSWER, 503)
        response = RedirectResponse("/portal/second-step", status_code=303)
        # A browser takes a __Host- cookie only with Path=/, and drops any other.
        response.set_cookie(own_cookie(request, approvals.STEP_COOKIE), step, max_age=approvals.STEP_S, httponly=True,
                            samesite="strict", path="/", secure=request.scope["scheme"] == "https")
        return response
    if need and not await asyncio.to_thread(approvals.totp_ok, user, form.get("code", "")):
        if need["mode"] == "on":
            return _refuse("second_factor_required: send the code of your app as `code` with the password", 401)
        approvals.log.warning("sign-in (dry run): this Portal sign-in of %s would have been refused: no right code", user)
    token = await _log_in(user, rows[0]["password_hash"], where, addresses, portal.PORTAL_SESSION_TTL)
    if token is None:
        return _refuse("temporarily_unavailable", 503) if wants_json else _page(NO_ANSWER, 503)
    _ATTEMPTS.pop(address, None)
    await approvals.connected(user, "portal", device=where)
    if wants_json:
        return JSONResponse({"token": token, "user": user, "expires_in": portal.PORTAL_SESSION_TTL},
                            headers={"Cache-Control": "no-store"})
    return _welcome(request, token, portal.PORTAL_SESSION_TTL)


_TAILNET = ipaddress.ip_network("100.64.0.0/10"), ipaddress.ip_network("fd7a:115c:a1e0::/48")


async def device(address):
    """What Tailscale knows about the device at this address, for the person who reads it, and all its addresses. It opens
    nothing: the owner's Tailscale login is also on cloud machines, and their own computers are tagged, so they belong to
    nobody there."""
    if address.startswith("uid "):      # counted_as: it did not come through Tailscale, whatever it says
        return f"A program on this machine ({address})", []
    try:
        ipaddress.ip_address(address)
        asked = await asyncio.create_subprocess_exec("tailscale", "whois", "--json", address, stdout=asyncio.subprocess.PIPE,
                                                     stderr=asyncio.subprocess.DEVNULL)
        try:
            found = json.loads((await asyncio.wait_for(asked.communicate(), ANSWER_S))[0])
        finally:
            if asked.returncode is None:
                asked.kill()
        node = found["Node"]
        name = f"{node['ComputedName']} ({node['Hostinfo']['OS']})"
        return (name if node.get("Tags") else f"{name}, {found['UserProfile']['LoginName']}",
                [str(ipaddress.ip_interface(each).ip) for each in node["Addresses"]])
    except (OSError, ValueError, KeyError, TypeError, TimeoutError):
        with suppress(ValueError):      # a tailnet address names one device by itself
            if ipaddress.ip_address(address) in _TAILNET[":" in address]:
                return address, [str(ipaddress.ip_address(address))]
        return address, []


async def _log_in(user, password_hash, where, addresses, ttl):
    """The token of a new login on the device `where`, or None when PostgreSQL did not save it."""
    from mios_pipe.routing import portal
    text = random_text(addresses)
    token = text if shared_login.enabled() else portal._portal_make_token(text, ttl)
    now = time.time()
    await _db("DELETE FROM portal_session WHERE expires < %(now)s", {"now": now})
    saved = await _db("INSERT INTO portal_session (id, login, host, username, password, expires, device) VALUES"
                      " (%(id)s, %(id)s, '', %(user)s, %(password)s, %(expires)s, %(device)s)",
                      {"id": _hash(token), "user": user, "password": _hash(password_hash), "expires": now + ttl, "device": where})
    return None if saved is None else token


def _welcome(request, token, ttl):
    """Send a browser that just signed in to the page it came for."""
    from mios_pipe.routing import portal
    page = request.cookies.get("mios_next", "")
    response = RedirectResponse(page if page.startswith("/portal/authorize?") else "/", status_code=303)
    response.set_cookie(own_cookie(request, portal.PORTAL_COOKIE), token, max_age=ttl, httponly=True, samesite="lax", path="/",
                        secure=request.scope["scheme"] == "https")
    return response


# The Portal is the login of the other MiOS services: they ask /portal/session about each request. A program gets a
# token for one service's address through the MCP authorization flow (OAuth 2.1 with PKCE). The programs and their
# single-use codes are in PostgreSQL (portal_client, portal_code), and no answer from it refuses.
signin_router = APIRouter()
CODE_TTL_S = 60
MAX_UNUSED_CLIENTS = 1000       # anyone on the tailnet may register; a program nobody allowed yet makes room
_LOOPBACK = ("127.0.0.1", "localhost", "::1")


def _refuse(error, status=400):
    return JSONResponse({"error": error}, status_code=status, headers={"Cache-Control": "no-store"})


def _public():
    """(the Portal's public address, the addresses a program may ask for), as mios-tailscale-sync wrote them for this
    tailnet ([mcp.gateway].settings). Without them no program can sign in."""
    from mios_pipe.kernel.config import _toml_section
    try:
        with open((_toml_section("mcp").get("gateway") or {})["settings"], encoding="utf-8") as fh:
            known = json.load(fh)
        return known["sign_in"], {f"https://{known['host']}{path}" for path in known["backends"]}
    except (OSError, ValueError, KeyError, TypeError):
        return "", set()


def _redirect_ok(uri):
    """A callback a program may register: https, or http on the person's own device. Nothing before an @."""
    to = _url(uri) if isinstance(uri, str) and len(uri) <= 500 and uri.isascii() and uri.isprintable() else _url("")
    return not to.fragment and "@" not in to.netloc and (to.scheme == "https" and bool(to.hostname)
                                                         or to.scheme == "http" and to.hostname in _LOOPBACK)


def _same_redirect(asked, registered):
    """Exactly the registered callback; on the person's own device any port (RFC 8252)."""
    a, r = _url(asked), _url(registered)
    return asked == registered or (
        a.scheme == r.scheme == "http" and a.hostname == r.hostname and r.hostname in _LOOPBACK
        and a._replace(netloc="") == r._replace(netloc=""))


@signin_router.get("/portal/session")
async def portal_session(request: Request, host: str = "") -> JSONResponse:
    """Who is signed in: for a service on this machine, about one of its requests."""
    if "mios_tailnet" in request.scope:
        return _refuse("this machine only", 404)
    session = await (_session(request.headers.get("authorization", "")[len("Bearer "):].strip(), host) if host
                     else _signed_in(request))
    if session:
        return JSONResponse({"signed_in": True, "user": session["username"], "admin": bool(session["is_admin"])},
                            headers={"Cache-Control": "no-store"})
    return JSONResponse({"signed_in": False}, status_code=503 if session is None else 401)


@signin_router.get("/portal/administrator")
async def portal_administrator(request: Request, uid: int) -> JSONResponse:
    """Whether this user number is an administrator: for the other tool servers of this machine (mios_callers)."""
    if "mios_tailnet" in request.scope:
        return _refuse("this machine only", 404)
    rows = await _db("SELECT 1 FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled AND is_admin", {"uid": uid})
    return _refuse("temporarily_unavailable", 503) if rows is None else JSONResponse({"admin": bool(rows)}, headers={"Cache-Control": "no-store"})


@signin_router.get("/.well-known/oauth-authorization-server")
async def oauth_metadata(request: Request) -> JSONResponse:
    here, _resources = _public()
    if not here:
        return _refuse("temporarily_unavailable", 503)
    return JSONResponse({
        "issuer": here, "authorization_endpoint": f"{here}/portal/authorize", "token_endpoint": f"{here}/portal/token",
        "registration_endpoint": f"{here}/portal/register", "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"], "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"], "authorization_response_iss_parameter_supported": True})


@signin_router.post("/portal/register")
async def oauth_register(request: Request) -> JSONResponse:
    """A program registers the exact callbacks its codes may go to."""
    try:
        redirects = (await request.json())["redirect_uris"]
    except (ValueError, KeyError, TypeError):
        redirects = None
    if not (isinstance(redirects, list) and 0 < len(redirects) <= 10 and all(_redirect_ok(uri) for uri in redirects)):
        return _refuse("invalid_redirect_uri")
    client = uuid.uuid4().hex
    if await _db("INSERT INTO portal_client (client_id, redirect_uris, created, allowed) VALUES (%(id)s, %(uris)s, %(now)s, 0)",
                 {"id": client, "uris": json.dumps(redirects), "now": time.time()}) is None:
        return _refuse("temporarily_unavailable", 503)
    await _db("DELETE FROM portal_client WHERE allowed = 0 AND client_id NOT IN (SELECT client_id FROM portal_client"
              " WHERE allowed = 0 ORDER BY created DESC LIMIT %(keep)s)", {"keep": MAX_UNUSED_CLIENTS})
    return JSONResponse({"client_id": client, "redirect_uris": redirects, "token_endpoint_auth_method": "none",
                         "grant_types": ["authorization_code"], "response_types": ["code"]}, status_code=201,
                        headers={"Cache-Control": "no-store"})


@signin_router.api_route("/portal/authorize", methods=["GET", "POST"])
async def oauth_authorize(request: Request) -> Response:
    """Ask the signed-in person, then send a single-use code to the program's registered callback. A request that is
    wrong in any way stays here: an error is never forwarded to a callback nobody vetted."""
    ask, (here, resources) = request.query_params, _public()
    client, back, resource = ask.get("client_id", ""), ask.get("redirect_uri", ""), ask.get("resource", "")
    if not here:
        return _page("<p>This machine does not know its own address on the tailnet yet. Try again in a few minutes.</p>", 503)
    if not (client.isascii() and client.isprintable() and client and _redirect_ok(back) and resource in resources
            and re.fullmatch(r"[A-Za-z0-9_-]{43}", ask.get("code_challenge", "")) and ask.get("response_type") == "code"
            and ask.get("code_challenge_method") == "S256" and _own_page(request)):
        return _page("<p>This program asked for a MiOS sign-in in a way MiOS does not accept.</p>", 400)
    rows = await _db("SELECT redirect_uris FROM portal_client WHERE client_id = %(id)s", {"id": client})
    if rows is None:
        return _page(NO_ANSWER, 503)
    if not rows:
        own_list = "" if shared_login.enabled() else " Each machine keeps its own list of programs."
        return _page(f"<p>This MiOS machine does not know this program.{own_list}</p>"
                     "<p>Remove the saved MiOS login in the program, then connect it again.</p>", 400)
    if not any(_same_redirect(back, uri) for uri in json.loads(rows[0]["redirect_uris"])):
        return _page("<p>This program asked for an answer at an address it did not register.</p>", 400)
    session = await _signed_in(request)
    if session is None:
        return _page(NO_ANSWER, 503)
    if not session:
        response = RedirectResponse("/login", status_code=303)
        _forget(response, request)
        response.set_cookie("mios_next", f"{request.url.path}?{request.url.query}", max_age=600, httponly=True,
                            samesite="lax", path="/portal", secure=request.scope["scheme"] == "https")
        return response
    to, service = _url(back), resource.removeprefix("https://")
    if request.method == "GET":
        who = "A program on this device" if to.hostname in _LOOPBACK else f"The website <b>{html.escape(to.hostname)}</b>"
        return _page(f"<h1>Allow this program?</h1><p>{who} asks to use <b>{html.escape(service)}</b> as"
                     f" <b>{html.escape(session['username'])}</b>.</p><form method=\"post\"><button>Allow</button></form>"
                     "<p>If you did not start this, close the page.</p>")
    code, now = secrets.token_urlsafe(32), time.time()
    await _db("DELETE FROM portal_code WHERE expires < %(now)s", {"now": now})
    saved = await _db(
        "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
        " (%(code)s, %(id)s, %(back)s, %(resource)s, %(challenge)s, %(login)s, %(expires)s)",
        {"code": _hash(code), "id": client, "back": back, "resource": resource, "challenge": ask["code_challenge"],
         "login": session["id"], "expires": now + CODE_TTL_S})
    if saved is None or await _db("UPDATE portal_client SET allowed = 1 WHERE client_id = %(id)s", {"id": client}) is None:
        return _page(NO_ANSWER, 503)
    answer = urlencode({"code": code, "iss": here, **({"state": ask["state"]} if "state" in ask else {})})
    return RedirectResponse(f"{back}{'&' if to.query else '?'}{answer}", status_code=303)


@signin_router.post("/portal/token")
async def oauth_token(request: Request) -> JSONResponse:
    """Change a code for a token that works for one service. Only the program, callback, resource and proof it was made for
    can use it, and only while the login it came from lasts."""
    from mios_pipe.routing import portal
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace")))
    # One statement takes the code out, so of two exchanges at once only one finds it, on any machine of this database.
    rows = await _db("DELETE FROM portal_code WHERE code_hash = %(code)s AND resource <> 'device' RETURNING client_id, redirect_uri,"
                     " resource, challenge, login, expires", {"code": _hash(form.get("code"))})
    if rows is None:
        return _refuse("temporarily_unavailable", 503)
    verifier, now = form.get("code_verifier", ""), time.time()
    proof = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    if not (rows and rows[0]["expires"] > now and form.get("grant_type") == "authorization_code"
            and all(form.get(name) == rows[0][name] for name in ("client_id", "redirect_uri", "resource"))
            and re.fullmatch(r"[A-Za-z0-9._~-]{43,128}", verifier) and hmac.compare_digest(proof, rows[0]["challenge"])):
        return _refuse("invalid_grant")
    service, text = rows[0]["resource"].removeprefix("https://"), secrets.token_urlsafe(32)
    token = text if shared_login.enabled() else f"{text}.{_signature(text, service)}"
    made = await _db("INSERT INTO portal_session (id, login, host, username, password, expires) SELECT CAST(%(id)s AS text),"
                     " id, CAST(%(host)s AS text), username, password, CASE WHEN expires < %(end)s THEN expires ELSE %(end)s END"
                     " FROM portal_session WHERE id = %(login)s AND expires > %(now)s RETURNING expires",
                     {"id": _hash(token), "host": service, "login": rows[0]["login"], "now": now,
                      "end": now + portal.PORTAL_SESSION_TTL})
    if not made:
        return _refuse("temporarily_unavailable", 503) if made is None else _refuse("invalid_grant")
    return JSONResponse({"access_token": token, "token_type": "Bearer", "expires_in": int(made[0]["expires"] - now)},
                        headers={"Cache-Control": "no-store"})


@signin_router.api_route("/portal/second-step", methods=["GET", "POST"])
async def portal_second_step(request: Request) -> Response:
    from mios_pipe import approvals
    return await approvals.second_step(request)


# ADR-0033 D3: approval requests, connection notices, codes. Mounted with the sign-in's own routes.
from mios_pipe.approvals import approval_router  # noqa: E402

signin_router.include_router(approval_router)
