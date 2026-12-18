# AI-hint: typed pydantic models + pure VRAM-fit / preemption / pinned-evict math for the scheduler cluster (task 1786).
# AI-doc: usr/share/doc/mios/manual/scheduler.md
"""Typed contracts for the scheduler cluster. Pure, no I/O, degrade-open:
missing/garbled signals yield an ADMIT decision, never an exception."""
from __future__ import annotations

from typing import Any, List, Optional, Sequence

from pydantic import BaseModel, ConfigDict, Field


class VramBudget(BaseModel):
    """A blade's VRAM budget (MB) and what is already committed."""
    model_config = ConfigDict(frozen=True)
    budget_mb: int = Field(ge=0)
    used_mb: int = Field(default=0, ge=0)

    @property
    def free_mb(self) -> int:
        return max(0, self.budget_mb - self.used_mb)


class AdmissionDecision(BaseModel):
    model_config = ConfigDict(frozen=True)
    admit: bool
    reason: str
    need_mb: int = 0
    free_mb: int = 0


class SloTarget(BaseModel):
    model_config = ConfigDict(frozen=True)
    slo_class: str
    budget_s: float = Field(gt=0)
    priority: float = 5.0


class LaneRef(BaseModel):
    model_config = ConfigDict(frozen=True)
    name: str
    priority: float = 5.0
    pinned: bool = False


class PreemptPlan(BaseModel):
    """Which running lanes yield to a waiter of `waiter_priority`."""
    model_config = ConfigDict(frozen=True)
    waiter_priority: float
    victims: List[str] = Field(default_factory=list)


def admit(budget: Optional[VramBudget], need_mb: Any) -> AdmissionDecision:
    """Admit only when need fits the free budget. Missing budget or an
    unparseable request degrades OPEN (admit) -- the existing gate contract."""
    if budget is None:
        return AdmissionDecision(admit=True, reason="no-budget-signal")
    try:
        need = max(0, int(need_mb))
    except (TypeError, ValueError):
        return AdmissionDecision(admit=True, reason="bad-request-signal",
                                 free_mb=budget.free_mb)
    free = budget.free_mb
    if need <= free:
        return AdmissionDecision(admit=True, reason="fits", need_mb=need, free_mb=free)
    return AdmissionDecision(admit=False, reason="over-budget", need_mb=need, free_mb=free)


def plan_preempt(running: Sequence[LaneRef], waiter_priority: float) -> PreemptPlan:
    """Victims are unpinned running lanes with STRICTLY lower priority than the
    waiter, lowest priority first. Monotonic: raising waiter_priority never
    shrinks the victim set."""
    cands = [r for r in running if not r.pinned and r.priority < waiter_priority]
    cands.sort(key=lambda r: (r.priority, r.name))
    return PreemptPlan(waiter_priority=waiter_priority, victims=[r.name for r in cands])


def evict_lanes(lanes: Sequence[LaneRef], need: int) -> List[str]:
    """Pick up to `need` lanes to drop, lowest priority first; pinned lanes are
    never returned."""
    pool = sorted((l for l in lanes if not l.pinned), key=lambda l: (l.priority, l.name))
    return [l.name for l in pool[:max(0, int(need))]]


def commit(budget: VramBudget, decision: AdmissionDecision) -> VramBudget:
    """Apply an admitted decision to the budget."""
    if not decision.admit or decision.reason != "fits":
        return budget
    return VramBudget(budget_mb=budget.budget_mb, used_mb=budget.used_mb + decision.need_mb)


__all__ = ["VramBudget", "AdmissionDecision", "SloTarget",
                                         "LaneRef", "PreemptPlan", "admit", "plan_preempt",
                                         "evict_lanes", "commit"]
