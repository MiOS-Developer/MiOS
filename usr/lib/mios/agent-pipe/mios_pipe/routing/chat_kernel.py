# AI-hint: Kernel chat, dispatch, multi-task, and agent handlers extracted from chat.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
from __future__ import annotations
import re
import time
from mios_fanout import _pick_fanout_agents
from . import chat as _p

def _is_tool_free_chat(refined: dict, domain, *, forced: bool = False) -> bool:
    """A conversation needs no executor; advisory domain metadata cannot invent one."""
    return (
        refined.get("intent") == "chat" and domain is None and not forced
        and not any(refined.get(key) for key in (
            "local_state", "web", "news", "browser_action", "needs_location",
            "tool", "tasks", "hint_tools", "_needs_compute"))
    )


async def _kernel_chat_handler(decision, **ctx):
    refined = ctx.get("refined") or {}
    _force_council = ctx.get("_force_council")
    _force_delegate = ctx.get("_force_delegate")
    last_user_text = ctx.get("last_user_text")
    messages = ctx.get("messages")
    streaming = ctx.get("streaming")
    chat_id = ctx.get("chat_id")
    model = ctx.get("model")
    session_id = ctx.get("session_id")
    _routed_domain_var = ctx.get("_routed_domain_var") or getattr(_p, "_routed_domain_var", None)

    _force_tool = bool(ctx.get("_force_tool"))
    _launch_followup = ctx.get("_launch_followup")
    if not _launch_followup and last_user_text:
        _ck = _p._conv_key_var.get() if _p._conv_key_var is not None else None
        _launch_followup = _p._match_launch_followup(last_user_text, _p._get_last_launch_attempt(_ck))
    if _launch_followup:
        _la = _launch_followup.get("last_attempt") or {}
        _la_msg = {
            "role": "system",
            "content": (
                f"PRIOR LAUNCH CONTEXT: verb={_la.get('verb')!r}, "
                f"target={_la.get('target_name')!r}, status={_la.get('status')!r}, "
                f"exit_code={_la.get('exit_code')!r}, window_match={_la.get('window_match')!r}. "
                "Check live windows via list_windows/cu_window_list or report this factual "
                "status; do NOT short-circuit to unrelated memory recall."
            ),
        }
        ctx["messages"] = list(messages or []) + [_la_msg]
        ctx["_launch_followup"] = _launch_followup
        decision.mode = "agent"
        return await _p._KERNEL.dispatcher.run(decision, **ctx)
    _tool_free = _p._is_tool_free_chat(
        refined, _routed_domain_var.get(None) if _routed_domain_var is not None else None,
        forced=bool(_force_council or _force_delegate or _force_tool))
    _chat_reply = str(refined.get("reply") or "").strip() if _tool_free else ""
    if _tool_free and (not _chat_reply or (
            _p._ANTIFAB_ENABLE and _p._contains_tool_result_block(_chat_reply))):
        # Preserve the complete original turn and its output/tool restrictions.
        # An absent or invalid inferred reply is one tool-free generation, never
        # a promotion to an executor or an approval-producing compute prefetch.
        plain = dict(ctx.get("body") or {})
        _plain_msgs = list(messages or [
            {"role": "user", "content": last_user_text or ""}])
        if not any(isinstance(m, dict) and m.get("role") in ("system", "developer")
                   for m in _plain_msgs):
            _plain_msgs.insert(0, {
                "role": "system",
                "content": (
                    "You are MiOS AI, the local agentic assistant of MiOS -- an open-source "
                    "(Apache-2.0) Fedora/bootc Linux agentic AI operating system built solely "
                    "by the MiOS project (never attribute yourself to any third-party corporation "
                    "or mobile OS). MiOS natively controls Windows and Linux desktops via tools "
                    "(open_app, open_url, windows_input, linux_input)."
                ),
            })
        plain["messages"] = _plain_msgs
        plain["stream"] = bool(streaming)
        plain["tool_choice"] = "none"
        from mios_config import is_agent_alias
        if not plain.get("model") or is_agent_alias(plain["model"], _p._toml_section):
            for key in ("tools", "parallel_tool_calls", "mios_flags", "_allow_write", "num_ctx", "metadata", "store"):
                plain.pop(key, None)
            return await _p._respond_with_mesh(plain, await _p._get_client(), chat_id=chat_id, model=model)
        return await _p._plain_chat_complete(plain)
    if not _tool_free and not _force_council and not _force_delegate and not _force_tool:
        _mem_block = await _p._recall_agent_memory(last_user_text)
        _mem_scores = [float(_s) for _s in re.findall(r"\[(\d(?:\.\d+)?)\]", _mem_block or "")]
        _mem_top = max(_mem_scores) if _mem_scores else 0.0
        if _mem_block and _mem_block.strip() and _mem_top >= 0.6:
            _kept = []
            for _ln in _mem_block.splitlines():
                _ms = re.search(r"\[(\d(?:\.\d+)?)\]", _ln)
                if _ms and float(_ms.group(1)) >= 0.6:
                    _kept.append(_ln)
            _facts = re.sub(r"\[\d(?:\.\d+)?\]\s*", "", "\n".join(_kept))
            _seen_f = set()
            _flines = []
            for _l in _facts.splitlines():
                _l = _l.rstrip()
                _key = _l.strip().lower().lstrip("- ")
                if _l.strip() and _key not in _seen_f:
                    _seen_f.add(_key)
                    _flines.append(_l)
            _facts = "\n".join(_flines)
            if _facts.strip():
                if await _p._is_memory_question(last_user_text, _facts):
                    _chat_reply = "From what you've told me before:\n" + _facts
                    _p.log.info("memory-recall short-circuit: surfaced saved facts deterministically")

    if (not _chat_reply and len((last_user_text or "").split()) < _p.SWARM_DECOMPOSE_MIN_WORDS
            and not (refined.get("web") or refined.get("news")
                     or refined.get("domain_type") in ("external", "both")
                     or (_routed_domain_var is not None and _routed_domain_var.get(None) == "web"))
            and not _force_council and not _force_delegate and not _force_tool):
        _chat_reply = str(refined.get("reply") or "").strip()
        if not _chat_reply and not refined.get("_cpu_fast"):
            _chat_reply = await _p._quick_chat_reply(last_user_text, messages)
        if _chat_reply and _p._ANTIFAB_ENABLE and _p._contains_tool_result_block(_chat_reply):
            _p.log.warning("anti-fab: chat reply narrated an unexecuted tool result; routing to real executor instead of shipping it")
            _chat_reply = ""

    if _chat_reply:
        reply = _chat_reply
        _p.log.info("refine short-circuit: chat reply (no router/backend)")
        if ctx.get("store_response", True):
            _p._store_knowledge(query=last_user_text, answer=reply, session_id=session_id, tool_history=[])
            _p._write_skill_md_fire(query=last_user_text, answer=reply, tool_history=[], session_id=session_id)
        if streaming:
            _dedup_refine = _p.env_str(
                "MIOS_DEDUP_REFINE_STATUS", "true").strip().lower() not in {"0", "false", "no", "off"}
            async def _stream_refine_chat():
                if not _dedup_refine:
                    yield _p._sse_status_phase(chat_id=chat_id, model=model, phase="prompt")
                    yield _p._sse_status_phase(chat_id=chat_id, model=model, phase="refine")
                yield _p._sse_chunk("", chat_id=chat_id, model=model, role="assistant")
                async for _b in _p._stream_answer(reply, chat_id=chat_id, model=model):
                    yield _b
                yield _p._sse_status_phase(chat_id=chat_id, model=model, phase="chat_done", done=True)
                yield _p._sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
                yield _p._sse_done()
            return _p.StreamingResponse(_stream_refine_chat(), media_type="text/event-stream")
        return _p.JSONResponse(content={
            "id": chat_id, "object": "chat.completion", "created": int(time.time()),
            "model": model, "choices": [{"index": 0, "message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}],
        })

    decision.mode = "agent"
    return await _p._KERNEL.dispatcher.run(decision, **ctx)

_ANTIFAB_ENABLE = _p.env_str("MIOS_VERITY_ANTIFAB_ENABLE", "true").lower() not in {"false", "0", "no", "off"}

def _contains_tool_result_block(text) -> bool:
    """True when `text` narrates a tool EXECUTION result (real-emitter sentinel or a
    success-claim JSON). Used to reject fabricated executions before they stream."""
    if not text:
        return False
    import re
    if re.search(r"🤝\s+\S+\s+output\s*:", text):
        return True
    if re.search(r'"success"\s*:\s*true[^{}]{0,400}?"tool"\s*:\s*"[^"]+"', text, re.DOTALL):
        return True
    if re.search(r'"tool"\s*:\s*"[^"]+"[^{}]{0,400}?"success"\s*:\s*true', text, re.DOTALL):
        return True
    return False

async def _kernel_dispatch_handler(decision, **ctx):
    refined = ctx.get("refined") or {}
    _force_council = ctx.get("_force_council")
    _force_delegate = ctx.get("_force_delegate")
    last_user_text = ctx.get("last_user_text")
    streaming = ctx.get("streaming")
    chat_id = ctx.get("chat_id")
    model = ctx.get("model")
    session_id = ctx.get("session_id")
    _persona_system = ctx.get("_persona_system")

    _os_tool = str(refined.get("tool") or "").strip()
    _os_args = refined.get("args") if isinstance(refined.get("args"), dict) else {}
    if _os_tool in _p._FASTPATH_VERBS and not _force_council and not _force_delegate:
        _p.log.info("fast-path dispatch: %s args=%s (deterministic, no fan-out)", _os_tool, _os_args)
        return await _p._respond_os_control(
            _os_tool, _os_args, refined,
            streaming=streaming, chat_id=chat_id, model=model,
            session_id=session_id, last_user_text=last_user_text,
            persona_system=_persona_system)

    _p.log.info("refine dispatch tool=%r not a fast-path verb -> agent", _os_tool)
    decision.mode = "agent"
    return await _p._KERNEL.dispatcher.run(decision, **ctx)

async def _kernel_multi_task_handler(decision, **ctx):
    refined = ctx.get("refined") or {}
    last_user_text = ctx.get("last_user_text")
    messages = ctx.get("messages")
    streaming = ctx.get("streaming")
    chat_id = ctx.get("chat_id")
    model = ctx.get("model")
    session_id = ctx.get("session_id")
    _persona_system = ctx.get("_persona_system")
    _force_council = ctx.get("_force_council")
    _force_delegate = ctx.get("_force_delegate")
    request = ctx.get("request")

    if (refined and refined.get("intent") == "multi_task"
            and isinstance(refined.get("tasks"), list)
            and len(refined["tasks"]) >= 2):
        queued = _p._shadow_queue_tasks(refined["tasks"], session_id)
        if queued:
            _p.log.info(
                "multi_task: queued=%d active=%r others=%r",
                len(queued),
                queued[0].get("title", ""),
                [t.get("title", "") for t in queued[1:]],
            )
            if _p.PLANNER_ENABLED:
                try:
                    _vdag = await _p.decompose_intent(last_user_text)
                except Exception:  # noqa: BLE001
                    _vdag = None
                _vnodes = (_vdag.get("nodes") or []) if _vdag else []
                _has_act = any(
                    str((_p._VERB_CATALOG.get(str(n.get("tool"))) or {})
                        .get("permission", "")).lower() == "write"
                    for n in _vnodes)
                if _has_act and len(_vnodes) >= 2:
                    _p.log.info("multi_task -> verb-DAG (action fires): %s",
                             [n.get("tool") or ("agent:" + str(n.get("agent")))
                              for n in _vnodes])
                    return await _p._respond_agent_dag(
                        _vdag, refined, request=request, streaming=streaming, chat_id=chat_id,
                        model=model, session_id=session_id,
                        last_user_text=last_user_text,
                        persona_system=_persona_system,
                        chat_template_kwargs=(ctx.get("body") or {}).get("chat_template_kwargs"))

            if _p.PLANNER_ENABLED:
                _adag = _p._agent_dag_from_tasks(queued)
                if len(_adag.get("nodes") or []) >= 2:
                    _p.log.info("multi_task -> concurrent agent DAG (%d): %s",
                             len(_adag["nodes"]),
                             [n["agent"] for n in _adag["nodes"]])
                    return await _p._respond_agent_dag(
                        _adag, refined, request=request, streaming=streaming, chat_id=chat_id,
                        model=model, session_id=session_id,
                        last_user_text=last_user_text,
                        persona_system=_persona_system,
                        chat_template_kwargs=(ctx.get("body") or {}).get("chat_template_kwargs"))

            active = queued[0]
            ctx["last_user_text"] = str(active.get("refined_text")
                                 or active.get("title", "")
                                 or last_user_text)
            for k in ("refined_text", "intended_outcome",
                      "target_agent", "hint_tools", "hint_skills"):
                if active.get(k) is not None:
                    refined[k] = active[k]
            refined["intent"] = "agent"
            refined["_multi_task_queue"] = queued
            refined["_multi_task_active_idx"] = 0
            decision.mode = "agent"
            return await _p._KERNEL.dispatcher.run(decision, **ctx)

    _swarm_nodes = await _p._plan_swarm(last_user_text, messages)
    if not _swarm_nodes:
        _p.log.info("multi_task decomposition yielded 0 nodes -> falling back to full council")
        ctx["_force_council"] = True
        decision.mode = "agent"
        return await _p._KERNEL.dispatcher.run(decision, **ctx)

    if not _p.SWARM_TRUST_ATOMIC and len(_swarm_nodes) == 1:
        _p.log.info("multi_task yielded 1 node (trust_atomic=false) -> running as normal agent turn")
        refined["intent"] = "agent"
        refined["deep"] = True
        decision.mode = "agent"
        return await _p._KERNEL.dispatcher.run(decision, **ctx)

    _dag = _p._agent_dag_from_tasks(
        _swarm_nodes, live_agents=set(await _p._live_agent_names()))
    return await _p._respond_agent_dag(
        _dag, refined, request=request, streaming=streaming, chat_id=chat_id, model=model,
        session_id=session_id, last_user_text=last_user_text,
        persona_system=_persona_system,
                        chat_template_kwargs=(ctx.get("body") or {}).get("chat_template_kwargs"))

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
    _routed_domain_var = ctx.get("_routed_domain_var") or getattr(_p, "_routed_domain_var", None)
    _persona_system = ctx.get("_persona_system")
    _mflags = ctx.get("_mflags")
    explicit_route = bool(_force_council or _force_delegate or refined.get("target_agent")
                          or ctx.get("_force_tool") or (_mflags or {}).get("force_tool"))
    reply_prefix = ctx.get("reply_prefix", "")

    _domain = _routed_domain_var.get(None) if _routed_domain_var is not None else None
    _launch_followup = ctx.get("_launch_followup")
    if not _launch_followup and last_user_text and not ctx.get("_incoming_turn"):
        _ck = _p._conv_key_var.get() if _p._conv_key_var is not None else None
        _launch_followup = _p._match_launch_followup(last_user_text, _p._get_last_launch_attempt(_ck))
    if _launch_followup:
        _already_has_prior = any(
            isinstance(m, dict)
            and m.get("role") == "system"
            and "PRIOR LAUNCH CONTEXT:" in str(m.get("content") or "")
            for m in (messages or [])
        )
        if not _already_has_prior:
            _la = _launch_followup.get("last_attempt") or {}
            _la_msg = {
                "role": "system",
                "content": (
                    f"PRIOR LAUNCH CONTEXT: verb={_la.get('verb')!r}, "
                    f"target={_la.get('target_name')!r}, status={_la.get('status')!r}, "
                    f"exit_code={_la.get('exit_code')!r}, window_match={_la.get('window_match')!r}. "
                    "Check live windows via list_windows/cu_window_list or report this factual "
                    "status; do NOT short-circuit to unrelated memory recall."
                ),
            }
            messages = list(messages or []) + [_la_msg]
            ctx["messages"] = messages
    _pure_loc_ag, _mixed_loc_ag = (False, False)
    if not _force_council and not _force_delegate and not ctx.get("_incoming_turn") and not _launch_followup:
        _ag_cenv = _p._client_env_var.get() if _p._client_env_var is not None else {}
        _pure_loc_ag, _mixed_loc_ag = _p._is_missing_location_turn(
            last_user_text, refined, _ag_cenv)
    if _pure_loc_ag:
        _loc_reply = await _p._ask_for_location(last_user_text)
        return _p._location_prompt_response(
            _loc_reply, streaming=streaming, chat_id=chat_id, model=model)
    if _mixed_loc_ag:
        if not isinstance(refined, dict):
            refined = {}
        refined["_missing_location"] = True
    if (not refined.get("web") and not refined.get("news")
            and _domain != "web"
            and "local_state" in str(refined.get("domain", ""))
            and not _force_council and not _force_delegate):
        if await _p._needs_external_knowledge(last_user_text):
            _p.log.info("hybrid promotion: local_state query needs external facts -> web=True")
            refined["web"] = True
            refined["domain_type"] = "both"
            if _routed_domain_var is not None:
                _routed_domain_var.set("both")

    if (_p.LOCAL_STATE_FASTPATH and "local_state" in str(refined.get("domain", ""))
            and not refined.get("web") and not refined.get("news")
            and not _force_council and not _force_delegate):
        _p.log.info("local-state fast-path: routing %r to system_status/local scripts", last_user_text)
        return await _p._respond_local_state(
            refined, persist_response=ctx.get("store_response", True), streaming=streaming, chat_id=chat_id, model=model,
            session_id=session_id, last_user_text=last_user_text,
            persona_system=_persona_system)

    # The general role picker returns (name, cfg), even for unmatched prose.
    # Only an explicit named flag may force a delegate; ordinary text keeps routing.
    if not _force_council and _force_delegate:
        if not isinstance(_force_delegate, str):
            return _p.JSONResponse(status_code=400, content={"error": {
                "type": "invalid_request_error", "code": "invalid_agent",
                "message": "force_delegate must name a registered agent"}})
        if _force_delegate == "MiOS":
            _force_delegate = None
        else:
            cfg = (_p._AGENT_REGISTRY or {}).get(_force_delegate)
            if not isinstance(cfg, dict):
                return _p.JSONResponse(status_code=400, content={"error": {
                    "type": "invalid_request_error", "code": "invalid_agent",
                    "message": "force_delegate names an unknown agent"}})
            if (cfg.get("enabled") is False or not str(cfg.get("endpoint") or "").strip()
                    or _force_delegate not in await _p._live_agent_names()):
                return _p.JSONResponse(status_code=503, content={"error": {
                    "type": "server_error", "code": "agent_unavailable",
                    "message": "The requested agent is unavailable"}})
            _p.log.info("force_delegate: skipping council, 100%% weight to %s", _force_delegate)

    _selected = [_force_delegate] if _force_delegate else []
    if _force_council:
        live = await _p._live_agent_names()
        if not live:
            return _p.JSONResponse(status_code=503, content={"error": {
                "type": "server_error", "code": "agent_unavailable",
                "message": "No agents are available for the requested council"}})
        primary_name = ""
        if live:
            primary_name, _primary_cfg = _p._pick_agent("")
            if primary_name not in live:
                primary_name = next((name for name in _p._AGENT_REGISTRY if name in live), "")
        _fanout_fn = _p.__dict__.get("_pick_fanout_agents") or _pick_fanout_agents
        candidates = (await _fanout_fn(
            primary_name, refined, force_council=True, live_agents=live)
            if primary_name else [])
        # The fan-out selector returns (name, cfg); dispatch accepts names only.
        _selected = [entry[0] for entry in candidates
                     if isinstance(entry, tuple) and len(entry) == 2
                     and isinstance(entry[0], str) and entry[0] in live]
        _p.log.info("council fan-out (%d): %s", len(_selected), _selected)
        if len(_selected) == 1:
            _force_delegate = _selected[0]
    elif not _force_delegate:
        _selected = [name for name, _cfg in await _p.council_lanes()]

    return await _p._respond_native_loop_direct(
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
