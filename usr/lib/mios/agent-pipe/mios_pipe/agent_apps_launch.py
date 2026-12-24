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


_DIGEST = re.compile(r"sha256:[0-9a-f]{64}", re.ASCII)
_ADMITTED = {"vendor-signed-repository-pinned", "vendor-checksum-pinned"}


def _verified_members(projected, specs):
    """Validate an already authenticated local-image receipt (never request JSON).

    The API currently supplies no such receipt. The caller must first attest the
    per-user image via the native broker; syntactic validation is not attestation.
    """
    if projected is None:
        return {}, None, None
    if (not isinstance(projected, dict) or projected.get("schema_version") != 1
            or not _DIGEST.fullmatch(str(projected.get("image_id", "")))
            or not _DIGEST.fullmatch(str(projected.get("image_digest", "")))
            or not isinstance(projected.get("apps"), list)):
        raise ValueError("invalid private image receipt")
    members = {}
    for row in projected["apps"]:
        name = row.get("id") if isinstance(row, dict) else None
        if (not isinstance(name, str) or name in members or name not in specs
                or specs[name].get("status") not in _ADMITTED
                or row.get("desktop_id") != f"mios-agent-apps.{name}.desktop"
                or row.get("payload_present") is not True
                or row.get("launch_admitted") is not False):
            raise ValueError("invalid or unadmitted private image member")
        members[name] = row
    if not members:
        raise ValueError("empty private image receipt")
    return members, projected["image_id"], projected["image_digest"]


def catalog(merged, *, verified_projection=None):
    """Project policy and separately attest installed payload (no process launch)."""
    table = ((merged.get("agent_cli") or {}).get("desktop_apps")
             if isinstance(merged, dict) else None)
    if not isinstance(table, dict):
        if verified_projection is not None:
            raise ValueError("private image receipt without policy")
        return {"schema_version": 1, "optional": True, "declared": False,
                "present": False, "installation_verified": False, "apps": []}
    apps = table.get("apps")
    if not isinstance(apps, dict):
        raise ValueError("agent_cli.desktop_apps.apps must be a table")
    order = table.get("default_apps")
    order = order if isinstance(order, list) else sorted(apps)
    members, image_id, image_digest = _verified_members(verified_projection, apps)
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
        status = spec.get("status", "")
        quarantined = isinstance(status, str) and status.startswith("quarantined-")
        if (not isinstance(label, str) or not label or
                (not quarantined and (not isinstance(entry, str) or not entry.startswith("/")))):
            raise ValueError("optional GUI app needs a label and admitted entrypoint")
        if quarantined and name in members:
            raise ValueError("quarantined app cannot be installed")
        seen.add(name)
        reason = ("publisher/package admission pending" if quarantined else
                  "graphical broker admission pending" if name in members else
                  "no verified local image membership")
        rows.append({
            "id": name,
            "desktop_id": f"mios-agent-apps.{name}.desktop",
            "app": name,
            "name": label,
            "icon": str(spec.get("dock_icon") or "application-x-executable-symbolic"),
            "payload_present": name in members,
            "launch_admitted": False,
            "quarantined": quarantined,
            "reason": reason,
        })
    if set(apps) - seen:
        raise ValueError("optional GUI catalog order omitted declared apps")
    result = {"schema_version": 1, "optional": True, "declared": True,
              "present": bool(members), "installation_verified": bool(members),
              "auto_start": table.get("auto_start") is True, "apps": rows}
    if members:
        result.update(image_id=image_id, image_digest=image_digest)
    return result


def plan_launch(merged, app_id):
    """Return a fail-closed plan without exposing host/container executable paths."""
    prefix = "mios-agent-apps."
    wanted = app_id.removeprefix(prefix).removesuffix(".desktop") if isinstance(app_id, str) else None
    projected = catalog(merged)
    row = next((item for item in projected["apps"] if item["id"] == wanted), None)
    if row is None:
        return {"ok": False, "launch_admitted": False, "reason": "unknown optional GUI app"}
    if projected.get("auto_start"):
        return {"ok": False, "launch_admitted": False, "reason": "optional GUI sidecar must not autostart"}
    return {"ok": False, "launch_admitted": False, "app": row["app"],
            "reason": "graphical broker admission pending; " + row["reason"]}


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
