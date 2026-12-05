# AI-hint: The Portal's side of the Settings page: finds out whose settings a request is about, and asks that person's own service (mios_settings.py, mios-settings.socket) to show or save them, because the Portal may not open anybody's home. It adds what only the Portal can: the proof of its login for [security.operator_tier], and the owner's changes for the AI services that run in its own account.
# AI-related: /usr/lib/mios/mios_settings.py, /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /tests/test-settings-save.py
# AI-functions: whose, ask, packed, body, save

from __future__ import annotations

import asyncio
import contextlib
import gzip
import json
import logging
import os
import pwd
import socket
import threading
import time
import tomllib
from typing import Any

from fastapi.responses import Response

import mios_credentials
import mios_settings
import mios_toml
from mios_callers import OWNER_UID, LocalCallers
from mios_settings import Refused

log = logging.getLogger("mios-agent-pipe")

NOBODY = "Only a person can open settings. Sign in to the Portal with your own account."
AWAY = "Your account is not running on this machine, so your settings cannot be opened. Sign in to this machine, then try again."
TAKEN = "Another account on this machine answers in place of yours, so nothing was sent to it. Restart this machine, then try again."
NO_ANSWER = "Your settings did not answer. Open the page again to see what is saved."
TOO_BIG = "This is more than settings can be; nothing was written."
NO_PROOF = "This change needs a Portal that asks for a password, and it could not be handed over; nothing was written."

_for_root: dict[str, dict] = {}     # what the root helper has not taken over yet: the name of each request, and its settings
_saving = threading.RLock()         # one save at a time: _for_root and the file of the AI services are shared by all of them


async def whose(request: Any) -> int:
    """The user number of the person whose settings a request is about, or 0. Through the tailnet it is the one who signed
    in, on this machine the one whose account owns the browser's connection (the kernel says so)."""
    from mios_pipe import auth
    from mios_pipe.routing import portal
    if "mios_tailnet" in request.scope:
        person = await auth._signed_in(request) or {}
        uid = int(person.get("uid") or 0)
        with contextlib.suppress(KeyError):     # the owner's name can differ on each machine, nobody else's may
            if uid == OWNER_UID or uid > OWNER_UID and pwd.getpwuid(uid).pw_name == person["username"]:
                return uid
        return 0
    found, allowed = await asyncio.to_thread(LocalCallers.caller, request.scope)
    if not allowed:
        return 0
    if found[0] == 0 and portal._cookie_ok(request):        # a browser on Windows arrives as root (WSL)
        return OWNER_UID
    return found[0] if found[0] >= OWNER_UID else 0


@contextlib.contextmanager
def _service(uid: int):
    """Asks this person's own service: with a line it gives the answer."""
    if not uid:
        raise Refused(403, NOBODY)
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(mios_settings.WAIT_S)
        try:
            conn.connect(mios_settings.address().replace("%U", str(uid)))
        except OSError:
            raise Refused(503, AWAY) from None
        if mios_settings.peer(conn) != uid:     # any account may put a socket there first
            raise Refused(503, TAKEN)
        with conn.makefile("rb") as line:
            def ask(what: str) -> dict:
                try:
                    conn.sendall(what.encode() + b"\n")
                    answer = json.loads(line.readline(mios_settings.MAX_LINE))
                except (OSError, ValueError):
                    raise Refused(503, NO_ANSWER) from None
                if "status" in answer:
                    raise Refused(answer["status"], answer["error"], answer.get("errors"))
                return answer
            yield ask


def _inbox(host: dict, name: str) -> str:
    return os.path.join(mios_credentials._paths(host, "run_credential_inbox_dir"), name)


def _waiting() -> dict:
    """The switches that were saved and that root has not taken over yet."""
    with _saving:
        if not _for_root:
            return {}
        host = mios_toml.load_host()
        for name in [n for n in _for_root if not os.path.exists(_inbox(host, n))]:
            del _for_root[name]
        return {k: v for updates in _for_root.values() for k, v in updates.items() if isinstance(v, bool)}


def _newer(host: dict, was: int, ahead: int) -> None:
    """Root drops what was queued before the owner's file was last changed, as an edit by hand that wins (ingest_inbox).
    A save of this page is none: what it queued, or another one did since the file changed before, is made newer than it,
    `ahead` seconds even before the file is written, so that root never sees it older."""
    for name in list(_for_root):
        with contextlib.suppress(OSError):
            if os.stat(_inbox(host, name)).st_mtime_ns >= was:
                at = time.time_ns() + ahead * 10**9
                os.utime(_inbox(host, name), ns=(at, at))


def ask(uid: int, do: str) -> dict:
    with _service(uid) as service:
        return service(json.dumps({"do": do, "waiting": _waiting()}))


def packed(request: Any, answer: dict) -> Response:
    """The explanations of all settings, small enough for a phone."""
    body, headers = json.dumps(answer, separators=(",", ":")).encode(), {"Cache-Control": "no-store", "Vary": "Accept-Encoding"}
    if "gzip" in request.headers.get("accept-encoding", ""):
        body, headers["Content-Encoding"] = gzip.compress(body, 5), "gzip"
    return Response(body, media_type="application/json", headers=headers)


async def body(request: Any) -> bytes:
    """What the page sends, read only as far as a save may be long: written as JSON, a value can take six times as much."""
    most, out = 6 * int(mios_toml.get("portal", "config_max_body_bytes")) + 1024, bytearray()
    async for part in request.stream():
        out += part
        if len(out) > most:
            raise Refused(413, TOO_BIG)
    try:
        out.decode("utf-8")
    except UnicodeDecodeError:
        raise Refused(400, "Invalid TOML syntax") from None
    return bytes(out)


def save(uid: int, toml: str, mark: str | None, proof: str) -> None:
    """Save the settings on the page as this person's own. All of it is saved, or Refused says why nothing was."""
    with _saving, _service(uid) as service:
        ready = service(json.dumps({"do": "save", "toml": toml, "mark": mark, "waiting": _waiting()}))
        posted, host = tomllib.loads(toml), mios_toml.load_host()
        updates = {}
        # The keys that may sign in are never handed over: the person's service refuses them (mios_settings.SIGN_IN_KEYS).
        for dotted in (mios_settings.machine_keys(host) - mios_settings.sign_in_keys(host)) & set(ready["for_root"]):
            value = mios_toml._dotted_get(posted, dotted)
            if isinstance(value, bool) or value:
                updates[dotted] = value
        # The AI services run in the Portal's account and read its file, not the owner's.
        edits = [(tuple(path), mios_settings._at(posted, path) if kept else None) for path, kept in ready["edits"]]
        with mios_settings.staged(mios_toml._tier_dirs()[4], edits if uid == OWNER_UID else []) as commit:
            name = ""
            if updates:
                try:
                    name = mios_credentials.inbox_submit(host, updates, proof)
                except mios_credentials.CredentialError:
                    raise Refused(500, NO_PROOF) from None
                _for_root[name] = updates
            _newer(host, ready["was"], 1)
            try:
                service("go")
            except Refused:
                if name and _for_root.pop(name):
                    with contextlib.suppress(OSError):
                        os.unlink(_inbox(host, name))
                raise
            commit()
            _newer(host, ready["was"], 0)
    mios_toml.clear_cache()
