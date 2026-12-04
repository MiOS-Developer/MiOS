#!/usr/bin/env python3
# AI-hint: The decisions of the shared login with stand-in connections: what counts as an answer, and which server is asked next. No database.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py
import asyncio
import os
import socket
import sys
import tempfile
import time
from contextlib import asynccontextmanager
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_pipe import shared_login as login  # noqa: E402

_fails = 0


def check(name, cond, detail=""):
    global _fails
    _fails += not cond
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if not cond else ""))


class _Conn:
    """One connection to a server that: says yes | cannot save (a copy) | was interrupted | never answers | has ended |
    loses the answer of a save."""

    def __init__(self, server, does, saved):
        self.server, self.does, self.saved, self.warnings, self.asked = server, does, saved, [], []
        self.near, self.far = socket.socketpair()
        self.near.setblocking(False)
        self.pgconn = SimpleNamespace(finish=self.near.close)
        self.fileno = self.near.fileno

    async def execute(self, sql, _params=None):
        self.asked.append(sql)
        if self.does == "has ended" or self.does == "cannot save" and sql == login._SAVE:
            raise OSError(self.does)
        if sql == "COMMIT":
            await self.commit()

        async def fetchall():
            return [{"from": self.server}]
        return SimpleNamespace(description=True, fetchall=fetchall)

    async def commit(self):
        if self.does == "never answers":
            await asyncio.get_running_loop().sock_recv(self.near, 1)
            raise OSError("the connection was closed")
        self.saved.append(self.asked[-3])
        if self.does == "loses the answer":
            raise OSError("the connection was closed")
        if self.does == "was interrupted":          # PostgreSQL then says "finished", and warns
            self.warnings.append("canceling wait for synchronous replication")

    @asynccontextmanager
    async def transaction(self):
        await self.execute("BEGIN")
        yield
        await self.execute("COMMIT")


def ask(*servers, sql="SELECT 1", free=None):
    """What ask() answers when servers a, b, ... behave like this; connections in free were used before."""
    got = SimpleNamespace(saved=[], made=[])
    does = dict(zip("abc", servers))
    login.SERVERS[:] = list(does)
    login._free = {"a": [_Conn("a", free, got.saved)]} if free else {}

    async def connect(server):
        if does[server] == "cannot be reached":
            await asyncio.sleep(login.TIMEOUT_S - 0.1)
            raise OSError(does[server])
        got.made.append(_Conn(server, does[server], got.saved))
        return got.made[-1]
    login._connect = connect

    async def timed():
        began = time.monotonic()
        rows = await login.ask(sql)
        got.took = time.monotonic() - began
        got.answer = rows and rows[0]["from"]
    asyncio.run(timed())
    return got


CHANGES = {
    "using a code": "DELETE FROM portal_code WHERE code_hash = 'x' RETURNING login",
    "creating a login": "INSERT INTO portal_session VALUES ('x')",
    "logging out": "DELETE FROM portal_session WHERE id = 'x'",
}


def main():
    with tempfile.TemporaryDirectory() as tmp:
        files = {f"MIOS_{tier}_TOML": f"{tmp}/{tier}" for tier in ("HOST", "USER")}
        for tier, file in files.items():
            with open(file, "w", encoding="utf-8") as f:
                f.write(f'[shared_login]\nmachine = "one"\nmachines = {{ one = "192.0.2.1", {tier.lower()} = "192.0.2.2" }}\n')
        files["MIOS_TOML"] = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../share/mios/mios.toml")
        with mock.patch.dict(os.environ, files), mock.patch.object(login, "USED", f"{tmp}/used"):
            got = login._servers()
            check("the Portal's own settings cannot name another database", [s.split()[0] for s in got] == ["host=one", "host=mios_host_toml"], got)
            check("this machine's own server is reached directly, the others on the tailnet",
                  [s.split()[1] for s in got] == ["hostaddr=127.0.0.1", "hostaddr=192.0.2.2"], got)
            check("every connection is encrypted and checks the other side", all("sslmode=verify-full" in s and "user=one" in s for s in got), got)
            with open(files["MIOS_HOST_TOML"], "a", encoding="utf-8") as f:
                f.write("broken = [")
            with mock.patch.object(login, "SERVERS", login._servers()), mock.patch.object(login, "_free", {}):
                got = login.enabled(), asyncio.run(login.ask("SELECT 1"))
            check("a broken settings file does not bring the machine's own logins back", got == (True, None), got)
            with open(files["MIOS_HOST_TOML"], "w", encoding="utf-8") as f:
                f.write("[shared_login]\nmachines = {}\n")
            got = [login._servers()]
            with open(files["MIOS_HOST_TOML"], "a", encoding="utf-8") as f:
                f.write("broken = [")
            got.append(login._servers())
            check("nor does it lock anyone out of a machine that does not share its logins", got == [[], []], got)
    got = ask("says yes")
    check("a server that can save answers", got.answer == "a", vars(got))
    check("every answer is read first and saved after", got.made[0].asked == ["BEGIN READ ONLY", "SELECT 1", login._SAVE, "COMMIT"], got.made[0].asked)
    for does in ("cannot save", "was interrupted", "never answers", "has ended", "cannot be reached"):
        got = ask(does)
        check(f"a server that {does} is never a yes", got.answer is None, vars(got))
        ask(does, "says yes")
        rows = asyncio.run(login.ask("SELECT 1"))
        check(f"after a server that {does} the other one is asked, at the latest by the next question",
              bool(rows) and rows[0]["from"] == "b", (rows, login.SERVERS))
    for does in ("cannot be reached", "never answers"):
        got = ask(does, does, does)
        check(f"one time limit covers three servers that {does}", got.took < login.TIMEOUT_S + 0.3, got.took)

    for what, sql in CHANGES.items():
        for where, got in (("another server", ask("loses the answer", "says yes", sql=sql)),
                           ("a new connection", ask("says yes", sql=sql, free="loses the answer"))):
            check(f"{what}: when the answer is lost after the save, it is not repeated on {where}",
                  (got.saved, got.answer) == ([sql], None), (got.saved, got.answer))
        got = ask("cannot save", "says yes", sql=sql)
        check(f"{what}: a server that did not save it does not stop the next one", (got.saved, got.answer) == ([sql], "b"), (got.saved, got.answer))

    async def impatient():
        try:
            await asyncio.wait_for(login.ask(CHANGES["logging out"]), 0.1)
        except TimeoutError:
            return len(login._asked)
    ask("never answers")
    login.SERVERS[:], login._free = ["a"], {}
    got = asyncio.run(impatient())
    check("a caller that stops waiting does not interrupt the save", got == 1, got)
    got = ask("loses the answer", "says yes")
    check("a question that changes nothing is asked again", got.answer == "b", vars(got))
    got = ask("says yes", free="has ended", sql=CHANGES["creating a login"])
    check("a free connection that ended does not sign anybody out", got.answer == "a", vars(got))
    print(f"{_fails} failed")
    return bool(_fails)


if __name__ == "__main__":
    sys.exit(main())
