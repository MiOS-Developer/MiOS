# AI-hint: Account-gated discovery of remotely hosted cluster services and [remote.apps] from the canonical SSOT catalog.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, usr/share/mios/mios.toml [tailscale.services] [remote.apps]
# AI-functions: named_rows, remote_apps, get
"""Remotely hosted apps and services the signed-in person may open.

Names, routes and labels come from the same SSOT the Portal uses. A local enable switch
describes this host, not the fleet. Only a successful HTTPS probe makes a shared address
launchable. Entitlement is rechecked after the probes."""

from __future__ import annotations

import asyncio
import re
import time
from urllib.parse import urlsplit

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse

from mios_pipe import dock_pins, shared_login
from mios_pipe.kernel.httpclient import _get_client
from mios_pipe.routing import portal_home

PATH = "/portal/dock-catalog"
READ = "SELECT uid, meta FROM account WHERE " + dock_pins._IDENTITY
_ID = re.compile(r"[a-z0-9][a-z0-9-]{0,62}", re.ASCII)
_SUFFIX = re.compile(r"(?:[a-z0-9][a-z0-9-]{0,62}\.)+ts\.net", re.ASCII)
_ICON = "applications-internet"
_CACHE = None
_LOCK = asyncio.Lock()


def named_rows(merged, ssot, tailnet):
    """Stable shared service IDs from [tailscale.services]; existing desktop launcher IDs win."""
    suffix = str((tailnet or {}).get("suffix") or "").lower().strip(".")
    if not _SUFFIX.fullmatch(suffix):
        return []
    routes = ssot["serve"]["routes"]
    home = ssot["home"]
    launchers = merged.get("desktop", {}).get("launchers", {})
    candidates = portal_home.service_probe_targets(ssot, tailnet)
    rows, seen = [], set()
    for service in sorted(candidates):
        if not _ID.fullmatch(service):
            continue
        item = ssot["services"]["items"].get(service) or {}
        route_id = next((r for r in item.get("routes") or []
                         if routes.get(r, {}).get("proto") == "https"), None)
        if not route_id:
            continue
        route = routes[route_id]
        port_key = route.get("upstream", "")
        legacy = next(((key, value) for key, value in sorted(launchers.items())
                       if key.startswith("mios-svc-") and isinstance(value, dict)
                       and value.get("port_key") in (port_key, route_id)), None)
        key, launcher = legacy or ("mios-svc-" + service, {})
        if key in seen or not dock_pins._app_id(key):
            continue
        seen.add(key)
        path = (route.get("path") or "/") if route.get("front_door") else "/"
        app_path = home.get("app_paths", {}).get(port_key, home.get("app_paths", {}).get(route_id, "/"))
        path = path.rstrip("/") + "/" + str(app_path or "/").lstrip("/")
        if not path.startswith("/") or path.startswith("//") or any(c in path for c in "\\?#\r\n"):
            continue
        href = "https://" + service + "." + suffix + path
        if urlsplit(href).hostname != service + "." + suffix:
            continue
        label = (launcher.get("title") or home.get("labels", {}).get(port_key)
                 or home.get("labels", {}).get(route_id)
                 or (service.upper() if len(service) <= 3 else service.replace("-", " ").title()))
        rows.append({"id": key, "kind": "service", "service": service, "name": str(label),
                     "icon": str(launcher.get("icon") or _ICON), "href": href,
                     "local_id": key if legacy else "",
                     "local_port": ssot["ports"].get((launcher.get("port_key")
                                                     or (route_id if route_id in ssot["ports"] else port_key)), 0)})
    return rows


def remote_apps(merged):
    """[remote.apps] rows. These are browser applications beside desktop sessions, not invented names."""
    table = merged.get("remote", {}).get("apps", {})
    order = table.get("order") if isinstance(table, dict) else None
    if not isinstance(order, list):
        return []
    rows = []
    for app_id in order:
        spec = table.get(app_id) if isinstance(app_id, str) else None
        if not isinstance(spec, dict) or not _ID.fullmatch(app_id):
            continue
        label = spec.get("label")
        transport = spec.get("transport")
        if not isinstance(label, str) or not label or not isinstance(transport, str) or not transport:
            continue
        key = "mios-app-" + app_id
        if not dock_pins._app_id(key):
            continue
        rows.append({"id": key, "kind": "remote-app", "service": app_id, "name": label,
                     "icon": "applications-internet", "href": "", "transport": transport,
                     "local_id": "", "local_port": 0})
    return rows


async def _probe(client, href):
    try:
        response = await client.get(href)
        status = response.status_code
        return "online" if 200 <= status < 400 or status == 401 else "offline"
    except (httpx.HTTPError, OSError):
        return "offline"


async def discover():
    """One bounded discovery for the desktop. Cached facts contain no account or credentials."""
    global _CACHE
    merged = portal_home._merged()
    home = portal_home.home_config(merged)
    apps = remote_apps(merged)
    if home is None:
        return apps
    async with _LOCK:
        now = time.monotonic()
        if _CACHE and now - _CACHE[0] < home["cache_s"]:
            return _CACHE[1]
        ssot = portal_home.ssot_facts(merged, home)
        rc, raw = await portal_home._run(["tailscale", "status", "--json"], home["probe_timeout_s"])
        tailnet = portal_home.parse_tailnet(raw.decode("utf-8", "replace")) if rc == 0 else None
        rows = named_rows(merged, ssot, tailnet)
        client = await _get_client(probe_timeout=home["probe_timeout_s"])
        try:
            states = await asyncio.gather(*(_probe(client, row["href"]) for row in rows))
        finally:
            client.cookies.clear()
        rows = [{**row, "state": state} for row, state in zip(rows, states)]
        for app in apps:
            rows.append({**app, "state": "unknown"})
        _CACHE = (time.monotonic(), rows)
        return rows


def _may_use(person, service):
    from mios_pipe.auth import _may_use as allowed
    return allowed(person, service)


async def get(ask, uid, name, *, discover_rows=discover, may_use=None):
    """Kernel caller UID/name comes from dock_pins._answer; the login database confirms entitlement."""
    rows = await ask(READ, dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    discovered = await discover_rows()
    rows = await ask(READ, dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    person = rows[0]
    check = may_use or _may_use
    services = []
    for row in discovered:
        kind = row.get("kind") or "service"
        if kind == "service" and not check(person, row["service"]):
            continue
        href = row.get("href") or ""
        state = row.get("state") or "unknown"
        services.append({**row, "href": href if state == "online" else "", "state": state})
    return 200, {"services": services}


router = APIRouter()


@router.get(PATH)
async def dock_catalog(request: Request) -> JSONResponse:
    return await dock_pins._answer(request, lambda uid, name: get(shared_login.ask, uid, name))
