# AI-hint: OpenAI /v1/chat/completions orchestration logic extracted from chat.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
from __future__ import annotations
from typing import Any
from typing import Optional
import asyncio
import json
import re
import time
import uuid
from . import chat as _p

async def chat_completions_logic(request: _p.Request) -> Any:
    from mios_sse import read_chat_request
    body, error = await read_chat_request(
        request, loads=_p._loads_lenient, ingress_key=_p._INGRESS_KEY,
        client_tools_passthrough=_p.CLIENT_TOOLS_PASSTHROUGH, has_client_tools=_p._has_client_tools)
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
        not _p._has_client_tools(body)
        and bool(_last_raw_user)
        and _is_owui_task_prompt(_last_raw_user)
    )
    _plain_tool_none = str(body.get("tool_choice") or "").strip().lower() == "none"
    if _plain_tool_none or _is_utility_task:
        if _p._INGRESS_KEY and not _plain_tool_none:
            authorization = request.headers.get("authorization") or ""
            credential = authorization.removeprefix("Bearer ").strip()
            from mios_pipe.access.authn import _check_inbound_principal
            if credential != _p._INGRESS_KEY and not _check_inbound_principal(credential):
                return _p.JSONResponse(status_code=401, content={"error": {
                    "message": "unauthorized", "type": "invalid_request_error"}})
        _p._record_active.set(False)
        _p._replay_active.set(False)
        if _is_utility_task:
            _p.log.info("OWUI background utility task detected -> direct plain inference")
            body = dict(body)
            body.setdefault("chat_template_kwargs", {"enable_thinking": False})
        return await _p._plain_chat_complete(body)

    # Explicit commands do not enter model planning, replay, or automatic retry.
    # Tool-free requests already returned above; normal ingress auth still applies.
    if (isinstance(messages[-1], dict) and messages[-1].get("role") == "user"
            and _last_raw_user.strip().split(maxsplit=1)[:1] == ["/agent"]):
        if _p._INGRESS_KEY:
            credential = (request.headers.get("authorization") or "").removeprefix("Bearer ").strip()
            from mios_pipe.access.authn import _check_inbound_principal
            if credential != _p._INGRESS_KEY and not _check_inbound_principal(credential):
                return _p.JSONResponse(status_code=401, content={"error": {
                    "message": "unauthorized", "type": "invalid_request_error"}})
        from mios_mcp import dispatch_agent_command
        try:
            result = await dispatch_agent_command(_last_raw_user.strip())
        except Exception:
            result = {"error": "node-local agent command failed; inspect the private service status"}
        return _p._location_prompt_response(json.dumps(result), streaming=streaming,
            chat_id=f"chatcmpl-{uuid.uuid4().hex[:24]}", model=body.get("model") or _p.BACKEND_MODEL)

    gateway_cfg = _p._toml_section("gateway") or {}
    meta = body.get("metadata") or {}
    session_id = str(meta.get("chat_id") or meta.get("session_id") or "")
    session_replay_opt_in = store_response and (
        bool(request.headers.get("x-mios-session-replay")) or
        bool(meta.get("session_replay")) or
        bool(gateway_cfg.get("session_replay", False))
    )
    if session_replay_opt_in and session_id:
        history = await _p._get_gateway_session(session_id)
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
                    _p.log.info("Stripped duplicate/canonical client system prompt from request messages")
                    continue
            filtered_messages.append(m)
        messages = filtered_messages
        body["messages"] = messages
    last_user_text = _p._extract_last_user_text(messages)
    _clean_user = _p._strip_owui_scaffold(last_user_text)
    if _clean_user != last_user_text:
        _p.log.info("un-templated OWUI task scaffold: %d -> %d chars",
                 len(last_user_text), len(_clean_user))
        for _i in range(len(messages) - 1, -1, -1):
            _m = messages[_i]
            if isinstance(_m, dict) and _m.get("role") == "user" \
                    and isinstance(_m.get("content"), str):
                messages[_i] = {**_m, "content": _clean_user}
                break
        last_user_text = _clean_user
    model = body.get("model") or _p.BACKEND_MODEL
    chat_id = f"chatcmpl-{uuid.uuid4().hex[:24]}"
    # Clients without metadata.chat_id (Hermes TUI, Open WebUI direct) still get a
    # stable per-conversation key, so an ask-to-run approval survives to the "yes".
    _p._conv_key_var.set(_p._scratchpad_key(
        body, _p._toolcat.conversation_key(body, request.headers) or chat_id))
    await _p._scratchpad_rehydrate(_p._conv_key_var.get())
    _p._record_active.set(False)
    _p._replay_active.set(False)
    _p._replay_llm_queue.set([])
    _p._replay_tool_queue.set([])
    obs_cfg = _p._toml_section("observability") or {}
    record_mode = store_response and bool(obs_cfg.get("record_mode", False))
    replay_mode = bool(obs_cfg.get("replay_mode", False)) or bool(request.headers.get("x-mios-replay"))
    replay_sess_id = request.headers.get("x-mios-replay-session") or _p._conv_key_var.get()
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
            _p._replay_llm_queue.set(llm_q)
            _p._replay_tool_queue.set(tool_q)
            _p._replay_active.set(True)
            _p.log.info("Replay mode active: loaded %d LLM responses, %d tool responses for session %s",
                     len(llm_q), len(tool_q), replay_sess_id)
            h = _p.hashlib.md5(replay_sess_id.encode("utf-8"), usedforsecurity=False).hexdigest()
            seed = int(h, 16) % (2**32)
            _p.random.seed(seed)
            try:
                import numpy as np
                np.random.seed(seed)
            except ImportError:
                pass
            _p.log.info("Deterministic stochasticity seeded: %d", seed)
        except Exception as e:
            _p.log.warning("Failed to initialize replay mode: %s", e)
    elif record_mode:
        _p._record_active.set(True)
        _p.log.info("Record mode active for session: %s", _p._conv_key_var.get())
    if store_response and _p.LETTA_MEMORY_BACKEND and _p._LETTA_CLIENT:
        try:
            import mios_tokenize
            _tok_count = mios_tokenize.count_messages(messages, tools=body.get("tools"))
            _letta_ctx_limit = 8000
            _fill = _tok_count / _letta_ctx_limit
            _session_id = _p._conv_key_var.get() or "default"
            if _fill >= 1.0:
                _p.log.info("Letta context fill >= 100%% (%d tokens), triggering oldest context message flush", _tok_count)
                await _p._LETTA_CLIENT.sync_to_pg(_session_id, lambda table, fields: _p._db_fire(_p._db_post(_p._db_create(_p.table, fields, now_fields=("ts",)))))
                await _p._LETTA_CLIENT.flush_oldest(_session_id)
            elif _fill >= 0.7:
                _p.log.info("Letta context fill >= 70%% (%d tokens), triggering native summarization loop", _tok_count)
                await _p._LETTA_CLIENT.trigger_compaction(_session_id)
        except Exception as _letta_err:
            _p.log.warning("Letta memory context threshold logic failed: %s", _letta_err)
    elif store_response:
        try:
            import mios_tokenize
            import os
            memory_cfg = _p._toml_section("memory") or {}
            messages = _p._cap_tool_outputs(messages)
            body["messages"] = messages
            n_ctx = max(int(_p.env_str("MIOS_MEMORY_N_CTX") or memory_cfg.get("n_ctx", 24576)), 24576 if body.get("tools") else 8000)
            compaction_interval = int(_p.env_str("MIOS_MEMORY_COMPACTION_INTERVAL") or memory_cfg.get("compaction_interval", 20))
            tool_result_ttl_turns = int(_p.env_str("MIOS_MEMORY_TOOL_RESULT_TTL_TURNS") or memory_cfg.get("tool_result_ttl_turns", 5))
            compaction_threshold_pct = float(_p.env_str("MIOS_MEMORY_COMPACTION_THRESHOLD_PCT") or memory_cfg.get("compaction_threshold_pct", 80)) / 100.0
            session_id = _p._conv_key_var.get() or "default"
            total_turns = sum(1 for m in messages if m.get("role") == "assistant")
            user_turns = sum(1 for m in messages if m.get("role") == "user")
            if total_turns >= compaction_interval:
                messages = _p._drop_stale_tool_results(messages, tool_result_ttl_turns)
                body["messages"] = messages
            tok_count = mios_tokenize.count_messages(messages, tools=body.get("tools"))
            fill = tok_count / n_ctx
            if user_turns >= 2 and fill >= compaction_threshold_pct:
                _p.log.info("Native context fill >= %d%% (%d/%d tokens). Evicting oldest turns and summarizing.", int(compaction_threshold_pct * 100), tok_count, n_ctx)
                import mios_compact
                budget = int(n_ctx * 0.5)
                plan = mios_compact.plan_compaction(messages, budget=budget, keep_recent=_p._safe_keep_recent(messages, 4), keep_system=True)
                if plan.needed and plan.to_summarize:
                    summary = await _p._summarize_evicted_messages(plan.to_summarize)
                    if _p._scratchpad_for is not None:
                        _p._scratchpad_for(session_id).appendleft({
                            "ts": time.time(),
                            "agent": "system-summary",
                            "lane": "",
                            "phase": "",
                            "note": f"Recursive summary of evicted conversation history: {summary}",
                        })
                    if _p.SCRATCHPAD_PERSIST and _p._db_write is not None:
                        try:
                            _p._db_write("scratch", {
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
                        if _p._embed_one is not None:
                            emb_val = await _p._embed_one(f"Summary of evicted conversation history: {summary}")
                    except Exception:
                        pass
                    fields = {
                        "fact": f"Summary of evicted conversation history: {summary}",
                        "scope": f"conversation:{session_id}",
                        "mem_key": f"archived-{time.time()}",
                        "source": "system",
                        "owner_user": _p._turn_tenant() if _p._turn_tenant else None,
                    }
                    if emb_val:
                        fields["emb"] = emb_val
                        fields["emb_model"] = _p.EMB_MODEL
                        fields["emb_version"] = _p.EMB_VERSION
                    if _p._db_write is not None:
                        try:
                            _p._db_write("agent_memory", fields)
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
                    if _p._db_write is not None:
                        try:
                            _p._db_write("event", {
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
                _p.log.info("Native context fill >= 70%% (%d/%d tokens). Warning agent.", tok_count, n_ctx)
                if _p._db_write is not None:
                    try:
                        _p._db_write("event", {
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
            _p.log.warning("Native memory context threshold logic failed: %s", _mem_err)
    try:
        _atr = await _p._maybe_run_pending_approval(
            last_user_text, _p._conv_key_var.get(),
            chat_id=chat_id, model=model, streaming=streaming)
        if _atr is not None:
            return _atr
    except Exception as _atre:  # noqa: BLE001 -- never break the turn on the approval path
        _p.log.debug("ask-to-run approval check skipped: %s", _atre)
    _p._sources_var.set([])
    _inbound_trace = (request.headers.get("x-mios-trace") or "").strip()
    _p._trace_id_var.set(_inbound_trace or _p.mios_trace.new_trace_id())
    _p._span_id_var.set("")
    _p._seed_hop_from_headers(request.headers.get(_p._HOP_HEADER),
                           request.headers.get(_p._VIA_HEADER))
    _incoming_turn = request.headers.get(_p._SRC_TURN_HEADER)
    if _incoming_turn:
        _p._src_turn_var.set(_incoming_turn)
    else:
        _p._src_turn_var.set(_p._src_turn_key())
        _p._src_turn_init()
    _p._client_env_var.set(_p._client_env(body, request.headers))
    _rok_hdr = (request.headers.get("x-mios-reasoning-ok") or "").strip().lower()
    _reasoning_ok = None if not _rok_hdr else (_rok_hdr not in {"false", "0", "no"})
    _p._routed_domain_var.set(None)
    _mflags = body.get("mios_flags")
    _mflags = _mflags if isinstance(_mflags, dict) else {}
    _force_council = bool(_mflags.get("force_council"))
    _force_delegate = _mflags.get("force_delegate") or None
    _force_tool = bool(_mflags.get("force_tool"))
    if _mflags:
        _p.log.info("swarm flags: council=%s delegate=%s tool=%s",
                 _force_council, _force_delegate, _force_tool)
    _meta_top = body.get("metadata") if isinstance(body.get("metadata"), dict) else {}
    _autonomous = bool(_meta_top.get("mios_autonomous"))
    _autonomous_source = None
    if _autonomous:
        _autonomous_source = str(
            _meta_top.get("mios_source") or _meta_top.get("rule_id")
            or _meta_top.get("schedule_id") or _meta_top.get("cron_id")
            or "autonomous")
        _p.log.info("AUTONOMOUS turn (source=%s) -> bounded (no wide research fan-out on either path)",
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
    if _p.VISION_ENABLE and _p._messages_have_image(messages):
        _p.log.info("vision: image turn -> %s", _p.VISION_MODEL)
        return await _p._vision_complete(body, streaming, chat_id, model)
    _client_tools_turn = _p.CLIENT_TOOLS_PASSTHROUGH and _p._has_client_tools(body)
    # Reuse the conservative SSOT parser before route/refine inference. The
    # existing dispatcher still enforces permissions, quotas and desktop policy.
    _exact_action = None
    _launch_followup = None
    if not (_incoming_turn or _force_council or _force_delegate
            or _autonomous or replay_mode):
        _exact_action = _p._deterministic_action_route(last_user_text)
        if _exact_action is None:
            _ck_val = _p._conv_key_var.get() if _p._conv_key_var is not None else None
            _last_attempt = _p._get_last_launch_attempt(_ck_val)
            _followup_route = _p._match_launch_followup(last_user_text, _last_attempt)
            if _followup_route:
                if (_followup_route.get("intent") == "dispatch"
                        and str(_followup_route.get("tool") or "") in _p._FASTPATH_VERBS):
                    _exact_action = _followup_route
                elif _followup_route.get("followup_kind") in ("status", "retry"):
                    _launch_followup = _followup_route
    if _exact_action and str(_exact_action.get("tool") or "") in _p._FASTPATH_VERBS:
        return await _p._respond_os_control(
            _exact_action["tool"], _exact_action.get("args") or {}, _exact_action,
            streaming=streaming, chat_id=chat_id, model=model, session_id=None,
            last_user_text=last_user_text, persona_system=_persona_system)
    if not (_incoming_turn or _force_council or _force_delegate
            or _autonomous or replay_mode or _launch_followup):
        _pre_cenv = _p._client_env_var.get() if _p._client_env_var is not None else {}
        _pre_pure_loc, _ = _p._is_missing_location_turn(last_user_text, None, _pre_cenv)
        if _pre_pure_loc:
            _loc_reply = await _p._ask_for_location(last_user_text)
            return _p._location_prompt_response(
                _loc_reply, streaming=streaming, chat_id=chat_id, model=model)
    _facts = _p._tc_question_facts(messages, _p._conv_key_var.get(), last_user_text,
                                _p._client_env_var.get()) if _client_tools_turn else {}
    if "domain" not in _facts:
        _facts["domain"] = await _p._route_domain(last_user_text)
    _p._routed_domain_var.set(_facts["domain"])
    if _client_tools_turn:
        _ct_user = last_user_text
        if not _incoming_turn and not _force_council and not _force_delegate and not _launch_followup:
            _ct_cenv = _p._client_env_var.get() if _p._client_env_var is not None else {}
            _ct_pure_loc, _ct_mixed_loc = _p._is_missing_location_turn(
                _ct_user, None, _ct_cenv)
            if _ct_pure_loc:
                _loc_reply = await _p._ask_for_location(_ct_user)
                return _p._location_prompt_response(
                    _loc_reply, streaming=streaming, chat_id=chat_id, model=model)
            if _ct_mixed_loc:
                body = dict(body)
                body["messages"] = list(body.get("messages") or []) + [{
                    "role": "system",
                    "content": (
                        "LOCATION UNAVAILABLE THIS TURN: User location is not set. "
                        "Do NOT guess a city from timezone and do NOT call web_search or "
                        "fetch_page for weather or local-location facts. State plainly in "
                        "the weather/location section that location is unset."
                    ),
                }]
        if _launch_followup:
            _la = _launch_followup.get("last_attempt") or {}
            body = dict(body)
            body["messages"] = list(body.get("messages") or []) + [{
                "role": "system",
                "content": (
                    f"PRIOR LAUNCH CONTEXT: verb={_la.get('verb')!r}, "
                    f"target={_la.get('target_name')!r}, status={_la.get('status')!r}, "
                    f"exit_code={_la.get('exit_code')!r}, window_match={_la.get('window_match')!r}. "
                    "Verify open windows via list_windows/cu_window_list or report this factual "
                    "status accurately; do NOT answer from unrelated memory."
                ),
            }]
        _ct_names = {
            ((t.get("function") or {}).get("name") or t.get("name"))
            for t in (body.get("tools") or []) if isinstance(t, dict)
        }
        # Skip redundant server-side web/file prefetch when the caller already
        # supplies native web_search / file-search tools (e.g., Open WebUI or
        # Hermes), so the caller's tool loop executes visibly without a 30s
        # pre-turn stall or trailing system-message citation interference.
        if (not _incoming_turn and _ct_user
                and _p._routed_domain_var.get(None) == "web"
                and "web_search" not in _ct_names):
            try:
                if "web" not in _facts:
                    _web = ""
                    _refined = (_p._cpu_fast_refine(_ct_user)
                                if await _p._rules_plan(_ct_user)
                                else await _p.refine_intent(_ct_user))
                    if not _refined or _refined.get("intent") != "chat":
                        _search_q = str((_refined or {}).get("refined_text") or "").strip() or _ct_user
                        _time_sensitive = bool((_refined or {}).get("news") or (_refined or {}).get("needs_recency"))
                        if _time_sensitive and not re.search(r"\b(?:19|20)\d{2}\b", _search_q):
                            _search_q = f"{_search_q} {_p._current_year()}".strip()
                            if isinstance(_refined, dict):
                                _refined["refined_text"] = _search_q
                        _web = await _p._web_research_enrich(_search_q, _refined)
                    _facts["web"] = _web
                if _facts["web"].strip():
                    body = dict(body)
                    body["messages"] = list(body.get("messages") or []) + [{
                        "role": "system", "content": _facts["web"]}]
                    _p.log.info("client-tools: web-grounded research turn "
                             "(prefetched deep web_research, anti-fabrication)")
            except Exception as _e:  # noqa: BLE001 -- degrade-open
                _facts["web"] = ""
                _p.log.debug("client-tools web prefetch skipped: %s", _e)
        if (_ct_user and _p._routed_domain_var.get(None) == "files"
                and not _ct_names.intersection({"everything_search", "fs_search"})):
            _mfn = (re.search(r"['\"]([^'\"]+\.[A-Za-z0-9]{1,8})['\"]", _ct_user)
                    or re.search(r"\b([\w.+-]+\.[A-Za-z0-9]{1,8})\b", _ct_user))
            _fn = _mfn.group(1).strip() if _mfn else None
            if _fn:
                _hits = []
                for _sv in ("everything_search", "fs_search"):
                    if _sv not in _p._VERB_CATALOG:
                        continue
                    try:
                        _sr = await _p.dispatch_mios_verb(_sv, {"query": _fn},
                                                       session_id=None)
                        _st = (str(_sr.get("output") or _sr.get("result") or _sr)
                               if isinstance(_sr, dict) else str(_sr or "")).strip()
                        if _st and _st not in ("{}", "null", "[]", '""'):
                            _hits.append(_sv + " -> " + _st[:1500])
                    except Exception:  # noqa: BLE001 -- degrade-open
                        pass
                if _hits:
                    body = dict(body)
                    body["messages"] = list(body.get("messages") or []) + [{
                        "role": "system", "content":
                        "LIVE local file-search results for '" + _fn + "' on THIS "
                        "machine (real paths). To answer, read_file the ACTUAL path "
                        "below; do NOT invent a path or answer from memory:\n"
                        + "\n".join(_hits)}]
                    _p.log.info("client-tools: file-search grounded files turn "
                             "(prefetched '%s')", _fn)
        _p.log.info("client-tools passthrough: %d tool(s) -> %s (%s)",
                 len(body.get("tools") or []), _p._TOOL_BACKEND_MODEL, _p._TOOL_BACKEND)
        return await _p._client_tools_complete(body, streaming, chat_id, model)
    session_id: Optional[str] = None
    try:
        resp = await _p._db_post(_p._db_create(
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
        _p.log.debug("session open failed: %s", e)
    if streaming:
        outer_ctx = locals().copy()
        async def _stream_refine_and_dispatch() -> _p.AsyncGenerator[bytes, None]:
            refined = None
            if not _incoming_turn:
                yield _p._sse_status_phase(chat_id=chat_id, model=model, phase="refine")
                yield _p._sse_status(chat_id=chat_id, model=model, emoji="🧠", label="Refining intent & decomposing plan...")
                await _p._vram_checkpoint()
                if await _p._rules_plan(last_user_text):
                    refined = _p._cpu_fast_refine(last_user_text, messages)
                else:
                    queue = asyncio.Queue(maxsize=1)
                    async def _on_refine_token(token_val: str, is_re: bool):
                        await queue.put((token_val, is_re))
                    from mios_sse import ParticipantStream, _sse_participant
                    refine_streams = {}
                    refine_closed = set()
                    async def _on_refine_event(value):
                        attempt = value.get("attempt", 0)
                        participant = refine_streams.setdefault(attempt, ParticipantStream(
                            chat_id, "intent:" + str(attempt), model=value.get("model") or "",
                            lane="refine", stage="refine", endpoint=value.get("endpoint")))
                        event = participant.event(value["kind"], text=value.get("text"),
                            model=value.get("model"), finish_reason=value.get("finish_reason"), error=value.get("error"))
                        if value.get("buffered"): event["buffered"] = True
                        await queue.put({"participant": event})
                        if value["kind"] in {"done", "error"}:
                            refine_closed.add(attempt)
                    refine_task = asyncio.create_task(
                        _p.refine_intent(last_user_text, messages, **(
                            {"on_event": _on_refine_event, "chat_template_kwargs": body.get("chat_template_kwargs")} if _p.refine_intent is _p._REAL_REFINE_INTENT
                            else {"on_token": _on_refine_token}))
                    )
                    try:
                        while not refine_task.done() or not queue.empty():
                            try:
                                value = await asyncio.wait_for(queue.get(), timeout=0.05)
                                if isinstance(value, dict):
                                    yield _sse_participant(value["participant"], chat_id=chat_id, model=model)
                                else:
                                    token_val, is_re = value
                                    if token_val and is_re:
                                        yield _p._sse_reasoning(token_val, chat_id=chat_id, model=model,
                                                             reasoning_ok=_reasoning_ok)
                                queue.task_done()
                            except asyncio.TimeoutError:
                                continue
                        refined = await refine_task
                        for attempt, participant in refine_streams.items():
                            if attempt not in refine_closed:
                                yield _sse_participant(participant.event("error", error="refine_unavailable"),
                                    chat_id=chat_id, model=model)
                    finally:
                        if not refine_task.done():
                            refine_task.cancel()
                        await asyncio.gather(refine_task, return_exceptions=True)
            if not _incoming_turn:
                refined = _p._toolcat.ensure_action_route(
                    refined, last_user_text, messages, _p._VERB_CATALOG)
            _pure_loc, _mixed_loc = (False, False)
            if not _incoming_turn and not _force_council and not _force_delegate and not replay_mode and not _launch_followup:
                _s_cenv = _p._client_env_var.get() if _p._client_env_var is not None else {}
                _pure_loc, _mixed_loc = _p._is_missing_location_turn(
                    last_user_text, refined, _s_cenv)
            if _pure_loc:
                _loc_reply = await _p._ask_for_location(last_user_text)
                yield _p._sse_chunk("", chat_id=chat_id, model=model, role="assistant")
                async for _lb in _p._stream_answer(_loc_reply, chat_id=chat_id, model=model):
                    yield _lb
                yield _p._sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                yield _p._sse_done()
                return
            if _mixed_loc:
                if not isinstance(refined, dict):
                    refined = {}
                refined["_missing_location"] = True
            try:
                _p._turn_volatile_var.set(bool(
                    (refined and (
                        refined.get("local_state") or refined.get("news")
                        or refined.get("web") or refined.get("needs_location")))
                    or _pure_loc or _mixed_loc
                ))
            except Exception:
                pass
            try:
                _turn_priority = float(_p._sched_priority(refined).get("score", 5.0))
            except Exception:
                _turn_priority = 5.0
            if _autonomous:
                _turn_priority = min(_turn_priority, _p.AUTONOMOUS_PRIORITY)
            try:
                await _p.mios_preempt.turn_boundary(task_id=str(chat_id), priority=_turn_priority)
            except Exception:
                pass
            if _p.mios_preempt.QUEUE_ENABLE:
                try:
                    _p.mios_preempt._TURN_QUEUE.enqueue(str(chat_id), _turn_priority)
                    _p.mios_preempt._TURN_QUEUE.dispatch()
                except Exception:
                    pass
            if refined:
                _intent = refined.get("intent")
                _text = refined.get("refined_text")
                _tasks = refined.get("tasks") or []
                _label = f"Refined intent: {_intent}"
                if _text:
                    _label += f" | Plan: {_text}"
                if _tasks:
                    _label += f" ({len(_tasks)} tasks planned)"
                yield _p._sse_status(chat_id=chat_id, model=model, emoji="📋", label=_label)
                _refine_reasoning = f"💭 [refine] classified intent as '{_intent}'\n"
                if _text:
                    _refine_reasoning += f"🎯 refined query: '{_text}'\n"
                if refined.get("intended_outcome"):
                    _refine_reasoning += f"🏁 intended outcome: '{refined.get('intended_outcome')}'\n"
                if _tasks:
                    _refine_reasoning += "📋 planned tasks:\n"
                    for _t in _tasks:
                        _refine_reasoning += f"  - {_t.get('title')}: {_t.get('refined_text')} (web={_t.get('web')}, local={_t.get('local_state')})\n"
                yield _p._sse_status(chat_id=chat_id, model=model, emoji="📋",
                                  label="Refinement summary", detail=_refine_reasoning)
            _budget_turn_token = (chat_id if (_autonomous and _autonomous_source) else None)
            _budget_ok, _budget_reason = await _p._budget_admit(
                _p._scratchpad_key(body, chat_id), _autonomous_source, _budget_turn_token)
            if not _budget_ok:
                _p.log.warning("budget HARD-HALT: %s", _budget_reason)
                _halt_msg = (
                    "I'm pausing here: this conversation has reached its aggregate "
                    "compute budget for now (" + _budget_reason + "). Please try again "
                    "shortly, or rephrase as a single focused request.")
                async for _ab in _p._stream_answer(_halt_msg, chat_id=chat_id, model=model):
                    yield _ab
                yield _p._sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                yield _p._sse_done()
                return
            if _p._KERNEL:
                _kdec = _p._KERNEL.router.route(refined)
                _p.log.info("kernel dispatch (stream): routing mode=%s", _kdec.mode)
                ctx_copy = outer_ctx.copy()
                ctx_copy.update({
                    "refined": refined,
                    "_turn_priority": _turn_priority,
                    "_budget_turn_token": _budget_turn_token,
                })
                try:
                    res = await _p._KERNEL.dispatcher.run(_kdec, **ctx_copy)
                    if isinstance(res, _p.StreamingResponse):
                        async for chunk in res.body_iterator:
                            yield chunk
                    else:
                        payload = json.loads(bytes(res.body).decode("utf-8"))
                        if isinstance(payload.get("error"), dict):
                            yield ("data: " + json.dumps({"error": payload["error"]}) + "\n\n").encode("utf-8")
                        else:
                            _content = payload["choices"][0]["message"]["content"]
                            yield _p._sse_chunk(_content, chat_id=chat_id, model=model)
                            yield _p._sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                        yield _p._sse_done()
                except Exception as _run_err:
                    _p.log.warning("streaming dispatcher execution failed: %s", _run_err)
                    yield ("data: " + json.dumps({"error": {
                        "type": "server_error", "code": "dispatch_failed",
                        "message": "Agent dispatch failed"}}) + "\n\n").encode("utf-8")
                    yield _p._sse_done()
                finally:
                    await _p._budget_release_inflight(_budget_turn_token)
            else:
                yield _p._sse_chunk("Error: Kernel not configured", chat_id=chat_id, model=model)
                yield _p._sse_done()
        _res_stream = _p.StreamingResponse(_stream_refine_and_dispatch(), media_type="text/event-stream")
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
                    await _p._save_gateway_session(session_id, save_history)
            _res_stream.body_iterator = _session_saving_iterator()
        return _res_stream
    refined = None
    if not _incoming_turn:
        await _p._vram_checkpoint()
        refined = (_p._cpu_fast_refine(last_user_text, messages)
                   if await _p._rules_plan(last_user_text)
                   else await _p.refine_intent(last_user_text, messages))
        # A desktop/app/file/terminal request never lands on a tool-less chat path.
        refined = _p._toolcat.ensure_action_route(refined, last_user_text, messages, _p._VERB_CATALOG)
    _pure_loc, _mixed_loc = (False, False)
    if not _incoming_turn and not _force_council and not _force_delegate and not replay_mode and not _launch_followup:
        _ns_cenv = _p._client_env_var.get() if _p._client_env_var is not None else {}
        _pure_loc, _mixed_loc = _p._is_missing_location_turn(
            last_user_text, refined, _ns_cenv)
    if _pure_loc:
        _loc_reply = await _p._ask_for_location(last_user_text)
        return _p._location_prompt_response(
            _loc_reply, streaming=False, chat_id=chat_id, model=model)
    if _mixed_loc:
        if not isinstance(refined, dict):
            refined = {}
        refined["_missing_location"] = True
    try:
        _p._turn_volatile_var.set(bool(
            (refined and (
                refined.get("local_state") or refined.get("news")
                or refined.get("web") or refined.get("needs_location")))
            or _pure_loc or _mixed_loc
        ))
    except Exception:  # noqa: BLE001
        pass
    try:
        _turn_priority = float(_p._sched_priority(refined).get("score", 5.0))
    except Exception:  # noqa: BLE001
        _turn_priority = 5.0
    if _autonomous:
        _turn_priority = min(_turn_priority, _p.AUTONOMOUS_PRIORITY)
        _p.log.info("autonomous turn priority clamped to %.2f (foreground preempts)",
                 _turn_priority)
    try:
        await _p.mios_preempt.turn_boundary(task_id=str(chat_id), priority=_turn_priority)
    except Exception:  # noqa: BLE001 -- degrade-open: a seam failure never breaks a turn
        pass
    if _p.mios_preempt.QUEUE_ENABLE:
        try:
            _p.mios_preempt._TURN_QUEUE.enqueue(str(chat_id), _turn_priority)
            _p.mios_preempt._TURN_QUEUE.dispatch()
        except Exception:  # noqa: BLE001 -- degrade-open: the queue never breaks a turn
            pass
    _budget_turn_token = (chat_id if (_autonomous and _autonomous_source) else None)
    _budget_ok, _budget_reason = await _p._budget_admit(
        _p._scratchpad_key(body, chat_id), _autonomous_source, _budget_turn_token)
    if not _budget_ok:
        _p.log.warning("budget HARD-HALT: %s (chat=%s autonomous=%s)",
                    _budget_reason, chat_id, _autonomous)
        _halt_msg = (
            "I'm pausing here: this conversation has reached its aggregate "
            "compute budget for now (" + _budget_reason + "). Please try again "
            "shortly, or rephrase as a single focused request.")
        return _p.JSONResponse(content={
            "id": chat_id, "object": "chat.completion",
            "created": int(time.time()), "model": model,
            "choices": [{"index": 0,
                         "message": {"role": "assistant", "content": _halt_msg},
                         "finish_reason": "stop"}],
        })
    if _p._KERNEL:
        _kdec = _p._KERNEL.router.route(refined)
        _p.log.info("kernel dispatch: routing mode=%s", _kdec.mode)
        ctx = locals().copy()
        try:
            res = await _p._KERNEL.dispatcher.run(_kdec, **ctx)
            if session_replay_opt_in and session_id and isinstance(res, _p.JSONResponse):
                try:
                    res_body = json.loads(res.body.decode("utf-8"))
                    reply_content = res_body["choices"][0]["message"]["content"]
                    save_history = list(messages)
                    save_history.append({"role": "assistant", "content": reply_content})
                    await _p._save_gateway_session(session_id, save_history)
                except Exception as e:
                    _p.log.warning("failed to save JSON response to session %s: %s", session_id, e)
            return res
        finally:
            await _p._budget_release_inflight(_budget_turn_token)
    raise RuntimeError("Kernel not configured")
