#!/usr/bin/env python3
# AI-hint: The decisions of the shared login with stand-in connections: what counts as an answer, and which server is asked next. No database; tests/test-shared-login.py is the database test.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, tests/test-shared-login.py
import asyncio
import os
import socket
import sys
import time
from contextlib import asynccontextmanager
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mios_pipe import shared_login as login  # noqa: E402

_fails = 0


def check(name, cond, detail=""):
    global _fails
    _fails += not cond
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if not cond else ""))


class _Conn:
    """One connection to a server that: says yes | cannot save (a copy) | was interrupted | never answers | has ended."""

    def __init__(self, server, does):
        self.server, self.does, self.warnings, self.asked = server, does, [], []
        self.near, self.far = socket.socketpair()
        self.near.setblocking(False)
        self.pgconn = SimpleNamespace(finish=self.near.close)
        self.fileno = self.near.fileno

    async def execute(self, sql, _params=None):
        self.asked.append(sql)
        if self.does == "has ended" or self.does == "cannot save" and sql == login._SAVE:
            raise OSError(self.does)

        async def fetchall():
            return [{"from": self.server}]
        return SimpleNamespace(description=True, fetchall=fetchall)

    @asynccontextmanager
    async def transaction(self):
        yield
        self.asked.append("COMMIT")
        if self.does == "was interrupted":          # PostgreSQL then says "finished", and warns
            self.warnings.append("canceling wait for synchronous replication")
        if self.does == "never answers":
            await asyncio.get_running_loop().sock_recv(self.near, 1)
            raise OSError("the connection was closed")


def ask(**servers):
    """(the server that answered or None, the connections made, seconds)"""
    made, began = [], time.monotonic()
    login.SERVERS[:], login._free = list(servers), {}

    async def connect(server):
        made.append(_Conn(server, servers[server]))
        return made[-1]
    login._connect = connect

    async def both():
        rows = await login.ask("SELECT 1")
        took = time.monotonic() - began
        return rows, took
    rows, took = asyncio.run(both())
    return rows and rows[0]["from"], made, took


def main():
    got, made, _ = ask(a="says yes")
    check("a server that can save answers", got == "a", got)
    check("every answer is read first and saved after", made[0].asked == ["SELECT 1", login._SAVE, "COMMIT"], made[0].asked)
    for does in ("cannot save", "was interrupted", "never answers", "has ended"):
        got, _, took = ask(a=does)
        check(f"a server that {does} is never a yes", got is None, got)
        check(f"and the refusal comes in time ({does})", took < 2 * login.TIMEOUT_S, took)
        got, _, took = ask(a=does, b="says yes")
        check(f"after a server that {does} the next one is asked", (got, login.SERVERS) == ("b", ["b", "a"]), (got, login.SERVERS))

    ended = _Conn("a", "has ended")
    real_free = {"a": [ended]}

    async def reuse():
        login.SERVERS[:], login._free = ["a"], real_free

        async def connect(server):
            return _Conn(server, "says yes")
        login._connect = connect
        return await login.ask("SELECT 1")
    check("a kept connection that ended does not sign anybody out", bool(asyncio.run(reuse())))
    print(f"{_fails} failed")
    return bool(_fails)


if __name__ == "__main__":
    sys.exit(main())
