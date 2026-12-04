# AI-hint: Asks the login database that all MiOS machines share. An answer counts only when the server could still save after reading it.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml [shared_login], usr/lib/mios/agent-pipe/test_mios_shared_login.py
# AI-functions: ask, enabled, take_key
"""The login database all MiOS machines share: the people, their logins, the programs and their codes.

A server that was cut off or replaced still has its old copy, and there a login that ended meanwhile looks fine. So every
answer ends with a save, and counts only when PostgreSQL finished it. A copy cannot save. With three machines or more, a
save also needs a second machine (synchronous_standby_names), so a server that is cut off cannot finish one. With two it
can: until it sees that the other one took over, it still knows its own logins (login-db.sh)."""

from __future__ import annotations

import asyncio
import ctypes
import os
import socket
from contextlib import suppress

import mios_toml
from mios_pipe.memory import pg

TIMEOUT_S = 2       # for one question, over all servers
_SAVE = "SELECT pg_logical_emit_message(true, 'mios', 'shared login')"      # a save that changes no table


USED = "/var/lib/mios/agent-pipe/shared-login"          # this machine shares its logins


def _servers():
    """[shared_login].machines from the files that only root writes: the Portal's own settings page could name another
    database there, and with it another owner. While one of the files is broken, nobody knows whether it names them. Then
    a machine that shared its logins refuses them all: its own database still has the ones from before."""
    try:
        servers = list(pg.mios_db_login.shared(mios_toml.derive_ports(mios_toml.base_view())).values())
    except mios_toml.LayerError as exc:
        if os.path.exists(USED):
            pg.log.error("shared login: nobody can sign in through the tailnet until this file is repaired: %s", exc)
            return ["unknown"]          # no PostgreSQL connection text, so no server answers
        return list(pg.mios_db_login.shared(mios_toml.load_host()).values())
    with suppress(OSError):
        if servers:
            open(USED, "w").close()
        else:
            os.unlink(USED)
    return servers


SERVERS = _servers()
_free: dict[str, list] = {}         # server -> connections nobody is using
_asked = set()                      # questions that are not finished
_key = {}                           # this machine's key, once systemd handed it over


def enabled():
    """Whether the machines share a login database. Without one, this machine's own PostgreSQL answers."""
    return bool(SERVERS)


def take_key(fd):
    """The key of this machine. Only root can read its file, so systemd opens it for this one service (OpenFile=). Every
    other program of the same Linux account is kept out of this process as well, or it could take the key from here."""
    ctypes.CDLL(None).prctl(4, 0, 0, 0, 0)      # PR_SET_DUMPABLE
    copy = os.memfd_create("login-key")         # PostgreSQL's library only takes a file
    os.fchmod(copy, 0o600)
    os.write(copy, os.read(fd, 65536))
    _key["sslkey"] = f"/proc/self/fd/{copy}"


async def _connect(server):
    import psycopg
    from psycopg.rows import dict_row
    conn = await psycopg.AsyncConnection.connect(server, autocommit=True, connect_timeout=TIMEOUT_S, row_factory=dict_row, **_key)
    conn.warnings = []
    conn.add_notice_handler(lambda notice: conn.warnings.append(notice) if notice.severity_nonlocalized == "WARNING" else None)
    return conn


def _hang_up(conn):
    with socket.socket(fileno=os.dup(conn.fileno())) as s:
        s.shutdown(socket.SHUT_RDWR)


def _question(sql):
    """Whether this only asks, so it may run twice. PostgreSQL refuses it when it changes data after all, for example
    through a function."""
    return sql.lstrip().upper().startswith("SELECT ")


class _NothingSaved(Exception):
    """The server failed before it was told to save, so another one may do the same."""


async def _answer(conn, sql, params):
    try:
        conn.warnings.clear()
        try:
            await conn.execute("BEGIN READ ONLY" if _question(sql) else "BEGIN")
            cur = await conn.execute(sql, params or {})
            rows = await cur.fetchall() if cur.description else []
            await conn.execute(_SAVE)
        except Exception as exc:
            raise _NothingSaved from exc
        await conn.execute("COMMIT")
        # A save whose wait for the other machine was interrupted ends with a warning only, and can still be lost.
        if conn.warnings:
            raise RuntimeError("the save was not confirmed")
        return rows
    except BaseException:
        conn.pgconn.finish()
        raise


async def ask(sql, params=None):
    """The rows of one statement ([] when it has none), or None when no machine can say yes. After None nobody knows
    whether a change was saved. Only a question (a SELECT) is ever asked twice, and it cannot change anything."""
    question = asyncio.ensure_future(_ask(sql, params))
    _asked.add(question)
    question.add_done_callback(_asked.discard)
    return await asyncio.shield(question)       # a caller that stops waiting would interrupt the save


async def _ask(sql, params):
    loop = asyncio.get_running_loop()
    end = loop.time() + TIMEOUT_S
    for server in list(SERVERS) or [pg.dsn()]:
        for reuse in (True, False):         # a free connection may have ended meanwhile
            if reuse and not _free.get(server):
                continue
            conn, late = _free[server].pop() if reuse else None, None
            try:
                if not conn:
                    async with asyncio.timeout_at(end):
                        conn = await _connect(server)
                late = loop.call_at(end, _hang_up, conn)
                rows = await _answer(conn, sql, params)
                _free.setdefault(server, []).append(conn)
                SERVERS.sort(key=lambda s: s != server)     # the one that can save comes first
                return rows
            except Exception as exc:  # noqa: BLE001 -- whatever went wrong, this server did not say yes
                pg.log.warning("shared login: a server gave no answer (%s)", type(exc.__cause__ or exc).__name__)
                if loop.time() >= end or not (_question(sql) or conn is None or isinstance(exc, _NothingSaved)):
                    SERVERS.sort(key=lambda s: s == server)     # the next question starts with another one
                    return None
            finally:
                if late:
                    late.cancel()
    return None
