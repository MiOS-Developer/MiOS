# AI-hint: The one check of who on this machine may use the MiOS tools: the kernel says which account owns the caller's socket, [security.local_callers] names the services and PostgreSQL the people.
# AI-related: /usr/share/mios/mios.toml [security.local_callers], /usr/libexec/mios/mios-mcp-server, /usr/libexec/mios/mios-computer-use-server, /usr/lib/mios/agent-pipe/server.py, /usr/libexec/mios/mios-mcp-gateway, /usr/lib/mios/test_mios_callers.py
# AI-functions: owner, may_use_tools, counted_as, while_allowed, without, Seal, LocalCallers
"""Which account on this machine is calling, and whether it may use the MiOS tools.

A tool runs with the operator's rights, so a loopback port is no sign-in. The answer comes from the kernel
alone, never from a header. Whoever is not allowed signs in to the Portal and uses the signed-in addresses.
"""
import asyncio
import contextlib
import contextvars
import functools
import grp
import hashlib
import html
import hmac
import importlib.machinery
import importlib.util
import json
import os
import pwd
import secrets
import socket
import struct
import urllib.request

WITHOUT = "mios-without"    # a request header: what this one caller may not do ("desktop"). It only ever takes away.
without = contextvars.ContextVar("mios_without", default="")        # the same, while its request is served
OWNER_UID = 1000            # the owner's login on every machine, as in mios_access
OWN_UID = os.geteuid()      # it can already do everything this process can
RECHECK_S = ANSWER_S = 2    # an open request asks again this often and waits this long for the answer: never 5 seconds


def owner(peer, here):
    """(uid, control group) of the socket at peer that is connected to here, or None when no running program of
    this machine has it. The question is the kernel's sock_diag one, which any account may ask."""
    family = socket.AF_INET6 if ":" in peer[0] else socket.AF_INET
    try:
        address = [socket.inet_pton(family, host).ljust(16, b"\0") for host in (peer[0], here[0])]
        wanted = struct.pack("!HH", peer[1], here[1]) + b"".join(address) + struct.pack("=I", 0) + b"\xff" * 8
        request = struct.pack("=BBBBI", family, socket.IPPROTO_TCP, 0xff, 0, 0xffffffff) + wanted
        with socket.socket(socket.AF_NETLINK, socket.SOCK_DGRAM, 4) as diag:        # NETLINK_SOCK_DIAG
            diag.settimeout(2)
            diag.sendto(struct.pack("=IHHII", 16 + len(request), 20, 1, 1, 0) + request, (0, 0))
            answer = diag.recv(65536)
    except OSError:
        return None
    length, kind = struct.unpack_from("=IH", answer)
    if kind != 20 or length < 88:
        return None
    uid, inode = struct.unpack_from("=II", answer, 16 + 64)
    group, at = 0, 88
    while at + 4 <= length:
        size, attribute = struct.unpack_from("=HH", answer, at)
        if attribute == 21:                                                         # INET_DIAG_CGROUP_ID
            group = struct.unpack_from("=Q", answer, at + 4)[0]
        at += max(4, (size + 3) & ~3)
    return (uid, group) if inode else None      # no inode: the program closed it, so nobody answers for it


def counted_as(scope, client):
    """Whom a wrong password counts against: the address a forwarder of root's names, else the caller's own account."""
    found = owner(scope["mios_peer"], scope["server"]) if scope.get("mios_peer") else None
    return (client if found[0] == 0 else f"uid {found[0]}") if found else (scope.get("mios_peer") or ["unknown"])[0]


@functools.lru_cache(maxsize=1)
def _policy():
    import mios_toml
    data = mios_toml.load_host()        # every program can write to the database, and a service to its own user's files
    return {**data["security"]["local_callers"], "keep": data["accounts"]["keep"], "shared": bool(data["shared_login"]["machines"]),
            "portal": f"http://{data['network']['loopback']}:{data['ports']['agent_pipe']}"}


@functools.lru_cache(maxsize=1)
def _pg():
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "libexec", "mios", "mios-pg-query")
    loader = importlib.machinery.SourceFileLoader("mios_pg_query", path)
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


def _shared_administrator(uid):
    """The same from the login database all machines share. Only the Portal can ask it. There the owner always is one (a
    rule of its table), so nobody has to ask, and the owner's own tools work while no machine answers."""
    if uid == OWNER_UID:
        return True
    try:
        ask = urllib.request.build_opener(urllib.request.ProxyHandler({})).open
        with ask(f"{_policy()['portal']}/portal/administrator?uid={int(uid)}", timeout=ANSWER_S) as answer:
            return json.load(answer)["admin"]
    except Exception:  # noqa: BLE001 -- whatever goes wrong there, it is no answer
        return None


def _administrator(uid):
    """Whether PostgreSQL has this person as an enabled administrator; None while it does not answer."""
    if _policy().get("shared"):
        return _shared_administrator(uid)
    try:
        connection, rows = _pg()._connect(), []
        if connection is None:
            return None
        failed = _pg()._simple_query(connection, f"SELECT 1 FROM account WHERE uid = {int(uid)} AND kind = 'user'"
                                                 " AND enabled AND is_admin", rows)
        _pg()._terminate(connection)
    except Exception:  # noqa: BLE001 -- whatever goes wrong there, it is no answer
        return None
    return None if failed else bool(rows)


def may_use_tools(uid, group):
    """True, False, or None while PostgreSQL does not answer."""
    if uid == 0:        # a forwarder runs as root for anyone who connects to it
        for unit in _policy()["forwarders"]:
            try:
                if os.stat(f"/sys/fs/cgroup/{unit if '/' in unit else f'system.slice/{unit}'}").st_ino == group:
                    return False
            except OSError:
                pass
    try:
        account = pwd.getpwuid(uid)
        groups = os.getgrouplist(account.pw_name, account.pw_gid)
    except KeyError:
        account, groups = None, []
    name = account.pw_name if account else str(uid)
    if uid == OWN_UID or name in _policy()["accounts"]:
        return True
    if name in _policy().get("keep", ()):       # PostgreSQL does not decide about these logins, so it never makes one an administrator
        return False
    # Every program here can write to PostgreSQL, so its word alone makes nobody an administrator, nor does it lock the owner out.
    try:
        return grp.getgrnam(_policy()["group"]).gr_gid in groups and (uid == OWNER_UID or _administrator(uid))
    except KeyError:
        return False


@contextlib.asynccontextmanager
async def while_allowed(check):
    """Ends its block with TimeoutError once check() does not answer True in time. Whoever waits for a tool stops
    waiting and its task is cancelled, but a command that a tool has already started runs to its end."""
    async with asyncio.timeout(None) as limit:
        async def watch():
            answer = True
            while answer is True:
                await asyncio.sleep(RECHECK_S)
                try:
                    answer = await asyncio.wait_for(check(), ANSWER_S)
                except Exception:  # noqa: BLE001 -- an answer that does not come is not a yes
                    answer = False
            limit.reschedule(0)
        watcher = asyncio.create_task(watch())
        try:
            yield limit
        finally:
            watcher.cancel()


class Seal:
    """Session ids that are worth something only to the one they were given to, and only in this process."""

    def __init__(self):
        self.key = secrets.token_bytes(32)

    def close(self, session, *whose):
        return f"{session}.{hmac.new(self.key, repr((session, whose)).encode(), hashlib.sha256).hexdigest()}"

    def open(self, sealed, *whose):
        """The session id, or "" when it is not theirs."""
        session = sealed.rpartition(".")[0]
        return session if hmac.compare_digest(self.close(session, *whose).encode(), sealed.encode()) else ""


class LocalCallers:
    """ASGI wrapper: only an allowed account of this machine gets through, and an MCP session stays with its account."""

    def __init__(self, app, open_paths=()):
        self.app, self.open_paths, self.seal = app, frozenset(open_paths), Seal()

    async def __call__(self, scope, receive, send):
        # mios_tailnet: the Portal's own wrapper around this one has signed the request in. No header can set it.
        if scope["type"] == "lifespan" or scope.get("mios_tailnet") or scope["path"] in self.open_paths:
            return await self.app(scope, receive, send)
        try:
            found, allowed = await asyncio.wait_for(asyncio.to_thread(self.caller, scope), 2 * ANSWER_S)
        except TimeoutError:
            return await self.refuse(scope, send, 503)
        if not allowed:
            return await self.refuse(scope, send, 503 if allowed is None else 401)
        uid, started = found[0], []
        headers = []
        for name, value in scope["headers"]:
            if name == WITHOUT.encode():
                without.set(value.decode("latin-1"))
            if name == b"mcp-session-id":
                value = self.seal.open(value.decode("latin-1"), uid).encode()
                if not value:
                    return await self.refuse(scope, send, 404)      # an MCP client then starts a new session
            headers.append((name, value))

        async def sealed(message):
            started.append(message["type"])
            if message["type"] == "http.response.start":
                message = {**message, "headers": [
                    (name, self.seal.close(value.decode("latin-1"), uid).encode() if name.lower() == b"mcp-session-id" else value)
                    for name, value in message.get("headers", [])]}
            await send(message)

        async def still():
            return await asyncio.to_thread(may_use_tools, *found)
        try:
            async with while_allowed(still) as limit:
                await self.app({**scope, "headers": headers}, receive, sealed)
        except TimeoutError:
            if not limit.expired():
                raise
            if scope["type"] == "http" and started:
                return await send({"type": "http.response.body", "body": b""})
            await self.refuse(scope, send, 401)

    @staticmethod
    def caller(scope):
        """(uid and control group, what may_use_tools says): from the socket, by its peer credentials on a unix one."""
        here, peer = scope.get("server") or ("", None), scope.get("mios_peer") or scope.get("client")
        if here[1] is None or not peer:
            credentials = scope.get("peercred")
            found = (credentials[1], 0) if credentials else None
        else:
            found = owner(peer, here)
        return found, bool(found) and may_use_tools(*found)

    @staticmethod
    async def refuse(scope, send, status):
        if scope["type"] == "websocket":
            return await send({"type": "websocket.close", "code": 1008})
        # The desktop/home page is not an operator tool. Explain the boundary
        # to a browser without letting it reach a protected handler or proxy.
        if (status == 401 and scope.get("method") == "GET" and scope.get("path") in ("/", "/login")
                and not scope.get("mios_tailnet")
                and any(k.lower() == b"accept" and b"text/html" in v.lower() for k, v in scope.get("headers", []))):
            from mios_portal_entry import portal_entry
            url = portal_entry()
            link = (f'<p><a href="{html.escape(url, quote=True)}">Open the MiOS Portal</a></p>' if url else
                    "<p>Open your shared MiOS Portal address while connected to Tailscale.</p>")
            body = ('<!doctype html><html lang="en"><meta charset="utf-8"><title>MiOS Portal</title>'
                    '<h1>Open the shared MiOS Portal</h1><p>This local address is for the machine operator.</p>'
                    + link + '</html>').encode()
            await send({"type": "http.response.start", "status": 401,
                        "headers": [(b"content-type", b"text/html; charset=utf-8"), (b"cache-control", b"no-store"),
                                    (b"content-security-policy", b"default-src 'none'; frame-ancestors 'none'")]})
            return await send({"type": "http.response.body", "body": body})
        text = {401: b"this account may not use the MiOS tools here: sign in to the MiOS Portal and use its address",
                404: b"Session not found: start a new one", 503: b"PostgreSQL does not answer, so nobody can be checked"}
        await send({"type": "http.response.start", "status": status, "headers": [
            (b"content-type", b"application/json"), *([(b"www-authenticate", b"Bearer")] if status == 401 else [])]})
        await send({"type": "http.response.body", "body": b'{"error": "' + text[status] + b'"}'})
