# AI-hint: Signs a phone or computer in to the Portal without a password: it shows a number, and the person enters that number where they are already signed in, or on the MiOS machine itself. Their list of signed-in devices locks a lost one.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/test_mios_devices.py, usr/share/mios/mios.toml
# AI-functions: ask, wait, devices
"""The number is no secret and opens nothing by itself: only the browser that shows it gets in, with the random text in its
cookie, and only after the person allowed it. It waits in portal_code, like the single-use codes of the programs."""

from __future__ import annotations

import asyncio
import html
import re
import secrets
import socket
import time
from urllib.parse import parse_qsl

from fastapi import APIRouter, Request
from fastapi.responses import RedirectResponse, Response

from mios_pipe import auth, people

device_router = APIRouter()
AGAIN_S = 3         # how often the device looks whether it was allowed
COOKIE = "mios_device"
NOBODY = "<p>Open this page with the Linux account of the person who uses this machine.</p>"


@device_router.post("/portal/device")
async def ask(request: Request) -> Response:
    """A device that is not signed in asks for a number. The machine itself knows who is in front of it, so there its
    person is in: whatever happens to a password or a device, they never lock themselves out."""
    from mios_callers import counted_as
    from mios_pipe.routing import portal
    if "mios_tailnet" not in request.scope:
        return auth._welcome(request, portal._portal_make_token(portal.PORTAL_USER), portal.PORTAL_SESSION_TTL) if (
            await _in_front(request)) else auth._page(NOBODY, 403)
    address = await asyncio.to_thread(counted_as, request.scope, request.client.host if request.client else "")
    if auth._too_many_attempts(address):
        return auth._page(f"<p>Too many attempts. Try again in {auth.ATTEMPTS_S // 60} minutes.</p>", 429)
    device, addresses = await auth.device(address)
    number, secret = f"{secrets.randbelow(10 ** 6):06}", auth.random_text(addresses)
    if not await people.ask("add_device", number=auth._hash(number), secret=auth._hash(secret), device=device):
        return auth._page(auth.NO_ANSWER, 503)
    response = RedirectResponse("/portal/device", status_code=303)
    response.set_cookie(auth.own_cookie(request, COOKIE), f"{number}.{secret}", max_age=people.WAIT_S, httponly=True, samesite="lax",
                        path="/", secure=request.scope["scheme"] == "https")
    return response


@device_router.get("/portal/device")
async def wait(request: Request) -> Response:
    """The page with the number. It looks again by itself and is signed in once the person allowed it."""
    import mios_toml
    from mios_pipe.routing import portal
    number, _, secret = request.cookies.get(auth.own_cookie(request, COOKIE), "").partition(".")
    state = ""      # a browser on another device with this cookie gets nothing for it
    if await auth.for_this_device(request, secret):
        ttl = int(portal._pcfg("portal", "device_ttl") or portal.PORTAL_SESSION_TTL)
        token = auth._new_token(ttl, (await auth.device(request.client.host if request.client else ""))[1])
        state = await people.ask("let_in", number=auth._hash(number), secret=auth._hash(secret), token=auth._hash(token), ttl=ttl)
        if state == "in":
            return auth._welcome(request, token, ttl)
    if state is None:
        response = auth._page(auth.NO_ANSWER, 503)
    elif not state:
        return auth._page('<p>This number does not work any more.</p><p><a href="/login">Try again</a></p>', 403)
    else:
        here = f"http://localhost:{mios_toml.resolved_export('MIOS_PORTS_AGENT_PIPE')}/portal/devices"
        response = auth._page(
            f'<h1 style="font-size:4em">{number[:3]} {number[3:]}</h1><p>Enter this number:</p><ul><li>where you are already signed'
            " in: open the menu with your name and choose <b>Devices</b>, or</li>"
            f"<li>on the machine {html.escape(socket.gethostname())} itself: open <b>{here}</b></li></ul>"
            "<p>This page then continues by itself.</p>")
    response.headers["Refresh"] = str(AGAIN_S)
    return response


async def _in_front(request):
    """The user number of the person in front of this machine, whose account owns the caller's connection, or 0."""
    from mios_callers import LocalCallers
    # A website can give its own name this machine's address. The browser then takes that site for the Portal.
    if auth._url(f"//{request.headers.get('host')}").hostname not in auth._LOOPBACK or not auth._own_page(request):
        return 0
    found, allowed = await asyncio.to_thread(LocalCallers.caller, request.scope)
    return found[0] if allowed and found[0] >= people.OWNER_UID else 0


async def _person(request):
    """Whose devices these are: the person who signed in, or the one in front of this machine, who needs no password. {} for
    nobody, None when PostgreSQL gives no answer."""
    if "mios_tailnet" in request.scope:
        return await auth._signed_in(request)
    uid = await _in_front(request)
    if not uid or people.in_home():       # mios-home does not take the Portal's word for who is in front of the machine
        return {}
    return await people._person(uid=uid)


@device_router.api_route("/portal/devices", methods=["GET", "POST"])
async def devices(request: Request) -> Response:
    """The person's signed-in devices: let another one in with its number, or sign one out."""
    if "mios_tailnet" in request.scope:
        session = await auth._signed_in(request)
        if session is None:
            return auth._page(auth.NO_ANSWER, 503)
        if not session:
            return RedirectResponse("/login", status_code=303)
        who = {"login": session["id"]}
    else:
        who = {"uid": await _in_front(request)}
        if not who["uid"]:
            return auth._page(NOBODY, 403)
        if people.SOCKET:       # mios-home does not take the Portal's word for who is in front of the machine
            return auth._page("<p>Let a device in with its number, in a terminal on this machine:</p><pre>/usr/libexec/mios/mios-home 123456</pre>")
    form = dict(parse_qsl((await request.body()).decode("utf-8", "replace"))) if request.method == "POST" else {}
    number = re.sub(r"\D", "", form.get("number", ""))
    # exactly the device whose name was on the page (its secret in `allow`), not another one with the same number
    found = await people.ask("devices", number=auth._hash(number) if number else "", allow=form.get("allow", ""),
                             end=form.get("end", ""), **who)
    if not found:
        return auth._page(auth.NO_ANSWER if found is None else NOBODY, 503 if found is None else 403)
    user, asks, told = found["user"], found["asks"], "The device is signed out." if "end" in form else ""
    if asks:
        return auth._page(
            f"<h1>Sign in this device?</h1><p><b>{html.escape(asks['device'])}</b> wants to use MiOS as <b>{html.escape(user)}</b>.</p>"
            f'<form method="post"><input type="hidden" name="number" value="{number}">'
            f'<button name="allow" value="{html.escape(asks["secret"])}">Sign in</button></form>'
            "<p>If this is not your device, or someone asked you to enter the number, close this page.</p>")
    if "number" in form:
        told = f"{found['allowed']} is signed in." if found["allowed"] else "No device shows this number. It works for 10 minutes."
    mine = {auth._hash(token) for token in auth._tokens(request)}
    listed = "".join(
        f'<li><form method="post">{html.escape(row["device"] or "A device without a name")}'
        f'{" (this device)" if row["id"] in mine else ""}, until {time.strftime("%d %B %Y", time.localtime(row["expires"]))}'
        f' <button name="end" value="{html.escape(row["id"])}">Sign out</button></form></li>' for row in found["devices"])
    return auth._page(
        f"<h1>Devices of {html.escape(user)}</h1><p>{html.escape(told)}</p>"
        '<form method="post"><label>Number on the new device: <input name="number" inputmode="numeric" autocomplete="off" required>'
        f"</label> <button>Continue</button></form><h2>Signed in</h2><ul>{listed or '<li>None</li>'}</ul>"
        '<p><a href="/">Back to the Portal</a></p>')
