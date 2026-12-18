# AI-hint: WEB PORTAL helper logic + PWA asset builders + the swarm-roster probe, extracted VERBATIM from server.py (refactor R10 wave).
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import asyncio
import base64
import glob
import hashlib
import hmac
import logging
import os
import re
import sys
import time
from typing import Any, Optional

import httpx
from fastapi import APIRouter, Request, WebSocket, BackgroundTasks
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse, Response

import mios_credentials
from mios_jsonsalvage import loads_lenient as _loads_lenient
from mios_pipe.kernel.config import PROBE_VERIFY_TLS as _PROBE_VERIFY_TLS
from mios_pipe.routing import portal_person, portal_proxy, portal_term

log = logging.getLogger("mios-agent-pipe")

_probe_auth_headers = None
_agent_lane = None
_AGENT_REGISTRY = None
_sanitize_tool_text = None
websockets = None

def configure(*, probe_auth_headers=None, agent_lane=None,
              agent_registry=None, sanitize_tool_text=None,
              websockets=None) -> None:
    g = globals()
    if probe_auth_headers is not None:
        g["_probe_auth_headers"] = probe_auth_headers
    if agent_lane is not None:
        g["_agent_lane"] = agent_lane
    if agent_registry is not None:
        g["_AGENT_REGISTRY"] = agent_registry
    if sanitize_tool_text is not None:
        g["_sanitize_tool_text"] = sanitize_tool_text
    if websockets is not None:
        g["websockets"] = websockets

PORTAL_PUBLIC_HOST = os.environ.get("MIOS_PUBLIC_HOST", "").strip() or "localhost"

def _portal_toml() -> dict:
    try:
        import mios_toml
        return mios_toml.load_merged()
    except Exception:
        return {}

_PORTAL_TOML = _portal_toml()

def _pcfg(section: str, key: str, default=None):
    return (_PORTAL_TOML.get(section) or {}).get(key, default)

def _portal_port(env: str, key: str, default: int) -> int:
    """One [ports] value: MIOS_PORT_* -> [ports].<key> -> the SSOT literal.

    Law 5/7: the literal is the SSOT's own number (check_port_fallbacks holds the
    two in agreement), not a stale one -- the previous defaults named stale and
    retired ports. A set-but-EMPTY env var (bare `KEY=` in install.env, which
    Law 10 permits) must not win over the config tier, and a non-numeric value
    must not 500 the portal page, so each candidate is tried in turn."""
    for cand in (os.environ.get(env), _pcfg("ports", key, None), default):
        if cand is None or not str(cand).strip():
            continue
        try:
            return int(str(cand).strip())
        except (TypeError, ValueError):
            continue
    return default

def _portal_login() -> tuple:
    """(password, user) from mios_credentials.portal_login: the imported credstore, then the
    process environment unless install.env carries it; never a tier default -- none refuses all."""
    return mios_credentials.portal_login(_PORTAL_TOML, log)

PORTAL_PASSWORD, PORTAL_USER = _portal_login()
_portal_rl = os.environ.get("MIOS_PORTAL_REQUIRE_LOGIN")
if _portal_rl is None:
    _portal_rl = str(_pcfg("portal", "require_login", True))
PORTAL_REQUIRE_LOGIN = _portal_rl.strip().lower() not in (
    "0", "false", "no", "off")
PORTAL_SESSION_TTL = int(os.environ.get("MIOS_PORTAL_SESSION_TTL")
                         or _pcfg("portal", "session_ttl") or 604800)
PORTAL_COOKIE = "mios_portal"
_portal_secret_cfg = (os.environ.get("MIOS_PORTAL_SECRET")
                      or _pcfg("portal", "secret") or "")

def _portal_session_key() -> bytes:
    """Stretch password-derived keys once per worker; explicit secrets stay stable. A fixed, versioned domain separator
    preserves restart/multiworker agreement without storing another secret. Changing the password or work factor revokes
    derived sessions. Upgrade from the old single-hash key requires a new login."""
    if _portal_secret_cfg or not PORTAL_PASSWORD:  # no credential: a "" key would be public
        return _portal_secret_cfg.encode("utf-8") if _portal_secret_cfg else os.urandom(32)
    # Everybody can compute a key from a published password, so that machine has its own.
    if key := mios_credentials.session_key(PORTAL_PASSWORD):
        return key
    raw = os.environ.get("MIOS_PORTAL_SESSION_KDF_ITERATIONS")
    if raw in (None, ""):
        raw = _pcfg("portal", "session_kdf_iterations", 600000)
    if type(raw) not in (int, str):
        raise ValueError("portal.session_kdf_iterations must be an integer >= 600000")
    try:
        iterations = int(raw)
    except ValueError:
        raise ValueError("portal.session_kdf_iterations must be an integer >= 600000") from None
    if iterations < 600000:
        raise ValueError("portal.session_kdf_iterations must be an integer >= 600000")
    return hashlib.pbkdf2_hmac("sha256", PORTAL_PASSWORD.encode("utf-8"),
                               b"mios-portal-session|v2", iterations)

_PORTAL_SECRET = _portal_session_key()

def _portal_make_token(user: str, ttl: Optional[int] = None) -> str:
    """Stateless signed session token: b64(user|exp).hmac(secret)."""
    exp = int(time.time()) + (ttl or PORTAL_SESSION_TTL)
    body = base64.urlsafe_b64encode(
        f"{user}|{exp}".encode("utf-8")).decode("ascii").rstrip("=")
    sig = hmac.new(_PORTAL_SECRET, body.encode("ascii"),
                   hashlib.sha256).hexdigest()[:32]
    return f"{body}.{sig}"

def _portal_token_ok(tok: Optional[str]) -> bool:
    if not tok or "." not in tok:
        return False
    body, _, sig = tok.partition(".")
    exp_sig = hmac.new(_PORTAL_SECRET, body.encode("ascii"),
                       hashlib.sha256).hexdigest()[:32]
    if not hmac.compare_digest(sig, exp_sig):
        return False
    try:
        pad = "=" * (-len(body) % 4)
        # Strictly: the same key signs other texts (auth._signature), and each of those has a "|".
        _, _, exp = base64.b64decode(body + pad, b"-_", validate=True).decode("utf-8").partition("|")
        return int(exp) > int(time.time())
    except Exception:
        return False

def _login_required(request: Any) -> bool:
    """[portal].require_login, and always for a request auth.TailnetSignIn marked as coming through the tailnet."""
    return PORTAL_REQUIRE_LOGIN or "mios_tailnet" in (getattr(request, "scope", None) or {})

def _cookie_ok(conn: Any) -> bool:      # mios_signed_in: auth.TailnetSignIn has signed this request in
    return bool((getattr(conn, "scope", None) or {}).get("mios_signed_in")) or _portal_token_ok(conn.cookies.get(PORTAL_COOKIE))

def _portal_term_settings() -> Optional["portal_term.Settings"]:
    return portal_term.settings_or_none(_PORTAL_TOML)

def _portal_authed(request: Request) -> bool:
    if not _login_required(request) or _cookie_ok(request):
        return True
    auth = request.headers.get("authorization", "")
    return auth.lower().startswith("bearer ") and _portal_token_ok(auth[7:].strip())

def _portal_unit_hidden(quadlet_file: str) -> bool:
    base = os.path.basename(quadlet_file)
    if not base.endswith(".container"):
        return False
    unit = base[:-len(".container")] + ".service"
    try:
        import subprocess
        out = subprocess.run(
            ["systemctl", "show", "-p", "LoadState", "-p", "ConditionResult",
             "--value", unit], capture_output=True, text=True, timeout=4)
        vals = [v.strip() for v in out.stdout.splitlines()]
        load = vals[0] if len(vals) > 0 else ""   # -p order: LoadState first
        cond = vals[1] if len(vals) > 1 else ""    # then ConditionResult
        return load == "masked" or cond == "no"
    except Exception:  # noqa: BLE001 -- never hide a service on a query error
        return False

def _discover_portal_services() -> list[dict]:
    """Scan the Quadlet *.container files for io.podman_desktop.openInBrowser
    labels -> {name, port, local health URL}. Adds the host Cockpit service.
    Deduped by port, sorted by name. SSOT: the quadlet labels, not a list.
    Masked / condition-gated-OFF units are dropped (see _portal_unit_hidden)."""
    svcs: list[dict] = []
    seen: set[str] = set()
    for d in ("/etc/containers/systemd", "/usr/share/containers/systemd"):
        for f in sorted(glob.glob(os.path.join(d, "*.container"))):
            title = url = cname = ""
            try:
                for line in open(f, encoding="utf-8", errors="replace"):
                    s = line.strip()
                    if "openInBrowser=" in s:
                        url = s.split("openInBrowser=", 1)[1].strip()
                    elif "image.title=" in s:
                        title = s.split("image.title=", 1)[1].strip()
                    elif s.startswith("ContainerName="):
                        cname = s.split("=", 1)[1].strip()
            except OSError:
                continue
            m = re.search(r"(https?)://[^:/]+:(\d+)(/\S*)?", url)
            if not m or (m.group(3) or "").startswith("/v1"):   # an API behind MiOS AI, no page of its own
                continue
            scheme, port, path = m.group(1), m.group(2), (m.group(3) or "/")
            if port in seen:
                continue
            if _portal_unit_hidden(f):
                continue
            seen.add(port)
            name = (title or os.path.basename(f).replace(".container", ""))
            name = name.replace("mios-", "").replace("-", " ").strip().title()
            if not cname:
                cname = os.path.basename(f).replace(".container", "")
            svcs.append({"name": name, "port": int(port), "path": path,
                         "container_name": cname, "kind": "",
                         "local": f"{scheme}://127.0.0.1:{port}{path}"})
    host_svcs = {"cockpit": ("Cockpit", "http", ""),
                 "hermes_dashboard": ("Hermes Dashboard", "http", ""),
                 "code_server": ("Code Server", "http", ""),
                 "ttyd_bash": ("Terminal · Bash", "http", "terminal"),
                 "ttyd_powershell": ("Terminal · PowerShell", "http", "terminal")}
    try:
        import mios_toml
        merged = mios_toml.load_merged()
        ports = mios_toml.section(merged, "ports")
    except Exception:
        ports = {}
    for key, (label, scheme, kind) in host_svcs.items():
        p = ports.get(key)
        if not p or str(p) in seen:
            continue
        seen.add(str(p))
        svcs.append({"name": label, "port": int(p), "path": "/",
                     "container_name": "", "kind": kind,
                     "local": f"{scheme}://127.0.0.1:{p}/"})
    svcs.sort(key=lambda s: (s.get("kind") != "terminal", s["name"].lower()))
    return svcs

_PORTAL_SERVICES = portal_person.visible(_discover_portal_services())

def _host_stats() -> dict:
    """Cheap host telemetry from /proc (no psutil dependency)."""
    out: dict[str, Any] = {"cpu": os.cpu_count()}
    try:
        out["host"] = open("/proc/sys/kernel/hostname").read().strip()
    except OSError:
        pass
    try:
        out["load"] = open("/proc/loadavg").read().split()[:3]
    except OSError:
        pass
    try:
        mi: dict[str, int] = {}
        for line in open("/proc/meminfo"):
            k, _, v = line.partition(":")
            if v:
                mi[k.strip()] = int(v.split()[0])
        tot, avail = mi.get("MemTotal", 0), mi.get("MemAvailable", 0)
        if tot:
            out["mem_used_pct"] = round((tot - avail) * 100 / tot)
            out["mem_total_gb"] = round(tot / 1048576, 1)
    except (OSError, ValueError):
        pass
    try:
        out["uptime_s"] = int(float(open("/proc/uptime").read().split()[0]))
    except (OSError, ValueError):
        pass
    return out

_PODMAN_PS_SNAPSHOT = os.environ.get(
    "MIOS_PODMAN_PS_SNAPSHOT", "/var/lib/mios/podman-ps.json")

async def _podman_ps() -> dict:
    data = None
    try:
        with open(_PODMAN_PS_SNAPSHOT, "rb") as _f:
            data = _loads_lenient(_f.read() or b"[]")
    except Exception:
        data = None
    if data is None:
        try:
            proc = await asyncio.create_subprocess_exec(
                "podman", "ps", "-a", "--format", "json",
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL)
            out, _ = await asyncio.wait_for(proc.communicate(), timeout=4.0)
            data = _loads_lenient(out or b"[]")
        except Exception:
            try: proc.kill()
            except: pass
            return {"port": {}, "name": {}}
    by_port: dict[int, dict] = {}
    by_name: dict[str, dict] = {}
    for c in data if isinstance(data, list) else []:
        names = c.get("Names") or []
        info = {"container": (names[0] if names else (c.get("Id") or "")[:12]),
                "state": str(c.get("State", "")).lower(),
                "image": c.get("Image", "")}
        for nm in names:
            by_name[str(nm)] = info
        for p in (c.get("Ports") or []):
            hp = p.get("host_port") if isinstance(p, dict) else None
            if hp:
                by_port[int(hp)] = info
    return {"port": by_port, "name": by_name}

def _portal_theme_css(merged=None, edge=True) -> str:
    """The [colors] roles as :root custom properties (portal_glass.roles_css) in a <style>, plus the [theme.edge]
    terminal card rules unless edge=False; "" without a palette."""
    try:
        from mios_pipe.routing import portal_edge, portal_glass
        decl = portal_glass.roles_css(merged)
    except Exception:
        return ""
    return (f"<style>{decl}</style>" if decl else "") + (portal_edge.style_block(safe=True) if edge else "")


def _portal_glass_head(merged=None) -> str:
    """What a Portal page without the home shell puts in its head (portal_glass.glass_head)."""
    from mios_pipe.routing import portal_glass
    return portal_glass.glass_head(merged)

# The static PWA assets live in portal_assets, imported where they were defined (icon read order kept);
# re-exported for the routes below, server.py and the tests (mios_portal.<name>).
from mios_pipe.routing import portal_assets  # noqa: E402
from mios_pipe.routing.portal_assets import (  # noqa: E402,F401 -- re-exported
    _PORTAL_ICON, _read_portal_asset, _PORTAL_ICON_192, _PORTAL_ICON_512,
    _PORTAL_MANIFEST, _PORTAL_SW, _PORTAL_LOGIN_HTML, _IOSTEST_HTML,
)

async def _portal_swarm_probe(name: str, cfg: dict, client) -> dict:
    ep = (cfg.get("endpoint") or "").rstrip("/")
    t0 = time.time()
    reachable, live = False, []
    try:  # OpenAI /v1/models
        r = await client.get(f"{ep}/models", headers=_probe_auth_headers(ep))
        if r.status_code < 500:
            reachable = True
            live = [str(m.get("id")) for m in
                    ((r.json() or {}).get("data") or [])
                    if isinstance(m, dict) and m.get("id")]
    except Exception:
        pass
    return {"name": name, "role": cfg.get("role", ""),
            "lane": _agent_lane(cfg), "endpoint": ep,
            "model": cfg.get("model", ""), "live_models": live[:8],
            "reachable": reachable, "ms": int((time.time() - t0) * 1000),
            "default": bool(cfg.get("default")),
            "fanout": bool(cfg.get("fanout", True)),
            "health_gate": bool(cfg.get("health_gate")),
            "strengths": cfg.get("strengths") or []}

async def portal_stats_logic(request: Request) -> JSONResponse:
    """Live server-side health of every discovered MiOS service + host
    stats + best-effort container state. Self-signed backends checked
    insecurely. The single source the dashboard polls."""
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    pmap = await _podman_ps()

    async def _check(svc: dict, client) -> dict:
        t0 = time.time()
        ok = False
        try:
            if svc.get("kind") == "terminal":           # it has a private socket, not a port
                _reader, writer = await asyncio.wait_for(asyncio.open_unix_connection(_terminal_socket(svc["port"])), 3)
                writer.close()
                ok = True
            else:
                r = await client.get(svc["local"])
                ok = r.status_code < 500
        except Exception:
            ok = False
        cinfo = (pmap["port"].get(svc["port"])
                 or pmap["name"].get(svc.get("container_name", ""), {}))
        pub_url = portal_proxy.resolve_public_url(
            request, svc, PORTAL_PUBLIC_HOST, str(_pcfg("portal", "public_host", "") or ""))
        emb, emb_url = portal_proxy.embed_metadata(request, svc, pub_url)
        return {"name": svc["name"], "port": svc["port"], "ok": ok,
                "ms": int((time.time() - t0) * 1000),
                "internal": svc["local"], "kind": svc.get("kind", ""),
                "container": cinfo.get("container", ""),
                "state": cinfo.get("state", ""),
                "image": cinfo.get("image", ""),
                "url": pub_url, "embeddable": emb, "embed_url": emb_url}
    async with httpx.AsyncClient(verify=_PROBE_VERIFY_TLS, timeout=4.0,
                                 follow_redirects=False) as client:
        services = await asyncio.gather(
            *[_check(s, client) for s in _PORTAL_SERVICES])
    return JSONResponse({"host": _host_stats(), "services": services,
                         "ts": int(time.time())})

async def portal_service_detail_logic(port: int, request: Request) -> JSONResponse:
    """On-demand detail for one service (clicked in the dashboard): live
    status + container state/image + recent log lines (best-effort)."""
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    svc = next((s for s in _PORTAL_SERVICES if s["port"] == port), None)
    if not svc:
        return JSONResponse({"error": "unknown service"}, status_code=404)
    pmap = await _podman_ps()
    cinfo = (pmap["port"].get(port)
             or pmap["name"].get(svc.get("container_name", ""), {}))
    logs = ""
    cname = cinfo.get("container", "")
    if cname:
        try:
            proc = await asyncio.create_subprocess_exec(
                "podman", "logs", "--tail", "40", cname,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.STDOUT)
            out, _ = await asyncio.wait_for(proc.communicate(), timeout=5.0)
            logs = _sanitize_tool_text((out or b"").decode(
                "utf-8", "replace"))[-4000:]
        except Exception:
            try: proc.kill()
            except: pass
            logs = ""
    ok = False
    async with httpx.AsyncClient(verify=_PROBE_VERIFY_TLS, timeout=4.0,
                                 follow_redirects=False) as client:
        try:
            r = await client.get(svc["local"])
            ok = r.status_code < 500
        except Exception:
            ok = False
    pub_url = portal_proxy.resolve_public_url(
        request, svc, PORTAL_PUBLIC_HOST, str(_pcfg("portal", "public_host", "") or ""))
    emb, emb_url = portal_proxy.embed_metadata(request, svc, pub_url)
    return JSONResponse({
        "name": svc["name"], "port": port, "ok": ok,
        "internal": svc["local"],
        "url": pub_url, "embeddable": emb, "embed_url": emb_url,
        "container": cname, "state": cinfo.get("state", ""),
        "image": cinfo.get("image", ""), "logs": logs})

async def portal_swarm_logic(request: Request) -> JSONResponse:
    """Live SWARM roster ('emitters for all nodes/
    endpoints to confirm live the nodes/models/endpoints'): every registered
    agent/node with live reachability + the model(s) it actually serves
    (probed, not just configured). health_gate client nodes (mobile/Tailscale)
    show up/down as they join/leave the swarm."""
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    async with httpx.AsyncClient(verify=_PROBE_VERIFY_TLS, timeout=3.0,
                                 follow_redirects=False) as client:
        agents = await asyncio.gather(
            *[sys.modules["mios_portal"]._portal_swarm_probe(n, c, client)
              for n, c in _AGENT_REGISTRY.items()])
    agents.sort(key=lambda a: (not a["reachable"], a["name"]))
    up = sum(1 for a in agents if a["reachable"])
    return JSONResponse({"agents": agents, "up": up,
                         "total": len(agents), "ts": int(time.time())})


def _terminal_socket(port: int) -> str:
    """The private socket of the web terminal behind this port ([ttyd].socket). Only its owner and this process may open it."""
    for variant in ("bash", "powershell"):
        if port == _portal_port(f"MIOS_PORTS_TTYD_{variant.upper()}", f"ttyd_{variant}", 0):
            return portal_person.terminal_socket(variant) or str(_pcfg("ttyd", "socket", "") or "").replace("{variant}", variant)
    return ""

async def portal_term_ws_logic(ws: WebSocket, port: int):
    """Same-origin WebSocket bridge to a loopback ttyd. The operator's device
    reaches the portal but NOT ttyd directly (a private socket,
    not tailscale-served), so the native xterm embed connects here and we proxy
    to ttyd inside the VM -- works from any device with no per-port serve."""
    if PORTAL_REQUIRE_LOGIN and not _cookie_ok(ws):
        await ws.close(code=1008)
        return
    if port not in {s["port"] for s in _PORTAL_SERVICES
                    if s.get("kind") == "terminal"}:
        await ws.close(code=1008)
        return

    def connect():
        return websockets.unix_connect(_terminal_socket(port), "ws://localhost/ws", subprotocols=["tty"],
                                       max_size=None, open_timeout=10)
    # ?resume= asks for a resumable terminal (portal_term); a reattach also needs this connection's Portal identity.
    resume = portal_term.resume_of(ws)
    if resume is not None and (term_settings := _portal_term_settings()) is not None:
        return await portal_term.serve(ws, port, portal_term.identity(ws, PORTAL_COOKIE, _portal_token_ok), resume, connect, term_settings)
    await ws.accept(subprotocol="tty")
    try:
        upstream = await connect()
    except Exception as e:
        log.warning("portal term proxy: terminal :%s connect failed -- %s", port, e)
        try:
            await ws.close(code=1011)
        except Exception:
            pass
        return
    await portal_proxy.bridge_ws(ws, upstream, encode_text=True)

async def portal_login_page_logic(request: Request, e: int = 0):
    if _portal_authed(request):
        return RedirectResponse("/", status_code=303)
    err = '<div class="err" role="alert">Incorrect password &mdash; try again.</div>' if e else ""
    if (getattr(request, "scope", None) or {}).get("mios_people"):
        err += '<input name="username" placeholder="Name" autocomplete="username">'
    html = _PORTAL_LOGIN_HTML.replace("{ERR}", err).replace("{OTHER}", (getattr(request, "scope", None) or {}).get("mios_offer", ""))
    from mios_pipe.routing import portal_glass, portal_home
    try:
        merged = portal_home._merged()
        theme = portal_glass.theme_attr(merged)
    except Exception:  # noqa: BLE001 -- the page still signs in without its SSOT look
        merged, theme = None, "dark"
    html = html.replace('<html lang="en">', f'<html lang="en" data-theme="{theme}">', 1)
    try:
        import mios_toml
        bg = mios_toml.colors(merged).get("bg", "")
    except Exception:  # noqa: BLE001
        bg = ""
    head = (f'<meta name="theme-color" content="{bg}">' if re.fullmatch(r"#[0-9A-Fa-f]{3,8}", bg or "") else "")
    head += portal_assets.pwa_head(merged)
    return HTMLResponse(html.replace("</head>", head + _portal_glass_head(merged) + "</head>"),
                        headers={"Cache-Control": "no-store, must-revalidate"})

def _cteq(left: str, right: str) -> bool:
    """Compare UTF-8 credentials; unencodable text never authenticates."""
    try:
        return hmac.compare_digest(left.encode("utf-8"), right.encode("utf-8"))
    except UnicodeError:
        return False

async def portal_login_logic(request: Request):
    from urllib.parse import parse_qs
    body = (await request.body()).decode("utf-8", "replace")
    pw = (parse_qs(body).get("password") or [""])[0]
    wants_json = "application/json" in request.headers.get("accept", "")
    if PORTAL_REQUIRE_LOGIN and (not PORTAL_PASSWORD or not _cteq(pw, PORTAL_PASSWORD)):
        if wants_json:
            return JSONResponse({"error": "incorrect password"}, status_code=401)
        return RedirectResponse("/login?e=1", status_code=303)
    token = _portal_make_token(PORTAL_USER)
    if wants_json:
        return JSONResponse({"token": token, "user": PORTAL_USER, "expires_in": PORTAL_SESSION_TTL})
    resp = RedirectResponse("/", status_code=303)
    resp.set_cookie(PORTAL_COOKIE, token, max_age=PORTAL_SESSION_TTL, httponly=True, samesite="lax", path="/")
    return resp

portal_router = APIRouter()

@portal_router.get("/portal/stats")
async def portal_stats(request: Request) -> JSONResponse:
    """Live server-side health of every discovered MiOS service + host stats +
    best-effort container state -- the single source the dashboard polls. Calls
    portal_stats_logic (same module)."""
    return await portal_stats_logic(request)

@portal_router.get("/portal/service/{port}")
async def portal_service_detail(port: int, request: Request) -> JSONResponse:
    """On-demand detail for one clicked service (live status + container state/image
    + recent log lines). Calls portal_service_detail_logic (same module)."""
    return await portal_service_detail_logic(port, request)

@portal_router.get("/portal/swarm")
async def portal_swarm(request: Request) -> JSONResponse:
    """Live swarm roster -- every registered agent/node probed for reachability +
    the model(s) it actually serves. Calls portal_swarm_logic (same module)."""
    return await portal_swarm_logic(request)

def _layered():
    """The layered SSOT for a static asset, or None (the asset then draws from the vendor palette)."""
    from mios_pipe.routing import portal_home
    try:
        return portal_home._merged()
    except Exception:  # noqa: BLE001 -- an icon or a manifest is not worth a failed request
        return None

@portal_router.get("/portal/icon.svg")
async def portal_icon() -> Response:
    """The app icon in the [colors] palette (portal_assets.icon_svg); no secret in it, open without a sign-in."""
    return Response(portal_assets.icon_svg(_layered(), "any"), media_type="image/svg+xml",
                    headers={"Cache-Control": "no-cache"})

@portal_router.get("/portal/icon-maskable.svg")
async def portal_icon_maskable() -> Response:
    """The full-bleed icon a launcher masks to its own shape (the mark inside the 80% safe zone)."""
    return Response(portal_assets.icon_svg(_layered(), "maskable"), media_type="image/svg+xml",
                    headers={"Cache-Control": "no-cache"})

@portal_router.get("/portal/icon-monochrome.svg")
async def portal_icon_monochrome() -> Response:
    """The bare mark an OS tints (notification and status icons)."""
    return Response(portal_assets.icon_svg(_layered(), "monochrome"), media_type="image/svg+xml",
                    headers={"Cache-Control": "no-cache"})

@portal_router.get("/portal/offline", response_class=HTMLResponse)
async def portal_offline() -> Response:
    """The page the service worker shows while the network is gone (static: no host, person or data in it)."""
    return HTMLResponse(portal_assets.offline_html(_layered()), headers={"Cache-Control": "no-cache"})

@portal_router.get("/portal/icon-192.png")
async def portal_icon_192() -> Response:
    if not _PORTAL_ICON_192:
        return Response(_PORTAL_ICON, media_type="image/svg+xml")
    return Response(_PORTAL_ICON_192, media_type="image/png")

@portal_router.get("/portal/icon-512.png")
async def portal_icon_512() -> Response:
    if not _PORTAL_ICON_512:
        return Response(_PORTAL_ICON, media_type="image/svg+xml")
    return Response(_PORTAL_ICON_512, media_type="image/png")

@portal_router.get("/portal/manifest.webmanifest")
async def portal_manifest() -> Response:
    """The web app manifest of the layered SSOT (portal_assets.manifest), the vendor's when that cannot be read."""
    merged = _layered()
    body = portal_assets.manifest_json(merged) if merged is not None else _PORTAL_MANIFEST
    return Response(body, media_type="application/manifest+json", headers={"Cache-Control": "no-cache"})

@portal_router.get("/portal/xterm.js")
async def portal_xterm_js() -> Response:
    return Response(_read_portal_asset("xterm.js"),
                    media_type="application/javascript")

@portal_router.get("/portal/xterm.css")
async def portal_xterm_css() -> Response:
    return Response(_read_portal_asset("xterm.css"), media_type="text/css")

@portal_router.get("/portal/addon-fit.js")
async def portal_addon_fit() -> Response:
    return Response(_read_portal_asset("addon-fit.js"),
                    media_type="application/javascript")

@portal_router.websocket("/portal/term/{port}")
async def portal_term_ws(ws: WebSocket, port: int):
    """Same-origin WebSocket bridge to a loopback ttyd terminal. Calls
    portal_term_ws_logic (same module)."""
    return await portal_term_ws_logic(ws, port)

@portal_router.post("/portal/login")
async def portal_login(request: Request):
    """Portal login POST -- validate the password + set the signed session cookie.
    Calls portal_login_logic (same module)."""
    return await portal_login_logic(request)

@portal_router.get("/portal/logout")
async def portal_logout():
    resp = RedirectResponse("/login", status_code=303)
    resp.delete_cookie(PORTAL_COOKIE, path="/")
    return resp

@portal_router.get("/sw.js")
async def portal_sw() -> Response:
    return Response(_PORTAL_SW, media_type="application/javascript")

@portal_router.get("/login", response_class=HTMLResponse)
async def portal_login_page(request: Request, e: int = 0):
    """Portal login page. Calls portal_login_page_logic (same module)."""
    return await portal_login_page_logic(request, e)

@portal_router.get("/iostest", response_class=HTMLResponse)
async def iostest_page():
    return HTMLResponse(_IOSTEST_HTML,
                        headers={"Cache-Control": "no-store, must-revalidate"})

@portal_router.get("/portal/configurator")
async def portal_configurator_redirect(request: Request):
    """The old settings page's address leads to the Portal's Settings."""
    return RedirectResponse("/configure" if _portal_authed(request) else "/login", status_code=303)

@portal_router.get("/mios.html")
async def portal_mios_html_redirect(request: Request):
    return await portal_configurator_redirect(request)

@portal_router.get("/portal/terminal/{port}", response_class=HTMLResponse)
async def portal_terminal_page(port: int, request: Request):
    if not _portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    svc = next((s for s in _PORTAL_SERVICES if s["port"] == port and s.get("kind") == "terminal"), None)
    if not svc:
        return JSONResponse({"error": "unknown terminal"}, status_code=404)
    try:
        import mios_toml
        palette = mios_toml.colors()
    except Exception:
        palette = {}
    try:
        from mios_pipe.routing import portal_glass, portal_home
        font = portal_glass.style_tokens(portal_home._merged()).get("terminal_font_px", 0)
    except Exception:  # noqa: BLE001 -- xterm's own size
        font = 0
    keepalive = portal_term.page_config(_portal_term_settings())
    return HTMLResponse(portal_proxy.render_terminal_html(port, svc["name"], palette, _portal_glass_head(), font, keepalive),
                        headers={"Cache-Control": "no-store, must-revalidate"})

@portal_router.get("/portal/search")
async def portal_search_proxy(request: Request):
    if not _portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    return await portal_proxy.proxy_search(request, verify=_PROBE_VERIFY_TLS)

@portal_router.get("/portal/proxy/{port}")
async def portal_proxy_root(port: int, request: Request):
    if not _portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    return RedirectResponse(f"/portal/proxy/{port}/", status_code=307)

@portal_router.api_route("/portal/proxy/{port}/{path:path}", methods=["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"])
async def portal_proxy_http_route(port: int, path: str, request: Request):
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    return await portal_proxy.proxy_http(request, port, path, {int(s["port"]): s for s in _PORTAL_SERVICES}, verify=_PROBE_VERIFY_TLS)

@portal_router.websocket("/portal/proxy/{port}/{path:path}")
async def portal_proxy_ws_route(ws: WebSocket, port: int, path: str):
    if PORTAL_REQUIRE_LOGIN and not _cookie_ok(ws):
        await ws.close(code=1008)
        return
    await portal_proxy.proxy_ws(ws, port, path, {int(s["port"]): s for s in _PORTAL_SERVICES},
                                ws_connect=websockets.connect if websockets else None)

def run_db_reseed_bg():
    import tempfile
    import subprocess

    import mios_toml
    from mios_pipe.kernel.config import to_toml

    tmp_path = None
    try:
        merged = mios_toml.load_merged()
        with tempfile.NamedTemporaryFile(suffix=".toml", delete=False, mode="w", encoding="utf-8") as tmp:
            tmp.write(to_toml(merged))
            tmp_path = tmp.name

        env = os.environ.copy()
        env["MIOS_TOML"] = tmp_path
        env["MIOS_VENDOR_TOML"] = tmp_path

        seeder_path = os.environ.get("MIOS_SEED_DB_CONFIG", "/usr/libexec/mios/seed-db-config.py")

        subprocess.run([sys.executable, seeder_path], env=env, check=True)
    except Exception:
        log.error("Failed to run background db-config re-seed")
    finally:
        if tmp_path and os.path.exists(tmp_path):
            try:
                os.remove(tmp_path)
            except Exception:
                pass

@portal_router.get("/portal/config")
async def get_portal_config(request: Request):
    """GET /portal/config -> the layered mios.toml, redacted like miosd's GET."""
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)

    from mios_pipe.routing import portal_settings
    if getattr(request, "query_params", {}).get("about"):  # defaults and explanations for the Settings page
        return await asyncio.to_thread(portal_settings.about_response, request)
    try:
        text, mark = await asyncio.to_thread(portal_settings.in_use)
        return Response(content=text, media_type="text/plain", headers={"ETag": mark, "Cache-Control": "no-store"})
    except Exception:
        log.error("Failed to load/serialize layered config")
        return Response(content="Unable to load configuration", status_code=500, media_type="text/plain")

@portal_router.post("/portal/config")
async def post_portal_config(request: Request, background_tasks: BackgroundTasks):
    """POST /portal/config -> Receive replacement TOML, write to USER TOML layer,
    and trigger db-config re-seeding in background."""
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)

    from mios_pipe.kernel.config import (REDACTED_ARRAY_REFUSAL, UNRESOLVED_REFUSAL,
                                         AmbiguousRedactedArray, TiersUnresolved,
                                         portal_post_toml, validate_config, write_user_config)
    toml_text = portal_post_toml(request.headers.get("content-type", ""), await request.body())
    if toml_text is None:
        return JSONResponse({"error": 'Invalid JSON envelope: expected {"toml": "<text>"}'}, status_code=400)

    try:
        import tomllib as _toml
    except ImportError:
        import tomli as _toml  # type: ignore

    try:
        parsed_config = _toml.loads(toml_text)
    except Exception:
        log.warning("Invalid TOML posted to /portal/config")
        return JSONResponse({"error": "Invalid TOML syntax"}, status_code=400)

    live_config = None
    try:
        import mios_toml
        from mios_pipe.routing import portal_settings
        if request.headers.get("if-match") not in (None, portal_settings.in_use()[1]):  # nothing awaits from here to the write
            return JSONResponse({"error": portal_settings.CHANGED_MEANWHILE}, status_code=412)
        live_config = mios_toml.load_merged()
    except Exception:
        log.warning("validate_config: could not load live config for drop-check")

    ok, errors = validate_config(toml_text, live_config)
    if not ok:
        log.warning("Rejected unsafe config POST (422): %d checks failed", len(errors))
        return JSONResponse({"error": "validation failed", "errors": errors},
                            status_code=422)

    try:
        write_user_config(parsed_config, live_config=live_config, proof=PORTAL_REQUIRE_LOGIN and PORTAL_PASSWORD)

        background_tasks.add_task(run_db_reseed_bg)

        return JSONResponse({"status": "ok"})
    except AmbiguousRedactedArray:
        log.warning("Refused ambiguous redacted array edit")
        return JSONResponse({"error": REDACTED_ARRAY_REFUSAL}, status_code=409)
    except Exception as e:  # TiersUnresolved: refused, nothing was written
        log.error("Failed to save configuration")
        return JSONResponse({"error": UNRESOLVED_REFUSAL if isinstance(e, TiersUnresolved) else "Unable to save configuration"}, status_code=500)

_THEME_RENDER_BIN = os.environ.get(
    "MIOS_THEME_RENDER", "/usr/libexec/mios/mios-dotfiles-render")

def _portal_user_toml_path() -> str:
    """The user-layer override path, resolved exactly like mios_toml's USER
    layer: $MIOS_USER_TOML, else $XDG_CONFIG_HOME/mios/mios.toml, else
    ~/.config/mios/mios.toml. Read-only -- used only to report presence."""
    return (os.environ.get("MIOS_USER_TOML")
            or os.path.join(
                os.environ.get("XDG_CONFIG_HOME",
                               os.path.expanduser("~/.config")),
                "mios", "mios.toml"))

def _portal_theme_check() -> dict:
    """Run ``mios-theme-render check`` and report the projection state WITHOUT
    ever writing. Returns {state, exit, summary}: state is 'PASS' (exit 0),
    'FAIL' (non-zero exit), or 'unknown' (the check could not be run at all --
    degrade-open, never raises). summary is the first PASS/FAIL line emitted."""
    import subprocess
    try:
        proc = subprocess.run([_THEME_RENDER_BIN, "check"],
                              capture_output=True, text=True, timeout=12)
    except Exception:  # noqa: BLE001 -- binary absent / timeout -> unknown
        return {"state": "unknown", "exit": None, "summary": ""}
    blob = (proc.stdout or "") + "\n" + (proc.stderr or "")
    summary = ""
    for line in blob.splitlines():
        if "PASS:" in line or "FAIL:" in line:
            summary = line.strip()
            break
    return {"state": "PASS" if proc.returncode == 0 else "FAIL",
            "exit": proc.returncode, "summary": summary}

def _portal_config_status() -> dict:
    merged: dict = {}
    try:
        import mios_toml
        merged = mios_toml.load_merged() or {}
    except Exception:  # noqa: BLE001 -- fall back to the single-file tomllib read
        merged = _portal_toml() or {}
    identity = merged.get("identity") if isinstance(
        merged.get("identity"), dict) else {}
    meta = merged.get("meta") if isinstance(merged.get("meta"), dict) else {}
    user = str(identity.get("mios_user") or identity.get("username") or "")
    version = str(meta.get("mios_version") or "")
    sections = sum(1 for v in merged.values() if isinstance(v, dict))
    user_path = _portal_user_toml_path()
    try:
        override = os.path.isfile(user_path)
    except Exception:  # noqa: BLE001
        override = False
    theme = _portal_theme_check()
    return {"user": user, "version": version, "sections": sections,
            "override": override, "override_path": user_path,
            "theme": theme.get("state", "unknown"),
            "theme_exit": theme.get("exit"),
            "theme_summary": theme.get("summary", "")}

@portal_router.get("/portal/config/status")
async def get_portal_config_status(request: Request):
    if not _portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    try:
        status = await asyncio.to_thread(_portal_config_status)
        return JSONResponse(status)
    except Exception as e:  # noqa: BLE001 -- never crash the dashboard fetch
        log.warning("portal config status unavailable: %s", e)
        return JSONResponse({"error": "unavailable"})

@portal_router.get("/configure", response_class=HTMLResponse)
async def portal_configure_page(request: Request):
    """The Portal, opened on its Settings page (links.ts startPlace)."""
    return await portal_page(request)

@portal_router.get("/", response_class=HTMLResponse)
async def portal_page(request: Request):
    """The Portal ([portal.home], portal_home.py); a plain list of the services while it has no page."""
    from mios_pipe.routing.portal_home import home_page
    return await home_page(request)

@portal_router.get("/v1", response_class=HTMLResponse)
async def portal_v1_chat_page(request: Request):
    """Local OpenAI-compatible chat front-end for MiOS-Portal sidebar."""
    fg = str(_pcfg("colors", "fg") or "#E7DFD3")
    bg = str(_pcfg("colors", "bg") or "#282262")
    cursor = str(_pcfg("colors", "cursor") or "#F35C15")
    return HTMLResponse(portal_proxy.render_v1_chat_html(fg, bg, cursor, str(_pcfg("owui", "model_id") or ""),
                                                      _portal_glass_head()))
