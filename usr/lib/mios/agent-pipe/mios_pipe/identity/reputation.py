# AI-hint: Pure in-memory per-peer reliability tracker (#54 zero-trust federation): AI-related: server.py, mios_a2a_principal, mios_lanes AI-func...
# AI-doc: usr/share/doc/mios/manual/identity.md
from __future__ import annotations

from typing import Any, Dict, List

NEUTRAL = 0.5

class PeerReputation:
    def __init__(self, recent_penalty: float = 0.15) -> None:
        self._stats: Dict[str, Dict[str, Any]] = {}
        self._recent_penalty = float(recent_penalty)

    def record(self, peer_id: str, ok: bool) -> None:
        """Record one delegation outcome for a peer."""
        if not peer_id:
            return
        s = self._stats.setdefault(str(peer_id),
                                   {"ok": 0, "bad": 0, "streak_bad": 0})
        if ok:
            s["ok"] += 1
            s["streak_bad"] = 0
        else:
            s["bad"] += 1
            s["streak_bad"] += 1

    def score(self, peer_id: str) -> float:
        """Reliability in [0,1]. Neutral (0.5) with no history. Each consecutive
        recent failure subtracts recent_penalty (floored at 0)."""
        s = self._stats.get(str(peer_id))
        if not s or (s["ok"] + s["bad"]) == 0:
            return NEUTRAL
        base = (s["ok"] + 1.0) / (s["ok"] + s["bad"] + 2.0)
        base -= self._recent_penalty * s["streak_bad"]
        return float(max(0.0, min(1.0, base)))

    def rank(self, peer_ids: List[str]) -> List[str]:
        """Candidates best-first. STABLE: equal scores keep input order, so an
        all-neutral list (no history) is returned unchanged -- the caller's
        existing preference (e.g. first-ready) is preserved."""
        idx = {p: i for i, p in enumerate(peer_ids)}
        return sorted(peer_ids, key=lambda p: (-self.score(p), idx[p]))

    def snapshot(self) -> Dict[str, Dict[str, Any]]:
        """Per-peer {ok, bad, streak_bad, score} for inspection/observability."""
        return {
            p: {**s, "score": round(self.score(p), 3)}
            for p, s in self._stats.items()
        }

    def attestation(self, peer_id: str, *, evaluator: str) -> Dict[str, Any] | None:
        """Measured local outcomes for a peer, suitable for binding into a
        signed delegation principal. Never imports a score from the peer card."""
        pid = str(peer_id or "").strip()
        who = str(evaluator or "").strip()
        stats = self._stats.get(pid)
        if not pid or not who or not stats:
            return None
        ok = int(stats.get("ok") or 0)
        bad = int(stats.get("bad") or 0)
        if ok + bad <= 0:
            return None
        return {
            "version": 1,
            "peer_id": pid,
            "evaluator": who,
            "observed_successes": ok,
            "observed_failures": bad,
            "quality": round(self.score(pid), 6),
            "source": "local_observed_delegation_outcomes",
        }

    def rows(self) -> List[Dict[str, Any]]:
        """The state as DB-insertable rows (the FLUSH form): one per peer with the
        raw counters only (NOT the derived score -- that's recomputed). Sorted +
        deterministic. server.py upserts these into the `peer_reputation` table."""
        return [
            {"peer_id": p, "ok": s["ok"], "bad": s["bad"], "streak_bad": s["streak_bad"]}
            for p, s in sorted(self._stats.items())
        ]

    def restore(self, rows: Any) -> None:
        """Load persisted counter rows back into state (REPLACING current), so
        reputation survives a restart. The inverse of rows(). Degrade-open: a
        malformed row is skipped (a bad row never wipes the rest)."""
        out: Dict[str, Dict[str, Any]] = {}
        for r in (rows or []):
            try:
                pid = str((r or {}).get("peer_id") or "").strip()
                if not pid:
                    continue
                out[pid] = {"ok": int(r.get("ok") or 0),
                            "bad": int(r.get("bad") or 0),
                            "streak_bad": int(r.get("streak_bad") or 0)}
            except (TypeError, ValueError, AttributeError):
                continue
        self._stats = out
