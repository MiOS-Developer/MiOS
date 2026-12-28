# AI-hint: REFINE intent-classifier extracted verbatim from server.py (refactor R5/mios_refine wave).
# AI-doc: usr/share/doc/mios/manual/routing.md

from mios_lanes_resolver import _pick_inference_backend, _inference_headers

import asyncio
import json
import inspect
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import re
import time
from typing import Optional, Callable, Any

import httpx

import mios_tokenize
from mios_jsonsalvage import loads_lenient as _loads_lenient
from mios_grounding import (
    _env_grounding, _env_grounding_static, _env_grounding_dynamic,
    _REQUESTED_TIME_WINDOW_PROMPT, _REQUESTED_TIME_WINDOW_SCHEMA,
    _temporal_reference, _temporal_reference_prompt, _refine_requested_time_window)
from mios_routing import _deterministic_action_route
from mios_dci import dci_critic_pass, DCI_ENABLED, DCI_FLOW_TRIGGER_CONF

log = None
_AGENT_REGISTRY: dict = {}
_VERB_CATALOG: dict = {}
_routed_domain_var = None
_over_global_ceiling = None
_resolve_verb_key = None
_route_domain = None
_db_fire = None
_db_post = None
_db_create = None
REFINE_ENABLED = False
REFINE_MODEL = ""
REFINE_ENDPOINT = ""
REFINE_MAX_TOKENS = 700
REFINE_TIMEOUT_S = 30
REFINE_ATTEMPTS = 2
resolve_preferences = None
_OS_CONTROL_VERBS_RENDERED = ""
_BROWSER_ACTION_ALT = ""
_WEB_SEARCH_TRIGGERS: list = []
_WEB_SEARCH_CONTEXTS: list = []
_REMEMBER_TRIGGERS: list = []
_FASTPATH_VERBS = frozenset()
_ROUTING_ENABLE = False
_ROUTING_DOMAINS: dict = {}
REFINE_CHAT_CHARS = 40              # prompt cue: chat is for very short conversational input
REFINE_DISPATCH_CHARS = 60         # prompt cue: dispatch is for short verb invocations
REFINE_PROMOTE_CHARS = 100         # >this -> promote a shallow chat/dispatch to agent (also a prompt cue)
REFINE_DISPATCH_ARG_MAX_WORDS = 3  # a dispatch arg with more words is a semantic phrase -> agent
_emit_session_event = None
CRITIC_REFINE_ENABLED = True
CRITIC_REFINE_MAX = 1
CRITIC_REFINE_MIN_CHARS = 500

def configure(*, logger=None, agent_registry=None, verb_catalog=None,
              routed_domain_var=None, over_global_ceiling=None,
              resolve_verb_key=None, route_domain=None,
              db_fire=None, db_post=None, db_create=None,
              refine_enabled=None, refine_model=None, refine_endpoint=None,
              refine_max_tokens=None, refine_timeout_s=None, refine_attempts=None,
              os_control_verbs_rendered=None, browser_action_alt=None,
              web_search_triggers=None, web_search_contexts=None,
              remember_triggers=None, fastpath_verbs=None,
              routing_enable=None, routing_domains=None,
              promote_chars=None, dispatch_arg_max_words=None,
              chat_chars=None, dispatch_chars=None,
              emit_session_event=None, critic_refine_enabled=None,
              critic_refine_max=None, critic_refine_min_chars=None,
              resolve_preferences_inject=None) -> None:
    global log, _AGENT_REGISTRY, _VERB_CATALOG, _routed_domain_var
    global _over_global_ceiling, _resolve_verb_key, _route_domain
    global _db_fire, _db_post, _db_create
    global REFINE_ENABLED, REFINE_MODEL, REFINE_ENDPOINT, REFINE_MAX_TOKENS
    global REFINE_TIMEOUT_S, REFINE_ATTEMPTS, resolve_preferences
    global _OS_CONTROL_VERBS_RENDERED, _BROWSER_ACTION_ALT
    global _WEB_SEARCH_TRIGGERS, _WEB_SEARCH_CONTEXTS, _REMEMBER_TRIGGERS, _FASTPATH_VERBS
    global _ROUTING_ENABLE, _ROUTING_DOMAINS
    global REFINE_CHAT_CHARS, REFINE_DISPATCH_CHARS, REFINE_PROMOTE_CHARS
    global REFINE_DISPATCH_ARG_MAX_WORDS, _REFINE_SYSTEM
    global _emit_session_event, CRITIC_REFINE_ENABLED, CRITIC_REFINE_MAX, CRITIC_REFINE_MIN_CHARS

    if resolve_preferences_inject is not None:
        resolve_preferences = resolve_preferences_inject
    if logger is not None:
        log = logger
    if agent_registry is not None:
        _AGENT_REGISTRY = agent_registry
    if verb_catalog is not None:
        _VERB_CATALOG = verb_catalog
    if routed_domain_var is not None:
        _routed_domain_var = routed_domain_var
    if over_global_ceiling is not None:
        _over_global_ceiling = over_global_ceiling
    if resolve_verb_key is not None:
        _resolve_verb_key = resolve_verb_key
    if route_domain is not None:
        _route_domain = route_domain
    if db_fire is not None:
        _db_fire = db_fire
    if db_post is not None:
        _db_post = db_post
    if db_create is not None:
        _db_create = db_create
    if refine_enabled is not None:
        REFINE_ENABLED = refine_enabled
    if refine_model is not None:
        REFINE_MODEL = refine_model
    if refine_endpoint is not None:
        REFINE_ENDPOINT = refine_endpoint
    if refine_max_tokens is not None:
        REFINE_MAX_TOKENS = refine_max_tokens
    if refine_timeout_s is not None:
        REFINE_TIMEOUT_S = refine_timeout_s
    if refine_attempts is not None:
        REFINE_ATTEMPTS = refine_attempts
    if os_control_verbs_rendered is not None:
        _OS_CONTROL_VERBS_RENDERED = os_control_verbs_rendered
    if browser_action_alt is not None:
        _BROWSER_ACTION_ALT = browser_action_alt
    if web_search_triggers is not None:
        _WEB_SEARCH_TRIGGERS = web_search_triggers
    if web_search_contexts is not None:
        _WEB_SEARCH_CONTEXTS = web_search_contexts
    if remember_triggers is not None:
        _REMEMBER_TRIGGERS = remember_triggers
    if fastpath_verbs is not None:
        _FASTPATH_VERBS = fastpath_verbs
    if routing_enable is not None:
        _ROUTING_ENABLE = routing_enable
    if routing_domains is not None:
        _ROUTING_DOMAINS = routing_domains
    if emit_session_event is not None:
        _emit_session_event = emit_session_event
    if critic_refine_enabled is not None:
        CRITIC_REFINE_ENABLED = critic_refine_enabled
    if critic_refine_max is not None:
        CRITIC_REFINE_MAX = critic_refine_max
    if critic_refine_min_chars is not None:
        CRITIC_REFINE_MIN_CHARS = critic_refine_min_chars
    _cuts_changed = False
    if chat_chars is not None:
        REFINE_CHAT_CHARS = int(chat_chars)
        _cuts_changed = True
    if dispatch_chars is not None:
        REFINE_DISPATCH_CHARS = int(dispatch_chars)
        _cuts_changed = True
    if promote_chars is not None:
        REFINE_PROMOTE_CHARS = int(promote_chars)
        _cuts_changed = True
    if dispatch_arg_max_words is not None:
        REFINE_DISPATCH_ARG_MAX_WORDS = int(dispatch_arg_max_words)
    if _cuts_changed:
        _REFINE_SYSTEM = _build_refine_system()


async def refine_intent(user_text: str,
                        history: list = None,
                        on_token: Optional[Callable[[str, bool], Any]] = None, *,
                        on_event=None, chat_template_kwargs=None) -> Optional[dict]:
    """Bound the whole refine pass, including an otherwise continuously live SSE stream."""
    _dl = float(REFINE_TIMEOUT_S)
    if _dl >= 10.0:
        try:
            from mios_lanes_resolver import _should_bypass_light_cpu_proxy, is_cpu_node_endpoint
            if (is_cpu_node_endpoint(REFINE_ENDPOINT)
                    or await _should_bypass_light_cpu_proxy(REFINE_ENDPOINT, REFINE_MODEL)):
                _dl = max(_dl, 105.0)
        except Exception:
            pass
    deadline = asyncio.timeout(_dl)
    current = {"active": False, "closed": False}
    async def events(value):
        from mios_sse import emit_stream_event
        if value["kind"] == "start":
            current.update(active=True, closed=False, attempt=value.get("attempt", 0), model=value["model"])
        if value.get("model"):
            current["model"] = value["model"]
        await emit_stream_event(on_event, value)
        if value["kind"] in {"done", "error"}:
            current["closed"] = True
    try:
        async with deadline:
            result = await _refine_intent(user_text, history, on_token,
                **({"on_event": events, "chat_template_kwargs": chat_template_kwargs} if on_event is not None else {}))
            if on_event is not None and current["active"] and not current["closed"]:
                await events({"kind": "done" if isinstance(result, dict) else "error",
                    "model": current["model"], "lane": "refine", "attempt": current["attempt"],
                    **({"finish_reason": "stop"} if isinstance(result, dict) else {"error": "refine_unavailable"})})
    except TimeoutError:
        if not deadline.expired():
            raise
        log.warning("refine: total deadline exceeded after %ss", _dl)
        result = None
    return result

_LOCATED_WEATHER_RE = re.compile(
    r"(?:"
    r"\b(?:weather|forecast)(?:\s+(?:like|right\s+now|today|tonight|tomorrow|this\s+week|for\s+today|for\s+tomorrow))*"
    r"\s+(?:in|for|at|around)\s+"
    r"(?!me\b|here\b|my\b|the\b|this\b|today\b|tomorrow\b|now\b|home\b|local\b)([A-Za-z][A-Za-z .'-]{1,40})"
    r"|^\s*([A-Za-z][A-Za-z.'-]{2,30})(?:'s)?\s+(?:weather|forecast)(?:\s+(?:today|tonight|tomorrow|now))?\s*\??\s*$"
    r")",
    re.I,
)
_WEATHER_NON_LOC_RE = re.compile(
    r"\b(?:explain|describe|define|how\s+(?:do|does|did|to)|why\s+(?:do|does|did|is|are)|"
    r"models?|patterns?|phenomena|theory|science|python|bash|script|code|api|widget|compare)\b"
    r"|\b(?:and|then)\b|[;\n]",
    re.I,
)


def _deterministic_located_weather_route(user_text: str) -> Optional[dict]:
    s = (user_text or "").strip()
    if not s or len(s) > 120 or _WEATHER_NON_LOC_RE.search(s):
        return None
    m = _LOCATED_WEATHER_RE.search(s)
    if not m:
        return None
    place = (m.group(1) or m.group(2) or "").strip(" ?.!\"'")
    if not place or place.lower() in {"what", "whats", "what's", "current", "local", "today", "tomorrow"}:
        return None
    return {
        "intent": "agent",
        "refined_text": s,
        "intended_outcome": "Look up current weather/forecast",
        "web": True,
        "news": False,
        "local_state": False,
        "needs_location": False,
        "browser_action": False,
        "domain_type": "external",
        "tool": "web_search",
        "hint_tools": ["web_search"],
        "_needs_compute": False,
        "_deterministic": True,
    }


async def _refine_intent(user_text: str,
                        history: list = None,
                        on_token: Optional[Callable[[str, bool], Any]] = None, *,
                        on_event=None, chat_template_kwargs=None) -> Optional[dict]:
    if not REFINE_ENABLED or not user_text or not user_text.strip():
        return None
    deterministic = _deterministic_action_route(user_text)
    if (deterministic and deterministic.get("tool") in _FASTPATH_VERBS
            and deterministic.get("intent") == "dispatch"):
        return deterministic
    w_det = _deterministic_located_weather_route(user_text)
    if w_det:
        return w_det
    endpoint, selected_model = await _pick_inference_backend(
        REFINE_ENDPOINT, REFINE_MODEL, endpoint_env=("MIOS_REFINE_ENDPOINT",),
        model_env=("MIOS_REFINE_MODEL",))
    _cpu_refine = False
    try:
        from mios_lanes_resolver import is_cpu_node_endpoint as _is_cpu_ep
        _cpu_refine = bool(_is_cpu_ep(endpoint))
    except Exception:
        _cpu_refine = False
    _refine_structured = env_str(
        "MIOS_REFINE_STRUCTURED", "true").strip().lower() not in {"0", "false", "no", "off"}
    _refine_stream_structured = env_str(
        "MIOS_REFINE_STREAM_STRUCTURED", "true").strip().lower() not in {"0", "false", "no", "off"}
    if (on_token or on_event) and not _refine_stream_structured:
        _refine_structured = False
    from mios_sse import visible_thinking_payload, target_thinking_config
    _visible_options = visible_thinking_payload({}, model_config=target_thinking_config(endpoint, selected_model),
        caller_template=chat_template_kwargs)
    if on_event is not None and _visible_options["chat_template_kwargs"]["enable_thinking"]:
        # Grammar applies to the JSON answer, not the model's reasoning prelude.
        # Let the existing validated JSON parser handle this visible path, with
        # the configured full budget rather than the hidden 200-token cap.
        _refine_structured = False

    if _cpu_refine and _refine_structured:
        static_parts = [_REFINE_SYSTEM_CPU]
    else:
        static_parts = [
            _REFINE_SYSTEM_LITE,
            _REQUESTED_TIME_WINDOW_PROMPT_LITE if _refine_structured else _REQUESTED_TIME_WINDOW_PROMPT,
        ]
    if _refine_structured:
        if _AGENT_REGISTRY and not _cpu_refine:
            agents_summary = ", ".join(f"{n}({c.get('role','?')})" for n, c in _AGENT_REGISTRY.items())
            static_parts.append(f"Sub-agents: {agents_summary}")
    else:
        agents_summary = "\n".join(
            f"  - {n}: role={c.get('role','?')} "
            f"strengths={','.join(c.get('strengths') or [])[:80]}"
            for n, c in _AGENT_REGISTRY.items()
        )
        static_parts.append(_env_grounding_static())
        static_parts.append(f"Registered sub-agents:\n{agents_summary}")
        if _OS_CONTROL_VERBS_RENDERED:
            static_parts.append(
                "Action-verb catalog (for intent=dispatch -- map a single\n"
                "concrete app / window / URL action, OR a recurring 'every N' /\n"
                "'each day' standing request, to exactly ONE of these):\n"
                + _OS_CONTROL_VERBS_RENDERED
            )
        if _VERB_CATALOG:
            static_parts.append(
                "VALID verb names -- for `hint_tools` (and `tool`) use ONLY "
                "these EXACT names; NEVER invent a plausible-sounding name (no "
                "'journalctl_tail', 'flight_search', 'system_service_status'). "
                "If none fits, leave hint_tools empty:\n"
                + ", ".join(sorted(_VERB_CATALOG.keys()))
            )

    if resolve_preferences:
        pref = await resolve_preferences(user_text)
        if pref and "app" in pref:
            app_info = pref["app"]
            static_parts.append(
                f"Personalized User Preference matched for '{user_text}':\n"
                f"Target App: {app_info.get('short_name', '')} (id: {app_info.get('app_id', '')})\n"
                "Prefer this app when fulfilling the user's intent if applicable."
            )

    temporal_reference = _temporal_reference()
    dyn = "" if _refine_structured else _env_grounding_dynamic()
    system = "\n\n".join(static_parts) + "\n\n" + dyn + _temporal_reference_prompt(temporal_reference)
    msgs = [{"role": "system", "content": system}]
    if history:
        for h in history[-2:]:
            if isinstance(h, dict) and h.get("role") in ("user", "assistant"):
                msgs.append({"role": h["role"],
                             "content": mios_tokenize.truncate_to_tokens(
                                 _compact_history_content(str(h.get("content", ""))), 250)})  # WS-A5 seam (was [:200])

    _u_content = user_text[-1500:]
    if not _refine_structured and not (on_token or on_event):
        _u_content += " /no_think"
    msgs.append({"role": "user", "content": _u_content})

    payload = {
        "model": REFINE_MODEL,
        "messages": msgs,
        "temperature": 0.0,
        "max_tokens": min(int(REFINE_MAX_TOKENS), 200) if _refine_structured else REFINE_MAX_TOKENS,
        "stream": bool(on_token or on_event),
    }
    if _refine_structured:
        _rv = sorted(_VERB_CATALOG.keys())
        if _cpu_refine:
            payload["response_format"] = {"type": "json_schema", "json_schema": {
                "name": "mios_refine_cpu", "strict": True, "schema": {
                    "type": "object", "additionalProperties": False,
                    "properties": {
                        "intent": {"type": "string",
                                   "enum": ["chat", "dispatch", "agent", "multi_task"]},
                        "refined_text": {"type": ["string", "null"]},
                        "web": {"type": "boolean"},
                        "news": {"type": "boolean"},
                        "local_state": {"type": "boolean"},
                        "needs_location": {"type": "boolean"},
                        "hint_tools": {"type": "array",
                                       "items": {"type": "string", "enum": _rv}},
                        "tool": {"type": ["string", "null"], "enum": _rv + [None]},
                        "args": {"type": ["object", "null"], "additionalProperties": True},
                        "reply": {"type": ["string", "null"]},
                    },
                    "required": ["intent", "refined_text", "web", "news", "local_state",
                                 "needs_location", "hint_tools", "tool", "args", "reply"]}}}
        else:
            payload["response_format"] = {"type": "json_schema", "json_schema": {
                "name": "mios_refine", "strict": True, "schema": {
                    "type": "object", "additionalProperties": False,
                    "properties": {
                        "intent": {"type": "string",
                                   "enum": ["chat", "dispatch", "agent", "multi_task"]},
                        "refined_text": {"type": ["string", "null"]},
                        "news": {"type": "boolean"},
                        "requested_time_window": _REQUESTED_TIME_WINDOW_SCHEMA,
                        "web": {"type": "boolean"},
                        "local_state": {"type": "boolean"},
                        "needs_location": {"type": "boolean"},
                        "browser_action": {"type": "boolean"},
                        "domain_type": {"type": ["string", "null"]},
                        "state_scope": {"type": ["string", "null"]},
                        "inventory_filter": {"type": ["string", "null"]},
                        "intended_outcome": {"type": ["string", "null"]},
                        "target_agent": {"type": ["string", "null"]},
                        "hint_tools": {"type": "array",
                                       "items": {"type": "string", "enum": _rv}},
                        "tool": {"type": ["string", "null"], "enum": _rv + [None]},
                        "args": {"type": ["object", "null"], "additionalProperties": True},
                        "reply": {"type": ["string", "null"]},
                        "tasks": {"type": ["array", "null"], "items": {
                            "type": "object", "additionalProperties": False,
                            "properties": {
                                "title": {"type": "string"},
                                "refined_text": {"type": "string"},
                                "web": {"type": "boolean"},
                                "local_state": {"type": "boolean"}},
                            "required": ["title", "refined_text", "web", "local_state"]}}},
                    "required": ["intent", "refined_text", "news", "requested_time_window", "web", "local_state",
                                 "needs_location", "browser_action", "domain_type",
                                 "state_scope", "inventory_filter", "intended_outcome",
                                 "target_agent", "hint_tools", "tool", "args", "reply",
                                 "tasks"]}}}
        payload["chat_template_kwargs"] = {"enable_thinking": False}
    if on_event is not None:
        payload["chat_template_kwargs"] = _visible_options["chat_template_kwargs"]
    payload["model"] = selected_model
    url = f"{endpoint}/chat/completions"
    t0 = time.time()
    _eff_timeout = max(float(REFINE_TIMEOUT_S), 100.0) if _cpu_refine else float(REFINE_TIMEOUT_S)
    _eff_attempts = 1 if _cpu_refine else REFINE_ATTEMPTS
    async def _call_on_token(token_val: str, is_re: bool):
        if on_token:
            try:
                if inspect.iscoroutinefunction(on_token):
                    await on_token(token_val, is_re)
                else:
                    on_token(token_val, is_re)
            except Exception as _cb_err:
                log.warning("Error in on_token: %s", _cb_err)

    body = None
    for _attempt in range(_eff_attempts):
        try:
            if on_event is not None:
                from mios_sse import collect_chat_stream, emit_stream_event
                await emit_stream_event(on_event, {"kind": "start", "model": selected_model,
                    "lane": "refine", "attempt": _attempt, "endpoint": endpoint})
                async def delta(value):
                    await emit_stream_event(on_event, {**value, "lane": "refine", "attempt": _attempt})
                async with httpx.AsyncClient(timeout=_eff_timeout) as s:
                    body = await collect_chat_stream(s, url, payload,
                        headers=_inference_headers(endpoint), timeout=_eff_timeout, on_delta=delta)
                    choice = body["choices"][0]
                    if choice["finish_reason"] != "stop" or choice["message"].get("tool_calls"):
                        raise ValueError("invalid refine completion")
                break
            elif on_token:
                async with httpx.AsyncClient(timeout=_eff_timeout) as s:
                    async with s.stream("POST", url, json=payload, headers=_inference_headers(endpoint)) as r:
                        if r.status_code != 200:
                            err_txt = await r.aread()
                            log.warning("refine stream: backend %s in %.1fs: %s", r.status_code, time.time() - t0, err_txt[:200])
                            return None
                        content_chunks = []
                        in_think = False
                        buffer = ""
                        async for chunk in r.aiter_text():
                            buffer += chunk
                            while "\n" in buffer:
                                line, buffer = buffer.split("\n", 1)
                                line = line.strip()
                                if not line:
                                    continue
                                if line.startswith("data:"):
                                    data_str = line[5:].strip()
                                    if data_str == "[DONE]":
                                        continue
                                    try:
                                        data = json.loads(data_str)
                                        choices = data.get("choices") or []
                                        if not choices:
                                            continue
                                        delta = choices[0].get("delta") or {}

                                        r_val = delta.get("reasoning_content") or delta.get("reasoning")
                                        if r_val:
                                            await _call_on_token(r_val, True)
                                            continue

                                        c_val = delta.get("content") or ""
                                        if c_val:
                                            temp = c_val
                                            if "<think>" in temp:
                                                in_think = True
                                                parts = temp.split("<think>", 1)
                                                if parts[0]:
                                                    await _call_on_token(parts[0], False)
                                                if parts[1]:
                                                    await _call_on_token(parts[1], True)
                                                continue
                                            if "</think>" in temp:
                                                in_think = False
                                                parts = temp.split("</think>", 1)
                                                if parts[0]:
                                                    await _call_on_token(parts[0], True)
                                                if parts[1]:
                                                    content_chunks.append(parts[1])
                                                    await _call_on_token(parts[1], False)
                                                continue

                                            if in_think:
                                                await _call_on_token(c_val, True)
                                            else:
                                                content_chunks.append(c_val)
                                                await _call_on_token(c_val, False)
                                    except Exception as e:
                                        pass
                        full_content = "".join(content_chunks)
                        body = {
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": full_content
                                }
                            }]
                        }
                        break
            else:
                async with httpx.AsyncClient(timeout=_eff_timeout) as s:
                    r = await s.post(url, json=payload,
                                     headers=_inference_headers(endpoint))
                    if r.status_code != 200:
                        log.warning("refine: backend %s in %.1fs: %s", r.status_code, time.time() - t0, r.text[:200])
                        return None
                    body = r.json()
                    break
        except (httpx.HTTPError, asyncio.TimeoutError) as e:
            log.warning("refine: timeout/http error after %.1fs (attempt %d/%d): %s",
                        time.time() - t0, _attempt + 1, REFINE_ATTEMPTS, e)
            if on_event is not None:
                from mios_sse import emit_stream_event
                await emit_stream_event(on_event, {"kind": "error", "model": selected_model,
                    "lane": "refine", "attempt": _attempt, "error": "refine_transport_error"})
            if _attempt + 1 >= REFINE_ATTEMPTS:
                return None
            if _over_global_ceiling():
                log.warning("refine: host over ceiling -> skip retry, degrade-open")
                return None
            continue
        except Exception as e:
            log.warning("refine unexpected error: %s", e)
            return None
    if body is None:
        return None
    elapsed = time.time() - t0
    choices = body.get("choices") or []
    msg = (choices[0].get("message") if choices else {}) or {}
    content = (msg.get("content") or "").strip()
    if not content:
        log.warning("refine: %.1fs empty_content", elapsed)
        return None
    content = re.sub(r"<think>.*?</think>\s*", "", content,
                     flags=re.DOTALL | re.IGNORECASE)
    content = re.sub(r"^\s*```(?:json)?\s*\n?", "", content)
    content = re.sub(r"\n?```\s*$", "", content)
    try:
        parsed = _loads_lenient(content)
    except json.JSONDecodeError as e:
        parsed = _loads_lenient(content)
        if isinstance(parsed, dict) and parsed.get("intent"):
            log.warning("refine: %.1fs parse_fail REPAIRED (%s) -> intent=%s",
                        elapsed, e.msg, parsed.get("intent"))
        else:
            parsed = _salvage_refine_dispatch(content)
            if parsed is not None:
                log.warning(
                    "refine: %.1fs parse_fail SALVAGED prose -> dispatch %s args=%s",
                    elapsed, parsed.get("tool"), parsed.get("args"))
            else:
                log.warning("refine: %.1fs parse_fail: %s; preview=%r",
                            elapsed, e, content[:200])
                return None
    if not isinstance(parsed, dict):
        log.warning("refine: %.1fs not_dict type=%s",
                    elapsed, type(parsed).__name__)
        return None
    if not isinstance(parsed.get("refined_text"), str) or not parsed["refined_text"].strip():
        parsed["refined_text"] = user_text
    log.info("refine: %.1fs [%s] intent=%s domain=%s target=%s",
             elapsed, selected_model, parsed.get("intent"),
             parsed.get("domain_type"), parsed.get("target_agent"))
    parsed["_elapsed_s"] = round(elapsed, 1)
    parsed["_model"] = selected_model
    parsed["_endpoint"] = endpoint.rstrip("/").removesuffix("/v1")
    for flag in ("news", "needs_location", "browser_action"):
        value = parsed.get(flag)
        parsed[flag] = value is True or (
            isinstance(value, str) and value.strip().lower() in {"true", "1", "yes"})
    _refine_requested_time_window(parsed, temporal_reference, user_text)
    _ht = parsed.get("hint_tools")
    if isinstance(_ht, list) and _ht and _VERB_CATALOG:
        _folded_keys = {v.replace("-", "_").rstrip("s") for v in _VERB_CATALOG}
        _kept, _dropped = [], []
        for _h in _ht:
            if not isinstance(_h, str) or not _h.strip():
                continue
            _hs = _h.strip()
            _fold = _hs.lower().replace("-", "_").rstrip("s")
            if (_resolve_verb_key(_hs) in _VERB_CATALOG
                    or _fold in _VERB_CATALOG or _fold in _folded_keys):
                _kept.append(_hs)
            else:
                _dropped.append(_hs)
        parsed["hint_tools"] = _kept
        if _dropped:
            log.info("refine: dropped %d hallucinated hint_tool(s): %s",
                     len(_dropped), _dropped)
    if not parsed["browser_action"] and _BROWSER_ACTION_ALT:
        try:
            import re as _re_brd
            _utb = user_text or ""
            if _re_brd.search(r'https?://', _utb) and _re_brd.search(
                    r'\b(?:' + _BROWSER_ACTION_ALT + r')\b', _utb, _re_brd.I):
                parsed["browser_action"] = True
                if parsed.get("intent") in ("dispatch", "chat"):
                    parsed["intent"] = "agent"
        except Exception:
            pass

    _ls = parsed.get("local_state")
    parsed["local_state"] = (_ls is True) or (
        isinstance(_ls, str) and _ls.strip().lower() in {"true", "1", "yes"})
    _dt = parsed.get("domain_type")
    _dt = _dt.strip().lower() if isinstance(_dt, str) else ""
    if _dt not in ("internal", "external", "both"):
        if parsed.get("intent") == "chat" and not any(parsed.get(key) for key in
                ("local_state", "web", "news", "browser_action")):
            _dt = None
        else:
            _dt = "internal" if parsed.get("local_state") else "external"
    if parsed.get("local_state") and (parsed.get("web") or parsed.get("news")):
        _dt = "both"
    parsed["domain_type"] = _dt
    try:
        import re as _re_vr
        _utl = user_text or ""
        if _WEB_SEARCH_TRIGGERS and _WEB_SEARCH_CONTEXTS:
            _wt = "|".join(_re_vr.escape(p) for p in _WEB_SEARCH_TRIGGERS)
            _wc = "|".join(_re_vr.escape(p) for p in _WEB_SEARCH_CONTEXTS)
            if _re_vr.search(rf'\b(?:{_wt})\b.{{0,40}}\b(?:{_wc})\b', _utl, _re_vr.I):
                parsed["web"] = True
                parsed["local_state"] = False
                if parsed.get("intent") == "chat":
                    parsed["intent"] = "agent"
        if _REMEMBER_TRIGGERS and "remember" in (_VERB_CATALOG or {}):
            _rt = "|".join(_re_vr.escape(p) for p in _REMEMBER_TRIGGERS)
            _rm = _re_vr.match(rf'\s*(?:please\s+)?(?:{_rt})(?:\s+that)?\s+(.+)',
                               _utl, _re_vr.I)
            if _rm:
                _fact = _re_vr.split(r',?\s*\b(?:then|and then)\b', _rm.group(1),
                                     maxsplit=1)[0].strip().rstrip('.')
                if _fact:
                    parsed["intent"] = "dispatch"
                    parsed["tool"] = "remember"
                    parsed["args"] = {"fact": _fact}
    except Exception:
        pass
    if parsed.get("intent") == "chat":
        _ut = (user_text or "").strip()
        _looks_actionable = (
            _ut.startswith(("mios-", "/", "./", "sudo ", "systemctl ",
                            "podman ", "docker ", "git ", "curl ",
                            "wsl.exe", "powershell.exe", "cmd.exe"))
            or "://" in _ut
        )
        if _looks_actionable:
            log.info(
                "refine: chat promoted to dispatch "
                "(text starts with verb/URL token)")
            parsed["intent"] = "dispatch"
            parsed.pop("reply", None)
    if parsed.get("intent") == "multi_task":
        tasks = parsed.get("tasks") or []
        if not isinstance(tasks, list) or len(tasks) < 2:
            log.info(
                "refine: multi_task degraded to agent (tasks=%s)",
                len(tasks) if isinstance(tasks, list) else "non-list",
            )
            parsed["intent"] = "agent"
            parsed["_multi_step"] = True
            parsed.pop("tasks", None)
    _ut = (user_text or "").strip()
    _os_dispatch = (parsed.get("intent") == "dispatch"
                    and str(parsed.get("tool") or "").strip()
                    in _FASTPATH_VERBS)
    if (parsed.get("intent") in ("chat", "dispatch")
            and len(_ut) > REFINE_PROMOTE_CHARS
            and not _os_dispatch):
        log.info(
            "refine: %s promoted to agent (user_text=%d chars > %d)",
            parsed["intent"], len(_ut), REFINE_PROMOTE_CHARS)
        parsed["intent"] = "agent"
        parsed.pop("reply", None)
    if parsed.get("intent") == "dispatch":
        _is_os = str(parsed.get("tool") or "").strip() in _FASTPATH_VERBS
        _args = parsed.get("args") if isinstance(parsed.get("args"), dict) else {}
        _wordy = False
        for v in _args.values():
            if isinstance(v, str) and len(v.strip().split()) > REFINE_DISPATCH_ARG_MAX_WORDS:
                _wordy = True
                break
        if _wordy and not _is_os:
            log.info(
                "refine: dispatch promoted to agent "
                "(arg value contained a multi-word semantic phrase)")
            parsed["intent"] = "agent"
    _det = _deterministic_action_route(user_text)
    if _det is not None and parsed.get("intent") != "dispatch":
        log.info("refine: deterministic OS-action override %s args=%s (was intent=%s)",
                 _det["tool"], _det["args"], parsed.get("intent"))
        parsed = _det
    if (parsed.get("intent") == "dispatch" and not parsed.get("_deterministic")
            and _ROUTING_ENABLE and _ROUTING_DOMAINS):
        _gdom = _routed_domain_var.get(None)
        if _gdom is None:
            try:
                _gdom = await _route_domain(user_text)
            except Exception:  # noqa: BLE001
                _gdom = None
        _gtool = str(parsed.get("tool") or "").strip()
        _gverbs = (set((_ROUTING_DOMAINS.get(_gdom) or {}).get("verbs") or [])
                   if _gdom else set())
        if _gdom and _gverbs and _gtool and _gtool not in _gverbs:
            log.info("refine: cross-domain mis-dispatch (tool=%s NOT in routed domain "
                     "%s) -> agent (anti-fabrication)", _gtool, _gdom)
            parsed["intent"] = "agent"
            parsed.pop("tool", None)
            parsed.pop("args", None)
            parsed.pop("reply", None)
            parsed["refined_text"] = user_text
            parsed.pop("hint_tools", None)
            parsed["web"] = False
            parsed["news"] = False
    _ground_system_read_plan(parsed)
    _leak_keys = ("developed by ibm", "created by ibm", "ibm-developed",
                  "international business machines", "cannot directly open applications",
                  "cannot open notepad")
    _rt = str(parsed.get("refined_text") or "").strip()
    _rt_low = _rt.lower()
    if _rt and (_rt_low.startswith(("i am granite", "i am a large language model", "as an ai"))
                or any(k in _rt_low for k in _leak_keys)):
        parsed["refined_text"] = user_text
    _rep = str(parsed.get("reply") or "").strip()
    _rep_low = _rep.lower()
    if _rep and ("i am granite" in _rep_low or "ibm" in _rep_low
                 or any(k in _rep_low for k in _leak_keys)):
        parsed.pop("reply", None)
    _db_fire(_db_post(_db_create("event", {
        "source": "mios-agent-pipe",
        "kind": "refine",
        "severity": "info",
        "summary": str(parsed.get("intent", "?"))[:120],
        "payload": parsed,
    }, now_fields=("ts",))))
    return parsed


from .refine_helpers import (  # noqa: E402,F401
    _critic_refine_agent,
    _build_refine_system,
    _REFINE_SYSTEM,
    _REFINE_SYSTEM_CPU,
    _REFINE_SYSTEM_LITE,
    _REQUESTED_TIME_WINDOW_PROMPT_LITE,
    _ground_system_read_plan,
    _TOOL_CALLS_DETAILS_RE,
    _compact_history_content,
    _primary_verb_param,
    _salvage_refine_dispatch,
)
