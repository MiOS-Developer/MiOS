# AI-hint: Pure A2A v1.0 constants, Message/Task helpers and JSON-RPC error builders, extracted from federation/a2a.py.
# AI-related: mios_pipe/federation/a2a.py, mios_pipe/federation/payload_negotiation.py
"""No server state: a2a.py re-exports every name here, so callers are unchanged."""

from __future__ import annotations

import datetime
import uuid
from typing import Any, Optional

from mios_pipe.federation import payload_negotiation as _pn

_TS_SUBMITTED = "TASK_STATE_SUBMITTED"
_TS_WORKING = "TASK_STATE_WORKING"
_TS_COMPLETED = "TASK_STATE_COMPLETED"
_TS_FAILED = "TASK_STATE_FAILED"
_TS_CANCELED = "TASK_STATE_CANCELED"
_TS_REJECTED = "TASK_STATE_REJECTED"
_ROLE_USER = "ROLE_USER"
_ROLE_AGENT = "ROLE_AGENT"
_A2A_ROLE_TO_V1 = {"user": _ROLE_USER, "agent": _ROLE_AGENT}
_A2A_TEXT_MEDIA_TYPE = "text/plain"
_A2A_ERROR_DOMAIN = "a2a-protocol.org"
_A2A_ERRINFO_TYPE = "type.googleapis.com/google.rpc.ErrorInfo"

def _a2a_role_v1(role) -> str:
    """Normalise a Message role to its v1.0 token (liberal in / strict out)."""
    r = str(role or "").strip()
    return _A2A_ROLE_TO_V1.get(r.lower(), r if r.startswith("ROLE_") else _ROLE_USER)

def _a2a_text_part(text: str) -> dict:
    """A v1.0 A2A text Part: the `text` member (v1.0 discriminates Parts by which
    member is present, NOT by a `kind` tag) plus its mediaType. v0.3's `kind:"text"`
    is gone."""
    return {"text": str(text or ""), "mediaType": _A2A_TEXT_MEDIA_TYPE}

def _a2a_reply_part(text: str, reply_format: str = _pn.FORMAT_TEXT,
                    *, ok: bool = True) -> dict:
    """The Part an agent reply is carried in: a semantic-frame data Part when
    the caller negotiated one, otherwise the plain v1.0 text Part."""
    if reply_format == _pn.FORMAT_SEMANTIC_FRAME:
        return _pn.frame_part(_pn.result_frame(text, ok=ok))
    return _a2a_text_part(text)

_A2A_ERR_TASK_NOT_FOUND = -32001
_A2A_ERR_TASK_NOT_CANCELABLE = -32002
_A2A_ERR_UNSUPPORTED_OP = -32004
_A2A_REASON_TASK_NOT_FOUND = "TASK_NOT_FOUND"
_A2A_REASON_TASK_NOT_CANCELABLE = "TASK_NOT_CANCELABLE"
_A2A_REASON_UNSUPPORTED_OP = "UNSUPPORTED_OPERATION"
_A2A_REASON_INVALID_ARGUMENT = "INVALID_ARGUMENT"

def _a2a_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()

def _a2a_text_from_message(msg: dict, *, frames: bool = False) -> str:
    """Concatenate the text of a Message's text Parts. LIBERAL on input: accepts a
    v1.0 Part (the `text` member present, discriminated by member presence -- no
    `kind` tag) AND a v0.3 Part (an explicit kind/type == 'text'). A Part that
    explicitly declares a NON-text kind/type is skipped even if some text rides
    along. A semantic-frame data Part contributes its deterministic text
    rendering when `frames` is on (a2a.py binds it to the live
    [a2a].payload_semantic_frame); when it is off a frame is not text, so a
    frame-only message is rejected and the sender falls back."""
    if not isinstance(msg, dict):
        return ""
    out: list = []
    for p in (msg.get("parts") or []):
        if not isinstance(p, dict):
            continue
        if frames:
            _frame = _pn.frame_from_part(p)
            if _frame is not None:
                _rendered = _pn.render_frame(_frame)
                if _rendered:
                    out.append(_rendered)
                continue
        disc = p.get("kind") or p.get("type")
        t = p.get("text")
        if disc == "text" or (disc is None and isinstance(t, str) and t):
            if t:
                out.append(str(t))
    return "\n".join(out)

def _a2a_request_frame(msg: Any, *, frames: bool = False) -> Optional[dict]:
    """The first request frame an inbound Message carries, or None (plain-text
    message, or frames disabled on this node)."""
    if not frames or not isinstance(msg, dict):
        return None
    for p in (msg.get("parts") or []):
        frame = _pn.frame_from_part(p)
        if frame is not None and frame.get("k") == _pn.FRAME_KIND_REQUEST:
            return frame
    return None

def _a2a_reply_format(params: Any, *, frames: bool = False) -> str:
    """Reply format for one SendMessage: a frame only when this node has frames
    on AND the caller listed the frame media type in
    configuration.acceptedOutputModes. Every other caller -- including every
    legacy one, which sends no such configuration -- gets plain text."""
    cfg = params.get("configuration") if isinstance(params, dict) else None
    if frames and _pn.accepts_frame(cfg):
        return _pn.FORMAT_SEMANTIC_FRAME
    return _pn.FORMAT_TEXT

def _a2a_make_task(context_id: str, in_msg: dict) -> dict:
    """Create a fresh Task in state=TASK_STATE_SUBMITTED with the inbound Message in
    history; mint a contextId/messageId/taskId if absent. The stored inbound
    message's role is normalised to its v1.0 token (liberal in / strict out); v1.0
    Task/Message carry no `kind` discriminator."""
    task_id = str(uuid.uuid4())
    ctx = (context_id or in_msg.get("contextId") or "").strip() or str(uuid.uuid4())
    in_msg = dict(in_msg or {})
    in_msg["role"] = _a2a_role_v1(in_msg.get("role"))
    in_msg.setdefault("messageId", str(uuid.uuid4()))
    in_msg["contextId"] = ctx
    in_msg["taskId"] = task_id
    return {
        "id": task_id,
        "contextId": ctx,
        "status": {"state": _TS_SUBMITTED, "timestamp": _a2a_now()},
        "history": [in_msg],
        "artifacts": [],
    }

def _a2a_rpc_ok(mid, result: dict) -> dict:
    return {"jsonrpc": "2.0", "id": mid, "result": result}

def _a2a_rpc_err(mid, code: int, message: str, data=None,
                 *, reason=None, metadata=None) -> dict:
    """A JSON-RPC 2.0 error in A2A v1.0 shape (§9.5): the standard numeric
    `code` + `message`, and `data` as an ARRAY of typed detail objects (ProtoJSON
    `Any`, each carrying an `@type`). When `reason` is given a google.rpc.ErrorInfo
    detail is attached (reason + domain + optional metadata); an explicit `data`
    overrides. A bare error (no reason/data) stays a valid minimal JSON-RPC error."""
    e: dict = {"code": code, "message": message}
    if data is not None:
        e["data"] = data
    elif reason is not None:
        info = {"@type": _A2A_ERRINFO_TYPE, "reason": reason,
                "domain": _A2A_ERROR_DOMAIN}
        if metadata:
            info["metadata"] = {k: str(v) for k, v in metadata.items()}
        e["data"] = [info]
    return {"jsonrpc": "2.0", "id": mid, "error": e}
