# AI-hint: Asks the login database that all MiOS machines share. An answer counts only when the server could still save after reading it.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml [shared_login], usr/lib/mios/agent-pipe/test_mios_shared_login.py, tests/test-shared-login.py
# AI-functions: ask, enabled
"""The login database all MiOS machines share: the people, their logins, the programs and their codes.

A server that was cut off or replaced still has its old copy, and there a login that ended meanwhile looks fine. So every
answer ends with a save, and counts only when PostgreSQL finished it. It does that when another machine has the save too
(synchronous_standby_names), and the machines stop confirming the old server's saves before another one takes over."""

from __future__ import annotations

import asyncio
import os
import socket
import time

from mios_pipe.kernel.config import _toml_section
from mios_pipe.memory import pg

TIMEOUT_S = 2       # for one answer of one server
_SAVE = "SELECT pg_logical_emit_message(true, 'mios', 'shared login')"      # a save that changes no table

SERVERS = list((_toml_section("shared_login") or {}).get("servers") or [])
_free: dict[str, list] = {}         # server -> connections nobody is using


def enabled():
    """Whether the machines share a login database. Without one, this machine's own PostgreSQL answers."""
    return bool(SERVERS)


async def _connect(server):
    import psycopg
    from psycopg.rows import dict_row
    conn = await psycopg.AsyncConnection.connect(server, autocommit=True, connect_timeout=TIMEOUT_S, row_factory=dict_row)
    conn.warnings = []
    conn.add_notice_handler(lambda notice: conn.warnings.append(notice) if notice.severity_nonlocalized == "WARNING" else None)
    return conn


def _hang_up(conn):
    with socket.socket(fileno=os.dup(conn.fileno())) as s:
        s.shutdown(socket.SHUT_RDWR)


async def _answer(conn, sql, params):
    late, rows = asyncio.get_running_loop().call_later(TIMEOUT_S, _hang_up, conn), None
    conn.warnings.clear()
    try:
        async with conn.transaction():
            cur = await conn.execute(sql, params or {})
            found = await cur.fetchall() if cur.description else []
            await conn.execute(_SAVE)
        # A save whose wait for the other machine was interrupted ends with a warning only, and can still be lost.
        if conn.warnings:
            raise RuntimeError("the save was not confirmed")
        rows = found
        return rows
    finally:
        late.cancel()
        if rows is None:
            conn.pgconn.finish()


async def ask(sql, params=None):
    """The rows of one statement ([] when it has none), or None when no machine can say yes. After None nobody knows
    whether a change was saved."""
    for server in list(SERVERS) or [pg.dsn()]:
        free = _free.get(server)
        for conn in ([free.pop()] if free else []) + [None]:
            began = time.monotonic()
            try:
                conn = conn or await _connect(server)
                rows = await _answer(conn, sql, params)
            except Exception as exc:  # noqa: BLE001 -- whatever went wrong, this server did not say yes
                pg.log.warning("shared login: a server gave no answer (%s)", type(exc).__name__)
                for old in _free.pop(server, []):
                    old.pgconn.finish()
                if time.monotonic() - began < TIMEOUT_S:
                    continue        # a free connection that had ended says nothing about the server
                break
            _free.setdefault(server, []).append(conn)
            SERVERS.sort(key=lambda s: s != server)     # the one that can save comes first
            return rows
    return None
