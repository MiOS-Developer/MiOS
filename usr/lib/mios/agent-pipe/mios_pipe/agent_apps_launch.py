# AI-hint: Optional GUI sidecar launcher catalog. Reads [agent_cli.desktop_apps] when present; never builds an image or opens a display.
# AI-related: usr/share/mios/mios.toml [agent_cli], usr/share/doc/mios/guides/agent-apps.md
# AI-functions: catalog, plan_launch
"""Launcher orchestration for the optional private graphical agent-apps sidecar.

The catalog is SSOT-driven. Missing table means the sidecar is not installed. Every row
stays launch_admitted=false until a reviewed GUI broker exists. This module never runs
Podman, never pulls vendor payloads, and never starts a compositor."""

from __future__ import annotations

import re

from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse

from mios_pipe import dock_pins, shared_login
from mios_pipe.routing import portal_home

PATH = "/portal/agent-apps"
_ID = re.compile(r"[a-z][a-z0-9-]{0,62}", re.ASCII)


def catalog(merged):
    """Project optional desktop apps from SSOT. Absent table -> empty optional catalog."""
    table = ((merged.get("agent_cli") or {}).get("desktop_apps")
             if isinstance(merged, dict) else None)
    if not isinstance(table, dict):
        return {"schema_version": 1, "optional": True, "present": False, "apps": []}
    apps = table.get("apps")
    if not isinstance(apps, dict):
        raise ValueError("agent_cli.desktop_apps.apps must be a table")
    default = table.get("default_apps")
    order = default if isinstance(default, list) else sorted(apps)
    rows = []
    seen = set()
    for name in order:
        if not isinstance(name, str) or not _ID.fullmatch(name) or name in seen:
            raise ValueError("invalid optional GUI app id")
        spec = apps.get(name)
        if not isinstance(spec, dict):
            raise ValueError("optional GUI app is not declared")
        label = spec.get("label")
        entry = spec.get("entrypoint")
        if not isinstance(label, str) or not label or not isinstance(entry, str) or not entry.startswith("/"):
            raise ValueError("optional GUI app needs a label and absolute entrypoint")
        seen.add(name)
        rows.append({
            "id": "mios-agent-apps." + name,
            "app": name,
            "name": label,
            "icon": str(spec.get("dock_icon") or "application-x-executable-symbolic"),
            "entrypoint": entry,
            "launch_admitted": False,
            "reason": "optional GUI sidecar; graphical broker admission pending",
        })
    extra = sorted(set(apps) - seen)
    if extra:
        raise ValueError("optional GUI catalog order omitted declared apps")
    return {"schema_version": 1, "optional": True, "present": True,
            "auto_start": table.get("auto_start") is True, "apps": rows}


def plan_launch(merged, app_id):
    """Return a fail-closed launch plan. Never starts a process."""
    wanted = app_id[16:] if isinstance(app_id, str) and app_id.startswith("mios-agent-apps.") else app_id
    projected = catalog(merged)
    row = next((item for item in projected["apps"] if item["app"] == wanted or item["id"] == app_id), None)
    if row is None:
        return {"ok": False, "launch_admitted": False, "reason": "unknown optional GUI app"}
    if projected.get("auto_start"):
        return {"ok": False, "launch_admitted": False, "reason": "optional GUI sidecar must not autostart"}
    return {"ok": False, "launch_admitted": False, "app": row["app"], "entrypoint": row["entrypoint"],
            "reason": row["reason"]}


async def get(ask, uid, name, *, merged=None):
    rows = await ask(dock_catalog_read(), dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    data = merged if merged is not None else portal_home._merged()
    return 200, catalog(data)


def dock_catalog_read():
    return "SELECT uid, name FROM account WHERE " + dock_pins._IDENTITY


router = APIRouter()


@router.get(PATH)
async def agent_apps_catalog(request: Request) -> JSONResponse:
    return await dock_pins._answer(request, lambda uid, name: get(shared_login.ask, uid, name))
