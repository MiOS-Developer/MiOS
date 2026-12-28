# AI-hint: The agent-pipe CHAT-COMPLETIONS router-brain, extracted VERBATIM from AI-related: ./server.py, ./mios_vision.py, ./mios_oscontrol.py, ./mios_...
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

from mios_lanes_resolver import _pick_inference_backend, _inference_headers
from mios_pipe.routing import planner as _planner, toolcatalogue as _toolcat
from mios_pipe.routing.fanout import council_lanes
from mios_pipe.routing.mesh_answer import for_lane, respond as _respond_with_mesh

import asyncio
import collections
import json
import logging
import os
from mios_pipe.kernel.config import agent_pipe_port, env_str   # noqa: E402
import re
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
import mios_pg as _mios_pg   # WS-9 Postgres client (canonical kanban upsert)
from mios_config import (   # layered mios.toml SSOT reader (aggregate-budget cluster + REFINE/ROUTER lanes)
    _cfg_num, _toml_section, REFINE_MODEL, REFINE_ENDPOINT, REFINE_TIMEOUT_S,
    ROUTER_MODEL, PLANNER_ENDPOINT, PLANNER_TIMEOUT_S)

from mios_agent_call import _call_agent_complete
from mios_dag_exec import _execute_dag_bounded, _execute_dag_emitting
from mios_dci import critic_then_maybe_flow
from mios_dispatch import dispatch_mios_verb
from mios_fanout import _pick_fanout_agents
from mios_grounding import _env_grounding
from mios_knowledge import _recall_knowledge, _store_knowledge
from mios_native_loop import _respond_local_state, _respond_native_loop_direct
import mios_oscontrol
from mios_oscontrol import _respond_os_control
from mios_planner import decompose_intent
import mios_preempt   # task_19/task_19: turn-boundary preemption seam (flag-gated, degrade-open)
import mios_refine
from mios_refine import refine_intent
_REAL_REFINE_INTENT = refine_intent
import mios_routing
from mios_routing import _deterministic_action_route
from mios_sse import _sse_chunk, _sse_status, _stream_answer
from mios_swarm import _agent_dag_from_tasks, _respond_agent_dag
import mios_tokenize
from mios_tokenize import _usage_estimate, _normalize_usage
from mios_verity import polish_response
from mios_vision import _client_tools_complete, _has_client_tools, _vision_complete
from mios_web_research import _web_research_enrich
# Conversation history lives in chat_history. Re-exported: chat_completions_logic
# resolves these names here, so tests that patch chat.<name> keep working.
from mios_pipe.routing.chat_history import (  # noqa: F401 -- re-exported
    _drop_stale_tool_results, _summarize_evicted_messages,
    _cap_tool_outputs, _safe_keep_recent,
    _get_gateway_session, _save_gateway_session,
)
from mios_pipe.routing.fanout_guards import _tc_question_facts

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
        deps["_KERNEL"].dispatcher._handlers["chat"] = _kernel_chat_handler
        deps["_KERNEL"].dispatcher._handlers["dispatch"] = _kernel_dispatch_handler
        deps["_KERNEL"].dispatcher._handlers["multi_task"] = _kernel_multi_task_handler
        deps["_KERNEL"].dispatcher._handlers["agent"] = _kernel_agent_handler
    for _k, _v in deps.items():
        if _k in _INJECTED:
            g[_k] = _v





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
        from mios_pipe.routing.embedgate import chat_turn
        async with chat_turn():
            return disconnect_aware_response(await chat_completions_logic(request))
    try:
        interval = float((_toml_section("agent_pipe") or {})["stream_keepalive_s"])
        from mios_pipe.routing.embedgate import chat_turn
        return deferred_chat_response(
            lambda: chat_completions_logic(request), keepalive_s=interval,
            activity=chat_turn,
            model=body.get("model") or BACKEND_MODEL,
            include_usage=bool((body.get("stream_options") or {}).get("include_usage")))
    except (KeyError, TypeError, ValueError):
        return JSONResponse(status_code=503, content={"error": {
            "message": "agent_pipe.stream_keepalive_s must be finite and positive",
            "type": "server_error", "code": "invalid_stream_config"}})


from .chat_heuristics import (  # noqa: E402,F401
    _pretty_name,
    _trim_sys_prefix,
    _quick_chat_reply,
    _rules_plan,
    _cpu_fast_refine,
    _is_memory_question,
    _ask_for_location,
    _EXPLICIT_PLACE_PREP_RE,
    _EXPLICIT_LEADING_PREP_PLACE_RE,
    _EXPLICIT_WEATHER_CITY_RE,
    _EXPLICIT_CITY_BEFORE_WEATHER_RE,
    _GREETING_LEAD_RE,
    _NON_LOCATION_CONCEPT_OR_CODE_RE,
    _get_last_launch_attempt,
    _match_launch_followup,
    _is_missing_location_turn,
    _location_prompt_response,
    _hints_write_action,
    _needs_external_knowledge,
    _shadow_queue_tasks,
)

from .chat_budget import (  # noqa: E402,F401
    _BUDGET_TOML,
    _budget_num,
    BUDGET_CONV_TOKEN_CEIL,
    BUDGET_AUTO_TOKEN_CEIL,
    BUDGET_AUTO_MAX_INFLIGHT,
    BUDGET_WINDOW_S,
    BUDGET_ENABLE,
    _BUDGET_LEDGER,
    _BUDGET_LEDGER_MAX,
    BUDGET_PER_TURN_ESTIMATE,
    _BUDGET_AUTO_INFLIGHT,
    BUDGET_INFLIGHT_TTL_S,
    _BUDGET_LOCK,
    _budget_bucket,
    _budget_window_total,
    _budget_debit,
    _budget_prune_inflight,
    _budget_admit,
    _budget_release_inflight,
    _plain_chat_complete,
)

from .chat_completions import (  # noqa: E402,F401
    chat_completions_logic,
)

from .chat_responses import (  # noqa: E402,F401
    _responses_heartbeat_s,
    _with_heartbeats,
    responses_api_logic,
)

from .chat_kernel import (  # noqa: E402,F401
    _is_tool_free_chat,
    _kernel_chat_handler,
    _ANTIFAB_ENABLE,
    _contains_tool_result_block,
    _kernel_dispatch_handler,
    _kernel_multi_task_handler,
    _kernel_agent_handler,
)
