# AI-hint: Every sign-in decision that needs the login database, as a few questions with a name. The Portal asks them here, or in the container mios-home, which then is the only place with the database's key and the password hashes.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/libexec/mios/mios-home, usr/share/mios/mios.toml [shared_login].socket, usr/lib/mios/agent-pipe/test_mios_people.py
# AI-functions: ask, serve
"""Who may sign in, and who is signed in. Every answer is None when PostgreSQL gives none, which is a no.

A question never takes a person's word for who they are: it takes what only they have (a login's token, a password, a
device's secret), each token and secret as its SHA-256. The one exception is `uid`, the account that owns a connection of
this machine: in the container the kernel says it, not the one who asks. No answer carries a password hash."""

from __future__ import annotations

import asyncio
import functools
import hashlib
import hmac
import json
import os
import socket
import struct
import time
from contextlib import suppress

import mios_toml
from mios_pipe import shared_login

OWNER_UID = 1000                # the owner's login on every machine, as in mios_access
MAX_UNUSED_PROGRAMS = 1000      # anyone on the tailnet may register one; a program nobody allowed yet makes room
CODE_S, WAIT_S = 60, 600        # how long a program's code and a device's number work
_WAITS = " WHERE code_hash = %(number)s AND resource = 'device' AND expires > %(now)s"
# portal_code also keeps what is no program's code: a device's number, and the second step, approvals and screens of
# approvals.py. A program's code is never one of them, so a program cannot spend one.
_NO_PROGRAM = "resource NOT IN ('device', 'second-step', 'approval', 'desktop', 'connection', 'password-state')"


def _hash(text):
    return hashlib.sha256((text or "").encode()).hexdigest()


_SERVING = False        # this process is mios-home (serve)


async def _db(sql, params=None):
    """In mios-home the shared login database itself; in the Portal its one way to the database (auth._db), which asks
    the shared one too once the machines share it."""
    if _SERVING:
        return await shared_login.ask(sql, params)
    from mios_pipe import auth
    return await auth._db(sql, params)


def _may_use(person, service):
    """The owner, or someone PostgreSQL gives this [tailscale.services] name (account.meta, see mios_access)."""
    return person["uid"] == OWNER_UID or service in ((person["meta"] or {}).get("services") or [])


@functools.lru_cache(maxsize=1)
def _published_passwords():
    import mios_credentials
    return mios_credentials.published_defaults("portal") | set(mios_credentials._RETIRED_PASSWORDS)


def _password_ok(user, password, stored):
    """The operator's own password, or, once [accounts].apply names "portal", the one PostgreSQL has for the user. Any
    program on the machine can write to a database that asks for no password, so that is the owner's decision. In the
    shared database one machine's password would open every machine, so there it is always the person's own."""
    import mios_credentials
    if not password or password in _published_passwords():
        return False
    if not shared_login.enabled():
        from mios_pipe.kernel.config import _toml_section
        from mios_pipe.routing import portal
        if "portal" not in (_toml_section("accounts").get("apply") or []):
            return user == portal.PORTAL_USER and bool(portal.PORTAL_PASSWORD) and portal._cteq(password, portal.PORTAL_PASSWORD)
    return mios_credentials.crypt_accepts(password, stored)


# ── a person's login ──
async def session(token, service=""):
    """The person a token belongs to: one made for exactly this service (its address without https://), or the Portal's
    own without it. {} when it does not count (any more)."""
    rows = await _db("SELECT l.id, l.username, l.password, t.expires, t.host, a.uid, a.is_admin, a.meta, a.password_hash"
                     " FROM portal_session t JOIN portal_session l ON l.id = t.login JOIN account a ON a.name = l.username"
                     " WHERE t.id = %(id)s AND a.kind = 'user' AND a.enabled AND a.password_hash IS NOT NULL", {"id": token})
    if not rows:
        return None if rows is None else {}
    row = rows[0]
    if row["host"] != service or row["expires"] <= time.time() or row["password"] != _hash(row["password_hash"]) \
            or not _may_use(row, service.partition(".")[0] or "portal"):
        return {}
    return {"id": row["id"], "username": row["username"], "uid": row["uid"], "is_admin": bool(row["is_admin"])}


async def log_out(token):
    """End the login, and with it every token that was made under it, even while the user is disabled."""
    return None if await _db("DELETE FROM portal_session WHERE id = %(id)s", {"id": token}) is None else True


async def _password_hash(user, password):
    """The person's password hash when this is their password and they may use the Portal; "" when not."""
    rows = await _db("SELECT uid, meta, password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                     " AND password_hash IS NOT NULL", {"user": user})
    if rows is None:
        return None
    if not (rows and _may_use(rows[0], "portal")
            and await asyncio.to_thread(_password_ok, user, password, rows[0]["password_hash"])):
        return ""
    return rows[0]["password_hash"]


async def password(user, password):
    """Whether this is the person's password and they may use the Portal, without signing them in: the second step
    (ADR-0033 D2) comes first."""
    stored = await _password_hash(user, password)
    return None if stored is None else bool(stored)


async def log_in(token, user, password, device, ttl):
    stored = await _password_hash(user, password)
    if not stored:
        return None if stored is None else False
    return await _save(token, user, stored, device, ttl)


async def log_in_after_step(token, user, device, ttl):
    """A login for a person whose password was right and who passed the second step since (approvals.py). Only in the
    Portal's own process: mios-home never makes a login without the password, so it is none of QUESTIONS."""
    rows = await _db("SELECT password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                     " AND password_hash IS NOT NULL", {"user": user})
    if not rows:
        return None if rows is None else False
    return await _save(token, user, rows[0]["password_hash"], device, ttl)


async def administrator(account):
    """Whether this user number is an enabled administrator (for the other tool servers of this machine, mios_callers). Not
    `uid`: in mios-home that name is the kernel's word for who asks."""
    rows = await _db("SELECT 1 FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled AND is_admin", {"uid": account})
    return None if rows is None else bool(rows)


async def _save(token, user, password_hash, device, ttl):
    now = time.time()
    await _db("DELETE FROM portal_session WHERE expires < %(now)s", {"now": now})
    saved = await _db("INSERT INTO portal_session (id, login, host, username, password, expires, device) VALUES"
                      " (%(id)s, %(id)s, '', %(user)s, %(password)s, %(expires)s, %(device)s)",
                      {"id": token, "user": user, "password": _hash(password_hash), "expires": now + ttl, "device": device})
    return None if saved is None else True


# ── the programs a person allows (OAuth 2.1 with PKCE) ──
async def add_program(program, callbacks):
    if await _db("INSERT INTO portal_client (client_id, redirect_uris, created, allowed) VALUES (%(id)s, %(uris)s, %(now)s, 0)",
                 {"id": program, "uris": json.dumps(callbacks), "now": time.time()}) is None:
        return None
    await _db("DELETE FROM portal_client WHERE allowed = 0 AND client_id NOT IN (SELECT client_id FROM portal_client"
              " WHERE allowed = 0 ORDER BY created DESC LIMIT %(keep)s)", {"keep": MAX_UNUSED_PROGRAMS})
    return True


async def callbacks(program):
    """The callbacks a program registered, [] when nobody knows it."""
    rows = await _db("SELECT redirect_uris FROM portal_client WHERE client_id = %(id)s", {"id": program})
    return json.loads(rows[0]["redirect_uris"]) if rows else rows


async def allow_program(login, code, program, callback, service, proof):
    """A single-use code for a program, from the person who is signed in."""
    person = await session(login)
    if not person:
        return None if person is None else False
    now = time.time()
    await _db("DELETE FROM portal_code WHERE expires < %(now)s", {"now": now})
    saved = await _db(
        "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
        " (%(code)s, %(id)s, %(back)s, %(resource)s, %(challenge)s, %(login)s, %(expires)s)",
        {"code": code, "id": program, "back": callback, "resource": service, "challenge": proof, "login": login, "expires": now + CODE_S})
    if saved is None or await _db("UPDATE portal_client SET allowed = 1 WHERE client_id = %(id)s", {"id": program}) is None:
        return None
    return True


async def program_token(token, code, program, callback, service, proof, ttl):
    """Change a code for a token of one service: the seconds it lasts, at most `ttl` and as long as the login. 0 when the code
    is not for this program, callback, service and proof. Any failed try also spends the code."""
    # One statement takes the code out, so of two exchanges at once only one finds it, on any machine of this database.
    rows, now = await _db("DELETE FROM portal_code WHERE code_hash = %(code)s AND " + _NO_PROGRAM + " RETURNING client_id,"
                          " redirect_uri, resource, challenge, login, expires", {"code": code}), time.time()
    if rows is None:
        return None
    if not rows or rows[0]["expires"] <= now or not program or [
            rows[0][name] for name in ("client_id", "redirect_uri", "resource", "challenge")] != [program, callback, service, proof]:
        return 0
    made = await _db("INSERT INTO portal_session (id, login, host, username, password, expires) SELECT CAST(%(id)s AS text),"
                     " id, CAST(%(host)s AS text), username, password, CASE WHEN expires < %(end)s THEN expires ELSE %(end)s END"
                     " FROM portal_session WHERE id = %(login)s AND expires > %(now)s RETURNING expires",
                     {"id": token, "host": service.removeprefix("https://"), "login": rows[0]["login"], "now": now, "end": now + ttl})
    return None if made is None else int(made[0]["expires"] - now) if made else 0


# ── a device without a password (devices.py) ──
def _allowed_by(user, secret):
    """What says that this person allowed this device. Any program can write to this machine's own database, so there it
    is signed. The shared database opens only with a machine's certificate."""
    if shared_login.enabled():
        return user
    from mios_pipe import auth
    return f"{user}.{auth._signature(user, secret)}"


def _user_of(allowed):
    """The person in what _allowed_by wrote: a name may have a dot, the signature has none."""
    return allowed if shared_login.enabled() else allowed.rpartition(".")[0]


def _asked_by(number, device, secret):
    """What says that this device got this number: without it, a program that can write to this machine's own database
    could put its own device behind the number. The shared database opens only with a machine's certificate."""
    if shared_login.enabled():
        return ""
    from mios_pipe import auth
    return auth._signature(f"{number}|{device}", secret)


async def _person(login="", uid=0):
    """The person with this login, or with this Linux account on the machine itself."""
    if login:
        return await session(login)
    rows = await _db("SELECT name AS username FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled"
                     " AND password_hash IS NOT NULL", {"uid": uid}) if uid >= OWNER_UID else []
    return rows[0] if rows else None if rows is None else {}


async def add_device(number, secret, device):
    """A device shows a number and waits."""
    now = time.time()
    await _db("DELETE FROM portal_code WHERE expires < %(now)s", {"now": now})
    saved = await _db("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                      " (%(number)s, %(asked)s, %(device)s, 'device', %(secret)s, '', %(expires)s)",
                      {"number": number, "asked": _asked_by(number, device, secret), "device": device, "secret": secret,
                       "expires": now + WAIT_S})
    return None if saved is None else True


async def let_in(number, secret, token, ttl):
    """"waits", "in" once a person allowed the device with this secret, or "" when its number does not work any more."""
    values = {"number": number, "secret": secret, "now": time.time()}
    rows = await _db("SELECT login FROM portal_code" + _WAITS + " AND challenge = %(secret)s", values)
    if not rows or not rows[0]["login"]:
        return None if rows is None else "waits" if rows else ""
    rows = await _db("DELETE FROM portal_code" + _WAITS + " AND challenge = %(secret)s RETURNING login, redirect_uri", values)
    user = _user_of(rows[0]["login"]) if rows else ""       # one statement takes it out, so it works once
    if not user or not hmac.compare_digest(rows[0]["login"].encode(), _allowed_by(user, secret).encode()):
        return None if rows is None else ""
    person = await _db("SELECT password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                       " AND password_hash IS NOT NULL", {"user": user})
    saved = await _save(token, user, person[0]["password_hash"], rows[0]["redirect_uri"], ttl) if person else person
    return "in" if saved else None if saved is None else ""


async def devices(number="", allow="", end="", **who):
    """The person's signed-in devices, after changing one: {"user", "devices", "asks", "allowed"}. With a number: which device
    asks for it ("asks"), and with that device's secret in `allow` it is let in. `end` signs one out."""
    person = await _person(**who)
    if not person:
        return person
    user, now = person["username"], time.time()
    found, values = {"user": user, "asks": None, "allowed": ""}, {"number": number, "secret": allow, "now": now}
    if end and await _db("DELETE FROM portal_session WHERE id = %(id)s AND username = %(user)s", {"id": end, "user": user}) is None:
        return None
    if number and allow:        # exactly the device whose name the person saw, not another one with the same number
        rows = await _db("UPDATE portal_code SET login = %(login)s" + _WAITS + " AND challenge = %(secret)s AND login = ''"
                         " RETURNING redirect_uri", {**values, "login": _allowed_by(user, allow)})
        if rows is None:
            return None
        found["allowed"] = rows[0]["redirect_uri"] if rows else ""
    elif number:
        rows = await _db("SELECT client_id, redirect_uri AS device, challenge AS secret FROM portal_code" + _WAITS + " AND login = ''",
                         values)
        if rows is None:
            return None
        asks = rows[0] if rows and hmac.compare_digest(rows[0]["client_id"], _asked_by(number, rows[0]["device"], rows[0]["secret"])) else None
        found["asks"] = {"device": asks["device"], "secret": asks["secret"]} if asks else None
    rows = await _db("SELECT id, device, expires FROM portal_session WHERE username = %(user)s AND id = login"
                     " AND expires > %(now)s ORDER BY expires DESC", {"user": user, "now": now})
    return None if rows is None else {**found, "devices": [dict(row) for row in rows]}


QUESTIONS = {f.__name__: f for f in (session, log_out, password, log_in, administrator, add_program, callbacks, allow_program,
                                     program_token, add_device, let_in, devices)}


# ── the container mios-home ──
def _socket():
    """[shared_login].socket from the files that only root writes: another program there could let anyone in."""
    with suppress(mios_toml.LayerError):
        return mios_toml.section(mios_toml.base_view(), "shared_login").get("socket") or ""
    return ""       # then nobody here has the database's key, so nobody is let in


SOCKET = _socket()
ANSWER_S = 10


def in_home():
    """Whether the questions go to mios-home: then this process has neither the database's key nor a password hash."""
    return bool(SOCKET and shared_login.enabled())


async def ask(question, **values):
    """The answer to one of QUESTIONS."""
    if not in_home():
        return await QUESTIONS[question](**values)
    try:
        async with asyncio.timeout(ANSWER_S):
            reader, writer = await asyncio.open_unix_connection(SOCKET)
            try:
                writer.write(json.dumps([question, values]).encode() + b"\n")
                return json.loads(await reader.readline())
            finally:
                writer.close()
    except (OSError, ValueError):       # TimeoutError is an OSError
        return None


async def _answer(reader, writer, service):
    """Answer one question. The service that asks for others never says who someone is; a person's own program asks only about
    that person, and the kernel says which account it runs as."""
    answer = None
    try:
        async with asyncio.timeout(ANSWER_S):
            uid = struct.unpack("3i", writer.get_extra_info("socket").getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1]
            question, values = json.loads(await reader.readline())
            own = question == "devices" and uid >= OWNER_UID and uid != service and not values.get("login")
            if own or uid == service and "uid" not in values:
                answer = await QUESTIONS[question](**values, **({"uid": uid} if own else {}))
            writer.write(json.dumps(answer).encode() + b"\n")
            await writer.drain()
    except (OSError, ValueError, KeyError, TypeError):
        pass            # no answer is a no
    finally:
        writer.close()


async def serve(path, service):
    """Answer on this socket. `service` is the account of the Portal."""
    global _SERVING
    if not shared_login.enabled():
        raise SystemExit("mios-home: the machines share no login database yet ([shared_login])")
    _SERVING = True
    with suppress(FileNotFoundError):
        os.unlink(path)
    server = await asyncio.start_unix_server(functools.partial(_answer, service=service), path, limit=1 << 20)
    os.chmod(path, 0o666)       # everyone may ask; the kernel says who does
    async with server:
        await server.serve_forever()
