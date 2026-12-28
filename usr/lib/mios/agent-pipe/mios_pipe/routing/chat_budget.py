# AI-hint: Chat budget admission, window accounting, and plain chat completion extracted from chat.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
from __future__ import annotations
from typing import Any
from typing import Optional
import asyncio
import json
import time
import uuid
from . import chat as _p


_BUDGET_TOML = _p._toml_section("budget")

def _budget_num(env: str, key: str, default, cast=int):
    """env override -> mios.toml [budget].<key> -> literal default (preserves 0)."""
    return _p._cfg_num(_p.__dict__.get("_BUDGET_TOML", _BUDGET_TOML), env, key, default, cast)

BUDGET_CONV_TOKEN_CEIL = _budget_num(
    "MIOS_BUDGET_CONV_TOKEN_CEIL", "conversation_token_ceil", 2_000_000)
BUDGET_AUTO_TOKEN_CEIL = _budget_num(
    "MIOS_BUDGET_AUTO_TOKEN_CEIL", "autonomous_token_ceil", 400_000)
BUDGET_AUTO_MAX_INFLIGHT = _budget_num(
    "MIOS_BUDGET_AUTO_MAX_INFLIGHT", "autonomous_max_inflight", 1)
BUDGET_WINDOW_S = _budget_num("MIOS_BUDGET_WINDOW_S", "window_s", 3600, float)
BUDGET_ENABLE = str(_p.env_str(
    "MIOS_BUDGET_ENABLE",
    str(_BUDGET_TOML.get("enable", "true")))).strip().lower() not in {"0", "false", "no"}

_BUDGET_LEDGER: "collections.OrderedDict" = _p.collections.OrderedDict()
_BUDGET_LEDGER_MAX = int(_p.env_str("MIOS_BUDGET_LEDGER_MAX", "1024"))
BUDGET_PER_TURN_ESTIMATE = _budget_num(
    "MIOS_BUDGET_PER_TURN_ESTIMATE", "per_turn_estimate", 8192)
_BUDGET_AUTO_INFLIGHT: dict = {}
BUDGET_INFLIGHT_TTL_S = _budget_num(
    "MIOS_BUDGET_INFLIGHT_TTL_S", "inflight_ttl_s", 900, float)
_BUDGET_LOCK = asyncio.Lock()

def _budget_bucket(key: str) -> "collections.deque":
    ledger = _p._BUDGET_LEDGER
    dq = ledger.get(key)
    if dq is None:
        dq = _p.collections.deque()
        ledger[key] = dq
        while len(ledger) > max(16, _p._BUDGET_LEDGER_MAX):
            ledger.popitem(last=False)
    else:
        ledger.move_to_end(key)
    return dq

def _budget_window_total(key: str, now: float) -> int:
    """Sum tokens debited to `key` within the rolling window; ages out the rest."""
    dq = _p._BUDGET_LEDGER.get(key)
    if not dq:
        return 0
    cutoff = now - _p.BUDGET_WINDOW_S
    while dq and dq[0][0] < cutoff:
        dq.popleft()
    return sum(t for _ts, t in dq)

def _budget_debit(key: str, tokens: int, now: Optional[float] = None) -> None:
    """Record `tokens` against `key`'s window ledger (best-effort, degrade-open)."""
    if not _p.BUDGET_ENABLE or tokens <= 0:
        return
    try:
        _now = now if now is not None else time.monotonic()
        _p._budget_bucket(key).append((_now, int(tokens)))
    except Exception:  # noqa: BLE001 -- ledger is a backstop, never crashes a turn
        _p.log.debug("budget debit failed for %s", key, exc_info=True)

def _budget_prune_inflight(now: float) -> None:
    """Drop in-flight autonomous tokens older than the TTL (crash/abandon safety;
    caller holds _BUDGET_LOCK)."""
    inflight = _p._BUDGET_AUTO_INFLIGHT
    if not inflight:
        return
    cutoff = now - _p.BUDGET_INFLIGHT_TTL_S
    for tok in [t for t, ts in inflight.items() if ts < cutoff]:
        inflight.pop(tok, None)

async def _budget_admit(conv_key: str, autonomous_source: Optional[str],
                        turn_token: Optional[str] = None) -> tuple:
    if not _p.BUDGET_ENABLE:
        return True, ""
    try:
        now = time.monotonic()
        async with _p._BUDGET_LOCK:
            conv_used = _p._budget_window_total("conv:" + conv_key, now)
            if _p.BUDGET_CONV_TOKEN_CEIL > 0 and conv_used >= _p.BUDGET_CONV_TOKEN_CEIL:
                return False, ("conversation token budget exhausted "
                               f"({conv_used}/{_p.BUDGET_CONV_TOKEN_CEIL} in "
                               f"{int(_p.BUDGET_WINDOW_S)}s)")
            if autonomous_source:
                _p._budget_prune_inflight(now)
                auto_used = _p._budget_window_total("auto:" + autonomous_source, now)
                if (_p.BUDGET_AUTO_TOKEN_CEIL > 0
                        and auto_used >= _p.BUDGET_AUTO_TOKEN_CEIL):
                    return False, ("autonomous token budget exhausted "
                                   f"({auto_used}/{_p.BUDGET_AUTO_TOKEN_CEIL} in "
                                   f"{int(_p.BUDGET_WINDOW_S)}s)")
                inflight = _p._BUDGET_AUTO_INFLIGHT
                if (_p.BUDGET_AUTO_MAX_INFLIGHT > 0
                        and len(inflight) >= _p.BUDGET_AUTO_MAX_INFLIGHT):
                    return False, ("autonomous concurrency limit reached "
                                   f"({len(inflight)}/"
                                   f"{_p.BUDGET_AUTO_MAX_INFLIGHT} in flight)")
            _p._budget_debit("conv:" + conv_key, _p.BUDGET_PER_TURN_ESTIMATE, now)
            if autonomous_source:
                _p._budget_debit("auto:" + autonomous_source,
                                 _p.BUDGET_PER_TURN_ESTIMATE, now)
                if turn_token:
                    _p._BUDGET_AUTO_INFLIGHT[turn_token] = now
        return True, ""
    except Exception:  # noqa: BLE001 -- degrade-open: never block a turn on a bug
        _p.log.warning("budget admit check failed, degrading open", exc_info=True)
        return True, ""

async def _budget_release_inflight(turn_token: Optional[str]) -> None:
    if not turn_token:
        return
    try:
        async with _p._BUDGET_LOCK:
            _p._BUDGET_AUTO_INFLIGHT.pop(turn_token, None)
    except Exception:  # noqa: BLE001
        _p.log.debug("budget inflight release failed for %s", turn_token, exc_info=True)

async def _plain_chat_complete(body: dict) -> Any:
    """Relay an explicitly tool-free request without planning or tool execution."""
    chat_id = f"chatcmpl-{uuid.uuid4().hex[:24]}"
    metadata = body.get("metadata") if isinstance(body.get("metadata"), dict) else {}
    autonomous = bool(metadata.get("mios_autonomous"))
    source = (str(metadata.get("mios_source") or metadata.get("rule_id")
                  or metadata.get("schedule_id") or metadata.get("cron_id") or "autonomous")
              if autonomous else None)
    turn_token = chat_id if source else None
    admitted, reason = await _p._budget_admit(_p._scratchpad_key(body, chat_id), source, turn_token)
    if not admitted:
        return _p.JSONResponse(status_code=429, content={"error": {
            "message": reason, "type": "rate_limit_error", "code": "budget_exhausted"}})
    payload = dict(body)
    for key in ("tools", "tool_choice", "parallel_tool_calls", "mios_flags", "_allow_write", "num_ctx"):
        payload.pop(key, None)
    payload["tool_choice"] = "none"
    requested_model = body.get("model")
    # The front door advertises the configured agent identity, while the
    # inference lane serves BACKEND_MODEL. Other explicit model IDs stay exact.
    from mios_config import is_agent_alias
    agent_selected = not requested_model or is_agent_alias(requested_model, _p._toml_section)
    payload["model"] = _p.BACKEND_MODEL if agent_selected else requested_model
    fallback_model = payload["model"]
    streaming = bool(payload.get("stream", False))
    payload["stream"] = streaming
    upstream = None
    stream_owned = False
    try:
        backend, selected_model = await _p._pick_inference_backend(
            _p.BACKEND, _p.BACKEND_MODEL,
            endpoint_env=("MIOS_AGENT_PIPE_BACKEND",),
            model_env=("MIOS_AGENT_PIPE_BACKEND_MODEL",),
            explicit_model=not agent_selected)
        if agent_selected:
            payload["model"] = selected_model
        headers = _p._inference_headers(backend)
        if not backend:
            raise ValueError("no inference backend is configured")
        payload = _p.for_lane(payload, backend)
        client = await _p._get_client()
        url = f"{backend.rstrip('/')}/chat/completions"
        if not streaming:
            try:
                reply = await client.post(url, json=payload, headers=headers)
            except _p.httpx.HTTPError:
                if backend.rstrip("/") == _p.BACKEND.rstrip("/"):
                    raise
                reply = None
            if ((reply is None or reply.status_code >= 500)
                    and backend.rstrip("/") != _p.BACKEND.rstrip("/")):
                # No tools or streamed output have run: one bounded CPU-floor retry is safe.
                fallback_payload = dict(payload, model=fallback_model)
                fallback_headers = _p._inference_headers(_p.BACKEND)
                reply = await client.post(f"{_p.BACKEND.rstrip('/')}/chat/completions",
                                          json=fallback_payload, headers=fallback_headers)
            data = reply.json()
            if isinstance(data, dict):
                data.pop("timings", None)
            return _p.JSONResponse(content=data, status_code=reply.status_code)
        request = client.build_request("POST", url, json=payload, headers=headers)
        upstream = await client.send(request, stream=True)
        if upstream.status_code >= 400:
            await upstream.aread()
            return _p.JSONResponse(content=upstream.json(), status_code=upstream.status_code)

        async def chunks():
            try:
                async for chunk in upstream.aiter_bytes():
                    yield chunk
            except Exception:
                _p.log.exception("plain inference stream failed")
                yield ("data: " + json.dumps({"error": {
                    "message": "The inference backend stream failed",
                    "type": "server_error", "code": "inference_unavailable"}})
                    + "\n\ndata: [DONE]\n\n").encode()
            finally:
                try:
                    await upstream.aclose()
                finally:
                    await _p._budget_release_inflight(turn_token)

        stream_owned = True
        return _p.StreamingResponse(chunks(), media_type="text/event-stream")
    except Exception:
        _p.log.exception("plain inference relay failed")
        return _p.JSONResponse(status_code=502, content={"error": {
            "message": "The configured inference backend is unavailable",
            "type": "server_error", "code": "inference_unavailable"}})
    finally:
        if not stream_owned:
            try:
                if upstream is not None:
                    await upstream.aclose()
            finally:
                await _p._budget_release_inflight(turn_token)
