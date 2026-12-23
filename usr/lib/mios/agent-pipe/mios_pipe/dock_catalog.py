# AI-hint: Native dock's account-scoped, live shared web-service catalog. Canonical names and routes
# come from the same SSOT as the Portal; only a successful HTTPS probe makes a shared address launchable.
from __future__ import annotations

import asyncio
import re
import time
from urllib.parse import urlsplit

import httpx

from mios_pipe import dock_pins
from mios_pipe.routing import portal_home

PATH = dock_pins.CATALOG_PATH
READ = "SELECT uid, meta FROM account WHERE " + dock_pins._IDENTITY
_ID = re.compile(r"[a-z0-9][a-z0-9-]{0,62}", re.ASCII)
_SUFFIX = re.compile(r"(?:[a-z0-9][a-z0-9-]{0,62}\.)+ts\.net", re.ASCII)
_ICON = "applications-internet"
_CACHE = None
_LOCK = asyncio.Lock()


def named_rows(merged, ssot, tailnet):
    """Stable shared service IDs; existing canonical desktop launcher IDs win.

    Host-local enable switches describe that host, not the fleet. Do not invent
    names, ports, or paths. Browser-facing first HTTPS route uses the bare
    service name exactly as Portal links.ts does. TCP-only names are excluded.
    """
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
        route_id = next((r for r in ssot["services"]["items"][service]["routes"]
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
        # Shared first route: mount path only on front-door routes.
        path = (route.get("path") or "/") if route.get("front_door") else "/"
        app_path = home.get("app_paths", {}).get(port_key, home.get("app_paths", {}).get(route_id, "/"))
        path = path.rstrip("/") + "/" + str(app_path or "/").lstrip("/")
        # This URL is constructed only from a valid DNS suffix, name, and SSOT path.
        if not path.startswith("/") or path.startswith("//") or any(c in path for c in "\\?#\r\n"):
            continue
        href = "https://" + service + "." + suffix + path
        if urlsplit(href).hostname != service + "." + suffix:
            continue
        label = launcher.get("title") or home.get("labels", {}).get(port_key) or home.get("labels", {}).get(route_id) or (service.upper() if len(service) <= 3 else service.replace("-", " ").title())
        rows.append({"id": key, "service": service, "name": str(label), "icon": str(launcher.get("icon") or _ICON),
                     "href": href, "local_id": key if legacy else "",
                     "local_port": ssot["ports"].get((launcher.get("port_key") or (route_id if route_id in ssot["ports"] else port_key)), 0)})
    return rows


async def _probe(client, href):
    try:
        response = await client.get(href)
        # A 401 is a live authentication gateway, not proof of an authenticated
        # backend. 403/404 and 5xx never advertise a launchable service.
        status = response.status_code
        return "online" if 200 <= status < 400 or status == 401 else "offline"
    except (httpx.HTTPError, OSError):
        return "offline"


async def discover():
    """One bounded discovery for the whole desktop, independently of account.

    Authority is rechecked per request below. Cached facts contain no account
    or credentials. Do not perform the home dashboard's expensive host probes.
    """
    global _CACHE
    merged = portal_home._merged()
    home = portal_home.home_config(merged)
    if home is None:
        return []
    async with _LOCK:
        now = time.monotonic()
        if _CACHE and now - _CACHE[0] < home["cache_s"]:
            return _CACHE[1]
        ssot = portal_home.ssot_facts(merged, home)
        rc, raw = await portal_home._run(["tailscale", "status", "--json"], home["probe_timeout_s"])
        tailnet = portal_home.parse_tailnet(raw.decode("utf-8", "replace")) if rc == 0 else None
        rows = named_rows(merged, ssot, tailnet)
        async with httpx.AsyncClient(verify=True, timeout=home["probe_timeout_s"], follow_redirects=False, trust_env=False) as client:
            states = await asyncio.gather(*(_probe(client, row["href"]) for row in rows))
        rows = [{**row, "state": state} for row, state in zip(rows, states)]
        _CACHE = (time.monotonic(), rows)
        return rows


async def get(ask, uid, name, *, discover_rows=discover, may_use=None):
    """Kernel caller UID/name comes from dock_pins._answer; live shared
    authority confirms enabled account and exact named service entitlement."""
    rows = await ask(READ, dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    discovered = await discover_rows()
    # Recheck authority after potentially slow probes.
    rows = await ask(READ, dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    person = rows[0]
    if may_use is None:
        from mios_pipe.auth import _may_use as may_use
    services = []
    for row in discovered:
        if not may_use(person, row["service"]):
            continue
        services.append({**row, "href": row["href"] if row["state"] == "online" else ""})
    return 200, {"services": services}
