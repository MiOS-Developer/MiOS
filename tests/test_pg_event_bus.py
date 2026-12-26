#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for PostgreSQL LISTEN/NOTIFY event bus triggers on tasks and pending_action plus reactive listener helper, reconnect backoff, and fail-open fallback controls (task_3220).
# AI-doc: usr/share/doc/mios/manual/tests.md
# AI-related: usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/mios_pg_events.py
"""Two-sided test suite for PostgreSQL LISTEN/NOTIFY event bus (task_3220)."""

from __future__ import annotations

import asyncio
import json
import re
import sys
import threading
import time
import unittest
from dataclasses import dataclass
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
SCHEMA_SQL = ROOT / "usr" / "share" / "mios" / "postgres" / "schema-init.sql"
AGENT_PIPE = ROOT / "usr" / "lib" / "mios" / "agent-pipe"
if str(AGENT_PIPE) not in sys.path:
    sys.path.insert(0, str(AGENT_PIPE))

import mios_pg_events as ev  # noqa: E402


@dataclass
class _FakeNotify:
    channel: str
    payload: str


class _FakePGConn:
    """Minimal async psycopg-compatible connection stub for deterministic LISTEN/NOTIFY tests."""

    def __init__(self, notify_queue: asyncio.Queue[_FakeNotify | None]) -> None:
        self.autocommit = False
        self.executed: list[str] = []
        self._queue = notify_queue

    async def __aenter__(self) -> "_FakePGConn":
        return self

    async def __aexit__(self, exc_type, exc, tb) -> None:
        return None

    async def set_autocommit(self, val: bool) -> None:
        self.autocommit = bool(val)

    async def execute(self, sql: str) -> None:
        self.executed.append(sql)

    async def notifies(self):
        while True:
            item = await self._queue.get()
            if item is None:
                break
            yield item


class TestPgEventBusSqlTriggers(unittest.TestCase):
    def setUp(self) -> None:
        self.sql = SCHEMA_SQL.read_text(encoding="utf-8")

    def test_idempotent_function_and_triggers_for_tasks_and_pending_action(self) -> None:
        self.assertIn("CREATE OR REPLACE FUNCTION mios_notify_table_change() RETURNS TRIGGER", self.sql)
        self.assertIn("DROP TRIGGER IF EXISTS mios_tasks_notify_trigger ON tasks;", self.sql)
        self.assertIn(
            "CREATE TRIGGER mios_tasks_notify_trigger\n"
            "    AFTER INSERT OR UPDATE OR DELETE ON tasks\n"
            "    FOR EACH ROW EXECUTE FUNCTION mios_notify_table_change('mios_tasks_changed');",
            self.sql,
        )
        self.assertIn("DROP TRIGGER IF EXISTS mios_pending_action_notify_trigger ON pending_action;", self.sql)
        self.assertIn(
            "CREATE TRIGGER mios_pending_action_notify_trigger\n"
            "    AFTER INSERT OR UPDATE OR DELETE ON pending_action\n"
            "    FOR EACH ROW EXECUTE FUNCTION mios_notify_table_change('mios_pending_action_changed');",
            self.sql,
        )

    def test_trigger_function_syntax_and_zero_secret_payload(self) -> None:
        m = re.search(
            r"CREATE OR REPLACE FUNCTION mios_notify_table_change\(\) RETURNS TRIGGER AS \$\$(.*?)\$\$ LANGUAGE plpgsql;",
            self.sql,
            re.DOTALL,
        )
        self.assertIsNotNone(m, "mios_notify_table_change() function block missing")
        body = m.group(1)
        self.assertIn("BEGIN", body)
        self.assertIn("END;", body)
        self.assertIn("pg_notify(target_channel, payload)", body)
        self.assertIn("OLD.id::text", body)
        self.assertIn("NEW.id::text", body)
        for field in ("'table'", "'op'", "'id'", "'status'", "'ts'"):
            self.assertIn(field, body)
        # Compact payload must NEVER embed args/notes/passport/secrets
        for forbidden in ("NEW.args", "OLD.args", "NEW.notes", "NEW.passport", "password", "token", "secret"):
            self.assertNotIn(forbidden, body.lower(), f"trigger payload references forbidden token {forbidden!r}")


class TestPgEventBusReactiveListener(unittest.TestCase):
    def test_simulated_listen_notify_wakes_under_50ms(self) -> None:
        async def _run() -> None:
            q: asyncio.Queue[_FakeNotify | None] = asyncio.Queue()
            conn = _FakePGConn(q)

            async def _connect(_dsn: str) -> _FakePGConn:
                return conn

            received: list[tuple[ev.AgentEvent, float]] = []
            woke = asyncio.Event()
            sent_at: dict[str, float] = {}

            async def _on_task(event: ev.AgentEvent) -> None:
                latency_ms = (time.perf_counter() - sent_at[event.channel]) * 1000.0
                received.append((event, latency_ms))
                if len(received) == 2:
                    woke.set()

            bus = ev.EventBus(
                dsn="postgresql://mios@127.0.0.1:5432/mios",
                channels=(ev.CHANNEL_TASKS, ev.CHANNEL_PENDING_ACTION),
                connect_fn=_connect,
                max_reconnects=1,
            )
            bus.subscribe(_on_task)

            listener_task = asyncio.create_task(bus.listen())
            # Allow LISTEN registration
            for _ in range(50):
                if len(conn.executed) >= 2:
                    break
                await asyncio.sleep(0.002)

            self.assertTrue(conn.autocommit)
            self.assertEqual(
                conn.executed,
                ["LISTEN mios_tasks_changed", "LISTEN mios_pending_action_changed"],
            )

            sent_at[ev.CHANNEL_TASKS] = time.perf_counter()
            await q.put(_FakeNotify(
                channel=ev.CHANNEL_TASKS,
                payload=json.dumps({
                    "table": "tasks",
                    "op": "INSERT",
                    "id": "00000000-0000-0000-0000-000000000001",
                    "status": "in-progress",
                    "ts": "2026-12-20T00:00:00.000Z",
                }),
            ))
            sent_at[ev.CHANNEL_PENDING_ACTION] = time.perf_counter()
            await q.put(_FakeNotify(
                channel=ev.CHANNEL_PENDING_ACTION,
                payload=json.dumps({
                    "table": "pending_action",
                    "op": "UPDATE",
                    "id": "42",
                    "status": "approved",
                    "ts": "2026-12-20T00:00:00.001Z",
                }),
            ))

            await asyncio.wait_for(woke.wait(), timeout=1.0)
            bus.stop()
            await q.put(None)
            await asyncio.wait_for(listener_task, timeout=1.0)

            self.assertEqual(len(received), 2)
            for event, latency_ms in received:
                self.assertLess(latency_ms, 50.0, f"reactive wake exceeded 50ms SLA: {latency_ms:.2f}ms")
            self.assertEqual(received[0][0].channel, ev.CHANNEL_TASKS)
            self.assertEqual(received[0][0].payload["table"], "tasks")
            self.assertEqual(received[1][0].channel, ev.CHANNEL_PENDING_ACTION)
            self.assertEqual(received[1][0].payload["status"], "approved")

        asyncio.run(_run())

    def test_daemon_event_wake_thread_bridge_and_timeout_fallback(self) -> None:
        wake = ev.DaemonEventWake()
        # Timeout fallback returns None cleanly
        self.assertIsNone(wake.wait_or_poll(timeout_s=0.005))

        # Reactive wake arrives in <50ms
        t_emit: list[float] = []

        def _producer() -> None:
            time.sleep(0.005)
            t_emit.append(time.perf_counter())
            asyncio.run(wake.on_event(ev.AgentEvent(
                channel=ev.CHANNEL_TASKS,
                payload={"table": "tasks", "op": "UPDATE", "id": "t-1"},
            )))

        th = threading.Thread(target=_producer, daemon=True)
        th.start()
        got = wake.wait_or_poll(timeout_s=1.0)
        elapsed_ms = (time.perf_counter() - t_emit[0]) * 1000.0
        th.join(timeout=1.0)
        self.assertIsNotNone(got)
        assert got is not None
        self.assertEqual(got.channel, ev.CHANNEL_TASKS)
        self.assertLess(elapsed_ms, 50.0, f"DaemonEventWake latency {elapsed_ms:.2f}ms >= 50ms")

    def test_negative_invalid_and_malformed_channels_rejected(self) -> None:
        bad_channels = [
            "",
            "   ",
            "mios_tasks_changed; DROP TABLE tasks; --",
            "MIOS_TASKS_CHANGED",
            "bad-dash-channel",
            "123_leading_digit",
            "unauthorized_channel",
            "a" * 64,
        ]
        for bad in bad_channels:
            with self.assertRaises(ValueError, msg=f"channel {bad!r} should be rejected"):
                ev.validate_channel(bad)
            with self.assertRaises(ValueError, msg=f"EventBus accepted bad channel {bad!r}"):
                ev.EventBus(dry_run=True, channels=(bad,))

        bus = ev.EventBus(dry_run=True)
        with self.assertRaises(ValueError):
            bus.inject({"table": "tasks"}, channel="mios_tasks_changed; SELECT 1")
        with self.assertRaises(ValueError):
            bus.subscribe(lambda _e: asyncio.sleep(0), channel="not_allowlisted")

    def test_negative_malformed_and_secret_payloads_sanitized(self) -> None:
        self.assertEqual(ev.parse_notify_payload("{not-valid-json"), {"malformed": True})
        self.assertEqual(ev.parse_notify_payload("[1, 2, 3]"), {"malformed": True})
        self.assertEqual(
            ev.parse_notify_payload("x" * 9000),
            {"malformed": True, "reason": "payload_too_large"},
        )
        sentinel = "secret-val-" + "99aabbcc"
        cleaned = ev.parse_notify_payload(json.dumps({
            "table": "pending_action",
            "op": "INSERT",
            "id": "7",
            "status": "pending",
            "args": {"password": sentinel},
            "api_token": sentinel,
            "portal_password": sentinel,
        }))
        self.assertEqual(cleaned["table"], "pending_action")
        self.assertEqual(cleaned["id"], "7")
        for forbidden in ("args", "api_token", "portal_password"):
            self.assertNotIn(forbidden, cleaned)
        self.assertNotIn(sentinel, json.dumps(cleaned))

    def test_negative_disconnect_triggers_bounded_backoff_and_poll_fallback(self) -> None:
        self.assertEqual(ev.compute_backoff(0, base_s=0.25, max_s=2.0), 0.25)
        self.assertEqual(ev.compute_backoff(1, base_s=0.25, max_s=2.0), 0.5)
        self.assertEqual(ev.compute_backoff(2, base_s=0.25, max_s=2.0), 1.0)
        self.assertEqual(ev.compute_backoff(10, base_s=0.25, max_s=2.0), 2.0)

        async def _run() -> None:
            polls = 0
            connect_calls = 0

            async def _failing_connect(_dsn: str):
                nonlocal connect_calls
                connect_calls += 1
                raise ConnectionError("pg down")

            async def _fallback() -> None:
                nonlocal polls
                polls += 1

            bus = ev.EventBus(
                dsn="postgresql://mios@127.0.0.1:5432/mios",
                connect_fn=_failing_connect,
                poll_fallback=_fallback,
                backoff_base_s=0.01,
                backoff_max_s=0.02,
                max_reconnects=3,
            )
            await asyncio.wait_for(bus.listen(), timeout=1.0)
            self.assertEqual(connect_calls, 3)
            self.assertEqual(polls, 3)
            self.assertEqual(bus.fallback_polls, 3)
            self.assertEqual(bus.reconnect_attempts, 3)

        asyncio.run(_run())

    def test_negative_missing_psycopg_falls_back_without_recursion(self) -> None:
        async def _run() -> None:
            polls = 0

            async def _fallback() -> None:
                nonlocal polls
                polls += 1

            bus = ev.EventBus(
                dsn="postgresql://mios@127.0.0.1:5432/mios",
                poll_fallback=_fallback,
                poll_interval_s=0.01,
                max_reconnects=2,
            )
            with patch.dict(sys.modules, {"psycopg": None}):
                await asyncio.wait_for(bus.listen(), timeout=1.0)
            self.assertEqual(polls, 2)
            self.assertEqual(bus.fallback_polls, 2)

        asyncio.run(_run())


if __name__ == "__main__":
    unittest.main()
