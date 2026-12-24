# AI-hint: Versioned account identity from the shared login database. The kernel names the caller; a local cache is never the authority.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, usr/share/mios/mios.toml [shared_login].additions
# AI-functions: get, snapshot, account_identity
"""The signed-in person's identity, versioned by the login database all machines share.

The dock may remember the last pins locally, but whose pins they are, and which version of that
person the authority currently holds, come from this snapshot. A header cannot name the account."""

from __future__ import annotations

from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse

from mios_pipe import dock_pins, shared_login

PATH = "/portal/account"
MAX_REVISION = dock_pins.MAX_REVISION
READ = (
    "SELECT uid, name, COALESCE(display, name) AS display, enabled, "
    "COALESCE(identity_revision, 1) AS revision "
    "FROM account WHERE " + dock_pins._IDENTITY
)


def snapshot(row):
    uid, name, display, enabled, rev = row["uid"], row["name"], row["display"], row["enabled"], row["revision"]
    if type(uid) is not int or uid < 1000:
        raise ValueError("invalid identity uid")
    if not isinstance(name, str) or not name:
        raise ValueError("invalid identity name")
    if not isinstance(display, str) or not display:
        raise ValueError("invalid identity display")
    if enabled is not True:
        raise ValueError("identity is not enabled")
    if type(rev) is not int or not 1 <= rev <= MAX_REVISION:
        raise ValueError("invalid identity revision")
    return {"revision": rev, "uid": uid, "name": name, "display": display, "enabled": True}


async def get(ask, uid, name):
    """Return (HTTP-equivalent status, identity). Never fall back to a local file."""
    rows = await ask(READ, dock_pins.user_key(uid, name))
    if rows is None:
        return 503, None
    if not rows:
        return 403, None
    return 200, snapshot(rows[0])


router = APIRouter()


@router.get(PATH)
async def account_identity(request: Request) -> JSONResponse:
    return await dock_pins._answer(request, lambda uid, name: get(shared_login.ask, uid, name))
