# AI-hint: Asks the login database that all MiOS machines share. Only a database that can still save may answer.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml [shared_login], tests/test-shared-login.py
# AI-functions: ask, enabled
"""The login database all MiOS machines share: the people, their logins, the programs and their codes.

A machine that was cut off still has its old copy, and there a login that ended meanwhile looks fine. So an answer
counts only from a server that saved something in the last SAVED_S seconds. PostgreSQL finishes a save when a second
machine has it too (synchronous_standby_names), so a server that is cut off or was replaced cannot finish one. With the
data on CephFS the storage decides the same."""

from __future__ import annotations

import asyncio
import os
import socket
import time

from mios_pipe.kernel.config import _toml_section
from mios_pipe.memory import pg

SAVED_S = 2         # how long a machine that was just cut off can still say yes
TIMEOUT_S = 2       # for one answer of one server
_SAVE = "SELECT pg_logical_emit_message(true, 'mios', 'shared login')"      # a save that changes no table

SERVERS = list((_toml_section("shared_login") or {}).get("servers") or [])
_free: dict[str, list] = {}         # server -> connections nobody is using


def enabled():
    """Whether the machines share a login database. Without one, this machine's own PostgreSQL answers."""
    return bool(SERVERS)


def _hang_up(conn):
    """End a wait. Not a cancel: PostgreSQL then reports a save that no second machine has as finished."""
    with socket.socket(fileno=os.dup(conn.fileno())) as s:
        s.shutdown(socket.SHUT_RDWR)


async def _answer(server, conn, sql, params):
    import psycopg
    from psycopg.rows import dict_row
    if not conn:
        conn = await psycopg.AsyncConnection.connect(server, autocommit=True, connect_timeout=TIMEOUT_S, row_factory=dict_row)
        conn.saved = float("-inf")      # when its last finished save began
    now, rows = time.monotonic(), None
    late = asyncio.get_running_loop().call_later(TIMEOUT_S, _hang_up, conn)
    try:
        if now - conn.saved > SAVED_S:
            await conn.execute(_SAVE)
            conn.saved = now
        cur = await conn.execute(sql, params or {})
        rows = await cur.fetchall() if cur.description else []
        return rows
    finally:
        late.cancel()
        if rows is None:
            conn.pgconn.finish()
        else:
            _free.setdefault(server, []).append(conn)


async def ask(sql, params=None):
    """The rows of one statement ([] when it has none), or None when no machine can say yes."""
    for server in list(SERVERS) or [pg.dsn()]:
        free = _free.get(server)
        for conn in ([free.pop()] if free else []) + [None]:
            began = time.monotonic()
            try:
                rows = await _answer(server, conn, sql, params)
            except Exception as exc:  # noqa: BLE001 -- whatever went wrong, this server did not say yes
                pg.log.warning("shared login: a server gave no answer (%s)", type(exc).__name__)
                for old in _free.pop(server, []):
                    old.pgconn.finish()
                if time.monotonic() - began < TIMEOUT_S:
                    continue        # a free connection that had ended says nothing about the server
                break
            SERVERS.sort(key=lambda s: s != server)     # the one that can save comes first
            return rows
    return None
