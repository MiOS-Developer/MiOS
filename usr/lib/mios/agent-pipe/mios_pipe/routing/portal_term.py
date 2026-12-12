# AI-hint: Resumable Portal web terminals ([portal.terminal]): a dropped browser connection (sleep, a network change, a backgrounded tab, an idle timer on the path) parks the signed-in ttyd session instead of ending it, so the page reconnects to the SAME session (and its tmux attach) with no new logon; reattach needs the same Portal identity, the session's unguessable token and the Portal's own sign-in on the new connection. MiOS heartbeat frames ("9") flow both ways and are never forwarded to ttyd.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (portal_term_ws_logic), /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py (render_terminal_html), /usr/share/mios/mios.toml [portal.terminal], /usr/libexec/mios/mios-ttyd-launch
# AI-functions: settings, settings_or_none, page_config, identity, resume_of, Settings, TermSession, Terminals, serve

"""Resumable web terminal sessions behind /portal/term/{port}.

ttyd starts one process per websocket and kills it when that websocket closes, so every dropped browser connection
used to end the remote logon (`miosd remote-login web`) and the next connection began a new one: the "Enter: sign in |
MiOS remote access" screen. Here the Portal keeps the ttyd websocket of a signed-in page open for [portal.terminal].park_s
after the browser leaves, buffers its output ([portal.terminal].replay_bytes) and lets the same page attach again.

Owner-only rules are unchanged: the route's own gates (TailnetSignIn, LocalCallers, the Portal cookie) run on every
connection, a reattach additionally needs the identity that opened the session and its token, and a connection that has
no Portal identity is never offered a token, so it can never be resumed.

Wire format added on top of ttyd's (client '0'-'3' and '{', server '0'-'2'): a frame whose first byte is "9" is MiOS's.
"9" alone is a heartbeat; "9" + JSON is a control message (server -> page: {"session", "resumed", "overflow"} once per
connection, {"ended": true} when the terminal process is gone)."""

from __future__ import annotations

import asyncio
import base64
import json
import logging
import secrets
import time
from collections import deque
from dataclasses import dataclass
from typing import Any, Awaitable, Callable, Optional
from urllib.parse import parse_qs

log = logging.getLogger("mios-pipe.portal-term")

MIOS_FRAME = b"9"          # never a ttyd command byte, in either direction
TTYD_INIT = b"{"           # ttyd starts the process on this frame; a resumed process already runs
REPLACED = 4000            # close code for a connection another reattach took over
_KEYS = ("heartbeat_s", "dead_after_s", "park_s", "replay_bytes", "max_parked",
         "reconnect_min_ms", "reconnect_max_ms", "redraw_ms", "ws_ping_interval_s", "ws_ping_timeout_s")


@dataclass(frozen=True)
class Settings:
    heartbeat_s: int
    dead_after_s: int
    park_s: int
    replay_bytes: int
    max_parked: int
    reconnect_min_ms: int
    reconnect_max_ms: int
    redraw_ms: int
    ws_ping_interval_s: int
    ws_ping_timeout_s: int


def settings(merged: Any) -> Settings:
    """[portal.terminal] from the merged SSOT, validated. Raises ValueError when a key is missing or the timers do not
    nest (heartbeat < every idle timer, a dead connection is noticed before the park ends), so a broken layer turns the
    resumable terminal off (the caller's choice) instead of running it on invented numbers."""
    table = ((merged or {}).get("portal") or {}).get("terminal") if isinstance(merged, dict) else None
    if not isinstance(table, dict):
        raise ValueError("[portal.terminal] is missing")
    values = {}
    for key in _KEYS:
        v = table.get(key)
        if type(v) is not int or v <= 0:
            raise ValueError(f"[portal.terminal].{key} must be a positive integer")
        values[key] = v
    s = Settings(**values)
    if s.dead_after_s <= 2 * s.heartbeat_s:
        raise ValueError("[portal.terminal].dead_after_s must exceed two heartbeats")
    if s.heartbeat_s >= s.ws_ping_interval_s:
        raise ValueError("[portal.terminal].heartbeat_s must be below ws_ping_interval_s")
    if s.park_s <= s.dead_after_s + s.ws_ping_interval_s + s.ws_ping_timeout_s:
        raise ValueError("[portal.terminal].park_s must outlast the time either side needs to notice a dead connection")
    if s.reconnect_max_ms < s.reconnect_min_ms or s.reconnect_max_ms > s.park_s * 1000:
        raise ValueError("[portal.terminal].reconnect_max_ms must be within reconnect_min_ms and park_s")
    return s


def settings_or_none(merged: Any) -> Optional[Settings]:
    """settings(), or None with a warning: a missing or inconsistent layer leaves the terminal ending with its connection."""
    try:
        return settings(merged)
    except ValueError as exc:
        log.warning("portal terminal: resumable sessions off -- %s", exc)
        return None


def identity(conn: Any, cookie_name: str, token_ok: Callable[[Any], bool]) -> Optional[str]:
    """Who the Portal signed this connection in as, or None: TailnetSignIn's person, else the user of a valid Portal
    cookie (token_ok: portal._portal_token_ok, which checks its signature and expiry)."""
    scope = getattr(conn, "scope", None) or {}
    if scope.get("mios_signed_in"):
        return "tailnet:" + str(scope.get("mios_portal_username") or "")
    tok = (getattr(conn, "cookies", None) or {}).get(cookie_name)
    if not token_ok(tok):
        return None
    body = tok.partition(".")[0]
    try:
        user = base64.b64decode(body + "=" * (-len(body) % 4), b"-_", validate=True).decode("utf-8").partition("|")[0]
    except Exception:  # noqa: BLE001 -- token_ok already decoded it
        return None
    return "cookie:" + user


def resume_of(ws: Any) -> Optional[str]:
    """The ?resume= token a page sent ("" for a new resumable terminal), or None: the page did not ask (as before)."""
    query = parse_qs(str(getattr(getattr(ws, "url", None), "query", "") or ""), keep_blank_values=True)
    return query["resume"][0] if "resume" in query else None


def page_config(s: Optional[Settings]) -> Optional[dict]:
    """What the terminal page needs (milliseconds), or None: the page then behaves as before (no reconnect)."""
    if s is None:
        return None
    return {"heartbeat_ms": s.heartbeat_s * 1000, "dead_ms": s.dead_after_s * 1000,
            "retry_min_ms": s.reconnect_min_ms, "retry_max_ms": s.reconnect_max_ms, "redraw_ms": s.redraw_ms}


class TermSession:
    """One ttyd connection, attached to at most one browser websocket at a time."""

    def __init__(self, token: str, identity: Optional[str], port: int, upstream: Any, s: Settings):
        self.token, self.identity, self.port, self.upstream, self.s = token, identity, port, upstream, s
        self.buffer: deque[bytes] = deque()
        self.buffered = 0
        self.overflow = False
        self.client: Any = None
        self.parked_at: Optional[float] = None
        self.ended = asyncio.Event()
        self.lock = asyncio.Lock()
        self.pump: Optional[asyncio.Task] = None
        self.reaper: Optional[asyncio.Task] = None

    def keep(self, data: bytes) -> None:
        self.buffer.append(data)
        self.buffered += len(data)
        while self.buffered > self.s.replay_bytes and self.buffer:
            self.buffered -= len(self.buffer.popleft())
            self.overflow = True

    async def send(self, ws: Any, data: bytes) -> bool:
        try:     # bounded: a half-open browser whose buffers filled must not hold the session (and its lock)
            await asyncio.wait_for(ws.send_bytes(data), self.s.heartbeat_s)
            return True
        except Exception:  # noqa: BLE001 -- a browser that went away; the session parks
            return False

    async def attach(self, ws: Any, resumed: bool) -> Any:
        """Make ws the session's browser, after the hello and the output it missed. Returns the connection it replaced."""
        async with self.lock:
            old, self.client, self.parked_at = self.client, None, None
            hello = {"session": self.token, "resumed": resumed, "overflow": resumed and self.overflow}
            ok = await self.send(ws, MIOS_FRAME + json.dumps(hello, sort_keys=True).encode())
            while ok and self.buffer:
                data = self.buffer.popleft()
                self.buffered -= len(data)
                ok = await self.send(ws, data)
            self.overflow = False
            if ok:
                self.client = ws
        return old if old is not ws else None

    async def from_upstream(self, data: bytes) -> None:
        async with self.lock:
            ws = self.client
            if ws is not None and await self.send(ws, data):
                return
            if ws is not None and self.client is ws:
                self.client = None
                self.parked_at = time.monotonic()
            self.keep(data)


class Terminals:
    """The parked and attached sessions of this process, by token."""

    def __init__(self):
        self.sessions: dict[str, TermSession] = {}

    def claim(self, token: Optional[str], identity: Optional[str], port: int) -> Optional[TermSession]:
        if not token or identity is None:
            return None
        s = self.sessions.get(token)
        if s is None or s.ended.is_set() or s.port != port or s.identity is None or \
                not secrets.compare_digest(s.identity.encode(), identity.encode()):
            return None
        return s

    def parked(self, identity: Optional[str], port: int) -> list[TermSession]:
        return sorted((s for s in self.sessions.values() if s.identity == identity and s.port == port
                       and s.client is None and not s.ended.is_set()), key=lambda s: s.parked_at or 0.0)

    async def end(self, s: TermSession) -> None:
        self.sessions.pop(s.token, None)
        try:
            await s.upstream.close()
        except Exception:  # noqa: BLE001
            pass

    async def trim(self, s: TermSession) -> None:
        """At most [portal.terminal].max_parked parked sessions per identity and port: the oldest end first."""
        waiting = self.parked(s.identity, s.port)
        for old in waiting[:max(0, len(waiting) - s.s.max_parked)]:
            await self.end(old)

    def park(self, s: TermSession) -> None:
        s.parked_at = time.monotonic()
        mark = s.parked_at

        async def reap():
            await asyncio.sleep(s.s.park_s)
            if s.client is None and s.parked_at == mark:
                log.info("portal terminal :%s parked past [portal.terminal].park_s; ending it", s.port)
                await self.end(s)
        if s.reaper is not None:
            s.reaper.cancel()
        s.reaper = asyncio.create_task(reap())


TERMINALS = Terminals()


async def _pump(s: TermSession, registry: Terminals) -> None:
    try:
        async for msg in s.upstream:
            await s.from_upstream(bytes(msg) if isinstance(msg, (bytes, bytearray)) else str(msg).encode("utf-8"))
    except Exception:  # noqa: BLE001 -- ttyd went away
        pass
    finally:
        s.ended.set()
        registry.sessions.pop(s.token, None)
        if s.reaper is not None:
            s.reaper.cancel()


async def _from_browser(ws: Any, s: TermSession, resumed: bool) -> None:
    while True:
        m = await ws.receive()
        if m.get("type") == "websocket.disconnect":
            return
        d = m.get("bytes")
        if d is None and m.get("text") is not None:
            d = m["text"].encode("utf-8")
        if not d or d[:1] == MIOS_FRAME:
            continue                                   # heartbeat / control: MiOS's own, never ttyd's
        if resumed and d[:1] == TTYD_INIT:
            continue                                   # the process already runs; ttyd must not see a second start
        try:
            await s.upstream.send(d)
        except Exception:  # noqa: BLE001 -- ttyd went away; the pump ends the session
            return


async def _beat(ws: Any, s: TermSession) -> None:
    while True:
        await asyncio.sleep(s.s.heartbeat_s)
        async with s.lock:
            if s.client is not ws or not await s.send(ws, MIOS_FRAME):
                return


async def serve(ws: Any, port: int, identity: Optional[str], resume: Optional[str],
                connect: Callable[[], Awaitable[Any]], s: Settings, registry: Optional[Terminals] = None) -> None:
    """Serve one browser connection that asked for a resumable terminal (?resume=). identity: the Portal identity that
    signed this connection in, or None (no reattach and no token: the terminal ends with the connection)."""
    registry = TERMINALS if registry is None else registry
    session = registry.claim(resume, identity, port)
    resumed = session is not None
    await ws.accept(subprotocol="tty")
    if session is None:
        try:
            upstream = await connect()
        except Exception as exc:  # noqa: BLE001
            log.warning("portal term proxy: terminal :%s connect failed -- %s", port, type(exc).__name__)
            try:
                await ws.close(code=1011)
            except Exception:  # noqa: BLE001
                pass
            return
        token = secrets.token_urlsafe(32) if identity is not None else ""
        session = TermSession(token, identity, port, upstream, s)
        if token:
            registry.sessions[token] = session
        session.pump = asyncio.create_task(_pump(session, registry))
    replaced = await session.attach(ws, resumed)
    if replaced is not None:
        try:
            await replaced.close(code=REPLACED)
        except Exception:  # noqa: BLE001
            pass
    tasks = [asyncio.create_task(_from_browser(ws, session, resumed)), asyncio.create_task(_beat(ws, session)),
             asyncio.create_task(session.ended.wait())]
    try:
        await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
    finally:
        for t in tasks:
            if not t.done():
                t.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
    if session.ended.is_set():
        try:
            await ws.send_bytes(MIOS_FRAME + b'{"ended": true}')
        except Exception:  # noqa: BLE001
            pass
        try:
            await ws.close(code=1000)
        except Exception:  # noqa: BLE001
            pass
        return
    async with session.lock:
        mine = session.client is ws or session.client is None
        if session.client is ws:
            session.client = None
    if not mine:
        return                                         # another connection took this session over
    if not session.token:
        await registry.end(session)                    # no Portal identity: ends with its connection, as before
        return
    registry.park(session)
    await registry.trim(session)
