# AI-hint: The one check of who on this machine may use the MiOS tools: the kernel says which account owns the caller's socket, [security.local_callers] names the services and PostgreSQL the people.
# AI-related: /usr/share/mios/mios.toml [security.local_callers], /usr/libexec/mios/mios-mcp-server, /usr/libexec/mios/mios-computer-use-server, /usr/lib/mios/agent-pipe/server.py, /usr/libexec/mios/mios-mcp-gateway, /usr/lib/mios/test_mios_callers.py
# AI-functions: owner, _diag_owner, _proc_owner, acts_for_people, may_use_tools, counted_as, while_allowed, without, passed_on, Seal, LocalCallers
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
import hmac
import importlib.machinery
import importlib.util
import json
import os
import pwd
import secrets
import socket
import struct
import time
import urllib.error
import urllib.request

WITHOUT = "mios-without"    # a request header: what this one caller may not do ("desktop"). It only ever takes away.
without = contextvars.ContextVar("mios_without", default="")        # the same, while its request is served
OWNER_UID = 1000            # the owner's login on every machine, as in mios_access
OWN_UID = os.geteuid()      # it can already do everything this process can
RECHECK_S = ANSWER_S = 2    # an open request asks again this often and waits this long for the answer: never 5 seconds
PORTAL_WAIT_S = 6           # [security.local_callers].portal_wait_s when unset: how long a restarting Portal gets to answer
unanswered = contextvars.ContextVar("mios_unanswered", default=None)   # a list: what did not answer for this caller


def passed_on():
    """The header for a request made on this caller's behalf: whoever answers it holds back the same."""
    return {WITHOUT: without.get()} if without.get() else {}


def _diag_owner(family, wanted):
    """Ask sock_diag for one socket, accepting only a complete kernel reply."""
    try:
        request = struct.pack("=BBBBI", family, socket.IPPROTO_TCP, 0xff, 0, 0xffffffff) + wanted
        with socket.socket(socket.AF_NETLINK, socket.SOCK_DGRAM, 4) as diag:        # NETLINK_SOCK_DIAG
            diag.settimeout(ANSWER_S)
            diag.sendto(struct.pack("=IHHII", 16 + len(request), 20, 1, 1, 0) + request, (0, 0))
            answer, sender = diag.recvfrom(65536)
    except OSError:
        return None
    if sender[0] != 0 or len(answer) < 88:
        return None
    length, kind, _flags, sequence, _pid = struct.unpack_from("=IHHII", answer)
    if (kind != 20 or sequence != 1 or not 88 <= length <= len(answer)
            or answer[16] != family or answer[20:56] != wanted[:36]):
        return None
    uid, inode = struct.unpack_from("=II", answer, 16 + 64)
    group, at = 0, 88
    while at + 4 <= length:
        size, attribute = struct.unpack_from("=HH", answer, at)
        if size < 4 or at + size > length:
            return None
        if attribute == 21:                                                         # INET_DIAG_CGROUP_ID
            if size != 12:
                return None
            group = struct.unpack_from("=Q", answer, at + 4)[0]
        at += (size + 3) & ~3
    return (uid, group) if inode else None      # no inode: the program closed it, so nobody answers for it


def _proc_owner(family, peer, here):
    """Kernel TCP-table fallback when sock_diag cannot answer in this runtime.

    A live inode and the exact four-tuple are required. Procfs has no socket
    cgroup: never identify root this way, since root may be a forwarder.
    Ambiguous, scoped or malformed entries remain unidentified, not trusted.
    """
    if family == socket.AF_INET6 and any(len(point) > 3 and point[3] for point in (peer, here)):
        return None

    def endpoint(text):
        address, port = text.split(":")
        size = 8 if family == socket.AF_INET else 32
        if len(address) != size or len(port) != 4:
            raise ValueError("invalid kernel TCP endpoint")
        # /proc prints native-endian 32-bit words, including each IPv6 word.
        packed = b"".join(struct.pack("=I", int(address[i:i + 8], 16)) for i in range(0, size, 8))
        return packed, int(port, 16)

    try:
        wanted = [(socket.inet_pton(family, point[0]), point[1]) for point in (peer, here)]
        # Match the querying thread's network namespace, just as sock_diag does.
        path = "/proc/thread-self/net/tcp6" if family == socket.AF_INET6 else "/proc/thread-self/net/tcp"
        found, deadline = None, time.monotonic() + ANSWER_S
        with open(path, encoding="ascii") as table:
            header = next(table, "").split()
            if "local_address" not in header or "inode" not in header:
                return None
            for row in table:
                if time.monotonic() >= deadline:
                    return None
                fields = row.split()
                if len(fields) < 10:
                    return None
                if [endpoint(fields[1]), endpoint(fields[2])] != wanted:
                    continue
                uid, inode = int(fields[7]), int(fields[9])
                if uid <= 0 or inode <= 0 or found is not None:
                    return None
                found = (uid, 0)
        return found
    except (OSError, ValueError, UnicodeError, struct.error):
        return None


def owner(peer, here):
    """Kernel-verified (uid, control group), or None when ownership is unproved.

    Some runtimes return ENOENT even for a live sock_diag request. Their procfs
    TCP tables can still prove a non-root owner; neither path trusts headers.
    """
    try:
        family = socket.AF_INET6 if ":" in peer[0] else socket.AF_INET
        if not all(type(point[1]) is int and 0 < point[1] <= 65535 for point in (peer, here)):
            return None
        address = [socket.inet_pton(family, point[0]).ljust(16, b"\0") for point in (peer, here)]
        wanted = struct.pack("!HH", peer[1], here[1]) + b"".join(address) + struct.pack("=I", 0) + b"\xff" * 8
        found = _diag_owner(family, wanted)
        return found if found is not None else _proc_owner(family, peer, here)
    except (OSError, ValueError, TypeError, IndexError, struct.error):
        return None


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
    # A Portal that restarts does not listen for a few seconds: ask again until portal_wait_s has passed, then say that it
    # was the Portal, not PostgreSQL, that did not answer. An answer of the Portal (even an error) is not asked again.
    ask = urllib.request.build_opener(urllib.request.ProxyHandler({})).open
    deadline = time.monotonic() + float(_policy().get("portal_wait_s", PORTAL_WAIT_S))
    while True:
        try:
            with ask(f"{_policy()['portal']}/portal/administrator?uid={int(uid)}", timeout=ANSWER_S) as answer:
                return json.load(answer)["admin"]
        except urllib.error.HTTPError:
            return None
        except (urllib.error.URLError, OSError):
            if time.monotonic() + 0.5 >= deadline:
                if (seen := unanswered.get()) is not None:
                    seen.append("portal")
                return None
            time.sleep(0.5)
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


def acts_for_people(uid):
    """Whether this account is a front end of [security.local_callers].front_ends: a service people sign in to (Open
    WebUI). Its tool calls must name the person they are for; the kernel only knows the service."""
    try:
        name = pwd.getpwuid(uid).pw_name
    except KeyError:
        name = str(uid)
    return name in _policy().get("front_ends", ()) or str(uid) in _policy().get("front_ends", ())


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
        held = [value.decode("latin-1") for name, value in scope.get("headers", ()) if name == WITHOUT.encode()]
        if held:        # also from another machine
            without.set(",".join(held))
        # mios_tailnet: the Portal's own wrapper around this one has signed the request in. No header can set it.
        if scope["type"] == "lifespan" or scope.get("mios_tailnet") or scope["path"] in self.open_paths:
            return await self.app(scope, receive, send)
        seen = []
        unanswered.set(seen)        # the thread below works in a copy of this context, with the same list
        try:
            found, allowed = await asyncio.wait_for(asyncio.to_thread(self.caller, scope),
                                                    2 * ANSWER_S + float(_policy().get("portal_wait_s", PORTAL_WAIT_S)))
        except TimeoutError:
            return await self.refuse(scope, send, 503, "portal" in seen)
        if not allowed:
            return await self.refuse(scope, send, 503 if allowed is None else 401, "portal" in seen)
        uid, started = found[0], []
        headers = []
        for name, value in scope["headers"]:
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
                # mios_caller: the account the kernel names, for a route that asks who is calling. No header can set it.
                await self.app({**scope, "headers": headers, "mios_caller": uid}, receive, sealed)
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
    async def refuse(scope, send, status, portal_silent=False):
        if scope["type"] == "websocket":
            return await send({"type": "websocket.close", "code": 1008})
        text = {401: b"this account may not use the MiOS tools here: sign in to the MiOS Portal and use its address",
                404: b"Session not found: start a new one", 503: b"PostgreSQL does not answer, so nobody can be checked"}
        if portal_silent:
            text[503] = b"the MiOS Portal does not answer (it may be restarting), so nobody can be checked: try again shortly"
        await send({"type": "http.response.start", "status": status, "headers": [
            (b"content-type", b"application/json"), *([(b"www-authenticate", b"Bearer")] if status == 401 else [])]})
        await send({"type": "http.response.body", "body": b'{"error": "' + text[status] + b'"}'})
