# AI-hint: typed pydantic models (KvForkSpec, KvGcPolicy, CtxPack) over the pure KV-fork / KV-GC / token-budget cores in this package
# AI-doc: usr/share/doc/mios/manual/context.md
"""Validated request shapes for the KV-cache / context cluster.

Thin wrappers: the decision logic stays in kvgc.plan_gc and ctxpack.pack.
"""

from __future__ import annotations

from typing import Any, Callable, List, Optional

from pydantic import BaseModel, ConfigDict, Field, model_validator

from .ctxpack import PackResult, pack
from .kvgc import GcPlan, plan_gc


class KvForkSpec(BaseModel):
    """Fork of one conversation's KV slot into another (src restored, dst saved)."""

    model_config = ConfigDict(frozen=True)

    src: str = Field(min_length=1)
    dst: str = Field(min_length=1)
    branches: int = Field(default=2, ge=1, le=8)
    pinned: bool = False

    @model_validator(mode="after")
    def _distinct(self) -> "KvForkSpec":
        if self.src.strip() == self.dst.strip():
            raise ValueError("source and destination resolve to the same KV file")
        return self


class KvGcPolicy(BaseModel):
    """KV file GC policy; every path in `pinned` is never evicted."""

    model_config = ConfigDict(frozen=True)

    ttl_s: float = Field(default=0.0, ge=0.0)
    max_bytes: int = Field(default=0, ge=0)
    pinned: List[str] = Field(default_factory=list)

    def plan(self, files: List[dict[str, Any]], now: float) -> GcPlan:
        return plan_gc(files, ttl_s=self.ttl_s, max_bytes=self.max_bytes,
                       now=now, protect=self.pinned)


class CtxPack(BaseModel):
    """Token-budget packing request; kept items never exceed budget - reserve."""

    model_config = ConfigDict(frozen=True)

    budget: int = Field(ge=0)
    reserve: int = Field(default=0, ge=0)

    def pack(self, items: List[Any], *, text_of: Optional[Callable[[Any], str]] = None,
             priority_of: Optional[Callable[[Any], Any]] = None) -> PackResult:
        return pack(items, self.budget, text_of=text_of, priority_of=priority_of,
                    reserve=self.reserve)
