# AI-hint: Extracted module for auth.py.
"""Auth and Usage Middleware."""

from __future__ import annotations

import base64
import hashlib
import hmac
import html
import ipaddress
import json
import secrets
import time
from urllib.parse import parse_qsl, urlencode, urlsplit

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response
from starlette.requests import HTTPConnection

_loads_lenient = None
_usage_estimate = None
_council_mode_var = None
_API_REQUIRE_AUTH = False
_AUTH_OPEN_PATHS = ()
_AUTH_GATED_PREFIXES = ()
_check_inbound_principal = None

_ALLOWLIST_HOSTS: set[str] = set()

def _is_allowed_host(host_hdr: str) -> bool:
    if not host_hdr:
        return True
    h = host_hdr.split(":")[0].strip().lower()
    return h in _ALLOWLIST_HOSTS

def _is_allowed_origin(origin_hdr: str) -> bool:
    if not origin_hdr:
        return True
    from urllib.parse import urlparse
    try:
        parsed = urlparse(origin_hdr)
        h = (parsed.hostname or "").strip().lower()
        return not h or h in _ALLOWLIST_HOSTS
    except Exception:
        return False

def configure(*, loads_lenient=None, usage_estimate=None, council_mode_var=None,
              api_require_auth=None, auth_open_paths=None, auth_gated_prefixes=None,
              check_inbound_principal=None, allowlist_hosts=None):
    global _loads_lenient, _usage_estimate, _council_mode_var, _API_REQUIRE_AUTH
    global _AUTH_OPEN_PATHS, _AUTH_GATED_PREFIXES, _check_inbound_principal, _ALLOWLIST_HOSTS
    if loads_lenient is not None: _loads_lenient = loads_lenient
    if usage_estimate is not None: _usage_estimate = usage_estimate
    if council_mode_var is not None: _council_mode_var = council_mode_var
    if api_require_auth is not None: _API_REQUIRE_AUTH = api_require_auth
    if auth_open_paths is not None: _AUTH_OPEN_PATHS = auth_open_paths
    if auth_gated_prefixes is not None: _AUTH_GATED_PREFIXES = auth_gated_prefixes
    if check_inbound_principal is not None: _check_inbound_principal = check_inbound_principal
    if allowlist_hosts is not None:
        _ALLOWLIST_HOSTS = {h.strip().lower() for h in allowlist_hosts if h and str(h).strip()}

async def host_origin_validation_mw(request, call_next):
    """P1-15 (task_3562): reject a Host or Origin outside [security].allowlist_hosts (DNS rebinding / CSRF protection)."""
    if _ALLOWLIST_HOSTS:
        host = request.headers.get("host")
        if host and not _is_allowed_host(host):
            return JSONResponse(
                status_code=403,
                content={"error": {"message": f"403: Host '{host}' outside allowlist_hosts",
                                   "type": "invalid_host", "code": 403}}
            )
        origin = request.headers.get("origin")
        if origin and not _is_allowed_origin(origin):
            return JSONResponse(
                status_code=403,
                content={"error": {"message": f"403: Origin '{origin}' outside allowlist_hosts",
                                   "type": "invalid_origin", "code": 403}}
            )
    return await call_next(request)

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


# Local uids the agent-pipe unix socket admits: root, the service uid and the operator.
ALLOWED_LOCAL_UIDS = frozenset((0, 815, 1000))


async def peercred_auth_mw(request, call_next):
    """SO_PEERCRED on the unix socket: an allowed uid becomes a principal, others get 401.
    Only the transport's scope marks a unix-socket request, never a header."""
    scope = getattr(request, "scope", None) or {}
    if scope.get("is_unix_socket") is not True:
        return await call_next(request)
    peercred = scope.get("peercred")
    if peercred and len(peercred) >= 2 and peercred[1] in ALLOWED_LOCAL_UIDS:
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


# What a browser loads before it can sign in. Everything else behind the Portal needs the session.
SIGN_IN_PATHS = frozenset({
    "/login", "/portal/login", "/portal/logout", "/sw.js", "/portal/manifest.webmanifest",
    "/portal/icon.svg", "/portal/icon-192.png", "/portal/icon-512.png",
    "/.well-known/oauth-authorization-server", "/portal/register", "/portal/authorize", "/portal/token"})


def _own_page(conn):
    """Not sent by another site's page. To a browser every machine of a tailnet is one site, so a page on another
    machine sends the Portal's cookie too."""
    origin = conn.headers.get("origin")
    return origin is None or origin.partition("://")[2] == conn.headers.get("host")


class TailnetSignIn:
    """Outermost ASGI app: a request that comes through the tailnet needs a Portal session, websockets included.

    The accepted socket decides, so no header takes the sign-in away. The [ports].agent_pipe listener and the unix
    socket serve this machine; any other listener is the one `tailscale serve` forwards to. A tailnet address on
    [ports].agent_pipe signs in too: a host that binds it wider, or an older forward that names its caller."""

    def __init__(self, app, *, local_port, tailnet, signed_in):
        self.app, self.local_port, self.signed_in = app, local_port, signed_in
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

    async def __call__(self, scope, receive, send):
        if scope["type"] == "lifespan" or not self._through_tailnet(scope):
            return await self.app(scope, receive, send)
        scope["mios_tailnet"] = True        # [portal].require_login = false never applies here (portal.py)
        conn = HTTPConnection(scope)
        if _own_page(conn) and (scope["path"] in SIGN_IN_PATHS or self.signed_in(conn)):
            return await self.app(scope, receive, send)
        if scope["type"] == "websocket":
            return await send({"type": "websocket.close", "code": 1008})
        if scope["method"] == "GET" and "text/html" in conn.headers.get("accept", ""):
            response = RedirectResponse("/login", status_code=303)
        else:
            response = JSONResponse({"error": "sign in to the MiOS Portal first"}, status_code=401)
        await response(scope, receive, send)


# The Portal is the login of the other MiOS services: they ask /portal/session about each request. A program gets a
# token for one service's host through the MCP authorization flow (OAuth 2.1 with PKCE).
signin_router = APIRouter()
CODE_TTL_S = 60
_CODES: dict[str, dict] = {}    # the authorization codes not used yet

_ALLOW_HTML = """<!doctype html><html lang="en"><head><meta charset="utf-8"><title>MiOS sign-in</title>
<meta name="viewport" content="width=device-width, initial-scale=1"></head><body><h1>Allow this program?</h1>
<p>A program on this device asks to use <b>{host}</b> as <b>{user}</b>.</p><form method="post"><button>Allow</button></form>
<p>If you did not start this, close the page.</p></body></html>"""


def _signature(body, host):
    from mios_pipe.routing import portal
    return hmac.new(portal._PORTAL_SECRET, f"{body}|{host}".encode(), hashlib.sha256).hexdigest()


def _session_user(token, host=""):
    """The user of a token made for host, or of the Portal's own session without one; "" for any other token."""
    from mios_pipe.routing import portal
    body, _, signature = (token or "").partition(".")
    if not (hmac.compare_digest(signature.encode(), _signature(body, host).encode()) if host
            else portal._portal_token_ok(token)):
        return ""
    user, _, expires = base64.urlsafe_b64decode(body + "==").decode().rpartition("|")
    return user if int(expires) > time.time() else ""


def after_login(request):
    """Where the login goes next: back to the authorization that asked for it, else the Portal home."""
    page = request.cookies.get("mios_next", "")
    return page if page.startswith("/portal/authorize?") else "/"


@signin_router.get("/portal/session")
async def portal_session(request: Request, host: str = "") -> JSONResponse:
    """Who is signed in: for a service on this machine, about one of its requests."""
    from mios_pipe.memory import pg
    from mios_pipe.routing import portal
    if "mios_tailnet" in request.scope:
        return JSONResponse({"error": "this machine only"}, status_code=404)
    bearer = request.headers.get("authorization", "")[len("Bearer "):].strip()
    user = _session_user(bearer, host) or (not host and _session_user(request.cookies.get(portal.PORTAL_COOKIE)))
    rows = await pg.execute("SELECT name FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                            " AND password_hash IS NOT NULL", {"user": user}, fetch=True) if user else []
    if rows:
        return JSONResponse({"signed_in": True, "user": user}, headers={"Cache-Control": "no-store"})
    return JSONResponse({"signed_in": False}, status_code=503 if rows is None else 401)


@signin_router.get("/.well-known/oauth-authorization-server")
async def oauth_metadata(request: Request) -> JSONResponse:
    here = str(request.base_url).rstrip("/")
    return JSONResponse({
        "issuer": here, "authorization_endpoint": f"{here}/portal/authorize", "token_endpoint": f"{here}/portal/token",
        "registration_endpoint": f"{here}/portal/register", "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"], "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"]})


@signin_router.post("/portal/register")
async def oauth_register(request: Request) -> JSONResponse:
    """A program registers itself. Nothing is kept: PKCE and a redirect to the person's own device protect the code."""
    try:
        redirects = (await request.json())["redirect_uris"]
    except (ValueError, KeyError, TypeError):
        return JSONResponse({"error": "invalid_client_metadata"}, status_code=400)
    return JSONResponse({"client_id": "mios", "redirect_uris": redirects, "token_endpoint_auth_method": "none",
                         "grant_types": ["authorization_code"], "response_types": ["code"]}, status_code=201)


@signin_router.api_route("/portal/authorize", methods=["GET", "POST"])
async def oauth_authorize(request: Request) -> Response:
    """Ask the signed-in person, then send a single-use code to the program on their device."""
    from mios_pipe.routing import portal
    ask = request.query_params
    host, back = urlsplit(ask.get("resource", "")).netloc.lower(), ask.get("redirect_uri", "")
    to = urlsplit(back)
    if not (host and ask.get("code_challenge") and ask.get("code_challenge_method") == "S256"
            and ask.get("response_type") == "code" and to.scheme == "http"
            and to.hostname in ("127.0.0.1", "localhost", "::1") and _own_page(request)):
        return JSONResponse({"error": "invalid_request"}, status_code=400)
    user = _session_user(request.cookies.get(portal.PORTAL_COOKIE))
    if not user:
        response = RedirectResponse("/login", status_code=303)
        response.set_cookie("mios_next", f"{request.url.path}?{request.url.query}", max_age=600, httponly=True,
                            samesite="lax", path="/portal/login")
        return response
    if request.method == "GET":
        return HTMLResponse(_ALLOW_HTML.format(host=html.escape(host), user=html.escape(user)), headers={
            "Cache-Control": "no-store", "Content-Security-Policy": "frame-ancestors 'none'"})
    now = time.time()
    for old in [c for c, grant in _CODES.items() if grant["expires"] < now]:
        del _CODES[old]
    code = secrets.token_urlsafe(32)
    _CODES[code] = {"expires": now + CODE_TTL_S, "user": user, "host": host, "back": back,
                    "challenge": ask["code_challenge"]}
    answer = urlencode({"code": code, **({"state": ask["state"]} if "state" in ask else {})})
    return RedirectResponse(f"{back}{'&' if to.query else '?'}{answer}", status_code=303)


@signin_router.post("/portal/token")
async def oauth_token(request: Request) -> JSONResponse:
    """Change a code for a token that works on one host."""
    from mios_pipe.routing import portal
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace")))
    grant = _CODES.pop(form.get("code", ""), None)      # taken out first: a code never gets a second try
    proof = base64.urlsafe_b64encode(hashlib.sha256(form.get("code_verifier", "").encode()).digest()).rstrip(b"=")
    if not (grant and grant["expires"] > time.time() and form.get("grant_type") == "authorization_code"
            and form.get("redirect_uri") == grant["back"] and hmac.compare_digest(proof, grant["challenge"].encode())):
        return JSONResponse({"error": "invalid_grant"}, status_code=400)
    body = portal._portal_make_token(grant["user"]).partition(".")[0]
    return JSONResponse({"access_token": f"{body}.{_signature(body, grant['host'])}", "token_type": "Bearer",
                         "expires_in": portal.PORTAL_SESSION_TTL}, headers={"Cache-Control": "no-store"})
