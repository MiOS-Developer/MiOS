# AI-hint: Signs a phone or computer in to the Portal without a password: it shows a number, and the person enters that number where they are already signed in, or on the MiOS machine itself. Their list of signed-in devices locks a lost one.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/test_mios_devices.py, usr/share/mios/mios.toml
# AI-functions: ask, wait, devices
"""The number is no secret and opens nothing by itself: only the browser that shows it gets in, with the random text in its
cookie, and only after the person allowed it. It waits in portal_code, like the single-use codes of the programs."""

from __future__ import annotations

import asyncio
import html
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import re
import secrets
import socket
import time
from urllib.parse import parse_qsl

from fastapi import APIRouter, Request
from fastapi.responses import RedirectResponse, Response

from mios_pipe import auth, shared_login

device_router = APIRouter()
WAIT_S, AGAIN_S = 600, 3        # how long a number can be entered, and how often the device looks
COOKIE = "mios_device"
NOBODY = "<p>Open this page with the Linux account of the person who uses this machine.</p>"
_WAITS = " WHERE code_hash = %(number)s AND resource = 'device' AND expires > %(now)s"


def _allowed_by(user, waiting):
    """What says that this person allowed this device. Any program can write to this machine's own database, so there it
    is signed. The shared database opens only with a machine's certificate."""
    return user if shared_login.enabled() else f"{user}.{auth._signature(user, waiting)}"


def _asked_by(number, device, waiting):
    """What says that this device got this number: without it, a program could put its own device behind the number."""
    return "" if shared_login.enabled() else auth._signature(f"{number}|{device}", waiting)


def _same_tab_url(request, *, back=False):
    """Fixed, opt-in HTTPS destinations. Query data never supplies an origin or a credential."""
    suffix = env_str("MIOS_DEVICE_APPROVAL_TAILNET", "").strip().lower()
    if not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.ts\.net", suffix):
        return ""
    if request.scope["scheme"] != "https" or not request.scope.get("mios_tailnet"):
        return ""
    # A node-local request cannot be approved on a load-balanced Portal name.
    # Pin the approval page to the backend that issued the request, or enable
    # the shared name only where the login database is actually shared.
    node = env_str("MIOS_DEVICE_APPROVAL_NODE", "").strip().lower()
    if node:
        if node == "portal" or node == "open-webui" or not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", node):
            return ""
    elif not shared_login.enabled():
        return ""
    approval = f"{node or 'portal'}.{suffix}"
    host = request.headers.get("host", "").lower()
    if back:
        if host == approval and request.query_params.get("from") == "open-webui":
            return f"https://open-webui.{suffix}/portal/device"
    elif host == f"open-webui.{suffix}":
        return f"https://{approval}/portal/devices?from=open-webui"
    return ""


def _request_cookie(request):
    number, _, secret = request.cookies.get(auth.own_cookie(request, COOKIE), "").partition(".")
    return number, secret


async def _pending(request, number, secret):
    """Only this browser may resume an unexpired request; never refresh its lifetime."""
    if re.fullmatch(r"[0-9]{6}", number) and secret and await auth.for_this_device(request, secret):
        return await auth._db("SELECT 1 FROM portal_code" + _WAITS + " AND challenge = %(waiting)s",
                              {"number": auth._hash(number), "waiting": auth._hash(secret), "now": time.time()})
    return []


@device_router.post("/portal/device")
async def ask(request: Request) -> Response:
    """A device that is not signed in asks for a number. The machine itself knows who is in front of it, so there its
    person is in: whatever happens to a password or a device, they never lock themselves out."""
    from mios_callers import counted_as
    from mios_pipe.routing import portal
    if "mios_tailnet" not in request.scope:
        return auth._welcome(request, portal._portal_make_token(portal.PORTAL_USER), portal.PORTAL_SESSION_TTL) if (
            await _in_front(request)) else auth._page(NOBODY, 403)
    number, secret = _request_cookie(request)
    pending = await _pending(request, number, secret)
    if pending is None:
        return auth._page(auth.NO_ANSWER, 503)
    if pending:
        return RedirectResponse("/portal/device", status_code=303, headers={"Cache-Control": "no-store"})
    address = await asyncio.to_thread(counted_as, request.scope, request.client.host if request.client else "")
    if auth._too_many_attempts(address):
        return auth._page(f"<p>Too many attempts. Try again in {auth.ATTEMPTS_S // 60} minutes.</p>", 429)
    device, addresses = await auth.device(address)
    number, secret, now = f"{secrets.randbelow(10 ** 6):06}", auth.random_text(addresses), time.time()
    waiting = auth._hash(secret)
    await auth._db("DELETE FROM portal_code WHERE expires < %(now)s", {"now": now})
    if await auth._db("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
                      " (%(number)s, %(asked)s, %(device)s, 'device', %(waiting)s, '', %(expires)s)",
                      {"number": auth._hash(number), "asked": _asked_by(number, device, waiting), "device": device,
                       "waiting": waiting, "expires": now + WAIT_S}) is None:
        return auth._page(auth.NO_ANSWER, 503)
    response = RedirectResponse("/portal/device", status_code=303)
    response.set_cookie(auth.own_cookie(request, COOKIE), f"{number}.{secret}", max_age=WAIT_S, httponly=True, samesite="lax",
                        path="/", secure=request.scope["scheme"] == "https")
    return response


@device_router.get("/portal/device")
async def wait(request: Request) -> Response:
    """The page with the number. It looks again by itself and is signed in once the person allowed it."""
    import mios_toml
    from mios_pipe.routing import portal
    number, secret = _request_cookie(request)
    values = {"number": auth._hash(number), "waiting": auth._hash(secret), "now": time.time()}
    rows = await auth._db("SELECT login FROM portal_code" + _WAITS + " AND challenge = %(waiting)s", values
                          ) if await auth.for_this_device(request, secret) else []
    if rows and rows[0]["login"]:       # one statement takes it out, so it works once
        rows = await auth._db("DELETE FROM portal_code" + _WAITS + " AND challenge = %(waiting)s RETURNING login, redirect_uri", values)
        user = rows[0]["login"] if rows else ""
        if not shared_login.enabled():
            user = user.rpartition(".")[0]
        people = await auth._db("SELECT password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled"
                                " AND password_hash IS NOT NULL", {"user": user}) if user else []
        if people and secrets.compare_digest(rows[0]["login"], _allowed_by(user, values["waiting"])):
            ttl = int(portal._pcfg("portal", "device_ttl") or portal.PORTAL_SESSION_TTL)
            address = request.client.host if request.client else ""
            token = await auth._log_in(user, people[0]["password_hash"], rows[0]["redirect_uri"], (await auth.device(address))[1], ttl)
            if token:
                return auth._welcome(request, token, ttl)
        rows = []
    if rows is None:
        response = auth._page(auth.NO_ANSWER, 503)
    elif not rows:
        return auth._page('<p>This number does not work any more.</p><p><a href="/login">Try again</a></p>', 403)
    else:
        here = f"http://localhost:{mios_toml.resolved_export('MIOS_PORTS_AGENT_PIPE')}/portal/devices"
        try:   # the tailnet Portal every device opens (mios-tailscale-sync's 66-portal-home.toml), when this host has it
            home = str(mios_toml.get("desktop.portal.gecko", "home_url", "") or "")
        except Exception:
            home = ""
        anywhere = (f"<li>on any of your devices: open <b>{html.escape(home.rstrip('/') + '/portal/devices')}</b>, or</li>"
                    if home.startswith("https://") else "")
        jump = _same_tab_url(request)
        handoff = (f'<p>Note the number, then <a rel="noreferrer" href="{html.escape(jump, quote=True)}">'
                   'open Portal Devices in this tab</a>. The Portal will offer a link back after approval.</p>') if jump else ""
        response = auth._page(
            f'<h1 style="font-size:4em">{number[:3]} {number[3:]}</h1><p>Enter this number:</p><ul><li>where you are already signed'
            " in: open the menu with your name and choose <b>Devices</b>, or</li>"
            f"{anywhere}<li>on the machine {html.escape(socket.gethostname())} itself: open <b>{here}</b></li></ul>"
            "<p>On iPhone, use two Safari tabs if you need to approve on this phone. Leave this page in the first tab "
            "and open the signed-in Portal in the other. If you return to the same sign-in page in this browser, "
            "choose <b>Resume device sign-in</b> instead of starting again.</p>"
            f"{handoff}<p>This page then continues by itself.</p>")
    response.headers["Refresh"] = str(AGAIN_S)
    return response


async def _in_front(request):
    """The user number of the person in front of this machine, whose account owns the caller's connection, or 0."""
    from mios_callers import LocalCallers
    # A website can give its own name this machine's address. The browser then takes that site for the Portal.
    if auth._url(f"//{request.headers.get('host')}").hostname not in auth._LOOPBACK or not auth._own_page(request):
        return 0
    found, allowed = await asyncio.to_thread(LocalCallers.caller, request.scope)
    return found[0] if allowed and found[0] >= auth.OWNER_UID else 0


async def _person(request):
    """Whose devices these are: the person who signed in, or the one in front of this machine, who needs no password. {} for
    nobody, None when PostgreSQL gives no answer."""
    if "mios_tailnet" in request.scope:
        return await auth._signed_in(request)
    uid = await _in_front(request)
    rows = await auth._db("SELECT name AS username FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled"
                          " AND password_hash IS NOT NULL", {"uid": uid}) if uid else []
    return rows[0] if rows else rows if rows is None else {}


@device_router.api_route("/portal/devices", methods=["GET", "POST"])
async def devices(request: Request) -> Response:
    """The person's signed-in devices: let another one in with its number, or sign one out."""
    person = await _person(request)
    if person is None:
        return auth._page(auth.NO_ANSWER, 503)
    if not person:
        return RedirectResponse("/login", status_code=303) if "mios_tailnet" in request.scope else auth._page(NOBODY, 403)
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace"))) if request.method == "POST" else {}
    user, now, told, return_link = person["username"], time.time(), "", ""
    if "end" in form:
        if await auth._db("DELETE FROM portal_session WHERE id = %(id)s AND username = %(user)s",
                          {"id": form["end"], "user": user}) is None:
            return auth._page(auth.NO_ANSWER, 503)
        told = "The device is signed out."
    elif "number" in form:
        number = re.sub(r"\D", "", form["number"])
        values = {"number": auth._hash(number), "now": now, "waiting": form.get("allow", "")}
        if "allow" in form:         # exactly the device whose name was on the page, not another one with the same number
            rows = await auth._db("UPDATE portal_code SET login = %(login)s" + _WAITS + " AND challenge = %(waiting)s AND login = ''"
                                  " RETURNING redirect_uri", {**values, "login": _allowed_by(user, values["waiting"])})
        else:
            rows = await auth._db("SELECT client_id, redirect_uri, challenge FROM portal_code" + _WAITS + " AND login = ''", values)
            if rows and not secrets.compare_digest(rows[0]["client_id"], _asked_by(number, rows[0]["redirect_uri"], rows[0]["challenge"])):
                rows = []
        if rows is None:
            return auth._page(auth.NO_ANSWER, 503)
        if rows and "allow" not in form:
            return auth._page(
                f"<h1>Sign in this device?</h1><p><b>{html.escape(rows[0]['redirect_uri'])}</b> wants to use MiOS as"
                f' <b>{html.escape(user)}</b>.</p><form method="post"><input type="hidden" name="number" value="{number}">'
                f'<button name="allow" value="{html.escape(rows[0]["challenge"])}">Sign in</button></form>'
                "<p>If this is not your device, or someone asked you to enter the number, close this page.</p>")
        told = f"{rows[0]['redirect_uri']} is signed in." if rows else "No device shows this number. It works for 10 minutes."
        if rows and "allow" in form and (jump := _same_tab_url(request, back=True)):
            return_link = f'<p><a rel="noreferrer" href="{html.escape(jump, quote=True)}">Return to Open WebUI</a></p>'
    rows = await auth._db("SELECT id, device, expires FROM portal_session WHERE username = %(user)s AND id = login"
                          " AND expires > %(now)s ORDER BY expires DESC", {"user": user, "now": now})
    if rows is None:
        return auth._page(auth.NO_ANSWER, 503)
    mine = {auth._hash(token) for token in auth._tokens(request)}
    listed = "".join(
        f'<li><form method="post">{html.escape(row["device"] or "A device without a name")}'
        f'{" (this device)" if row["id"] in mine else ""}, until {time.strftime("%d %B %Y", time.localtime(row["expires"]))}'
        f' <button name="end" value="{html.escape(row["id"])}">Sign out</button></form></li>' for row in rows)
    return auth._page(
        f"<h1>Devices of {html.escape(user)}</h1><p>{html.escape(told)}</p>{return_link}"
        '<form method="post"><label>Number on the new device: <input name="number" inputmode="numeric" autocomplete="off" required>'
        f"</label> <button>Continue</button></form><h2>Signed in</h2><ul>{listed or '<li>None</li>'}</ul>"
        '<p><a href="/">Back to the Portal</a></p>')
