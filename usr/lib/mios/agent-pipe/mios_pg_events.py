# AI-hint: PostgreSQL LISTEN/NOTIFY reactive event bus with channel allowlist validation, secret-free payload parsing, bounded reconnect backoff, and fail-open polling fallback for background daemons (task_286, task_3220).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
# AI-related: usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/test_mios_pg_events.py, tests/test_pg_event_bus.py
# AI-functions: validate_channel, parse_notify_payload, compute_backoff, AgentEvent, EventBus, DaemonEventWake

"""
mios_pg_events.py — task_286 MAO-03 & task_3220 PG Event Bus
PostgreSQL LISTEN/NOTIFY event-bus coordination.

Daemon agents subscribe to validated notification channels (`mios_agent_events`,
`mios_tasks_changed`, `mios_pending_action_changed`). Row mutations on `tasks`
and `pending_action` fire compact, secret-free NOTIFY payloads via idempotent
SQL triggers in `usr/share/mios/postgres/schema-init.sql`.

When PostgreSQL LISTEN is unavailable or disconnects, `EventBus` degrades
fail-open with bounded exponential reconnect backoff and an optional polling
fallback callback rather than spinning or crashing.
"""
from __future__ import annotations

import asyncio
import json
import logging
import re
import threading
import time
from dataclasses import dataclass, field
from typing import Any, Awaitable, Callable, Optional, Sequence

log = logging.getLogger(__name__)

CHANNEL = "mios_agent_events"
CHANNEL_TASKS = "mios_tasks_changed"
CHANNEL_PENDING_ACTION = "mios_pending_action_changed"
CHANNEL_DOCUMENT_MUTATIONS = "mios_document_mutations"
ALLOWED_CHANNELS = frozenset({
    CHANNEL,
    CHANNEL_TASKS,
    CHANNEL_PENDING_ACTION,
    CHANNEL_DOCUMENT_MUTATIONS,
})
DEFAULT_CHANNELS = (CHANNEL, CHANNEL_TASKS, CHANNEL_PENDING_ACTION, CHANNEL_DOCUMENT_MUTATIONS)

_LATENCY_SLA_MS = 50.0
_MAX_PAYLOAD_BYTES = 8000
_CHANNEL_IDENT_RE = re.compile(r"^[a-z_][a-z0-9_]{0,62}$")
_FORBIDDEN_PAYLOAD_KEY_RE = re.compile(
    r"(?:^|_)(?:password|passwd|passphrase|secret|token|api_?key|private_?key|"
    r"credential|authorization|bearer|cookie|args|passport|notes)(?:$|_)",
    re.IGNORECASE,
)


def validate_channel(channel: str, *, strict: bool = True) -> str:
    """Validate a PostgreSQL LISTEN channel name against identifier and allowlist rules."""
    if not isinstance(channel, str):
        raise ValueError(f"invalid PG notify channel type: {type(channel).__name__}")
    ch = channel.strip()
    if not _CHANNEL_IDENT_RE.fullmatch(ch):
        raise ValueError(f"malformed PG notify channel identifier: {channel!r}")
    if strict and ch not in ALLOWED_CHANNELS:
        raise ValueError(f"unauthorized PG notify channel: {ch!r}")
    return ch


def parse_notify_payload(raw: Any) -> dict[str, Any]:
    """Safely parse a NOTIFY payload into a secret-free dict.

    Malformed JSON, oversized payloads, and non-object JSON degrade cleanly
    without crashing the listener or echoing sensitive text.
    """
    if isinstance(raw, dict):
        data = raw
    else:
        if not isinstance(raw, str):
            return {"malformed": True}
        if len(raw.encode("utf-8", errors="replace")) > _MAX_PAYLOAD_BYTES:
            return {"malformed": True, "reason": "payload_too_large"}
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            return {"malformed": True}
        if not isinstance(parsed, dict):
            return {"malformed": True}
        data = parsed

    clean: dict[str, Any] = {}
    for k, v in data.items():
        ks = str(k)
        if _FORBIDDEN_PAYLOAD_KEY_RE.search(ks):
            continue
        clean[ks] = v
    return clean


def compute_backoff(attempt: int, *, base_s: float = 0.25, max_s: float = 30.0) -> float:
    """Bounded exponential reconnect backoff in seconds."""
    safe_base = max(0.01, float(base_s))
    safe_max = max(safe_base, float(max_s))
    exp = max(0, min(int(attempt), 20))
    return min(safe_max, safe_base * (2 ** exp))


@dataclass
class AgentEvent:
    """Parsed agent event from a NOTIFY payload."""
    channel: str
    payload: dict[str, Any]
    received_at: float = field(default_factory=time.monotonic)


class EventBus:
    """Subscribe to PostgreSQL NOTIFY events with bounded backoff and fail-open fallback."""

    def __init__(
        self,
        dsn: str = "",
        dry_run: bool = False,
        *,
        enabled: bool = True,
        direct_fallback: Optional[Callable[[], Awaitable[None]]] = None,
        channels: Sequence[str] = DEFAULT_CHANNELS,
        poll_fallback: Optional[Callable[[], Awaitable[None]]] = None,
        poll_interval_s: float = 5.0,
        backoff_base_s: float = 0.25,
        backoff_max_s: float = 30.0,
        max_reconnects: Optional[int] = None,
        connect_fn: Optional[Callable[[str], Awaitable[Any]]] = None,
    ) -> None:
        if not channels:
            raise ValueError("at least one PG notify channel is required")
        self.channels: tuple[str, ...] = tuple(
            dict.fromkeys(validate_channel(ch) for ch in channels)
        )
        self.dsn = dsn
        self.dry_run = dry_run
        self.enabled = bool(enabled)
        self.direct_fallback = direct_fallback
        self.poll_fallback = poll_fallback
        self.poll_interval_s = max(0.01, float(poll_interval_s))
        self.backoff_base_s = max(0.01, float(backoff_base_s))
        self.backoff_max_s = max(self.backoff_base_s, float(backoff_max_s))
        self.max_reconnects = max_reconnects
        self._connect_fn = connect_fn
        self._handlers: list[tuple[Optional[str], Callable[[AgentEvent], Awaitable[None]]]] = []
        self._injected: asyncio.Queue[AgentEvent] = asyncio.Queue()
        self._stop_event: Optional[asyncio.Event] = None
        self._running = False
        self.fallback_polls = 0
        self.reconnect_attempts = 0

    def subscribe(
        self,
        handler: Callable[[AgentEvent], Awaitable[None]],
        *,
        channel: Optional[str] = None,
    ) -> None:
        """Register an async event handler globally or scoped to one validated channel."""
        scoped = validate_channel(channel) if channel is not None else None
        self._handlers.append((scoped, handler))

    def inject(self, payload: dict[str, Any], channel: str = CHANNEL) -> AgentEvent:
        """Inject a synthetic event for unit testing (instant reactive wake)."""
        ch = validate_channel(channel)
        evt = AgentEvent(channel=ch, payload=parse_notify_payload(payload))
        self._injected.put_nowait(evt)
        return evt

    async def _dispatch(self, evt: AgentEvent) -> None:
        t0 = time.monotonic()
        for scoped_ch, handler in self._handlers:
            if scoped_ch is not None and scoped_ch != evt.channel:
                continue
            await handler(evt)
        latency_ms = (time.monotonic() - t0) * 1000.0
        if latency_ms > _LATENCY_SLA_MS:
            log.warning("EventBus: handler latency %.1f ms > SLA %.1f ms",
                        latency_ms, _LATENCY_SLA_MS)

    async def wait_next(self, timeout_s: float = 1.0) -> Optional[AgentEvent]:
        """Block reactively until the next injected event arrives or timeout elapses."""
        try:
            evt = await asyncio.wait_for(self._injected.get(), timeout=timeout_s)
        except asyncio.TimeoutError:
            return None
        await self._dispatch(evt)
        return evt

    async def run_once(self, timeout_s: float = 0.1) -> list[AgentEvent]:
        """Drain pending injected events and dispatch to handlers."""
        dispatched: list[AgentEvent] = []
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            try:
                evt = self._injected.get_nowait()
            except asyncio.QueueEmpty:
                break
            await self._dispatch(evt)
            dispatched.append(evt)
        return dispatched

    async def _sleep_or_stop(self, seconds: float) -> None:
        if self._stop_event is None:
            await asyncio.sleep(seconds)
            return
        try:
            await asyncio.wait_for(self._stop_event.wait(), timeout=seconds)
        except asyncio.TimeoutError:
            pass

    async def _run_poll_fallback(self) -> None:
        self.fallback_polls += 1
        if self.poll_fallback is not None:
            try:
                await self.poll_fallback()
            except Exception as exc:  # noqa: BLE001 -- fail-open fallback never crashes loop
                log.warning("EventBus: poll fallback error: %s", exc)

    async def _run_direct_fallback(self) -> None:
        """Dispatch pending DB-backed work directly when LISTEN is disabled or down."""
        if self.direct_fallback is not None:
            try:
                await self.direct_fallback()
            except Exception as exc:  # noqa: BLE001 -- fallback cannot crash agent-pipe
                log.warning("EventBus: direct fallback error: %s", exc)
            return
        await self._run_poll_fallback()

    async def listen(self) -> None:
        """Listen reactively on PG channels; direct-dispatch when the bus is unavailable."""
        self._stop_event = asyncio.Event()
        self._running = True
        if not self.enabled:
            log.info("EventBus: disabled; using direct dispatch fallback")
            await self._run_direct_fallback()
            return
        if self.dry_run:
            log.info("EventBus: dry-run mode, waiting reactively for injected events")
            while self._running:
                evt = await self.wait_next(timeout_s=0.05)
                if evt is None and not self._running:
                    break
            return
        await self._listen_real()

    def stop(self) -> None:
        self._running = False
        if self._stop_event is not None:
            self._stop_event.set()

    async def _open_connection(self) -> Any:
        if self._connect_fn is not None:
            return await self._connect_fn(self.dsn)
        if not self.dsn:
            raise ConnectionError("PG DSN is empty")
        import psycopg  # type: ignore[import-not-found]
        return await psycopg.AsyncConnection.connect(self.dsn)

    async def _listen_real(self) -> None:
        """Real async PG LISTEN loop with bounded reconnect backoff and polling fallback."""
        attempt = 0
        while self._running:
            try:
                conn_ctx = await self._open_connection()
                async with conn_ctx as conn:
                    await conn.set_autocommit(True)
                    for ch in self.channels:
                        safe_ch = validate_channel(ch)
                        await conn.execute(f"LISTEN {safe_ch}")
                    log.info("EventBus: listening on channels %s", ",".join(self.channels))
                    # LISTEN is active before replay, so mutations during replay
                    # remain queued as NOTIFY events instead of being lost.
                    if self.direct_fallback is not None:
                        await self._run_direct_fallback()
                    attempt = 0
                    async for notify in conn.notifies():
                        if not self._running:
                            break
                        try:
                            ch = validate_channel(notify.channel)
                        except ValueError:
                            log.warning("EventBus: ignoring unexpected channel %r", notify.channel)
                            continue
                        evt = AgentEvent(
                            channel=ch,
                            payload=parse_notify_payload(notify.payload),
                        )
                        await self._dispatch(evt)
                if not self._running:
                    break
                # Clean EOF from server counts as a disconnect; fall back + reconnect.
                raise ConnectionError("PG LISTEN stream closed")
            except ImportError:
                log.warning("EventBus: psycopg unavailable; using fail-open dispatch fallback")
                await self._run_direct_fallback()
                self.reconnect_attempts += 1
                if self.max_reconnects is not None and self.reconnect_attempts >= self.max_reconnects:
                    break
                await self._sleep_or_stop(self.poll_interval_s)
            except Exception as exc:  # noqa: BLE001 -- fail-open on transient DB outage
                if not self._running:
                    break
                self.reconnect_attempts += 1
                delay = compute_backoff(
                    attempt,
                    base_s=self.backoff_base_s,
                    max_s=self.backoff_max_s,
                )
                log.warning(
                    "EventBus: PG LISTEN unavailable (%s); direct fallback + backoff %.2fs",
                    type(exc).__name__,
                    delay,
                )
                await self._run_direct_fallback()
                attempt += 1
                if self.max_reconnects is not None and self.reconnect_attempts >= self.max_reconnects:
                    break
                await self._sleep_or_stop(delay)


class DaemonEventWake:
    """Thread-safe reactive wake bridge for synchronous daemons (e.g. mios-daemon)."""

    def __init__(self) -> None:
        self._wake = threading.Event()
        self._lock = threading.Lock()
        self._last_event: Optional[AgentEvent] = None

    async def on_event(self, evt: AgentEvent) -> None:
        with self._lock:
            self._last_event = evt
        self._wake.set()

    def wait_or_poll(self, timeout_s: float) -> Optional[AgentEvent]:
        """Wake immediately on NOTIFY event, or return None after timeout for poll fallback."""
        signaled = self._wake.wait(timeout=max(0.0, float(timeout_s)))
        if not signaled:
            return None
        with self._lock:
            evt = self._last_event
            self._last_event = None
            self._wake.clear()
        return evt
