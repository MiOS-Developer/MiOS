# AI-hint: A2A v1.0 JSON-RPC method dispatcher, extracted from federation/a2a.py.
# AI-related: mios_pipe/federation/a2a.py, mios_pipe/federation/a2a_msg.py
"""Task/push/principal state stays in a2a.py and is read through the module at
call time, so overriding it there (as the a2a suites do) still takes effect."""

from __future__ import annotations

import logging

from mios_pipe.federation.a2a_msg import (
    _TS_CANCELED, _A2A_ERR_TASK_NOT_FOUND, _A2A_ERR_TASK_NOT_CANCELABLE,
    _A2A_ERR_UNSUPPORTED_OP, _A2A_REASON_TASK_NOT_FOUND,
    _A2A_REASON_TASK_NOT_CANCELABLE, _A2A_REASON_UNSUPPORTED_OP,
    _A2A_REASON_INVALID_ARGUMENT, _A2A_ERRINFO_TYPE, _A2A_ERROR_DOMAIN,
    _a2a_now, _a2a_make_task, _a2a_rpc_ok, _a2a_rpc_err,
)

log = logging.getLogger("mios-agent-pipe")

def principal_refusal(in_msg: dict) -> str:
    """Why an inbound message must be refused under [agent_passport].principal_mode,
    or "" to let it through. message/send and message/stream both ask this."""
    from mios_pipe.federation import a2a as A
    ok, reason, claims = A._a2a_verify_principal(in_msg)
    if ok is True:
        log.info("a2a inbound: principal verified (agent=%s on behalf of %s)",
                 claims.get("agent") or "?", claims.get("principal") or "-")
        return ""
    if ok is False:
        log.warning("a2a inbound: principal verify FAILED (%s)", reason)
    else:                                            # no principal block at all
        reason = reason or "absent"
    if A._A2A_PRINCIPAL_MODE == "verify":            # audit it, allow through
        A._a2a_principal_audit("absent" if ok is None else "verify_failed", reason, claims)
    elif A._A2A_PRINCIPAL_REQUIRE:
        return f"signed principal required: {reason}"
    return ""

async def jsonrpc_dispatch(msg: dict) -> dict:
    from mios_pipe.federation import a2a as A  # live module state (tests patch it)
    mid = msg.get("id")
    method = str(msg.get("method") or "")
    params = msg.get("params") if isinstance(msg.get("params"), dict) else {}

    if method in ("message/send", "message:send", "SendMessage"):
        in_msg = params.get("message") or {}
        if not isinstance(in_msg, dict):
            return _a2a_rpc_err(mid, -32602, "params.message must be an object",
                                reason=_A2A_REASON_INVALID_ARGUMENT)
        if not A._a2a_text_from_message(in_msg):  # frame-aware when frames are on
            return _a2a_rpc_err(mid, -32602,
                                "params.message has no text Parts",
                                reason=_A2A_REASON_INVALID_ARGUMENT)
        refused = principal_refusal(in_msg)
        if refused:
            return _a2a_rpc_err(mid, -32600, refused)
        task = _a2a_make_task(in_msg.get("contextId") or "", in_msg)
        await A._a2a_task_record(task)
        task = await A._a2a_dispatch_send(task, A._a2a_reply_format(params))
        return _a2a_rpc_ok(mid, {"task": task})

    if method in ("tasks/get", "GetTask"):
        tid = str(params.get("id") or "").strip()
        if not tid:
            return _a2a_rpc_err(mid, -32602, "missing task id",
                                reason=_A2A_REASON_INVALID_ARGUMENT)
        async with A._A2A_TASKS_LOCK:
            t = A._A2A_TASKS.get(tid)
            if t is not None:
                A._A2A_TASKS.move_to_end(tid)
        if t is None:
            return _a2a_rpc_err(mid, _A2A_ERR_TASK_NOT_FOUND, "task not found",
                                reason=_A2A_REASON_TASK_NOT_FOUND,
                                metadata={"taskId": tid})
        try:
            hl = int(params.get("historyLength") or 0)
        except (TypeError, ValueError):
            hl = 0
        if hl > 0 and isinstance(t.get("history"), list):
            t = dict(t); t["history"] = t["history"][-hl:]
        return _a2a_rpc_ok(mid, t)

    if method in ("tasks/cancel", "CancelTask"):
        tid = str(params.get("id") or "").strip()
        if not tid:
            return _a2a_rpc_err(mid, -32602, "missing task id",
                                reason=_A2A_REASON_INVALID_ARGUMENT)
        async with A._A2A_TASKS_LOCK:
            t = A._A2A_TASKS.get(tid)
            if t is None:
                return _a2a_rpc_err(mid, _A2A_ERR_TASK_NOT_FOUND,
                                    "task not found",
                                    reason=_A2A_REASON_TASK_NOT_FOUND,
                                    metadata={"taskId": tid})
            state = ((t.get("status") or {}).get("state") or "")
            if state in A._A2A_TERMINAL:
                if state != _TS_CANCELED:
                    return _a2a_rpc_err(mid, _A2A_ERR_TASK_NOT_CANCELABLE,
                                        f"task already {state}",
                                        reason=_A2A_REASON_TASK_NOT_CANCELABLE,
                                        metadata={"taskId": tid, "state": state})
            else:
                t["status"] = {"state": _TS_CANCELED, "timestamp": _a2a_now()}
                await A._a2a_fire_push_notifications(t)
        return _a2a_rpc_ok(mid, t)

    if method in ("tasks/list", "ListTasks"):
        ctx = str(params.get("contextId") or "").strip()
        try:
            page_size = int(params.get("pageSize") or 50)
        except (TypeError, ValueError):
            page_size = 50
        page_size = max(1, min(page_size, 200))
        async with A._A2A_TASKS_LOCK:
            items = list(A._A2A_TASKS.values())
        if ctx:
            items = [t for t in items if t.get("contextId") == ctx]
        total = len(items)
        items = list(reversed(items))[:page_size]
        return _a2a_rpc_ok(mid, {"tasks": items, "nextPageToken": "",
                                 "pageSize": page_size, "totalSize": total})

    if method in ("tasks/pushNotificationConfig/set",
                  "tasks.pushNotificationConfig.set",
                  "SetTaskPushNotificationConfig",
                  "CreateTaskPushNotificationConfig"):
        tid = str(params.get("taskId")
                  or params.get("id") or "").strip()
        pcfg = params.get("pushNotificationConfig") or params.get("config")
        if not tid:
            return _a2a_rpc_err(mid, -32602, "missing taskId")
        if not isinstance(pcfg, dict) or not pcfg.get("url"):
            return _a2a_rpc_err(mid, -32602,
                                "pushNotificationConfig.url required")
        async with A._A2A_TASKS_LOCK:
            if tid not in A._A2A_TASKS:
                return _a2a_rpc_err(mid, _A2A_ERR_TASK_NOT_FOUND,
                                    "task not found")
        cfg_id = str(pcfg.get("id") or A._a2a_make_push_cfg_id())
        entry = {
            "id":             cfg_id,
            "url":            str(pcfg.get("url")),
            "token":          pcfg.get("token"),
            "authentication": pcfg.get("authentication"),
        }
        async with A._A2A_PUSH_LOCK:
            A._A2A_PUSH_CONFIGS.setdefault(tid, {})[cfg_id] = entry
        return _a2a_rpc_ok(mid, {"taskId": tid,
                                 "pushNotificationConfig": entry})

    if method in ("tasks/pushNotificationConfig/get",
                  "tasks.pushNotificationConfig.get",
                  "GetTaskPushNotificationConfig"):
        tid = str(params.get("taskId")
                  or params.get("id") or "").strip()
        cfg_id = str(params.get("pushNotificationConfigId")
                     or params.get("configId") or "").strip()
        if not tid or not cfg_id:
            return _a2a_rpc_err(mid, -32602,
                                "taskId + pushNotificationConfigId required")
        async with A._A2A_PUSH_LOCK:
            entry = (A._A2A_PUSH_CONFIGS.get(tid) or {}).get(cfg_id)
        if not entry:
            return _a2a_rpc_err(mid, _A2A_ERR_TASK_NOT_FOUND,
                                "push config not found")
        return _a2a_rpc_ok(mid, {"taskId": tid,
                                 "pushNotificationConfig": entry})

    if method in ("tasks/pushNotificationConfig/list",
                  "tasks.pushNotificationConfig.list",
                  "ListTaskPushNotificationConfig"):
        tid = str(params.get("taskId")
                  or params.get("id") or "").strip()
        if not tid:
            return _a2a_rpc_err(mid, -32602, "taskId required")
        async with A._A2A_PUSH_LOCK:
            entries = list((A._A2A_PUSH_CONFIGS.get(tid) or {}).values())
        return _a2a_rpc_ok(mid, {"taskId": tid,
                                 "pushNotificationConfigs": entries})

    if method in ("tasks/pushNotificationConfig/delete",
                  "tasks.pushNotificationConfig.delete",
                  "DeleteTaskPushNotificationConfig"):
        tid = str(params.get("taskId")
                  or params.get("id") or "").strip()
        cfg_id = str(params.get("pushNotificationConfigId")
                     or params.get("configId") or "").strip()
        if not tid or not cfg_id:
            return _a2a_rpc_err(mid, -32602,
                                "taskId + pushNotificationConfigId required")
        async with A._A2A_PUSH_LOCK:
            bucket = A._A2A_PUSH_CONFIGS.get(tid) or {}
            removed = bucket.pop(cfg_id, None) is not None
            if not bucket:
                A._A2A_PUSH_CONFIGS.pop(tid, None)
        return _a2a_rpc_ok(mid, {"taskId": tid,
                                 "deleted": bool(removed)})

    if method in ("message/stream", "tasks/resubscribe", "SubscribeToTask"):
        return _a2a_rpc_err(mid, _A2A_ERR_UNSUPPORTED_OP,
                            f"{method} not supported (no resubscribe token bus)",
                            reason=_A2A_REASON_UNSUPPORTED_OP)

    return _a2a_rpc_err(mid, -32601, f"unknown method: {method}")
