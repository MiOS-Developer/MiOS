# AI-hint: Durable, ordered event history for swarm and DAG runs, stored in the PostgreSQL event ledger.
# AI-doc: usr/share/doc/mios/concepts/upstream-gap-plan-2026-06.md
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py, usr/lib/mios/agent-pipe/mios_pipe/dbwrite.py, usr/share/mios/postgres/schema-init.sql

"""Append-only durable event history for one swarm/DAG run."""

from __future__ import annotations

import asyncio
import json
import logging
import re
from dataclasses import dataclass
from typing import Any, Mapping, Optional

import mios_pg
from mios_pipe.dbwrite import persist_event

log = logging.getLogger("mios-agent-pipe")

_EVENT_NAME = re.compile(r"^[a-z][a-z0-9_.-]{0,63}$")
_RUN_ID = re.compile(r"^[A-Za-z0-9_.:-]{1,128}$")
_LOAD_SQL = (
    "SELECT run_id, run_seq, kind, severity, summary, payload, ts FROM event "
    "WHERE run_id = %(run_id)s ORDER BY run_seq ASC"
)


@dataclass(frozen=True)
class RunEvent:
    """One immutable persisted run event, decoded from an event-table row."""

    run_id: str
    sequence: int
    kind: str
    payload: Mapping[str, Any]
    summary: str = ""
    severity: str = "info"
    timestamp: Any = None

    @classmethod
    def from_row(cls, row: Mapping[str, Any]) -> "RunEvent":
        payload = row.get("payload") or {}
        if isinstance(payload, str):
            try:
                payload = json.loads(payload)
            except (TypeError, ValueError):
                payload = {}
        if not isinstance(payload, Mapping):
            payload = {}
        return cls(
            run_id=str(row.get("run_id") or payload.get("run_id") or ""),
            sequence=int(row.get("run_seq") or payload.get("run_seq") or 0),
            kind=str(payload.get("event") or row.get("kind") or ""),
            payload=dict(payload),
            summary=str(row.get("summary") or ""),
            severity=str(row.get("severity") or "info"),
            timestamp=row.get("ts"),
        )


class RunHistory:
    """Serialize writes and reload durable history by its run ID."""

    def __init__(self, run_id: str, session_id: Optional[str] = None, *,
                 persist=None, read=None, resume: bool = False) -> None:
        self.run_id = str(run_id)
        if not _RUN_ID.fullmatch(self.run_id):
            raise ValueError("invalid run ID")
        self.session_id = str(session_id) if session_id else None
        self._persist = persist or persist_event
        self._read = read or mios_pg.execute
        self._sequence = 0
        self._loaded = not resume
        self._lock = asyncio.Lock()

    async def load(self) -> list[RunEvent]:
        """Return this run's durable events in append order."""
        try:
            rows = await self._read(_LOAD_SQL, {"run_id": self.run_id}, fetch=True)
        except Exception as exc:  # noqa: BLE001 -- history reads never stop a live run
            log.warning("DAG history read failed for %s (%s)", self.run_id, type(exc).__name__)
            return []
        if rows is None:
            return []
        events = [RunEvent.from_row(row) for row in (rows or [])
                  if isinstance(row, Mapping)]
        events.sort(key=lambda event: event.sequence)
        self._sequence = max((event.sequence for event in events), default=self._sequence)
        self._loaded = True
        return events

    async def append(self, kind: str, *, summary: str = "",
                     payload: Optional[Mapping[str, Any]] = None,
                     severity: str = "info") -> Optional[RunEvent]:
        """Commit one ordered event. A failed store is reported and does not break execution."""
        event_kind = str(kind or "").strip()
        if not _EVENT_NAME.fullmatch(event_kind):
            raise ValueError("invalid run event kind")
        async with self._lock:
            if not self._loaded:
                await self.load()
                if not self._loaded:
                    log.warning("DAG history sequence unavailable for run %s", self.run_id)
                    return None
            seq = self._sequence + 1
            data = dict(payload or {})
            data.update(run_id=self.run_id, run_seq=seq, event=event_kind)
            fields = {
                "source": "mios-agent-pipe",
                "kind": "swarm_run",
                "severity": str(severity or "info"),
                "summary": str(summary or event_kind)[:500],
                "payload": data,
                "session_id": self.session_id,
                "run_id": self.run_id,
                "run_seq": seq,
            }
            try:
                saved = await self._persist(fields)
            except Exception as exc:  # noqa: BLE001 -- one unavailable store must not stop the run
                log.warning("DAG history append failed for %s/%d (%s)",
                            self.run_id, seq, type(exc).__name__)
                return None
            if saved is False:
                log.warning("DAG history append was not committed for %s/%d",
                            self.run_id, seq)
                await self.load()
                return None
            self._sequence = seq
            return RunEvent.from_row(fields)
