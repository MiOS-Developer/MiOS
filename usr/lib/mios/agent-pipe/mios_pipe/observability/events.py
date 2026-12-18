# AI-hint: pydantic models for the audit / trace / cost-ledger records; model_dump() == the stored JSON shape.
# AI-doc: usr/share/doc/mios/manual/observability.md
"""Schema for the three observability record kinds. Field order is the stored
key order, so ``json.dumps(model.model_dump())`` is byte-identical to the
historical ad-hoc dicts. Producers degrade open: if validation fails they emit
the raw dict (see cost.py / trace.py / audit.py) rather than drop the record."""
from __future__ import annotations

from typing import Any, Dict

from pydantic import BaseModel, ConfigDict


class CostRecord(BaseModel):
    """One dispatch's cost estimate (CostModel.estimate)."""

    model_config = ConfigDict(extra="forbid")

    lane: str
    energy_wh: float
    usd: float
    tokens: int
    elapsed_s: float
    remote: bool


class TraceSpan(BaseModel):
    """One finished/open span (Span.to_dict)."""

    model_config = ConfigDict(extra="forbid")

    trace_id: str
    span_id: str
    parent_id: str
    name: str
    status: str
    error: str
    ts: float
    duration_ms: float
    attrs: Dict[str, Any]


class ChainStamp(BaseModel):
    """The three hash-chain columns added to an audit event row."""

    model_config = ConfigDict(extra="forbid")

    chain_seq: int
    prev_hash: str
    chain_hash: str


class AuditEvent(BaseModel):
    """An agent-plane ``event`` row: core fields hashed into the chain. Extra
    columns (id, ts, ...) pass through untouched."""

    model_config = ConfigDict(extra="allow")

    source: str
    kind: str
    severity: str
    summary: str
    payload: Any = None
