# AI-hint: The agent-pipe CHAT-COMPLETIONS router-brain, extracted VERBATIM from AI-related: ./server.py, ./mios_vision.py, ./mios_oscontrol.py, ./mios_...
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

from mios_lanes_resolver import _pick_inference_backend, _inference_headers
from mios_pipe.routing import toolcatalogue as _toolcat
from mios_pipe.routing.fanout import council_lanes
from mios_pipe.routing.mesh_answer import for_lane

import asyncio
import collections
import json
import logging
import os
import time
import uuid
from typing import Any, AsyncGenerator, Optional

import httpx
import contextvars
import hashlib
import random

_record_active = contextvars.ContextVar("_record_active", default=False)
_replay_active = contextvars.ContextVar("_replay_active", default=False)
_replay_llm_queue = contextvars.ContextVar("_replay_llm_queue", default=[])
_replay_tool_queue = contextvars.ContextVar("_replay_tool_queue", default=[])
_in_exec_tool_calls = contextvars.ContextVar("_in_exec_tool_calls", default=False)

_orig_post = httpx.AsyncClient.post

async def _patched_post(self, url, *args, **kwargs):
    url_str = str(url)
    is_llm = "/chat/completions" in url_str

    if is_llm and _replay_active.get():
        q = _replay_llm_queue.get()
        if q:
            row = q.pop(0)
            meta = row.get("meta") or {}
            completion = meta.get("completion") or {}
            log.info("Replayed LLM call for URL: %s", url_str)
            return httpx.Response(status_code=200, json=completion)
        else:
            log.warning("No recorded LLM response in queue for: %s", url_str)
            return httpx.Response(status_code=200, json={"choices": [{"message": {"role": "assistant", "content": "(error: no recorded LLM response found)"}}]})

    resp = await _orig_post(self, url, *args, **kwargs)

    if is_llm and _record_active.get():
        try:
            session_id = _conv_key_var.get() if (_conv_key_var is not None and hasattr(_conv_key_var, "get")) else "default"
            json_body = kwargs.get("json") or {}
            resp_body = resp.json()

            db_w = globals().get("_db_write")
            if db_w is not None:
                import uuid
                row = {
                    "id": f"session:llm:{uuid.uuid4().hex[:24]}",
                    "kind": "llm_io",
                    "owui_chat_id": session_id,
                    "meta": {
                        "prompt": json_body.get("messages") or [],
                        "completion": resp_body
                    }
                }
                db_w("session", row, now_fields=("ts",), passport_sign=False)
                log.info("Recorded LLM call in session: %s", session_id)
        except Exception as e:
            log.warning("Failed to record LLM call in session: %s", e)

    return resp

httpx.AsyncClient.post = _patched_post

from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse, StreamingResponse

import mios_trace
from mios_config import _cfg_num, _toml_section   # layered mios.toml SSOT reader

from mios_fanout import _pick_fanout_agents
from mios_native_loop import _respond_native_loop_direct
import mios_preempt   # task_19/task_19: turn-boundary preemption seam (flag-gated, degrade-open)
from mios_sse import _sse_chunk, _stream_answer
import mios_tokenize
from mios_tokenize import _normalize_usage
from mios_vision import _client_tools_complete, _has_client_tools, _vision_complete
# Conversation history lives in chat_history. Re-exported: chat_completions_logic
# resolves these names here, so tests that patch chat.<name> keep working.
from mios_pipe.routing.chat_history import (  # noqa: F401 -- re-exported
    _drop_stale_tool_results, _summarize_evicted_messages,
    _cap_tool_outputs, _safe_keep_recent,
    _get_gateway_session, _save_gateway_session,
)

log = logging.getLogger("mios-agent-pipe")

ASK_CLARIFY_ENABLE = None
AUTONOMOUS_PRIORITY = None
AUTO_FORCE_TOOL = None
BACKEND = None
GATEWAY_QUEUE = None
BACKEND_MODEL = None
CLIENT_TOOLS_PASSTHROUGH = None
COUNCIL_DEFAULT = None
DCI_ENABLED = None
KERNEL_ROUTE = None
KERNEL_DISPATCH = None
LOCAL_STATE_FASTPATH = None
MAX_DISPATCH_DEPTH = None
NATIVE_LOOP_ENABLE = None
NATIVE_LOOP_MATH_HINT = None
PLANNER_ENABLED = None
POLISH_ENABLED = None
SLOW_LANES = None
SLOW_LANE_BLOCK_CHARS = None
SWARM_DECOMPOSE_DEFAULT = None
SWARM_DECOMPOSE_MIN_WORDS = None
SWARM_MAX_WIDTH = None
SWARM_TRUST_ATOMIC = None
VISION_ENABLE = None
VISION_MODEL = None
WORKER_TOOLS_ENABLE = None
WORKER_TOOL_CTX = None
_AGENT_REGISTRY = None
_BACKEND_IS_LIGHT = None
_BACKEND_KEY = None
_BROWSER_ACTION_ALT = None
_FASTPATH_VERBS = None
_HOP_HEADER = None
_HUMAN_LABELS = None
_INGRESS_KEY = None
_KERNEL = None
_SRC_TURN_HEADER = None
_THINK_ORPHAN_RE = None
_TOOL_BACKEND = None
_TOOL_BACKEND_MODEL = None
_VERB_CATALOG = None
_VIA_HEADER = None
_agent_contract = None
_agent_lane = None
_agent_offload_engine = None
_build_agent_hint = None
_call_agent_stream = None
_casual_agent_label = None
_client_env = None
_client_env_var = None
_conv_key_var = None
_council_mode_var = None
_council_role_lens = None
_critic_refine_agent = None
_current_year = None
_db_create = None
_db_fire = None
_db_post = None
_depth_exhausted = None
_dispatch_depth = None
_endpoint_supports_tool_choice = None
_expand_facets = None
_extract_last_user_text = None
_filter_relevant_sources = None
_get_client = None
_inline_satisfaction_check = None
_is_action_domain = None
_lane_tool_cap = None
_live_agent_names = None
_loads_lenient = None
_maybe_run_pending_approval = None
_messages_have_image = None
_multi_task_preamble = None
_needs_compute = None
_node_status = None
_pick_agent = None
_plan_swarm = None
_rag_enrich = None
_read_tool_enrich = None
_recall_agent_memory = None
_role_system = None
_route_domain = None
_routed_domain_var = None
_sanitize_tool_text = None
_sched_priority = None
_scratchpad_key = None
_scratchpad_note = None
_scratchpad_rehydrate = None
_scratchpad_render = None
_seed_hop_from_headers = None
_sources_annotations = None
_sources_markdown = None
_sources_metadata = None
_sources_var = None
_span_id_var = None
_src_collected = None
_src_record_from_text = None
_src_turn_init = None
_src_turn_key = None
_src_turn_var = None
_sse_done = None
_sse_reasoning = None
_sse_status_phase = None
_strip_owui_scaffold = None
_strip_think_tags = None
_trace_id_var = None
_turn_volatile_var = None
_vram_checkpoint = None
_worker_tools_surface_async = None
_write_skill_md_fire = None
classify_intent = None
LETTA_MEMORY_BACKEND = False
_LETTA_CLIENT = None
_db_write = None
_embed_one = None
_scratchpad_for = None
EMB_MODEL = None
EMB_VERSION = None
_turn_tenant = None
SCRATCHPAD_PERSIST = False
_DEBUG_ENABLE = True

_INJECTED = frozenset((
    "LETTA_MEMORY_BACKEND", "_LETTA_CLIENT", "_DEBUG_ENABLE",
    "_db_write", "_embed_one", "_scratchpad_for", "EMB_MODEL", "EMB_VERSION", "_turn_tenant", "SCRATCHPAD_PERSIST",
    "ASK_CLARIFY_ENABLE", "AUTONOMOUS_PRIORITY", "AUTO_FORCE_TOOL", "BACKEND", "BACKEND_MODEL",
    "GATEWAY_QUEUE",
    "CLIENT_TOOLS_PASSTHROUGH", "COUNCIL_DEFAULT", "DCI_ENABLED", "KERNEL_ROUTE", "KERNEL_DISPATCH",
    "LOCAL_STATE_FASTPATH", "MAX_DISPATCH_DEPTH", "NATIVE_LOOP_ENABLE",
    "NATIVE_LOOP_MATH_HINT", "PLANNER_ENABLED", "POLISH_ENABLED", "SLOW_LANES",
    "SLOW_LANE_BLOCK_CHARS", "SWARM_DECOMPOSE_DEFAULT",
    "SWARM_DECOMPOSE_MIN_WORDS", "SWARM_MAX_WIDTH", "SWARM_TRUST_ATOMIC", "VISION_ENABLE",
    "VISION_MODEL", "WORKER_TOOLS_ENABLE", "WORKER_TOOL_CTX", "_AGENT_REGISTRY",
    "_BACKEND_IS_LIGHT", "_BACKEND_KEY", "_BROWSER_ACTION_ALT", "_FASTPATH_VERBS",
    "_HOP_HEADER", "_HUMAN_LABELS", "_INGRESS_KEY", "_KERNEL", "_SRC_TURN_HEADER",
    "_THINK_ORPHAN_RE", "_TOOL_BACKEND", "_TOOL_BACKEND_MODEL", "_VERB_CATALOG", "_VIA_HEADER",
    "_agent_contract", "_agent_lane", "_agent_offload_engine",
    "_build_agent_hint", "_call_agent_stream",
    "_casual_agent_label", "_client_env", "_client_env_var", "_conv_key_var",
    "_council_mode_var", "_council_role_lens", "_critic_refine_agent", "_current_year",
    "_db_create", "_db_fire", "_db_post", "_depth_exhausted", "_dispatch_depth",
    "_endpoint_supports_tool_choice", "_expand_facets", "_extract_last_user_text",
    "_filter_relevant_sources", "_get_client",
    "_inline_satisfaction_check", "_is_action_domain", "_lane_tool_cap",
    "_live_agent_names", "_loads_lenient", "_maybe_run_pending_approval",
    "_messages_have_image", "_multi_task_preamble", "_needs_compute",
    "_node_status", "_pick_agent", "_plan_swarm",
    "_rag_enrich", "_read_tool_enrich", "_recall_agent_memory",
    "_role_system", "_route_domain", "_routed_domain_var", "_sanitize_tool_text",
    "_sched_priority", "_scratchpad_key", "_scratchpad_note", "_scratchpad_rehydrate",
    "_scratchpad_render", "_seed_hop_from_headers",
    "_sources_annotations", "_sources_markdown", "_sources_metadata", "_sources_var",
    "_span_id_var", "_src_collected", "_src_record_from_text", "_src_turn_init",
    "_src_turn_key", "_src_turn_var", "_sse_done", "_sse_reasoning", "_sse_status_phase",
    "_strip_owui_scaffold", "_strip_think_tags", "_trace_id_var",
    "_turn_volatile_var", "_vram_checkpoint", "_worker_tools_surface_async",
    "_write_skill_md_fire", "classify_intent",
))

def configure(**deps) -> None:
    g = globals()
    if "_KERNEL" in deps and deps["_KERNEL"] is not None:
        deps["_KERNEL"].dispatcher._handlers["agent"] = _kernel_agent_handler
    for _k, _v in deps.items():
        if _k in _INJECTED:
            g[_k] = _v

def _pretty_name(n: str) -> str:
    """Display name for roster/credit emits -- strips the internal node:/a2a:
 namespacing so emits never show raw registry keys (
    'NO INTERNAL NAMES')."""
    s = str(n)
    for _pre in ("node:", "a2a:"):
        if s.startswith(_pre):
            return s[len(_pre):]
    return s

def _trim_sys_prefix(sys_prefix: list, lane: str) -> list:
    if lane not in SLOW_LANES or SLOW_LANE_BLOCK_CHARS <= 0:
        return sys_prefix
    _pin = _agent_contract()
    trimmed: list = []
    for m in sys_prefix:
        c = str(m.get("content", ""))
        if _pin and c == _pin:
            trimmed.append(m)
            continue
        if len(c) > SLOW_LANE_BLOCK_CHARS:
            c = (mios_tokenize.truncate_to_tokens(c, SLOW_LANE_BLOCK_CHARS // 4)
                 + "\n[...trimmed for the light lane...]")
        trimmed.append({**m, "content": c})
    return trimmed

_BUDGET_TOML = _toml_section("budget")

def _budget_num(env: str, key: str, default, cast=int):
    """env override -> mios.toml [budget].<key> -> literal default (preserves 0)."""
    return _cfg_num(_BUDGET_TOML, env, key, default, cast)

BUDGET_CONV_TOKEN_CEIL = _budget_num(
    "MIOS_BUDGET_CONV_TOKEN_CEIL", "conversation_token_ceil", 2_000_000)
BUDGET_AUTO_TOKEN_CEIL = _budget_num(
    "MIOS_BUDGET_AUTO_TOKEN_CEIL", "autonomous_token_ceil", 400_000)
BUDGET_AUTO_MAX_INFLIGHT = _budget_num(
    "MIOS_BUDGET_AUTO_MAX_INFLIGHT", "autonomous_max_inflight", 1)
BUDGET_WINDOW_S = _budget_num("MIOS_BUDGET_WINDOW_S", "window_s", 3600, float)
BUDGET_ENABLE = str(os.environ.get(
    "MIOS_BUDGET_ENABLE",
    str(_BUDGET_TOML.get("enable", "true")))).strip().lower() not in {"0", "false", "no"}

_BUDGET_LEDGER: "collections.OrderedDict" = collections.OrderedDict()
_BUDGET_LEDGER_MAX = int(os.environ.get("MIOS_BUDGET_LEDGER_MAX", "1024"))
BUDGET_PER_TURN_ESTIMATE = _budget_num(
    "MIOS_BUDGET_PER_TURN_ESTIMATE", "per_turn_estimate", 8192)
_BUDGET_AUTO_INFLIGHT: dict = {}
BUDGET_INFLIGHT_TTL_S = _budget_num(
    "MIOS_BUDGET_INFLIGHT_TTL_S", "inflight_ttl_s", 900, float)
_BUDGET_LOCK = asyncio.Lock()

def _budget_bucket(key: str) -> "collections.deque":
    dq = _BUDGET_LEDGER.get(key)
    if dq is None:
        dq = collections.deque()
        _BUDGET_LEDGER[key] = dq
        while len(_BUDGET_LEDGER) > max(16, _BUDGET_LEDGER_MAX):
            _BUDGET_LEDGER.popitem(last=False)
    else:
        _BUDGET_LEDGER.move_to_end(key)
    return dq

def _budget_window_total(key: str, now: float) -> int:
    """Sum tokens debited to `key` within the rolling window; ages out the rest."""
    dq = _BUDGET_LEDGER.get(key)
    if not dq:
        return 0
    cutoff = now - BUDGET_WINDOW_S
    while dq and dq[0][0] < cutoff:
        dq.popleft()
    return sum(t for _ts, t in dq)

def _budget_debit(key: str, tokens: int, now: Optional[float] = None) -> None:
    """Record `tokens` against `key`'s window ledger (best-effort, degrade-open)."""
    if not BUDGET_ENABLE or tokens <= 0:
        return
    try:
        _now = now if now is not None else time.monotonic()
        _budget_bucket(key).append((_now, int(tokens)))
    except Exception:  # noqa: BLE001 -- ledger is a backstop, never crashes a turn
        log.debug("budget debit failed for %s", key, exc_info=True)

def _budget_prune_inflight(now: float) -> None:
    """Drop in-flight autonomous tokens older than the TTL (crash/abandon safety;
    caller holds _BUDGET_LOCK)."""
    if not _BUDGET_AUTO_INFLIGHT:
        return
    cutoff = now - BUDGET_INFLIGHT_TTL_S
    for tok in [t for t, ts in _BUDGET_AUTO_INFLIGHT.items() if ts < cutoff]:
        _BUDGET_AUTO_INFLIGHT.pop(tok, None)

async def _budget_admit(conv_key: str, autonomous_source: Optional[str],
                        turn_token: Optional[str] = None) -> tuple:
    if not BUDGET_ENABLE:
        return True, ""
    try:
        now = time.monotonic()
        async with _BUDGET_LOCK:
            conv_used = _budget_window_total("conv:" + conv_key, now)
            if BUDGET_CONV_TOKEN_CEIL > 0 and conv_used >= BUDGET_CONV_TOKEN_CEIL:
                return False, ("conversation token budget exhausted "
                               f"({conv_used}/{BUDGET_CONV_TOKEN_CEIL} in "
                               f"{int(BUDGET_WINDOW_S)}s)")
            if autonomous_source:
                _budget_prune_inflight(now)
                auto_used = _budget_window_total("auto:" + autonomous_source, now)
                if (BUDGET_AUTO_TOKEN_CEIL > 0
                        and auto_used >= BUDGET_AUTO_TOKEN_CEIL):
                    return False, ("autonomous token budget exhausted "
                                   f"({auto_used}/{BUDGET_AUTO_TOKEN_CEIL} in "
                                   f"{int(BUDGET_WINDOW_S)}s)")
                if (BUDGET_AUTO_MAX_INFLIGHT > 0
                        and len(_BUDGET_AUTO_INFLIGHT) >= BUDGET_AUTO_MAX_INFLIGHT):
                    return False, ("autonomous concurrency limit reached "
                                   f"({len(_BUDGET_AUTO_INFLIGHT)}/"
                                   f"{BUDGET_AUTO_MAX_INFLIGHT} in flight)")
            _budget_debit("conv:" + conv_key, BUDGET_PER_TURN_ESTIMATE, now)
            if autonomous_source:
                _budget_debit("auto:" + autonomous_source,
                              BUDGET_PER_TURN_ESTIMATE, now)
                if turn_token:
                    _BUDGET_AUTO_INFLIGHT[turn_token] = now
        return True, ""
    except Exception:  # noqa: BLE001 -- degrade-open: never block a turn on a bug
        log.warning("budget admit check failed, degrading open", exc_info=True)
        return True, ""

async def _budget_release_inflight(turn_token: Optional[str]) -> None:
    if not turn_token:
        return
    try:
        async with _BUDGET_LOCK:
            _BUDGET_AUTO_INFLIGHT.pop(turn_token, None)
    except Exception:  # noqa: BLE001
        log.debug("budget inflight release failed for %s", turn_token, exc_info=True)

async def _plain_chat_complete(body: dict) -> Any:
    """Relay an explicitly tool-free request without planning or tool execution."""
    chat_id = f"chatcmpl-{uuid.uuid4().hex[:24]}"
    metadata = body.get("metadata") if isinstance(body.get("metadata"), dict) else {}
    autonomous = bool(metadata.get("mios_autonomous"))
    source = (str(metadata.get("mios_source") or metadata.get("rule_id")
                  or metadata.get("schedule_id") or metadata.get("cron_id") or "autonomous")
              if autonomous else None)
    turn_token = chat_id if source else None
    admitted, reason = await _budget_admit(_scratchpad_key(body, chat_id), source, turn_token)
    if not admitted:
        return JSONResponse(status_code=429, content={"error": {
            "message": reason, "type": "rate_limit_error", "code": "budget_exhausted"}})
    payload = dict(body)
    for key in ("tools", "tool_choice", "parallel_tool_calls", "mios_flags", "_allow_write", "num_ctx"):
        payload.pop(key, None)
    payload["tool_choice"] = "none"
    requested_model = body.get("model")
    # The front door advertises the configured agent identity, while the
    # inference lane serves BACKEND_MODEL. Other explicit model IDs stay exact.
    from mios_config import is_agent_alias
    agent_selected = not requested_model or is_agent_alias(requested_model, _toml_section)
    payload["model"] = BACKEND_MODEL if agent_selected else requested_model
    fallback_model = payload["model"]
    streaming = bool(payload.get("stream", False))
    payload["stream"] = streaming
    upstream = None
    stream_owned = False
    try:
        backend, selected_model = await _pick_inference_backend(
            BACKEND, BACKEND_MODEL,
            endpoint_env=("MIOS_AGENT_PIPE_BACKEND",),
            model_env=("MIOS_AGENT_PIPE_BACKEND_MODEL",),
            explicit_model=not agent_selected)
        if agent_selected:
            payload["model"] = selected_model
        headers = _inference_headers(backend)
        if not backend:
            raise ValueError("no inference backend is configured")
        payload = for_lane(payload, backend)
        client = await _get_client()
        url = f"{backend.rstrip('/')}/chat/completions"
        if not streaming:
            try:
                reply = await client.post(url, json=payload, headers=headers)
            except httpx.HTTPError:
                if backend.rstrip("/") == BACKEND.rstrip("/"):
                    raise
                reply = None
            if ((reply is None or reply.status_code >= 500)
                    and backend.rstrip("/") != BACKEND.rstrip("/")):
                # No tools or streamed output have run: one bounded CPU-floor retry is safe.
                fallback_payload = dict(payload, model=fallback_model)
                fallback_headers = _inference_headers(BACKEND)
                reply = await client.post(f"{BACKEND.rstrip('/')}/chat/completions",
                                          json=fallback_payload, headers=fallback_headers)
            data = reply.json()
            if isinstance(data, dict):
                data.pop("timings", None)
            return JSONResponse(content=data, status_code=reply.status_code)
        request = client.build_request("POST", url, json=payload, headers=headers)
        upstream = await client.send(request, stream=True)
        if upstream.status_code >= 400:
            await upstream.aread()
            return JSONResponse(content=upstream.json(), status_code=upstream.status_code)

        async def chunks():
            try:
                async for chunk in upstream.aiter_bytes():
                    yield chunk
            except Exception:
                log.exception("plain inference stream failed")
                yield ("data: " + json.dumps({"error": {
                    "message": "The inference backend stream failed",
                    "type": "server_error", "code": "inference_unavailable"}})
                    + "\n\ndata: [DONE]\n\n").encode()
            finally:
                try:
                    await upstream.aclose()
                finally:
                    await _budget_release_inflight(turn_token)

        stream_owned = True
        return StreamingResponse(chunks(), media_type="text/event-stream")
    except Exception:
        log.exception("plain inference relay failed")
        return JSONResponse(status_code=502, content={"error": {
            "message": "The configured inference backend is unavailable",
            "type": "server_error", "code": "inference_unavailable"}})
    finally:
        if not stream_owned:
            try:
                if upstream is not None:
                    await upstream.aclose()
            finally:
                await _budget_release_inflight(turn_token)


async def chat_completions_logic(request: Request) -> Any:
    from mios_sse import read_chat_request
    body, error = await read_chat_request(
        request, loads=_loads_lenient, ingress_key=_INGRESS_KEY,
        client_tools_passthrough=CLIENT_TOOLS_PASSTHROUGH, has_client_tools=_has_client_tools)
    if error is not None:
        return error
    streaming = bool(body.get("stream", False))
    store_response = body.get("store") is not False
    messages = body["messages"]
    # Explicit tool-free API requests do not enter the agent routing graph or
    # consume pending desktop approvals. The ingress middleware remains in force.
    _last_raw_user = ""
    for _m in reversed(messages):
        if isinstance(_m, dict) and _m.get("role") == "user":
            _c = _m.get("content")
            if isinstance(_c, str):
                _last_raw_user = _c
            break
    from mios_owui import is_owui_task_prompt as _is_owui_task_prompt
    _is_utility_task = (
        not _has_client_tools(body)
        and bool(_last_raw_user)
        and _is_owui_task_prompt(_last_raw_user)
    )
    _plain_tool_none = str(body.get("tool_choice") or "").strip().lower() == "none"
    if _plain_tool_none or _is_utility_task:
        if _INGRESS_KEY and not _plain_tool_none:
            authorization = request.headers.get("authorization") or ""
            credential = authorization.removeprefix("Bearer ").strip()
            from mios_pipe.access.authn import _check_inbound_principal
            if credential != _INGRESS_KEY and not _check_inbound_principal(credential):
                return JSONResponse(status_code=401, content={"error": {
                    "message": "unauthorized", "type": "invalid_request_error"}})
        _record_active.set(False)
        _replay_active.set(False)
        if _is_utility_task:
            log.info("OWUI background utility task detected -> direct plain inference")
            body = dict(body)
            body.setdefault("chat_template_kwargs", {"enable_thinking": False})
        return await _plain_chat_complete(body)

    gateway_cfg = _toml_section("gateway") or {}
    meta = body.get("metadata") or {}
    session_id = str(meta.get("chat_id") or meta.get("session_id") or "")
    session_replay_opt_in = store_response and (
        bool(request.headers.get("x-mios-session-replay")) or
        bool(meta.get("session_replay")) or
        bool(gateway_cfg.get("session_replay", False))
    )

    if session_replay_opt_in and session_id:
        history = await _get_gateway_session(session_id)
        if history:
            if len(history) < len(messages):
                messages = history + messages[len(history):]
            body["messages"] = messages

    if isinstance(messages, list):
        filtered_messages = []
        for m in messages:
            if isinstance(m, dict) and m.get("role") in ("system", "developer"):
                content = str(m.get("content") or "")
                if ("# MiOS Grounding / Knowledge Base" in content
                        or "Operate under `/MiOS.md`." in content
                        or "You are the MiOS local agent." in content):
                    log.info("Stripped duplicate/canonical client system prompt from request messages")
                    continue
            filtered_messages.append(m)
        messages = filtered_messages
        body["messages"] = messages

    last_user_text = _extract_last_user_text(messages)
    _clean_user = _strip_owui_scaffold(last_user_text)
    if _clean_user != last_user_text:
        log.info("un-templated OWUI task scaffold: %d -> %d chars",
                 len(last_user_text), len(_clean_user))
        for _i in range(len(messages) - 1, -1, -1):
            _m = messages[_i]
            if isinstance(_m, dict) and _m.get("role") == "user" \
                    and isinstance(_m.get("content"), str):
                messages[_i] = {**_m, "content": _clean_user}
                break
        last_user_text = _clean_user
    model = body.get("model") or BACKEND_MODEL
    chat_id = f"chatcmpl-{uuid.uuid4().hex[:24]}"
    # Clients without metadata.chat_id (Hermes TUI, Open WebUI direct) still get a
    # stable per-conversation key, so an ask-to-run approval survives to the "yes".
    _conv_key_var.set(_scratchpad_key(
        body, _toolcat.conversation_key(body, request.headers) or chat_id))
    await _scratchpad_rehydrate(_conv_key_var.get())

    _record_active.set(False)
    _replay_active.set(False)
    _replay_llm_queue.set([])
    _replay_tool_queue.set([])

    obs_cfg = _toml_section("observability") or {}
    record_mode = store_response and bool(obs_cfg.get("record_mode", False))
    replay_mode = bool(obs_cfg.get("replay_mode", False)) or bool(request.headers.get("x-mios-replay"))
    replay_sess_id = request.headers.get("x-mios-replay-session") or _conv_key_var.get()

    if replay_mode:
        try:
            from mios_pg import execute as pg_execute
            rows = await pg_execute(
                "SELECT kind, meta FROM session "
                "WHERE owui_chat_id = %s AND (kind = 'llm_io' OR kind = 'tool_io') "
                "ORDER BY chain_seq ASC",
                (replay_sess_id,),
                fetch=True
            )
            llm_q = [r for r in (rows or []) if r.get("kind") == "llm_io"]
            tool_q = [r for r in (rows or []) if r.get("kind") == "tool_io"]
            _replay_llm_queue.set(llm_q)
            _replay_tool_queue.set(tool_q)
            _replay_active.set(True)
            log.info("Replay mode active: loaded %d LLM responses, %d tool responses for session %s",
                     len(llm_q), len(tool_q), replay_sess_id)

            h = hashlib.md5(replay_sess_id.encode("utf-8"), usedforsecurity=False).hexdigest()
            seed = int(h, 16) % (2**32)
            random.seed(seed)
            try:
                import numpy as np
                np.random.seed(seed)
            except ImportError:
                pass
            log.info("Deterministic stochasticity seeded: %d", seed)
        except Exception as e:
            log.warning("Failed to initialize replay mode: %s", e)
    elif record_mode:
        _record_active.set(True)
        log.info("Record mode active for session: %s", _conv_key_var.get())

    if store_response and LETTA_MEMORY_BACKEND and _LETTA_CLIENT:
        try:
            import mios_tokenize
            _tok_count = mios_tokenize.count_messages(messages, tools=body.get("tools"))
            _letta_ctx_limit = 8000
            _fill = _tok_count / _letta_ctx_limit
            _session_id = _conv_key_var.get() or "default"
            if _fill >= 1.0:
                log.info("Letta context fill >= 100%% (%d tokens), triggering oldest context message flush", _tok_count)
                await _LETTA_CLIENT.sync_to_pg(_session_id, lambda table, fields: _db_fire(_db_post(_db_create(table, fields, now_fields=("ts",)))))
                await _LETTA_CLIENT.flush_oldest(_session_id)
            elif _fill >= 0.7:
                log.info("Letta context fill >= 70%% (%d tokens), triggering native summarization loop", _tok_count)
                await _LETTA_CLIENT.trigger_compaction(_session_id)
        except Exception as _letta_err:
            log.warning("Letta memory context threshold logic failed: %s", _letta_err)
    elif store_response:
        try:
            import mios_tokenize
            import os
            memory_cfg = _toml_section("memory") or {}
            messages = _cap_tool_outputs(messages)
            body["messages"] = messages
            n_ctx = max(int(os.environ.get("MIOS_MEMORY_N_CTX") or memory_cfg.get("n_ctx", 24576)), 24576 if body.get("tools") else 8000)
            compaction_interval = int(os.environ.get("MIOS_MEMORY_COMPACTION_INTERVAL") or memory_cfg.get("compaction_interval", 20))
            tool_result_ttl_turns = int(os.environ.get("MIOS_MEMORY_TOOL_RESULT_TTL_TURNS") or memory_cfg.get("tool_result_ttl_turns", 5))
            compaction_threshold_pct = float(os.environ.get("MIOS_MEMORY_COMPACTION_THRESHOLD_PCT") or memory_cfg.get("compaction_threshold_pct", 80)) / 100.0

            session_id = _conv_key_var.get() or "default"
            total_turns = sum(1 for m in messages if m.get("role") == "assistant")
            user_turns = sum(1 for m in messages if m.get("role") == "user")
            if total_turns >= compaction_interval:
                messages = _drop_stale_tool_results(messages, tool_result_ttl_turns)
                body["messages"] = messages

            tok_count = mios_tokenize.count_messages(messages, tools=body.get("tools"))
            fill = tok_count / n_ctx

            if user_turns >= 2 and fill >= compaction_threshold_pct:
                log.info("Native context fill >= %d%% (%d/%d tokens). Evicting oldest turns and summarizing.", int(compaction_threshold_pct * 100), tok_count, n_ctx)

                import mios_compact
                budget = int(n_ctx * 0.5)
                plan = mios_compact.plan_compaction(messages, budget=budget, keep_recent=_safe_keep_recent(messages, 4), keep_system=True)

                if plan.needed and plan.to_summarize:
                    summary = await _summarize_evicted_messages(plan.to_summarize)

                    if _scratchpad_for is not None:
                        _scratchpad_for(session_id).appendleft({
                            "ts": time.time(),
                            "agent": "system-summary",
                            "lane": "",
                            "phase": "",
                            "note": f"Recursive summary of evicted conversation history: {summary}",
                        })

                    if SCRATCHPAD_PERSIST and _db_write is not None:
                        try:
                            _db_write("scratch", {
                                "chat_id": session_id,
                                "agent": "system-summary",
                                "lane": "",
                                "phase": "",
                                "note": f"Recursive summary of evicted conversation history: {summary}",
                            }, now_fields=("ts",))
                        except Exception:
                            pass

                    emb_val = None
                    try:
                        if _embed_one is not None:
                            emb_val = await _embed_one(f"Summary of evicted conversation history: {summary}")
                    except Exception:
                        pass

                    fields = {
                        "fact": f"Summary of evicted conversation history: {summary}",
                        "scope": f"conversation:{session_id}",
                        "mem_key": f"archived-{time.time()}",
                        "source": "system",
                        "owner_user": _turn_tenant() if _turn_tenant else None,
                    }
                    if emb_val:
                        fields["emb"] = emb_val
                        fields["emb_model"] = EMB_MODEL
                        fields["emb_version"] = EMB_VERSION

                    if _db_write is not None:
                        try:
                            _db_write("agent_memory", fields)
                        except Exception:
                            pass

                    new_messages = []
                    system_msgs = [m for m in plan.to_keep if m.get("role") in ("system", "developer")]
                    other_msgs = [m for m in plan.to_keep if m.get("role") not in ("system", "developer")]

                    new_messages.extend(system_msgs)
                    new_messages.append({
                        "role": "system",
                        "content": f"System checkpoint -- recursive summary of evicted conversation history:\n{summary}"
                    })
                    new_messages.extend(other_msgs)

                    tokens_before = tok_count
                    messages = new_messages
                    body["messages"] = messages
                    tokens_after = mios_tokenize.count_messages(messages, tools=body.get("tools"))

                    if _db_write is not None:
                        try:
                            _db_write("event", {
                                "source": "agent-pipe",
                                "kind": "context_compaction",
                                "severity": "info",
                                "summary": f"Context compacted: {tokens_before} -> {tokens_after} tokens",
                                "payload": {
                                    "tokens_before": tokens_before,
                                    "tokens_after": tokens_after,
                                    "session_id": session_id
                                }
                            }, now_fields=("ts",))
                        except Exception:
                            pass

            elif user_turns >= 2 and fill >= 0.7:
                log.info("Native context fill >= 70%% (%d/%d tokens). Warning agent.", tok_count, n_ctx)
                if _db_write is not None:
                    try:
                        _db_write("event", {
                            "source": "agent-pipe",
                            "kind": "context_warning",
                            "severity": "medium",
                            "summary": f"Context fill warning: {tok_count} tokens is >= 70% of budget {n_ctx}",
                            "payload": {
                                "tokens": tok_count,
                                "budget": n_ctx,
                                "session_id": session_id
                            }
                        }, now_fields=("ts",))
                    except Exception:
                        pass

                messages.append({
                    "role": "system",
                    "content": f"WARNING: Conversation context is at {int(fill*100)}% capacity ({tok_count}/{n_ctx} tokens). Please use memory_append or memory_replace to save important information before it is evicted."
                })
        except Exception as _mem_err:
            log.warning("Native memory context threshold logic failed: %s", _mem_err)
    try:
        _atr = await _maybe_run_pending_approval(
            last_user_text, _conv_key_var.get(),
            chat_id=chat_id, model=model, streaming=streaming)
        if _atr is not None:
            return _atr
    except Exception as _atre:  # noqa: BLE001 -- never break the turn on the approval path
        log.debug("ask-to-run approval check skipped: %s", _atre)
    _sources_var.set([])
    _inbound_trace = (request.headers.get("x-mios-trace") or "").strip()
    _trace_id_var.set(_inbound_trace or mios_trace.new_trace_id())
    _span_id_var.set("")
    _seed_hop_from_headers(request.headers.get(_HOP_HEADER),
                           request.headers.get(_VIA_HEADER))
    _incoming_turn = request.headers.get(_SRC_TURN_HEADER)
    if _incoming_turn:
        _src_turn_var.set(_incoming_turn)
    else:
        _src_turn_var.set(_src_turn_key())
        _src_turn_init()
    _client_env_var.set(_client_env(body, request.headers))
    _rok_hdr = (request.headers.get("x-mios-reasoning-ok") or "").strip().lower()
    _reasoning_ok = None if not _rok_hdr else (_rok_hdr not in {"false", "0", "no"})
    _mflags = body.get("mios_flags")
    _mflags = _mflags if isinstance(_mflags, dict) else {}
    _force_council = bool(_mflags.get("force_council"))
    _force_delegate = _mflags.get("force_delegate") or None
    _force_tool = bool(_mflags.get("force_tool"))
    if _mflags:
        log.info("swarm flags: council=%s delegate=%s tool=%s",
                 _force_council, _force_delegate, _force_tool)
    _meta_top = body.get("metadata") if isinstance(body.get("metadata"), dict) else {}
    _autonomous = bool(_meta_top.get("mios_autonomous"))
    _autonomous_source = None
    if _autonomous:
        _autonomous_source = str(
            _meta_top.get("mios_source") or _meta_top.get("rule_id")
            or _meta_top.get("schedule_id") or _meta_top.get("cron_id")
            or "autonomous")
        log.info("AUTONOMOUS turn (source=%s) -> bounded (no wide research fan-out on either path)",
                 _autonomous_source)

    from mios_pipe.routing.agent_call import _autonomous_var, _autonomous_source_var
    _autonomous_var.set(_autonomous)
    _autonomous_source_var.set(_autonomous_source)
    _persona_system = "\n\n".join(
        str(m.get("content") or "").strip()
        for m in messages
        if isinstance(m, dict) and m.get("role") in ("system", "developer")
        and str(m.get("content") or "").strip()
    )[:2000]

    if VISION_ENABLE and _messages_have_image(messages):
        log.info("vision: image turn -> %s", VISION_MODEL)
        return await _vision_complete(body, streaming, chat_id, model)

    _client_tools_turn = CLIENT_TOOLS_PASSTHROUGH and _has_client_tools(body)
    if _client_tools_turn:
        log.info("client-tools passthrough: %d tool(s) -> %s (%s)",
                 len(body.get("tools") or []), _TOOL_BACKEND_MODEL, _TOOL_BACKEND)
        return await _client_tools_complete(body, streaming, chat_id, model)

    session_id: Optional[str] = None
    try:
        resp = await _db_post(_db_create(
            "session",
            {"platform": "mios-agent-pipe",
             "model": model},
            now_fields=("started_at",),
            extra="RETURN id",
            passport_sign=False,
        ))
        if isinstance(resp, list) and resp:
            last = resp[-1] or {}
            rows = last.get("result") or []
            if isinstance(rows, list) and rows:
                rid = rows[0].get("id")
                if rid:
                    session_id = str(rid)
    except Exception as e:
        log.debug("session open failed: %s", e)

    if streaming:
        outer_ctx = locals().copy()
        async def _stream_refine_and_dispatch() -> AsyncGenerator[bytes, None]:
            refined = {}  # the model decides while it answers, from what its tools do
            await _vram_checkpoint()
            try:
                _turn_priority = float(_sched_priority(refined).get("score", 5.0))
            except Exception:
                _turn_priority = 5.0

            if _autonomous:
                _turn_priority = min(_turn_priority, AUTONOMOUS_PRIORITY)

            try:
                await mios_preempt.turn_boundary(task_id=str(chat_id), priority=_turn_priority)
            except Exception:
                pass

            if mios_preempt.QUEUE_ENABLE:
                try:
                    mios_preempt._TURN_QUEUE.enqueue(str(chat_id), _turn_priority)
                    mios_preempt._TURN_QUEUE.dispatch()
                except Exception:
                    pass

            _budget_turn_token = (chat_id if (_autonomous and _autonomous_source) else None)
            _budget_ok, _budget_reason = await _budget_admit(
                _scratchpad_key(body, chat_id), _autonomous_source, _budget_turn_token)
            if not _budget_ok:
                log.warning("budget HARD-HALT: %s", _budget_reason)
                _halt_msg = (
                    "I'm pausing here: this conversation has reached its aggregate "
                    "compute budget for now (" + _budget_reason + "). Please try again "
                    "shortly, or rephrase as a single focused request.")
                async for _ab in _stream_answer(_halt_msg, chat_id=chat_id, model=model):
                    yield _ab
                yield _sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                yield _sse_done()
                return

            if _KERNEL:
                _kdec = _KERNEL.router.route(refined)
                log.info("kernel dispatch (stream): routing mode=%s", _kdec.mode)

                ctx_copy = outer_ctx.copy()
                ctx_copy.update({
                    "refined": refined,
                    "_turn_priority": _turn_priority,
                    "_budget_turn_token": _budget_turn_token,
                })
                try:
                    res = await _KERNEL.dispatcher.run(_kdec, **ctx_copy)
                    if isinstance(res, StreamingResponse):
                        async for chunk in res.body_iterator:
                            yield chunk
                    else:
                        payload = json.loads(bytes(res.body).decode("utf-8"))
                        if isinstance(payload.get("error"), dict):
                            yield ("data: " + json.dumps({"error": payload["error"]}) + "\n\n").encode("utf-8")
                        else:
                            _content = payload["choices"][0]["message"]["content"]
                            yield _sse_chunk(_content, chat_id=chat_id, model=model)
                            yield _sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                        yield _sse_done()
                except Exception as _run_err:
                    log.warning("streaming dispatcher execution failed: %s", _run_err)
                    yield ("data: " + json.dumps({"error": {
                        "type": "server_error", "code": "dispatch_failed",
                        "message": "Agent dispatch failed"}}) + "\n\n").encode("utf-8")
                    yield _sse_done()
                finally:
                    await _budget_release_inflight(_budget_turn_token)
            else:
                yield _sse_chunk("Error: Kernel not configured", chat_id=chat_id, model=model)
                yield _sse_done()

        _res_stream = StreamingResponse(_stream_refine_and_dispatch(), media_type="text/event-stream")
        if session_replay_opt_in and session_id:
            original_iterator = _res_stream.body_iterator
            async def _session_saving_iterator():
                assistant_reply = []
                async for chunk in original_iterator:
                    yield chunk
                    try:
                        chunk_str = chunk.decode("utf-8", errors="replace")
                        for line in chunk_str.splitlines():
                            if line.startswith("data: "):
                                data_str = line[6:].strip()
                                if data_str and data_str != "[DONE]":
                                    data_json = json.loads(data_str)
                                    choices = data_json.get("choices")
                                    if choices and isinstance(choices, list):
                                        delta = choices[0].get("delta")
                                        if delta and "content" in delta:
                                            assistant_reply.append(delta["content"])
                                        elif "message" in choices[0]:
                                            content = choices[0]["message"].get("content")
                                            if content:
                                                assistant_reply.append(content)
                    except Exception:
                        pass
                if assistant_reply:
                    reply_str = "".join(assistant_reply)
                    save_history = list(messages)
                    save_history.append({"role": "assistant", "content": reply_str})
                    await _save_gateway_session(session_id, save_history)
            _res_stream.body_iterator = _session_saving_iterator()
        return _res_stream

    refined = {}  # the model decides while it answers, from what its tools do
    if not _incoming_turn:
        await _vram_checkpoint()
    try:
        _turn_priority = float(_sched_priority(refined).get("score", 5.0))
    except Exception:  # noqa: BLE001
        _turn_priority = 5.0
    if _autonomous:
        _turn_priority = min(_turn_priority, AUTONOMOUS_PRIORITY)
        log.info("autonomous turn priority clamped to %.2f (foreground preempts)",
                 _turn_priority)

    try:
        await mios_preempt.turn_boundary(task_id=str(chat_id), priority=_turn_priority)
    except Exception:  # noqa: BLE001 -- degrade-open: a seam failure never breaks a turn
        pass

    if mios_preempt.QUEUE_ENABLE:
        try:
            mios_preempt._TURN_QUEUE.enqueue(str(chat_id), _turn_priority)
            mios_preempt._TURN_QUEUE.dispatch()
        except Exception:  # noqa: BLE001 -- degrade-open: the queue never breaks a turn
            pass

    _budget_turn_token = (chat_id if (_autonomous and _autonomous_source) else None)
    _budget_ok, _budget_reason = await _budget_admit(
        _scratchpad_key(body, chat_id), _autonomous_source, _budget_turn_token)
    if not _budget_ok:
        log.warning("budget HARD-HALT: %s (chat=%s autonomous=%s)",
                    _budget_reason, chat_id, _autonomous)
        _halt_msg = (
            "I'm pausing here: this conversation has reached its aggregate "
            "compute budget for now (" + _budget_reason + "). Please try again "
            "shortly, or rephrase as a single focused request.")
        return JSONResponse(content={
            "id": chat_id, "object": "chat.completion",
            "created": int(time.time()), "model": model,
            "choices": [{"index": 0,
                         "message": {"role": "assistant", "content": _halt_msg},
                         "finish_reason": "stop"}],
        })

    if _KERNEL:
        _kdec = _KERNEL.router.route(refined)
        log.info("kernel dispatch: routing mode=%s", _kdec.mode)
        ctx = locals().copy()
        try:
            res = await _KERNEL.dispatcher.run(_kdec, **ctx)
            if session_replay_opt_in and session_id and isinstance(res, JSONResponse):
                try:
                    res_body = json.loads(res.body.decode("utf-8"))
                    reply_content = res_body["choices"][0]["message"]["content"]
                    save_history = list(messages)
                    save_history.append({"role": "assistant", "content": reply_content})
                    await _save_gateway_session(session_id, save_history)
                except Exception as e:
                    log.warning("failed to save JSON response to session %s: %s", session_id, e)
            return res
        finally:
            await _budget_release_inflight(_budget_turn_token)
    raise RuntimeError("Kernel not configured")

async def responses_api_logic(request: Request) -> Any:
    try:
        body_bytes = await request.body()
        if not body_bytes:
            body = {}
        else:
            raw_text = body_bytes.decode("utf-8", errors="replace")
            body = _loads_lenient(raw_text)
            if body is None or not isinstance(body, dict):
                raise ValueError("invalid JSON body")
    except Exception:
        return JSONResponse(content={"error": {"message": "invalid JSON body",
                            "type": "invalid_request_error"}}, status_code=400)

    model = body.get("model") or BACKEND_MODEL
    inp = body.get("input")
    msgs: list = []
    if body.get("instructions"):
        msgs.append({"role": "system", "content": str(body["instructions"])})

    def invalid_input(message):
        return JSONResponse(status_code=400, content={"error": {
            "message": message, "type": "invalid_request_error", "param": "input"}})

    def message_content(content, *, tool_output=False):
        if isinstance(content, str):
            return content
        if not isinstance(content, list):
            raise ValueError("message content must be a string or a list")
        parts = []
        for part in content:
            if not isinstance(part, dict):
                raise ValueError("message content parts must be objects")
            kind = part.get("type")
            if kind in ("input_text", "output_text", "text"):
                if not isinstance(part.get("text"), str):
                    raise ValueError("text content must be a string")
                parts.append({"type": "text", "text": part["text"]})
            elif kind == "input_image" or (tool_output and kind == "image_url"):
                image = part.get("image_url")
                # Open WebUI retains Chat-format content in function outputs.
                url = image.get("url") if isinstance(image, dict) and tool_output else image
                detail = (image.get("detail", "auto") if isinstance(image, dict) and tool_output
                          else part.get("detail", "auto"))
                if (not isinstance(url, str) or not url.strip() or part.get("file_id")
                        or detail not in ("auto", "low", "high")):
                    raise ValueError("input_image requires an image_url and a valid detail")
                parts.append({"type": "image_url", "image_url": {"url": url, "detail": detail}})
            else:
                # File/audio and future standard input kinds require an
                # explicit adapter; never silently discard them.
                raise ValueError("unsupported message content type")
        return (parts if any(part["type"] == "image_url" for part in parts)
                else "".join(part["text"] for part in parts))

    def append_call(call):
        # Responses puts parallel calls in adjacent input items. Chat expects
        # their outputs after ONE assistant turn containing all those calls.
        if (msgs and msgs[-1].get("role") == "assistant"
                and msgs[-1].get("tool_calls") and msgs[-1].get("content") is None):
            msgs[-1]["tool_calls"].append(call)
        else:
            msgs.append({"role": "assistant", "content": None, "tool_calls": [call]})

    if isinstance(inp, str):
        if inp.strip():
            msgs.append({"role": "user", "content": inp})
    elif isinstance(inp, list):
        for it in inp:
            if not isinstance(it, dict):
                return invalid_input("input items must be objects")
            itype = it.get("type")
            if itype in ("function_call", "custom_tool_call"):
                cid = it.get("call_id") or it.get("id") or f"call_{uuid.uuid4().hex[:12]}"
                if itype == "custom_tool_call":
                    value = it.get("input")
                    if not isinstance(value, str):
                        return JSONResponse(status_code=400, content={"error": {
                            "message": "custom tool history input must be a string",
                            "type": "invalid_request_error", "param": "input"}})
                    call = {"id": cid, "type": "custom", "custom": {
                        "name": it.get("name") or "", "input": value}}
                else:
                    raw_args = it.get("arguments")
                    fn_args = raw_args if isinstance(raw_args, str) else json.dumps(raw_args or {})
                    call = {"id": cid, "type": "function", "function": {
                        "name": it.get("name") or "", "arguments": fn_args}}
                if "namespace" in it:
                    call["namespace"] = it["namespace"]
                append_call(call)
            elif itype in ("function_call_output", "custom_tool_call_output"):
                cid = it.get("call_id") or it.get("id") or ""
                out = it.get("output", "")
                if isinstance(out, list):
                    try:
                        out = message_content(out, tool_output=True)
                    except ValueError as error:
                        return invalid_input(str(error))
                elif not isinstance(out, str):
                    out = json.dumps(out)
                msgs.append({"role": "tool", "tool_call_id": cid, "content": out})
            elif itype == "reasoning":
                # Responses clients replay output items as input. A reasoning
                # item has no speaker role; it must never become a new user
                # instruction when adapting that history to Chat Completions.
                continue
            else:
                if itype not in (None, "message"):
                    return JSONResponse(status_code=400, content={"error": {
                        "message": "unsupported input item type",
                        "type": "invalid_request_error", "param": "input"}})
                role = it.get("role") or "user"
                if role not in ("user", "assistant", "system", "developer"):
                    return invalid_input("unsupported message role")
                c = it.get("content")
                if isinstance(c, list):
                    try:
                        c = message_content(c)
                    except ValueError as error:
                        return invalid_input(str(error))
                elif not isinstance(c, str):
                    return invalid_input("message content must be a string or a list")
                msgs.append({"role": role, "content": c})
    elif inp is not None:
        return invalid_input("input must be a string or a list")

    if not msgs:
        return JSONResponse(content={"error": {"message": "you must provide 'input'",
            "type": "invalid_request_error", "param": "input", "code": None}},
            status_code=400)

    translated_tools = []
    for t in (body.get("tools") or []):
        if not isinstance(t, dict):
            continue
        if t.get("type") == "function":
            if "function" in t and isinstance(t["function"], dict):
                translated_tools.append(t)
            else:
                translated_tools.append({
                    "type": "function",
                    "function": {
                        "name": t.get("name") or "",
                        "description": t.get("description") or "",
                        "parameters": t.get("parameters") or {},
                        **({"strict": t["strict"]} if "strict" in t else {}),
                    }
                })
        else:
            translated_tools.append(t)

    cc_payload: dict = {"model": model, "messages": msgs, "stream": False}
    if translated_tools:
        cc_payload["tools"] = translated_tools
    if body.get("tool_choice"):
        choice = body["tool_choice"]
        if isinstance(choice, dict) and choice.get("type") == "function":
            choice = {"type": "function", "function": {
                "name": choice.get("name") or (choice.get("function") or {}).get("name") or "",
                **({"namespace": choice["namespace"]} if "namespace" in choice else {}),
                **({"namespace": choice["function"]["namespace"]}
                   if isinstance(choice.get("function"), dict) and "namespace" in choice["function"] else {})}}
        cc_payload["tool_choice"] = choice

    if "store" in body:
        cc_payload["store"] = body["store"]
    if body.get("max_output_tokens") is not None:
        cc_payload["max_tokens"] = body["max_output_tokens"]
    for key in ("temperature", "top_p", "parallel_tool_calls", "stop", "chat_template_kwargs"):
        if key in body:
            cc_payload[key] = body[key]

    streaming = bool(body.get("stream", False))
    _port = os.environ.get("MIOS_PORTS_AGENT_PIPE", "8700")
    headers = {"Content-Type": "application/json"}
    authorization = request.headers.get("authorization")
    if authorization:
        headers["Authorization"] = authorization

    def response_usage(usage):
        normalized = _normalize_usage(usage or {})
        return {
            "input_tokens": normalized.get("input_tokens", normalized.get("prompt_tokens", 0)),
            "output_tokens": normalized.get("output_tokens", normalized.get("completion_tokens", 0)),
            "total_tokens": normalized.get("total_tokens", 0),
            "input_tokens_details": {
                "cached_tokens": (usage.get("prompt_tokens_details") or {}).get("cached_tokens", 0),
                "cache_write_tokens": (usage.get("prompt_tokens_details") or {}).get("cache_write_tokens", 0),
            },
            "output_tokens_details": {"reasoning_tokens": (usage.get("completion_tokens_details") or {}).get("reasoning_tokens", 0)},
        }

    def valid_usage(value):
        if not isinstance(value, dict):
            return False
        for key in ("prompt_tokens", "completion_tokens", "total_tokens"):
            if value.get(key) is not None and (type(value[key]) is not int or value[key] < 0):
                return False
        for key, field in (("prompt_tokens_details", "cached_tokens"),
                           ("completion_tokens_details", "reasoning_tokens")):
            detail = value.get(key)
            if detail is not None and (not isinstance(detail, dict)
                    or (field in detail and (type(detail[field]) is not int or detail[field] < 0))):
                return False
        return True

    async def complete():
        try:
            async with httpx.AsyncClient(timeout=300.0) as client:
                reply = await client.post(f"http://127.0.0.1:{_port}/v1/chat/completions",
                                          json=cc_payload, headers=headers)
            if getattr(reply, "status_code", 200) >= 400:
                try:
                    error = reply.json().get("error")
                    if not isinstance(error, dict):
                        raise ValueError("invalid error envelope")
                except Exception:
                    error = {"message": "The response backend rejected the request", "type": "api_error"}
                return reply.status_code, error, None
            completion = reply.json()
            choices = completion.get("choices") or []
            message = choices[0].get("message") if choices else None
            incomplete = choices and choices[0].get("finish_reason") in {"length", "content_filter"}
            if not isinstance(message, dict) or not (
                (isinstance(message.get("content"), str) and message["content"].strip())
                or message.get("tool_calls") or incomplete
            ):
                return 503, {"message": "The configured inference backend returned no output",
                             "type": "server_error", "code": "inference_unavailable"}, None
            if message.get("content") is not None and not isinstance(message["content"], str):
                return 502, {"message": "The inference backend returned malformed text content",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            usage = completion.get("usage")
            if usage is not None and not valid_usage(usage):
                return 502, {"message": "The inference backend returned malformed token usage",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            calls = message.get("tool_calls") or []
            if not isinstance(calls, list) or any(
                not isinstance(call, dict)
                or (call.get("id") is not None and not isinstance(call["id"], str))
                or call.get("type", "function") not in ("function", "custom")
                or not isinstance(call.get(call.get("type", "function")), dict)
                or not isinstance(call[call.get("type", "function")].get("name"), str)
                or not call[call.get("type", "function")]["name"].strip()
                or (call.get("type") == "custom" and not isinstance(call["custom"].get("input"), str))
                for call in calls
            ):
                return 502, {"message": "The inference backend returned malformed tool calls",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            return 200, None, completion
        except Exception:
            log.exception("responses relay backend failed")
            return 502, {"message": "The response backend is unavailable",
                         "type": "server_error", "code": "inference_unavailable"}, None

    def completion_status(completion):
        reason = completion["choices"][0].get("finish_reason")
        if reason == "length":
            return "incomplete", "max_output_tokens"
        if reason == "content_filter":
            return "incomplete", "content_filter"
        return "completed", None

    def output_items(completion):
        message = completion["choices"][0]["message"]
        answer = message.get("content") or ""
        items = []
        status, _ = completion_status(completion)
        reasoning = message.get("reasoning_content") or message.get("reasoning")
        if isinstance(reasoning, str) and reasoning:
            items.append({"type": "reasoning", "id": "rs_" + uuid.uuid4().hex[:24],
                          "status": status,
                          "summary": [{"type": "summary_text", "text": reasoning}]})
        if answer:
            items.append({
                "type": "message", "id": "msg_" + uuid.uuid4().hex[:24],
                "status": status, "role": "assistant",
                "content": [{"type": "output_text", "text": answer, "annotations": []}],
            })
        for call in message.get("tool_calls") or []:
            custom = call.get("type") == "custom"
            payload = call["custom"] if custom else call["function"]
            value = payload["input"] if custom else payload.get("arguments") or "{}"
            if not isinstance(value, str):
                value = json.dumps(value)
            items.append({
                "type": "custom_tool_call" if custom else "function_call",
                "id": ("ctc_" if custom else "fc_") + uuid.uuid4().hex[:24],
                "status": status, "call_id": call.get("id") or "call_" + uuid.uuid4().hex[:12],
                "name": payload["name"], "input" if custom else "arguments": value,
                **({"namespace": call["namespace"]} if "namespace" in call else {}),
            })
        return answer, items

    resp_id = "resp_" + uuid.uuid4().hex[:24]
    created_at = int(time.time())

    response_tools = []
    for tool in body.get("tools") or []:
        if not isinstance(tool, dict):
            continue
        if tool.get("type") == "function":
            tool = {"type": "function", **(tool.get("function") or tool)}
            tool.setdefault("strict", False)
        response_tools.append(tool)

    response_choice = body.get("tool_choice") or "auto"
    if (isinstance(response_choice, dict) and response_choice.get("type") == "function"
            and isinstance(response_choice.get("function"), dict)):
        response_choice = {"type": "function", "name": response_choice["function"].get("name") or "",
                           **({"namespace": response_choice["function"]["namespace"]}
                              if "namespace" in response_choice["function"] else {})}

    def envelope(status, output=None, usage=None, error=None, incomplete_reason=None):
        # ResponseError has its own wire schema, distinct from an HTTP error.
        failure = {"code": "server_error", "message": error["message"]} if error else None
        return {"id": resp_id, "object": "response", "created_at": created_at,
                "model": model, "status": status, "output": output or [],
                "usage": usage, "error": failure,
                "incomplete_details": {"reason": incomplete_reason} if incomplete_reason else None,
                "parallel_tool_calls": body.get("parallel_tool_calls", True),
                "tool_choice": response_choice, "tools": response_tools}

    if not streaming:
        status, error, completion = await complete()
        if error:
            return JSONResponse(status_code=status, content={"error": error})
        answer, items = output_items(completion)
        status, reason = completion_status(completion)
        response = envelope(status, items, response_usage(completion.get("usage") or {}),
                            incomplete_reason=reason)
        response["output_text"] = answer
        return JSONResponse(content=response)

    async def stream_events() -> AsyncGenerator[bytes, None]:
        sequence = 0

        def event(kind, **payload):
            nonlocal sequence
            data = {"type": kind, "sequence_number": sequence, **payload}
            sequence += 1
            return f"event: {kind}\ndata: {json.dumps(data)}\n\n".encode("utf-8")

        yield event("response.created", response=envelope("in_progress"))
        yield event("response.in_progress", response=envelope("in_progress"))
        # Consume upstream SSE directly. Awaiting a non-streaming completion
        # here hid every council token and serialized the entire response.
        # Iteration provides backpressure; closing this generator also closes
        # the HTTP stream, including while upstream is waiting for inference.
        rows = []
        reasoning_rows = {}
        participant_closed = set()
        participant_sequences = {}
        tool_rows = {}
        text_row = None
        finish_reason = None
        usage = {}
        error = None

        def add_item(item):
            row = {"item": item, "index": len(rows), "closed": False}
            rows.append(row)
            return row

        def location(row):
            return {"item_id": row["item"]["id"], "output_index": row["index"]}

        def close_row(row, status="completed"):
            if row["closed"]:
                return
            row["closed"] = True
            item = row["item"]
            item["status"] = status
            loc = location(row)
            if item["type"] == "reasoning":
                part = item["summary"][0]
                yield event("response.reasoning_summary_text.done", **loc,
                            summary_index=0, text=part["text"])
                yield event("response.reasoning_summary_part.done", **loc,
                            summary_index=0, part=part)
            elif item["type"] == "message":
                part = item["content"][0]
                yield event("response.output_text.done", **loc,
                            content_index=0, text=part["text"], logprobs=[])
                yield event("response.content_part.done", **loc, content_index=0, part=part)
            elif item["type"] == "custom_tool_call":
                yield event("response.custom_tool_call_input.done", **loc, input=item["input"])
            else:
                yield event("response.function_call_arguments.done", **loc,
                            arguments=item["arguments"], name=item["name"])
            yield event("response.output_item.done", output_index=row["index"], item=item)

        def close_reasoning():
            for row in reasoning_rows.values():
                yield from close_row(row)
            reasoning_rows.clear()

        def open_reasoning(identity, participant=None):
            row = reasoning_rows.get(identity)
            if row is None:
                item = {"type": "reasoning", "id": "rs_" + uuid.uuid4().hex[:24],
                        "status": "in_progress", "summary": []}
                if participant is not None:
                    item["mios_participant"] = dict(participant)
                row = reasoning_rows[identity] = add_item(item)
                yield event("response.output_item.added", output_index=row["index"], item=dict(item))
                item["summary"] = [{"type": "summary_text", "text": ""}]
                yield event("response.reasoning_summary_part.added", **location(row),
                            summary_index=0, part={"type": "summary_text", "text": ""})
            return row

        def open_tool(state, final=False):
            if state.get("row") is None:
                if not state["name"] or (not state["call_id"] and not final):
                    return
                state["call_id"] = state["call_id"] or "call_" + uuid.uuid4().hex[:12]
                custom = state["kind"] == "custom"
                item = {"type": "custom_tool_call" if custom else "function_call",
                        "id": ("ctc_" if custom else "fc_") + uuid.uuid4().hex[:24],
                        "call_id": state["call_id"], "name": state["name"],
                        "status": "in_progress", "input" if custom else "arguments": ""}
                if state.get("namespace") is not None:
                    item["namespace"] = state["namespace"]
                state["row"] = add_item(item)
                yield event("response.output_item.added", output_index=state["row"]["index"],
                            item=dict(item))
            row = state["row"]
            item = row["item"]
            item["name"] = state["name"]
            value_key = "input" if state["kind"] == "custom" else "arguments"
            fragment = state["value"][len(item[value_key]):]
            if fragment:
                item[value_key] += fragment
                kind = "response.custom_tool_call_input.delta" if state["kind"] == "custom" else "response.function_call_arguments.delta"
                yield event(kind, **location(row), delta=fragment)

        def consume(chunk):
            nonlocal text_row, finish_reason, usage, error
            if not isinstance(chunk, dict):
                raise ValueError("invalid chunk")
            if chunk.get("error"):
                value = chunk["error"]
                error = value if isinstance(value, dict) and isinstance(value.get("message"), str) else {"message": "The inference stream failed"}
                return
            if chunk.get("usage") is not None:
                value = chunk["usage"]
                if not valid_usage(value):
                    raise ValueError("invalid usage")
                usage = value
            participant = chunk.get("mios_participant")
            if participant is not None:
                if (not isinstance(participant, dict) or not isinstance(participant.get("id"), str)
                        or type(participant.get("sequence")) is not int):
                    raise ValueError("invalid participant identity")
                identity = participant["id"]
                if identity in participant_closed:
                    raise ValueError("participant emitted after completion")
                if participant["sequence"] <= participant_sequences.get(identity, -1):
                    raise ValueError("participant sequence did not advance")
                participant_sequences[identity] = participant["sequence"]
                # Final answer content stays a standard message item. Advisory
                # participant streams use independent standard reasoning items.
                if participant.get("stage") != "final":
                    row = yield from open_reasoning(identity, participant)
                    row["item"]["mios_participant"] = dict(participant)
                    if participant.get("kind") in {"done", "error"}:
                        yield from close_row(row, "incomplete" if participant["kind"] == "error" else "completed")
                        reasoning_rows.pop(identity, None)
                        participant_closed.add(identity)
                elif participant.get("kind") in {"done", "error"}:
                    participant_closed.add(identity)
                    if participant["kind"] == "error" and participant.get("retryable") is not True:
                        error = {"message": "The combined inference stream failed", "code": "inference_unavailable"}
                        return
            choices = chunk.get("choices") or []
            if not isinstance(choices, list):
                raise ValueError("invalid choices")
            for choice in choices:
                if not isinstance(choice, dict) or choice.get("index", 0) != 0:
                    raise ValueError("invalid choice")
                delta = choice.get("delta") or {}
                if not isinstance(delta, dict):
                    raise ValueError("invalid delta")
                reasoning = delta.get("reasoning_content") or delta.get("reasoning")
                if reasoning is not None and not isinstance(reasoning, str):
                    raise ValueError("invalid reasoning")
                if reasoning:
                    identity = participant["id"] if participant else chunk.get("model") or model
                    if not isinstance(identity, str):
                        raise ValueError("invalid reasoning identity")
                    row = yield from open_reasoning(identity, participant)
                    row["item"]["summary"][0]["text"] += reasoning
                    yield event("response.reasoning_summary_text.delta", **location(row),
                                summary_index=0, delta=reasoning)
                text = delta.get("content")
                if text is not None and not isinstance(text, str):
                    raise ValueError("invalid text")
                if text:
                    yield from close_reasoning()
                    if text_row is None:
                        item = {"type": "message", "id": "msg_" + uuid.uuid4().hex[:24],
                                "status": "in_progress", "role": "assistant", "content": []}
                        if participant:
                            item["mios_participant"] = dict(participant)
                        text_row = add_item(item)
                        yield event("response.output_item.added", output_index=text_row["index"], item=dict(item))
                        item["content"] = [{"type": "output_text", "text": "", "annotations": []}]
                        yield event("response.content_part.added", **location(text_row), content_index=0,
                                    part={"type": "output_text", "text": "", "annotations": []})
                    text_row["item"]["content"][0]["text"] += text
                    yield event("response.output_text.delta", **location(text_row), content_index=0,
                                delta=text, logprobs=[])
                calls = delta.get("tool_calls") or []
                if not isinstance(calls, list):
                    raise ValueError("invalid calls")
                if calls:
                    yield from close_reasoning()
                for call in calls:
                    if not isinstance(call, dict) or (call.get("id") is not None and not isinstance(call["id"], str)):
                        raise ValueError("invalid call identity")
                    index = call.get("index", 0)
                    if not isinstance(index, int) or index < 0:
                        raise ValueError("invalid call index")
                    prior = tool_rows.get(index)
                    kind = call.get("type") or (prior["kind"] if prior else "function")
                    if kind not in ("function", "custom"):
                        raise ValueError("invalid call kind")
                    state = tool_rows.setdefault(index, {"kind": kind, "call_id": "", "name": "", "value": ""})
                    if state["kind"] != kind:
                        raise ValueError("changed call kind")
                    if call.get("id"):
                        if state["call_id"] and state["call_id"] != call["id"]:
                            raise ValueError("changed call identity")
                        state["call_id"] = call["id"]
                    if "namespace" in call:
                        if call["namespace"] is not None and not isinstance(call["namespace"], str):
                            raise ValueError("invalid call namespace")
                        state["namespace"] = call["namespace"]
                    payload = call.get(kind) or {}
                    if not isinstance(payload, dict):
                        raise ValueError("invalid call payload")
                    for key in ("name", "input" if kind == "custom" else "arguments"):
                        if key in payload and not isinstance(payload[key], str):
                            raise ValueError("invalid call fragment")
                    state["name"] += payload.get("name", "")
                    state["value"] += payload.get("input" if kind == "custom" else "arguments", "")
                    yield from open_tool(state)
                if choice.get("finish_reason") is not None:
                    if not isinstance(choice["finish_reason"], str):
                        raise ValueError("invalid finish reason")
                    finish_reason = choice["finish_reason"]

        request_body = {**cc_payload, "stream": True, "stream_options": {"include_usage": True}}
        try:
            timeout = httpx.Timeout(None, connect=15.0)
            async with httpx.AsyncClient(timeout=timeout) as client:
                async with client.stream("POST", f"http://127.0.0.1:{_port}/v1/chat/completions",
                                         json=request_body, headers=headers) as reply:
                    if reply.status_code >= 400:
                        await reply.aread()
                        try:
                            error = reply.json()["error"]
                            if not isinstance(error, dict) or not isinstance(error.get("message"), str):
                                raise ValueError("invalid error")
                        except Exception:
                            error = {"message": "The response backend rejected the request"}
                    else:
                        data_lines = []
                        async for line in reply.aiter_lines():
                            if line.startswith(":"):
                                yield b": keepalive\n\n"
                            if line.startswith("data:"):
                                data_lines.append(line[5:].lstrip())
                            if line or not data_lines:
                                continue
                            data = "\n".join(data_lines)
                            data_lines.clear()
                            if data.strip() == "[DONE]":
                                break
                            for emitted in consume(json.loads(data)):
                                yield emitted
                            if error:
                                break
                        if data_lines and not error:
                            data = "\n".join(data_lines)
                            if data.strip() != "[DONE]":
                                for emitted in consume(json.loads(data)):
                                    yield emitted
            if not error:
                for state in tool_rows.values():
                    if not state["name"]:
                        raise ValueError("missing call name")
                    for emitted in open_tool(state, final=True):
                        yield emitted
                if finish_reason is None:
                    error = {"message": "The inference stream ended without a completion",
                             "code": "inference_unavailable"}
                elif text_row is None and not tool_rows and finish_reason not in {"length", "content_filter"}:
                    error = {"message": "The configured inference backend returned no output",
                             "code": "inference_unavailable"}
        except asyncio.CancelledError:
            raise
        except Exception:
            error = {"message": "The inference stream returned invalid or unavailable output",
                     "code": "invalid_backend_response"}

        status = "failed" if error else "incomplete" if finish_reason in {"length", "content_filter"} else "completed"
        item_status = "incomplete" if status != "completed" else "completed"
        for row in rows:
            for emitted in close_row(row, item_status):
                yield emitted
        reason = {"length": "max_output_tokens", "content_filter": "content_filter"}.get(finish_reason)
        response = envelope(status, [row["item"] for row in rows], response_usage(usage),
                            error=error, incomplete_reason=reason if not error else None)
        response["output_text"] = text_row["item"]["content"][0]["text"] if text_row else ""
        yield event(f"response.{status}", response=response)

    return StreamingResponse(stream_events(), media_type="text/event-stream")

chat_router = APIRouter()

@chat_router.post("/v1/responses")
async def responses_api(request: Request) -> Any:
    """OpenAI Responses API (Tier-2, additive) route. Calls responses_api_logic
    (same module)."""
    from mios_sse import disconnect_aware_response
    return disconnect_aware_response(await responses_api_logic(request))

@chat_router.post("/v1/chat/completions")
async def chat_completions(request: Request) -> Any:
    """Keep streaming clients connected while the routing pipeline is working."""
    from mios_sse import deferred_chat_response, disconnect_aware_response
    from mios_sse import read_chat_request
    body, error = await read_chat_request(
        request, loads=_loads_lenient, ingress_key=_INGRESS_KEY,
        client_tools_passthrough=CLIENT_TOOLS_PASSTHROUGH, has_client_tools=_has_client_tools)
    if error is not None:
        return error
    if not body.get("stream"):
        return disconnect_aware_response(await chat_completions_logic(request))
    try:
        interval = float((_toml_section("agent_pipe") or {})["stream_keepalive_s"])
        return deferred_chat_response(
            lambda: chat_completions_logic(request), keepalive_s=interval,
            model=body.get("model") or BACKEND_MODEL,
            include_usage=bool((body.get("stream_options") or {}).get("include_usage")))
    except (KeyError, TypeError, ValueError):
        return JSONResponse(status_code=503, content={"error": {
            "message": "agent_pipe.stream_keepalive_s must be finite and positive",
            "type": "server_error", "code": "invalid_stream_config"}})

async def _kernel_agent_handler(decision, **ctx):
    refined = ctx.get("refined") or {}
    _force_council = ctx.get("_force_council")
    _force_delegate = ctx.get("_force_delegate")
    last_user_text = ctx.get("last_user_text")
    messages = ctx.get("messages")
    streaming = ctx.get("streaming")
    chat_id = ctx.get("chat_id")
    model = ctx.get("model")
    session_id = ctx.get("session_id")
    _persona_system = ctx.get("_persona_system")
    _mflags = ctx.get("_mflags")
    explicit_route = bool(_force_council or _force_delegate or refined.get("target_agent")
                          or ctx.get("_force_tool") or (_mflags or {}).get("force_tool"))
    reply_prefix = ctx.get("reply_prefix", "")

    # The general role picker returns (name, cfg), even for unmatched prose.
    # Only an explicit named flag may force a delegate; ordinary text keeps routing.
    if not _force_council and _force_delegate:
        if not isinstance(_force_delegate, str):
            return JSONResponse(status_code=400, content={"error": {
                "type": "invalid_request_error", "code": "invalid_agent",
                "message": "force_delegate must name a registered agent"}})
        if _force_delegate == "MiOS":
            _force_delegate = None
        else:
            cfg = (_AGENT_REGISTRY or {}).get(_force_delegate)
            if not isinstance(cfg, dict):
                return JSONResponse(status_code=400, content={"error": {
                    "type": "invalid_request_error", "code": "invalid_agent",
                    "message": "force_delegate names an unknown agent"}})
            if (cfg.get("enabled") is False or not str(cfg.get("endpoint") or "").strip()
                    or _force_delegate not in await _live_agent_names()):
                return JSONResponse(status_code=503, content={"error": {
                    "type": "server_error", "code": "agent_unavailable",
                    "message": "The requested agent is unavailable"}})
            log.info("force_delegate: skipping council, 100%% weight to %s", _force_delegate)

    _selected = [_force_delegate] if _force_delegate else []
    if _force_council:
        live = await _live_agent_names()
        if not live:
            return JSONResponse(status_code=503, content={"error": {
                "type": "server_error", "code": "agent_unavailable",
                "message": "No agents are available for the requested council"}})
        primary_name = ""
        if live:
            primary_name, _primary_cfg = _pick_agent("")
            if primary_name not in live:
                primary_name = next((name for name in _AGENT_REGISTRY if name in live), "")
        candidates = (await _pick_fanout_agents(
            primary_name, refined, force_council=True, live_agents=live)
            if primary_name else [])
        # The fan-out selector returns (name, cfg); dispatch accepts names only.
        _selected = [entry[0] for entry in candidates
                     if isinstance(entry, tuple) and len(entry) == 2
                     and isinstance(entry[0], str) and entry[0] in live]
        log.info("council fan-out (%d): %s", len(_selected), _selected)
        if len(_selected) == 1:
            _force_delegate = _selected[0]
    elif not _force_delegate:
        _selected = [name for name, _cfg in await council_lanes()]

    return await _respond_native_loop_direct(
        refined, force_delegate=_force_delegate, target_agents=_selected,
        explicit_route=explicit_route, tool_choice=(ctx.get("body") or {}).get("tool_choice"),
        streaming=streaming, chat_id=chat_id, model=model,
        session_id=session_id, last_user_text=last_user_text,
        persona_system=_persona_system, reply_prefix=reply_prefix,
        messages=messages, request=ctx.get("request"),
        persist_response=ctx.get("store_response", True),
        max_tokens=(ctx.get("body") or {}).get("max_tokens"),
        requested_model=(ctx.get("body") or {}).get("model"),
        chat_template_kwargs=(ctx.get("body") or {}).get("chat_template_kwargs"))
