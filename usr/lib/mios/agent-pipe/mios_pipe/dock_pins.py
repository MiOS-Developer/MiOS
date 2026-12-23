# AI-hint: The dock's pinned apps, one ordered list per person in the login database the machines share, so every machine's dock shows the same ones. GET and PUT /portal/dock-pins for the desktop session on this machine; a PUT names the version it changes, and an older one never replaces a newer one.
# AI-related: usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/mios.toml [shared_login].additions, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py
# AI-functions: get, put, pin_ids, dock_pins, save_dock_pins
"""The ordered dock pins of one person, for the account the kernel says is asking.

No name, password or token is part of a request: the connection's own Linux account decides whose pins these are, and the
login database checks again that it has this person with this user number."""

from __future__ import annotations

import asyncio
import json
import pwd
import re

from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse

from mios_pipe import shared_login

PATH = "/portal/dock-pins"
CATALOG_PATH = "/portal/dock-catalog"
MAX_PINS = 64
MAX_ID = 128
MAX_BYTES = 8385        # as in the table
MAX_BODY = 65536
MAX_REVISION = (1 << 53) - 1  # exact in the QML JavaScript client
# The UID/name pair comes from kernel peer credentials + local NSS, not a request.
# The shared identity authority checks the pair again in every statement.
_IDENTITY = "uid = %(uid)s AND name = %(name)s AND kind = 'user' AND enabled"
READ = (
    "SELECT COALESCE(p.revision, 0) AS revision, p.pins "
    "FROM account a LEFT JOIN desktop_dock_pins p ON a.name = p.account_name "
    "WHERE a." + _IDENTITY
)
CREATE = (
    "INSERT INTO desktop_dock_pins (account_name, revision, pins) "
    "SELECT name, 1, %(pins)s FROM account WHERE " + _IDENTITY +
    " ON CONFLICT (account_name) DO NOTHING RETURNING revision, pins"
)
UPDATE = (
    "UPDATE desktop_dock_pins SET revision = revision + 1, pins = %(pins)s "
    "WHERE revision = %(revision)s AND account_name = "
    "(SELECT name FROM account WHERE " + _IDENTITY + ") RETURNING revision, pins"
)


def _app_id(value):
    """The name of a desktop entry without ".desktop". Some have spaces; none is a path."""
    return (isinstance(value, str) and 0 < len(value) <= MAX_ID and value.isprintable() and value == value.strip()
            and "/" not in value and not value.startswith(".") and not value.endswith(".desktop"))


def pin_ids(value):
    """Validate without silently changing order or treating an empty list as defaults."""
    if not isinstance(value, list) or len(value) > MAX_PINS:
        raise ValueError("invalid dock pin list")
    if any(not _app_id(i) for i in value):
        raise ValueError("invalid dock app ID")
    if len({i.lower() for i in value}) != len(value):
        raise ValueError("duplicate dock app ID")
    return value


def user_key(uid, name):
    if (type(uid) is not int or uid < 1000 or not isinstance(name, str)
            or not re.fullmatch(r"[a-z_][a-z0-9_-]{0,30}", name, re.ASCII)):
        raise ValueError("unproved native account")
    return {"uid": uid, "name": name}


def snapshot(row):
    rev = row["revision"]
    if type(rev) is not int or not 0 <= rev <= MAX_REVISION:
        raise ValueError("invalid revision from authority")
    values = row["pins"]
    if rev == 0 and values is None:
        return {"revision": 0, "pins": None}
    if rev == 0 or values is None:
        raise ValueError("invalid dock snapshot")
    return {"revision": rev, "pins": pin_ids(json.loads(values))}


async def get(ask, uid, name):
    """Return (HTTP-equivalent status, snapshot), never fall back to another database."""
    rows = await ask(READ, user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    return 200, snapshot(rows[0])


async def put(ask, uid, name, revision, pins):
    """A client observing version N can write only N+1. Unknown commit is never retried."""
    if type(revision) is not int or not 0 <= revision < MAX_REVISION:
        raise ValueError("invalid expected revision")
    text = json.dumps(pin_ids(pins), separators=(",", ":"))
    if len(text) > MAX_BYTES:
        raise ValueError("dock pin list too long")
    params = user_key(uid, name) | {"revision": revision, "pins": text}
    rows = await ask(CREATE if revision == 0 else UPDATE, params)
    if rows is None:
        return 503, None
    if rows:
        return 200, snapshot(rows[0])
    status, current = await get(ask, uid, name)
    return (409 if status == 200 else status), current


router = APIRouter()


def _reply(status, content):
    return JSONResponse(content, status_code=status, headers={"Cache-Control": "no-store"})


def _account(scope):
    """(uid, name) of the account on this machine that opened the connection, or None. No header can set it."""
    from mios_callers import owner
    here, peer = scope.get("server") or ("", None), scope.get("mios_peer") or scope.get("client")
    if here[1] is None or not peer:
        found = scope.get("peercred")
        uid = found[1] if found else None
    else:
        found = owner(peer, here)
        uid = found[0] if found else None
    try:
        return None if uid is None or uid < 1000 else (uid, pwd.getpwuid(uid).pw_name)
    except KeyError:
        return None


async def _answer(request, question):
    if "mios_tailnet" in request.scope:
        return _reply(404, {"error": "this machine only"})
    if not shared_login.enabled():
        return _reply(503, {"error": "the machines do not share a login database"})
    account = await asyncio.to_thread(_account, request.scope)
    if account is None:
        return _reply(403, {"error": "no person of this machine"})
    try:
        status, content = await question(*account)
    except (KeyError, TypeError, ValueError) as exc:
        return _reply(400, {"error": str(exc) or "invalid request"})
    return _reply(status, content or {"error": {403: "the login database does not know this person"}.get(status, "temporarily_unavailable")})


@router.get(PATH)
async def dock_pins(request: Request) -> JSONResponse:
    return await _answer(request, lambda uid, name: get(shared_login.ask, uid, name))


@router.put(PATH)
async def save_dock_pins(request: Request) -> JSONResponse:
    """{"revision": the version this changes (0: there is none yet), "pins": [...]}. 409 comes with the newer version."""
    async def save(uid, name):
        body = b""
        async for part in request.stream():
            body += part
            if len(body) > MAX_BODY:
                raise ValueError("too long")
        asked = json.loads(body)
        if not isinstance(asked, dict):
            raise ValueError("invalid request")
        return await put(shared_login.ask, uid, name, asked["revision"], asked["pins"])
    return await _answer(request, save)


@router.get(CATALOG_PATH)
async def dock_catalog(request: Request) -> JSONResponse:
    """Read-only catalog with the exact same kernel/account gate as pins."""
    from mios_pipe import dock_catalog as catalog
    return await _answer(request, lambda uid, name: catalog.get(shared_login.ask, uid, name))
