# AI-hint: Rule-of-Two, quarantine gate, and dispatch telemetry helpers extracted from mios_dispatch.py.
# AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py
from __future__ import annotations
import json
import time
from typing import Optional
import mios_dispatch as _p

def _emit_dispatch_dedup_event(tool: str, args: dict,
                               session_id: "Optional[str]") -> None:
    """Audit the single-flight collapse as the same `action_repeat_dedup`
    event the DAG cross-level guard emits -- one observability shape for both
    dedup paths (MiOS spec). Uses the module's injected event-DB writers."""
    try:
        _p._db_fire(_p._db_post(_p._db_create("event", {
            "source": "mios-agent-pipe",
            "kind": "action_repeat_dedup",
            "severity": "info",
            "summary": f"single-flight collapse: {tool}",
            "payload": {"tool": tool, "mode": "concurrent_single_flight"},
        }, now_fields=("ts",))))
    except Exception:
        pass

def _record_dispatch_tool_call_row(tool: str, result: dict,
                                   session_id: "Optional[str]") -> None:
    try:
        _row = {
            "tool": str(result.get("tool") or tool or ""),
            "args": result.get("args") if isinstance(result.get("args"), dict) else {},
            "result_preview": (result.get("output") or "")[:500],
            "success": bool(result.get("success")),
            "latency_ms": int(result.get("latency_ms", 0) or 0),
            "tainted": bool(result.get("tainted")),
            "taint_reason": (result.get("taint_reason") or "") or None,
        }
        _p._db_fire(_p._db_post(_p.tool_call_sql(_p._db_create, _row, session_id)))
    except Exception:  # noqa: BLE001 -- degrade-open: verb already ran; audit is best-effort
        pass

def _conversation_of(session_id: "Optional[str]") -> str:
    """The chat's own tool calls name no session, so the conversation key stands in for it."""
    return session_id or (_p._conv_key_var.get() if _p._conv_key_var is not None else "") or ""

async def _read_untrusted_before(session_id: "Optional[str]") -> bool:
    scope = _conversation_of(session_id)
    if not scope:
        return False
    return bool(_p.read_untrusted(scope)) or (await _p._session_is_tainted(scope))[0]

def _emit_ro2_event(tool: str, args: dict, session_id: "Optional[str]",
                    verdict: "mios_ruleof2.RuleOfTwoVerdict", *, blocked: bool) -> None:
    try:
        _p._db_fire(_p._db_post(_p._db_create("event", {
            "source": "agent-pipe",
            "kind": "rule_of_two_block" if blocked else "rule_of_two_audit",
            "severity": "high" if blocked else "warn",
            "summary": (f"rule-of-two {'BLOCK' if blocked else 'audit'}: {tool} holds "
                        f"all 3 (untrusted-input + sensitive-access + state-change)"),
            "payload": {
                "tool": tool, "args": args,
                "rule_of_two": verdict.to_dict(),
                "agent": (_p._dispatch_agent_var.get() if _p._dispatch_agent_var else "") or "",
            },
        }, now_fields=("ts",))))
    except Exception:  # noqa: BLE001 -- audit is best-effort; never breaks dispatch
        pass

async def _rule_of_two_gate(tool: str, args: dict, *,
                            session_id: "Optional[str]" = None) -> "Optional[dict]":
    try:
        mode = _p.mios_ruleof2.normalize_mode(_p.RULE_OF_TWO_MODE)
        if mode == _p.mios_ruleof2.MODE_OFF:
            return None
        vmeta = _p._VERB_CATALOG.get(tool) or {}
        a_tainted = await _read_untrusted_before(session_id)
        verdict = _p.mios_ruleof2.evaluate(
            session_tainted=a_tainted,
            permission_tier=vmeta.get("permission"),
            sensitive=vmeta.get("sensitive"),
            mode=mode)
        if not verdict.all_three:
            return None  # <=2 of {A,B,C} -> the invariant holds -> proceed
        if mode == _p.mios_ruleof2.MODE_AUDIT:
            _emit_ro2_event(tool, args, session_id, verdict, blocked=False)
            return None  # non-blocking: observe before enforce
        approved = False
        try:
            if _p._hitl_approved_var is not None:
                _appr = _p._hitl_approved_var.get()
                approved = bool(_appr) and _appr == _p._pending_hash(tool, args or {})
        except Exception:  # noqa: BLE001
            approved = False
        if _p.mios_hitl.decide(ro2_block=True, approved=approved) != _p.mios_hitl.BLOCK:
            return None  # approved -> downgraded -> proceed
        _ah = _p._pending_hash(tool, args or {})
        try:
            _p._hitl_record_pending(tool, args or {}, _ah, _conversation_of(session_id))
        except Exception:  # noqa: BLE001 -- recording is best-effort; the block still holds
            pass
        _emit_ro2_event(tool, args, session_id, verdict, blocked=True)
        _res = _p.mios_hitl.block_result(tool, args, _ah)
        _res["rule_of_two_blocked"] = True
        return _res
    except Exception:  # noqa: BLE001 -- degrade-open: any error -> existing gate behaviour
        return None

def _emit_quarantine_event(tool: str, args: dict, session_id: "Optional[str]",
                           verdict: "mios_quarantine.QuarantineVerdict", *,
                           blocked: bool) -> None:
    try:
        _p._db_fire(_p._db_post(_p._db_create("event", {
            "source": "agent-pipe",
            "kind": "quarantine_block" if blocked else "quarantine_audit",
            "severity": "high" if blocked else "warn",
            "summary": (f"quarantine {'BLOCK' if blocked else 'audit'}: {tool} -- "
                        f"untrusted content drives a privileged "
                        f"(sensitive-read OR state-change) action"),
            "payload": {
                "tool": tool, "args": args,
                "quarantine": verdict.to_dict(),
                "agent": (_p._dispatch_agent_var.get() if _p._dispatch_agent_var else "") or "",
            },
        }, now_fields=("ts",))))
    except Exception:  # noqa: BLE001 -- audit is best-effort; never breaks dispatch
        pass

async def _quarantine_gate(tool: str, args: dict, *,
                           session_id: "Optional[str]" = None) -> "Optional[dict]":
    try:
        mode = _p.mios_quarantine.normalize_mode(_p.QUARANTINE_MODE)
        if mode == _p.mios_quarantine.MODE_OFF:
            return None
        vmeta = _p._VERB_CATALOG.get(tool) or {}
        a_tainted = await _read_untrusted_before(session_id)
        if session_id:
            if not a_tainted and _p.mios_scratchpad.SQLITE_VEC_ENABLE:
                scratchpad_dir = _p.os.environ.get("MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR", "/tmp")
                if _p.mios_scratchpad.has_tainted(session_id, scratchpad_dir):
                    a_tainted = True

        sensitive = bool(vmeta.get("sensitive"))
        is_side_effecting = _p.mios_ruleof2.is_state_change(vmeta.get("permission"))
        if tool == "open_url" and _p._is_external_url(str((args or {}).get("url", ""))):
            is_side_effecting = True

        verdict = _p.mios_quarantine.evaluate(
            session_tainted=a_tainted,
            permission_tier="write" if is_side_effecting else vmeta.get("permission"),
            sensitive=sensitive,
            mode=mode)
        if not verdict.bites:
            return None  # untainted OR non-privileged -> nothing to quarantine -> proceed
        if mode == _p.mios_quarantine.MODE_AUDIT:
            _emit_quarantine_event(tool, args, session_id, verdict, blocked=False)
            return None  # non-blocking: observe before enforce
        approved = False
        try:
            if _p._hitl_approved_var is not None:
                _appr = _p._hitl_approved_var.get()
                approved = bool(_appr) and _appr == _p._pending_hash(tool, args or {})
        except Exception:  # noqa: BLE001
            approved = False
        if _p.mios_hitl.decide(quarantine_block=True, approved=approved) != _p.mios_hitl.BLOCK:
            return None  # approved -> downgraded -> proceed
        _ah = _p._pending_hash(tool, args or {})
        try:
            _p._hitl_record_pending(tool, args or {}, _ah, _conversation_of(session_id))
        except Exception:  # noqa: BLE001 -- recording is best-effort; the block still holds
            pass
        _emit_quarantine_event(tool, args, session_id, verdict, blocked=True)
        _res = _p.mios_hitl.block_result(tool, args, _ah)
        _res["quarantine_blocked"] = True
        return _res
    except Exception:  # noqa: BLE001 -- degrade-open: any error -> existing gate behaviour
        return None
