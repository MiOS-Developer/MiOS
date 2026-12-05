# AI-hint: ADR-0033 D2/D3 in the Portal: approval requests of sign-ins (opened by pam_mios_approve.so or the Portal's own second step, shown on the person's unlocked MiOS desktops by ApprovalPrompt.qml, answered with one of three numbers), connection notices, the TOTP code check and enrolment page, and the owner's password hash for `mios-credential apply login_db`. Everything is a confirmed save in portal_code of the login database; no answer is a no.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/lib/mios/pam/pam_mios_approve.c, usr/share/mios/quickshell/ApprovalPrompt.qml, usr/lib/mios/mios_sign_in.py, usr/lib/mios/mios_credentials.py, usr/share/mios/mios.toml [security.sign_in], usr/lib/systemd/system/mios-sign-in.socket, tests/test-sign-in-approvals.py
# AI-functions: sign_in_settings, open_request, answer_of, connected, totp_ok, pending, answer, password, second_factor_page
"""Someone typed a person's password correctly; one of their other MiOS screens says yes or no.

A request waits in portal_code (resource 'approval'), like a device's number: who, which service, which machine, which device
(Tailscale's name for it), when, and the two digits the sign-in shows. The person picks the same two digits out of three in
the dialog of an unlocked desktop of theirs; a wrong pick is a no, so guessing does not work twice. A client that cannot show
text (RDP, VNC) asks without a number, which [security.sign_in].approval_without_number may refuse. Only a confirmed save
counts: the shared login database answers only once it saved (shared_login.py), and no answer at all is a no.

Only root opens requests and asks for the owner's password hash (the kernel says who is on the unix socket; the socket of
mios-sign-in.socket is root's alone). A desktop answers only for its own person, and only while unlocked.
"""

from __future__ import annotations

import asyncio
import base64
import ctypes
import ctypes.util
import hashlib
import hmac
import html
import json
import logging
import os
import pwd
import re
import secrets
import socket
import struct
import threading
import time
from contextlib import suppress
from urllib.parse import parse_qsl

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, JSONResponse, PlainTextResponse, Response

log = logging.getLogger("mios-agent-pipe")
approval_router = APIRouter()
ROOT_UIDS = frozenset({0})          # who may open requests: root, whose PAM stacks ask
CONNECTION_S = 86400                # how long a connection notice stays to be seen
DESKTOP_S = 15                      # an unlocked desktop that has not looked for this long cannot answer
_SAID_HERE: dict = {}               # when this Portal last told the database that a desktop of a person is open
STATE_S = 10 * 365 * 86400          # which password a machine has: until it says another
STEP_S = 300                        # how long the Portal's second step waits for the person
POLL_S = 1.0
_SETTINGS: dict = {"at": 0.0, "value": None}
_PENDING_SECRETS: dict[str, tuple[str, float]] = {}      # enrolment: shown once, stored only after a right code


def sign_in_settings():
    """[security.sign_in] of the vendor and host tiers, checked; None when they do not load or do not say something MiOS
    can build. Every caller takes None as "refuse"."""
    now = time.monotonic()
    if now - _SETTINGS["at"] < 10:
        return _SETTINGS["value"]
    import mios_sign_in
    import mios_toml
    try:
        value = mios_sign_in.settings(mios_toml.base_view())
    except (mios_toml.LayerError, mios_sign_in.SignInError) as exc:
        log.error("sign-in: [security.sign_in] does not load (%s); every second factor is refused", exc)
        value = None
    _SETTINGS.update(at=now, value=value)
    return value


async def _db(sql, params=None):
    """The login database, as the sign-in asks it; no answer while the container mios-home answers the sign-in: this
    process then has no key for the database, and approvals, codes and notices have not moved there yet (every caller
    takes no answer as a no, so the second step refuses and a notice is only lost)."""
    from mios_pipe import auth, people
    if people.in_home():
        return None
    return await auth._db(sql, params)


def _hash(text):
    return hashlib.sha256((text or "").encode()).hexdigest()


def _machine():
    return socket.gethostname()


def _root_caller(request) -> bool:
    """A request on a unix socket whose peer the kernel says is root. Never one from the tailnet."""
    cred = request.scope.get("peercred")
    return ("mios_tailnet" not in request.scope and request.scope.get("is_unix_socket") is True
            and bool(cred) and len(cred) >= 2 and cred[1] in ROOT_UIDS)


async def _form(request) -> dict:
    body = await request.body()
    return dict(parse_qsl(body[:8192].decode("utf-8", "replace"), keep_blank_values=True))


def _text(text, status=200):
    return PlainTextResponse(text + "\n", status, headers={"Cache-Control": "no-store"})


def _decoys(rid: str, number: str) -> list[str]:
    """The three numbers the dialog offers: the right one and two others, the same each time it is shown. The others
    come from the same range as the right one (10 to 99), so none of them gives itself away."""
    seed = hashlib.sha256(f"decoys|{rid}".encode()).digest()
    out, i = [number], 0
    while len(out) < 3:
        n = f"{10 + (seed[i % 32] + 7 * i) % 90:02d}"
        if n not in out:
            out.append(n)
        i += 1
    order = sorted(range(3), key=lambda k: seed[20 + k])
    return [out[k] for k in order]


# ── requests ──
async def open_request(user, service, rhost="", tty="", numbers=True):
    """(id, number) of a new request, or (None, why). why: "too many", "unavailable", "refused ..."."""
    s = sign_in_settings()
    if s is None:
        return None, "refused the sign-in settings do not load"
    if "approval" not in s["methods"]:
        return None, "refused approval is not a method here"
    if not numbers and not s["approval_without_number"]:
        return None, "refused a sign-in that cannot show a number is not asked (approval_without_number = false)"
    try:
        if pwd.getpwnam(user).pw_uid < 1000:
            return None, "refused not a person's account"
    except KeyError:
        pass        # a person of the login database without an account on this machine
    from mios_pipe import auth
    now = time.time()
    screens = await _db("SELECT client_id FROM portal_code WHERE resource = 'desktop' AND login = %(user)s AND expires > %(now)s",
                        {"user": user, "now": now})
    if screens is None:
        return None, "unavailable"
    if not screens:      # nobody could answer: say so at once instead of waiting for the time to run out
        return None, "refused no MiOS screen of yours is open and unlocked"
    device, _ = await auth.device(rhost) if rhost else (f"this machine ({tty or service})", [])
    rid = secrets.token_urlsafe(24)
    number = f"{secrets.randbelow(90) + 10:02d}" if numbers else ""
    now = time.time()
    source = rhost or f"{_machine()}:{service}:{tty}"
    detail = json.dumps({"user": user, "service": service, "machine": _machine(), "device": device, "at": now,
                         "numbers": bool(numbers)})
    await _db("DELETE FROM portal_code WHERE expires < %(now)s", {"now": now})
    rows = await _db(
        "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires)"
        " SELECT %(id)s, %(source)s, %(detail)s, 'approval', %(number)s, '', %(expires)s"
        " WHERE (SELECT count(*) FROM portal_code WHERE resource = 'approval' AND client_id = %(source)s AND login = ''"
        " AND expires > %(now)s) < %(most)s RETURNING code_hash",
        {"id": _hash(rid), "source": source, "detail": detail, "number": number, "now": now,
         "expires": now + s["approval_timeout_s"], "most": s["approval_max_pending"]})
    if rows is None:
        return None, "unavailable"
    if not rows:
        return None, "refused too many sign-ins are waiting from this source"
    return rid, number


async def answer_of(rid):
    """"allow", "deny", "" (still waiting) or None (no answer from the database). A request that ended takes itself out."""
    now = time.time()
    rows = await _db("SELECT login, expires, redirect_uri FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval'",
                     {"id": _hash(rid)})
    if rows is None:
        return None
    if not rows:
        return "deny"
    said = rows[0]["login"].partition(":")[0]
    if said in ("allow", "deny") or rows[0]["expires"] <= now:
        if await _db("DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval'", {"id": _hash(rid)}) is None:
            return None
        if said == "allow":
            await _one_field_notice(rows[0]["redirect_uri"])
        return said if said in ("allow", "deny") else "timeout"
    return ""


async def _one_field_notice(detail):
    """RDP and VNC have no session phase of their own in PAM, so their allowed sign-in is their connection notice."""
    import mios_sign_in
    with suppress(ValueError, KeyError, TypeError):
        d = json.loads(detail)
        if (mios_sign_in.PAM_SERVICES.get(d["service"]) or {}).get("one_field"):
            await connected(d["user"], d["service"], device=d["device"])


async def wait_for(rid, timeout_s):
    end = time.monotonic() + timeout_s + 2
    while time.monotonic() < end:
        said = await answer_of(rid)
        if said is None:
            return "unavailable"
        if said:
            return said
        await asyncio.sleep(POLL_S)
    return "timeout"


async def connected(user, service, rhost="", tty="", device=""):
    """A connection notice for the person's other screens. A notice that cannot be saved is only logged."""
    s = sign_in_settings()
    if not s or not s["notify_connections"]:
        return False
    if not device:
        from mios_pipe import auth
        device = (await auth.device(rhost))[0] if rhost else f"this machine ({tty or service})"
    now = time.time()
    saved = await _db(
        "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
        " (%(id)s, %(machine)s, %(detail)s, 'connection', '', %(user)s, %(expires)s)",
        {"id": _hash(secrets.token_urlsafe(24)), "machine": _machine(), "user": user, "expires": now + CONNECTION_S,
         "detail": json.dumps({"user": user, "service": service, "machine": _machine(), "device": device, "at": now})})
    return saved is not None


@approval_router.post("/portal/approvals/open")
async def pam_open(request: Request) -> Response:
    if not _root_caller(request):
        return _text("refused root only", 403)
    form = await _form(request)
    rid, said = await open_request(form.get("user", ""), form.get("service", ""), form.get("rhost", ""), form.get("tty", ""),
                                   form.get("numbers", "1") != "0")
    if rid is None:
        return _text(said if said.startswith("refused") else "refused the login database does not answer")
    return _text(f"ok {rid} {said or '-'}")


@approval_router.post("/portal/approvals/wait")
async def pam_wait(request: Request) -> Response:
    if not _root_caller(request):
        return _text("refused root only", 403)
    s = sign_in_settings()
    form = await _form(request)
    return _text(await wait_for(form.get("id", ""), s["approval_timeout_s"] if s else 0))


@approval_router.post("/portal/approvals/connected")
async def pam_connected(request: Request) -> Response:
    if not _root_caller(request):
        return _text("refused root only", 403)
    form = await _form(request)
    await connected(form.get("user", ""), form.get("service", ""), form.get("rhost", ""), form.get("tty", ""))
    return _text("ok")


# ── the person's desktops ──
def _loginctl(*args):
    import subprocess
    try:
        out = subprocess.run(["loginctl", *args], capture_output=True, text=True, timeout=3, check=False)
    except (OSError, subprocess.SubprocessError):
        return ""
    return out.stdout if out.returncode == 0 else ""


def unlocked(uid) -> bool:
    """Whether this person has a desktop on this machine that is open and not locked: only there a request is shown."""
    for line in _loginctl("list-sessions", "--no-legend").splitlines():
        parts = line.split()
        if len(parts) < 2 or parts[1] != str(uid):
            continue
        props = dict(x.split("=", 1) for x in _loginctl("show-session", parts[0], "-p", "LockedHint", "-p", "Active",
                                                         "-p", "Type", "-p", "Remote").splitlines() if "=" in x)
        if (props.get("Type") in ("wayland", "x11") and props.get("Remote") == "no" and props.get("Active") == "yes"
                and props.get("LockedHint") == "no"):
            return True
    return False


async def _desktop_person(request):
    """(uid, account name) of a desktop of this machine asking about its own person, or None. The kernel says who."""
    if "mios_tailnet" in request.scope:
        return None
    from mios_pipe import auth
    # A website can give its own name this machine's address (DNS rebinding): the person's browser then reads this list
    # and answers as the person. The dialog asks 127.0.0.1 itself, and no website's page may ask at all.
    origin = auth._url(request.headers.get("origin") or "")
    if (auth._url(f"//{request.headers.get('host', '')}").hostname not in auth._LOOPBACK
            or origin.scheme in ("http", "https") and origin.hostname not in auth._LOOPBACK):
        return None
    from mios_callers import LocalCallers
    found, _ = await asyncio.to_thread(LocalCallers.caller, request.scope)
    if not found or found[0] < 1000:
        return None
    try:
        return found[0], pwd.getpwuid(found[0]).pw_name
    except KeyError:
        return None


async def _here(user, open_):
    """Tell the database whether a desktop of this person on this machine can answer: when that changes, and while open
    every few seconds. Requests are only opened while one can."""
    key = _hash(f"desktop|{_machine()}|{user}")
    now = time.monotonic()
    was, at = _SAID_HERE.get(key, (None, 0.0))
    if was == open_ and (not open_ or now - at < DESKTOP_S / 3):
        return True
    if open_:
        saved = await _db("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                          " (%(id)s, %(machine)s, '', 'desktop', '', %(user)s, %(expires)s) ON CONFLICT (code_hash)"
                          " DO UPDATE SET expires = excluded.expires",
                          {"id": key, "machine": _machine(), "user": user, "expires": time.time() + DESKTOP_S})
    else:
        saved = await _db("DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'desktop'", {"id": key})
    if saved is not None:
        _SAID_HERE[key] = (open_, now)
    return saved is not None


async def pending(user, uid, since=0.0):
    """What the dialog shows: the person's waiting requests and recent connections, or only a count when locked."""
    now = time.time()
    rows = await _db("SELECT code_hash, redirect_uri, challenge, resource, expires FROM portal_code WHERE login = %(empty)s"
                     " AND resource = 'approval' AND expires > %(now)s", {"empty": "", "now": now})
    conns = await _db("SELECT code_hash, redirect_uri FROM portal_code WHERE resource = 'connection' AND login = %(user)s"
                      " AND expires > %(now)s", {"user": user, "now": now})
    if rows is None or conns is None:
        return None
    mine = []
    for row in rows:
        try:
            d = json.loads(row["redirect_uri"])
        except ValueError:
            continue
        if d.get("user") == user:
            mine.append({"id": row["code_hash"], "service": d["service"], "machine": d["machine"], "device": d["device"],
                         "at": d["at"], "who": user, "numbers": bool(row["challenge"]),
                         "choices": _decoys(row["code_hash"], row["challenge"]) if row["challenge"] else [],
                         "left_s": max(0, int(row["expires"] - now))})
    s = sign_in_settings() or {}
    is_open = unlocked(uid)
    await _here(user, is_open)
    if not is_open:
        return {"locked": True, "count": len(mine), "requests": [], "connections": []}
    notes = []
    for row in conns:
        with suppress(ValueError, KeyError):
            d = json.loads(row["redirect_uri"])
            if d["at"] > since:
                notes.append({"id": row["code_hash"], **{k: d[k] for k in ("user", "service", "machine", "device", "at")}})
    return {"locked": False, "count": len(mine), "requests": sorted(mine, key=lambda r: r["at"]),
            "connections": sorted(notes, key=lambda r: r["at"]) if s.get("notify_connections") else [],
            "without_number": bool(s.get("approval_without_number"))}


@approval_router.get("/portal/approvals")
async def desktop_list(request: Request) -> Response:
    person = await _desktop_person(request)
    if not person:
        return JSONResponse({"error": "a person's own desktop on this machine only"}, 403)
    _watch_sessions()
    try:
        since = float(request.query_params.get("since", "0"))
    except ValueError:
        since = 0.0
    got = await pending(person[1], person[0], since)
    if got is None:
        return JSONResponse({"error": "the login database does not answer"}, 503, headers={"Cache-Control": "no-store"})
    return JSONResponse(got, headers={"Cache-Control": "no-store"})


async def answer(user, uid, request_hash, said, number):
    """Save the person's answer. Allow needs the right number (or "none" for a request without one, when allowed);
    a wrong number is saved as a no. Returns "allowed", "denied", "gone" or None (no answer from the database)."""
    if not unlocked(uid):
        return "locked"
    s = sign_in_settings()
    if s is None:
        return None
    rows = await _db("SELECT redirect_uri, challenge FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval'"
                     " AND login = '' AND expires > %(now)s", {"id": request_hash, "now": time.time()})
    if rows is None:
        return None
    if not rows or json.loads(rows[0]["redirect_uri"]).get("user") != user:
        return "gone"
    right = rows[0]["challenge"]
    ok = said == "allow" and (hmac.compare_digest(number, right) if right else
                              number == "none" and s["approval_without_number"])
    saved = await _db("UPDATE portal_code SET login = %(said)s WHERE code_hash = %(id)s AND resource = 'approval'"
                      " AND login = '' RETURNING code_hash",
                      {"said": f"{'allow' if ok else 'deny'}:{_machine()}", "id": request_hash})
    if saved is None:
        return None
    if not saved:
        return "gone"
    return "allowed" if ok else "denied"


@approval_router.post("/portal/approvals/answer")
async def desktop_answer(request: Request) -> Response:
    person = await _desktop_person(request)
    if not person:
        return JSONResponse({"error": "a person's own desktop on this machine only"}, 403)
    form = await _form(request)
    said = await answer(person[1], person[0], form.get("id", ""), form.get("answer", ""), form.get("number", ""))
    if said is None:
        return JSONResponse({"error": "the login database does not answer: nothing was allowed"}, 503)
    return JSONResponse({"result": said}, headers={"Cache-Control": "no-store"})


# SSH (public keys, no MiOS PAM) and other remote logins are seen through logind: a new remote session is a connection.
_SEEN: set = set()
_WATCH: dict = {}


def _watch_sessions():
    if _WATCH.get("task") and not _WATCH["task"].done():
        return
    _WATCH["task"] = asyncio.get_running_loop().create_task(_watch_loop())


async def watch_once(first=False):
    """Note every remote logind session that appeared since the last look. The first look only learns what is there."""
    for line in (await asyncio.to_thread(_loginctl, "list-sessions", "--no-legend")).splitlines():
        parts = line.split()
        if not parts or parts[0] in _SEEN:
            continue
        _SEEN.add(parts[0])
        if first:
            continue
        props = dict(x.split("=", 1) for x in (await asyncio.to_thread(
            _loginctl, "show-session", parts[0], "-p", "Remote", "-p", "Service", "-p", "Name", "-p", "RemoteHost"
        )).splitlines() if "=" in x)
        if props.get("Remote") == "yes":
            await connected(props.get("Name", ""), props.get("Service", "remote"), props.get("RemoteHost", ""))


async def _watch_loop():
    first = True
    while True:
        with suppress(Exception):
            await watch_once(first)
        first = False
        await asyncio.sleep(15)


# ── the owner's password hash, for `mios-credential apply login_db` (root) ──
OWNER_UID = 1000


async def password_machines():
    """{machine: True when it has the database's current password} from every machine's last report."""
    owner = await _db("SELECT password_hash FROM account WHERE uid = %(uid)s", {"uid": OWNER_UID})
    rows = await _db("SELECT client_id, challenge FROM portal_code WHERE resource = 'password-state'", {})
    if owner is None or rows is None or not owner:
        return None
    current = _hash(owner[0]["password_hash"] or "")[:16]
    return {row["client_id"]: row["challenge"] == current for row in rows}


async def _say_have(fingerprint):
    now = time.time()
    key = _hash(f"password-state|{_machine()}")
    if await _db("DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'password-state'", {"id": key}) is None:
        return None
    return await _db("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                     " (%(id)s, %(machine)s, '', 'password-state', %(have)s, '', %(expires)s)",
                     {"id": key, "machine": _machine(), "have": fingerprint, "expires": now + STATE_S})


@approval_router.post("/portal/sign-in/password")
async def password(request: Request) -> Response:
    """set=<sha512-crypt hash>: the owner's new password everywhere; get=1: the hash the database has; have=<fingerprint>:
    this machine applied that one. Root only. The answer carries a hash, never a password."""
    if not _root_caller(request):
        return _text("refused root only", 403)
    form = await _form(request)
    if "set" in form:
        h = form["set"]
        if not re.fullmatch(r"\$[0-9a-z]+\$[A-Za-z0-9./$=,+-]+", h):
            return _text("refused not a password hash")
        rows = await _db("UPDATE account SET password_hash = %(h)s WHERE uid = %(uid)s RETURNING name", {"h": h, "uid": OWNER_UID})
        if rows is None:
            return _text("unavailable")
        if not rows:
            return _text("refused the login database has no owner")
        await _say_have(_hash(h)[:16])
        return _text("saved")
    if "get" in form:
        rows = await _db("SELECT password_hash FROM account WHERE uid = %(uid)s", {"uid": OWNER_UID})
        if rows is None:
            return _text("unavailable")
        return _text(f"hash {rows[0]['password_hash']}" if rows and rows[0]["password_hash"] else "refused no owner hash")
    if "have" in form and re.fullmatch(r"[0-9a-f]{16}", form["have"]):
        return _text("ok" if await _say_have(form["have"]) is not None else "unavailable")
    return _text("refused nothing asked")


# ── codes (TOTP, RFC 6238) ──
def _store_dir():
    import mios_sign_in
    return mios_sign_in.STORE_DIR


def _store_path(user):
    if not re.fullmatch(r"[a-z_][a-z0-9_-]{0,30}", user or ""):
        raise ValueError("not an account name")
    return os.path.join(_store_dir(), f"{user}.json")


def _read_store(user):
    try:
        fd = os.open(_store_path(user), os.O_RDONLY | os.O_NOFOLLOW)
    except (OSError, ValueError):
        return None
    with os.fdopen(fd, encoding="utf-8") as fh:
        try:
            return json.load(fh)
        except ValueError:
            return None


def _write_store(user, value):
    path = _store_path(user)
    os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
    tmp = f"{path}.{secrets.token_hex(4)}.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump(value, fh)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, path)


# One code app for all machines (owner, 5 December 04:50): the secret is kept with the password hashes in the shared login
# database (table second_factor, [shared_login].upgrade) and copied into each machine's store, from which PAM's root-only
# file is rendered. A machine that cannot reach the database keeps the copy it has, so its console still takes codes.
async def save_shared_code(user, secret, now):
    """Save a person's new secret for all machines first. True when saved, False when the machines share no database
    (this machine's store is then the only one), None when the database does not answer."""
    from mios_pipe import shared_login
    if not shared_login.enabled():
        return False
    rows = await _db("INSERT INTO second_factor (name, secret, since) VALUES (%(user)s, %(secret)s, %(since)s)"
                     " ON CONFLICT (name) DO UPDATE SET secret = excluded.secret, since = excluded.since RETURNING name",
                     {"user": user, "secret": secret, "since": now})
    return True if rows else None


async def sync_codes():
    """Copy every person's secret from the shared login database into this machine's store. The number of people whose
    copy changed, or None when the machines share no database or it does not answer. A copy that is already the same
    keeps the codes it saw used."""
    from mios_pipe import shared_login
    if not shared_login.enabled():
        return None
    rows = await _db("SELECT name, secret, since FROM second_factor", {})
    if rows is None:
        return None
    changed = 0
    with _TOTP_LOCK:
        for row in rows:
            secret = row["secret"] or ""
            if not re.fullmatch(r"[A-Z2-7]{16,128}", secret):
                continue
            try:
                stored = _read_store(row["name"])
                if stored and stored.get("secret") == secret:
                    continue
                _write_store(row["name"], {"secret": secret, "since": float(row["since"] or 0), "last": -1})
            except (OSError, ValueError):
                continue
            changed += 1
    return changed


@approval_router.post("/portal/sign-in/second-factor")
async def second_factor_sync(request: Request) -> Response:
    """sync=1: copy the people's code apps from the shared login database into this machine's store (`mios-credential
    apply second_factor`). Root only. The answer never carries a secret."""
    if not _root_caller(request):
        return _text("refused root only", 403)
    form = await _form(request)
    if form.get("sync") != "1":
        return _text("refused nothing asked")
    from mios_pipe import shared_login
    if not shared_login.enabled():
        return _text("local")
    changed = await sync_codes()
    return _text("unavailable" if changed is None else f"synced {changed}")


def code_at(secret, counter, digits=6):
    key = base64.b32decode(secret)
    h = hmac.new(key, struct.pack(">Q", counter), hashlib.sha1).digest()
    o = h[-1] & 15
    return f"{(struct.unpack('>I', h[o:o + 4])[0] & 0x7FFFFFFF) % 10 ** digits:0{digits}d}"


def _counter_of(secret, code, s, now=None):
    """The time step a code belongs to, within the window, or None. The clock of a phone may be a period off."""
    t = s["totp"]
    step = int((now if now is not None else time.time()) // t["period_s"])
    code = re.sub(r"\s", "", code or "")
    if not re.fullmatch(r"\d{%d}" % t["digits"], code):
        return None
    for c in range(step - t["window"], step + t["window"] + 1):
        if hmac.compare_digest(code_at(secret, c, t["digits"]), code):
            return c
    return None


_TOTP_LOCK = threading.Lock()       # two sign-ins with the same code at once: only one gets in


def totp_ok(user, code, now=None) -> bool:
    """A right code of the person's app, used once: a code seen before does not open again."""
    s = sign_in_settings()
    if not s:
        return False
    with _TOTP_LOCK:
        stored = _read_store(user)
        if not stored or not stored.get("secret"):
            return False
        counter = _counter_of(stored["secret"], code, s, now)
        if counter is None or counter <= int(stored.get("last", -1)):
            return False
        _write_store(user, {**stored, "last": counter})
        return True


def _qr_svg(text):
    """A QR code of `text` as SVG through libqrencode, which Fedora ships; "" when it is missing."""
    name = ctypes.util.find_library("qrencode") or "libqrencode.so.4"
    try:
        lib = ctypes.CDLL(name)
    except OSError:
        return ""

    class QR(ctypes.Structure):
        _fields_ = [("version", ctypes.c_int), ("width", ctypes.c_int), ("data", ctypes.POINTER(ctypes.c_ubyte))]
    lib.QRcode_encodeString.restype = ctypes.POINTER(QR)
    lib.QRcode_encodeString.argtypes = (ctypes.c_char_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int)
    lib.QRcode_free.argtypes = (ctypes.POINTER(QR),)
    qr = lib.QRcode_encodeString(text.encode(), 0, 1, 2, 1)       # any version, level M, 8-bit, case sensitive
    if not qr:
        return ""
    try:
        w = qr.contents.width
        cells = [qr.contents.data[i] & 1 for i in range(w * w)]
    finally:
        lib.QRcode_free(qr)
    path = "".join(f"M{i % w + 4},{i // w + 4}h1v1h-1z" for i, on in enumerate(cells) if on)
    n = w + 8
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {n} {n}" width="240" height="240" '
            f'shape-rendering="crispEdges"><rect width="{n}" height="{n}" fill="#fff"/><path d="{path}" fill="#000"/></svg>')


async def _page_person(request):
    """The person this page is about: signed in to the Portal through the tailnet, or in front of this machine."""
    from mios_pipe import devices
    return await devices._person(request)


@approval_router.api_route("/portal/second-factor", methods=["GET", "POST"])
async def second_factor_page(request: Request) -> Response:
    """Settings: set up the code app. The secret and its QR code are shown once and kept only in the store; it counts
    once the person typed one right code. Also says which machines still have an old password."""
    from mios_pipe import auth
    person = await _page_person(request)
    if person is None:
        return auth._page(auth.NO_ANSWER, 503)
    if not person:
        return auth._page("<p>Sign in first.</p>", 403)
    user, s = person["username"], sign_in_settings()
    if s is None:
        return auth._page("<p>The sign-in settings of this machine do not load, so nothing can be set up.</p>", 503)
    form = await _form(request) if request.method == "POST" else {}
    if request.method == "POST" and not auth._own_page(request):
        return auth._page("<p>Another page may not change this.</p>", 403)
    told, now = "", time.time()
    for name, (_, until) in list(_PENDING_SECRETS.items()):
        if until < now:
            del _PENDING_SECRETS[name]
    # From the tailnet a Portal sign-in may be one made with the password alone (dry run, or before "on"). So there a new
    # code app needs the code of the one set up already, and the first one is set up in front of a MiOS machine. Else
    # whoever knows the password could put their own app in place of the owner's.
    remote = "mios_tailnet" in request.scope
    await sync_codes()          # the one code app of all machines: the one set up on another counts here too
    stored = _read_store(user)
    if "code" in form and user in _PENDING_SECRETS:
        secret = _PENDING_SECRETS[user][0]
        counter = _counter_of(secret, form["code"], s)
        if counter is None:
            told = "That code is not right. Type the code the app shows now."
        else:
            saved = await save_shared_code(user, secret, now)
            if saved is None:
                told = ("The login database does not answer, so the code app was not set up: every machine takes the same "
                        "one, and none may have another. Try again in a minute.")
            else:
                _write_store(user, {"secret": secret, "since": now, "last": counter})
                del _PENDING_SECRETS[user]
                told = ("Your code app is set up, for all your MiOS machines. Their sign-ins take its codes once they "
                        "copied it (`mios-credential apply second_factor`, every few minutes) and `mios-credential sign-in "
                        "render` ran there.")
            await connected(user, "a new code app was set up", rhost=request.client.host if remote and request.client else "",
                            device="" if remote else "this machine (Settings)")
    elif form.get("do") == "new":
        if remote and not stored:
            told = ("Set up your first code app in front of one of your MiOS machines: open this page there. Over the "
                    "network a code app can only be replaced, with a code of the one you have.")
        elif remote and not await asyncio.to_thread(totp_ok, user, form.get("current", "")):
            told = "To set up another app from here, type the code your current app shows now."
        else:
            _PENDING_SECRETS[user] = (_new_secret(), now + 600)
    stored = _read_store(user)
    machines = await password_machines()
    old = sorted(m for m, same in (machines or {}).items() if not same)
    parts = [f"<h1>Second factor of {html.escape(user)}</h1>"]
    if told:
        parts.append(f"<p><b>{html.escape(told)}</b></p>")
    if user in _PENDING_SECRETS:
        secret = _PENDING_SECRETS[user][0]
        t = s["totp"]
        uri = (f"otpauth://totp/MiOS:{user}?secret={secret}&issuer=MiOS&digits={t['digits']}&period={t['period_s']}"
               "&algorithm=SHA1")
        parts.append("<p>Scan this with your code app (any app for TOTP codes), or type the text below it. It is shown "
                     "this once: MiOS keeps it only where your password hashes are kept.</p>" + _qr_svg(uri)
                     + f"<p><code style=\"font-size:1.2em;letter-spacing:.1em\">{' '.join(secret[i:i + 4] for i in range(0, len(secret), 4))}</code></p>"
                     '<form method="post"><label>The code the app shows now: <input name="code" inputmode="numeric"'
                     ' autocomplete="one-time-code" required></label> <button>Set up</button></form>')
    elif stored:
        since = time.strftime("%d %B %Y", time.localtime(stored.get("since", 0)))
        current = ('<label>The code your current app shows now: <input name="current" inputmode="numeric" '
                   'autocomplete="one-time-code" required></label> ' if remote else "")
        parts.append(f"<p>A code app is set up since {since}.</p>"
                     f'<form method="post">{current}<button name="do" value="new">Set up another app instead</button></form>'
                     "<p>The old app keeps working until the new one is proved with a code.</p>")
    else:
        parts.append("<p>No code app is set up. With one, you sign in with your password and a six-digit code where no "
                     "other MiOS screen of yours can say yes, also over the NanoKVM.</p>"
                     + ("<p>Set it up in front of one of your MiOS machines: open this page there.</p>" if remote else
                        '<form method="post"><button name="do" value="new">Set up a code app</button></form>'))
    if machines is None:
        parts.append("<p>Which machines have your current password is not known: the login database does not answer.</p>")
    elif old:
        parts.append("<p>These machines still have your old password: " + ", ".join(map(html.escape, old))
                     + ". They take the new one once they reach the login database.</p>")
    parts.append(f"<p>Sign-ins here: {html.escape(s['mode'])}. <a href=\"/\">Back to the Portal</a></p>")
    return auth._page("".join(parts))


def _new_secret():
    import mios_sign_in
    return mios_sign_in.new_secret()


# ── the Portal's own sign-in: its second step ──
STEP_COOKIE = "mios_step"


def portal_needs_second_factor():
    """None: the settings do not load (refuse); False: not for the Portal; else the settings."""
    s = sign_in_settings()
    if s is None:
        return None
    return s if s["mode"] != "off" and "portal" in s["services"] else False


async def start_step(user, where, addresses):
    """A step token for a person whose password was right; None when it could not be saved."""
    token = secrets.token_urlsafe(32)
    now = time.time()
    saved = await _db("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                      " (%(id)s, '', %(detail)s, 'second-step', '', %(user)s, %(expires)s)",
                      {"id": _hash(token), "user": user, "expires": now + STEP_S,
                       "detail": json.dumps({"where": where, "addresses": addresses, "approval": ""})})
    return None if saved is None else token


async def step_of(token):
    rows = await _db("SELECT login, redirect_uri FROM portal_code WHERE code_hash = %(id)s AND resource = 'second-step'"
                     " AND expires > %(now)s", {"id": _hash(token), "now": time.time()})
    if not rows:
        return rows
    return {"user": rows[0]["login"], **json.loads(rows[0]["redirect_uri"])}


async def set_step(token, step):
    detail = json.dumps({k: step.get(k, "") for k in ("where", "addresses", "approval", "number")})
    return await _db("UPDATE portal_code SET redirect_uri = %(detail)s WHERE code_hash = %(id)s AND resource = 'second-step'"
                     " RETURNING code_hash", {"id": _hash(token), "detail": detail})


async def end_step(token):
    return await _db("DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'second-step'", {"id": _hash(token)})


STEP_PAGE = ('<h1>One more step</h1><p>Your password was right. Now one of these:</p>{told}'
             '<form method="post"><label>The code of your app: <input name="code" inputmode="numeric" autocomplete="one-time-code"'
             ' autofocus></label> <button>Sign in</button></form>'
             '<form method="post"><button name="ask" value="1">Ask my other MiOS screens instead</button></form>{dry}'
             '<p>A FIDO2 key works at the machine it is plugged into, not here.</p>')


async def second_step(request):
    """The Portal's second step: the code of the person's app, or a yes from one of their other MiOS screens with the
    number this page shows. In a dry run a no lets in too, and the log says so."""
    from mios_pipe import auth
    from mios_pipe.routing import portal
    from mios_callers import counted_as
    cookie = auth.own_cookie(request, STEP_COOKIE)
    token = request.cookies.get(cookie, "")
    need = portal_needs_second_factor()
    step = await step_of(token) if token else {}
    if need is None or step is None:
        return auth._page(auth.NO_ANSWER, 503)
    address = await asyncio.to_thread(counted_as, request.scope, request.client.host if request.client else "")
    if not step or _hash(address) not in step["addresses"]:
        return auth._page('<p>This sign-in ended. <a href="/login">Sign in again</a></p>', 403)
    if request.method == "POST" and not auth._own_page(request):
        return auth._page("<p>Another page may not answer for you.</p>", 403)
    user, dry = step["user"], need and need["mode"] == "dry-run"
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace"))) if request.method == "POST" else {}
    told = ""

    async def finish(why=""):
        if why:
            log.warning("sign-in (dry run): this Portal sign-in of %s would have been refused (%s)", user, why)
        token_ = await auth._log_in(user, step["where"], [], portal.PORTAL_SESSION_TTL)
        if token_ is None:
            return auth._page(auth.NO_ANSWER, 503)
        await end_step(token)
        await connected(user, "portal", device=step["where"])
        response = auth._welcome(request, token_, portal.PORTAL_SESSION_TTL)
        response.delete_cookie(cookie, path="/portal/second-step", secure=request.scope["scheme"] == "https")
        return response
    if not need:
        return await finish()
    if "code" in form:
        if auth._too_many_attempts(address):
            return auth._page(f"<p>Too many attempts. Try again in {auth.ATTEMPTS_S // 60} minutes.</p>", 429)
        if await asyncio.to_thread(totp_ok, user, form["code"]):
            auth._ATTEMPTS.pop(address, None)
            return await finish()
        if dry:
            return await finish("a wrong code")
        told = "<p><b>That code is not right.</b></p>"
    elif "ask" in form and not step.get("approval"):
        rid, said = await open_request(user, "portal", request.client.host if request.client else "", "", True)
        if rid is None:
            if dry:
                return await finish(said)
            told = f"<p><b>{html.escape('Your other screens cannot be asked now: ' + said.removeprefix('refused '))}</b></p>"
        else:
            step.update(approval=rid, number=said)
            if await set_step(token, step) is None:
                return auth._page(auth.NO_ANSWER, 503)
    elif "skip" in form and dry:
        return await finish("no second factor was given")
    if step.get("approval"):
        said = await answer_of(step["approval"])
        if said is None:
            return auth._page(auth.NO_ANSWER, 503)
        if said == "allow":
            return await finish()
        if said:
            if dry:
                return await finish(f"the other screen said {said}")
            await end_step(token)
            return auth._page('<p>Your other screen did not allow this sign-in. <a href="/login">Sign in again</a></p>', 403)
        number = html.escape(step.get("number", ""))
        response = auth._page(f'<h1 style="font-size:4em">{number}</h1><p>Someone typed your password correctly: you. Choose '
                              f"<b>{number}</b> on another MiOS screen of yours, where you are signed in. This page then "
                              "continues by itself.</p>")
        response.headers["Refresh"] = "3"
        return response
    dry_text = ('<form method="post"><button name="skip" value="1">Continue without (dry run: this would be refused)</button>'
                "</form>" if dry else "")
    return auth._page(STEP_PAGE.format(told=told, dry=dry_text))
