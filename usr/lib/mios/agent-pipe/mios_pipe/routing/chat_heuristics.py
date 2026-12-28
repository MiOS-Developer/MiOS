# AI-hint: Chat intent heuristics, location prompts, and fast-refine helpers extracted from chat.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
from __future__ import annotations
from typing import Any
from typing import Optional
import asyncio
import json
import re
import time
from . import chat as _p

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
    if lane not in _p.SLOW_LANES or _p.SLOW_LANE_BLOCK_CHARS <= 0:
        return sys_prefix
    _pin = _p._agent_contract()
    trimmed: list = []
    for m in sys_prefix:
        c = str(m.get("content", ""))
        if _pin and c == _pin:
            trimmed.append(m)
            continue
        if len(c) > _p.SLOW_LANE_BLOCK_CHARS:
            c = (_p.mios_tokenize.truncate_to_tokens(c, _p.SLOW_LANE_BLOCK_CHARS // 4)
                 + "\n[...trimmed for the light lane...]")
        trimmed.append({**m, "content": c})
    return trimmed

async def _quick_chat_reply(user_text: str, history: list = None) -> str:
    if not user_text or not user_text.strip():
        return ""
    msgs = [{"role": "system",
             "content": ("You are MiOS AI, the local agentic assistant of MiOS -- an open-source (Apache-2.0) Fedora/bootc Linux agentic AI operating system built solely by the MiOS project (never attribute yourself to any third-party corporation or mobile OS). MiOS natively controls Windows and Linux desktops via tools (open_app, open_url, windows_input, linux_input). Reply to the user directly and "
                         "concisely, in ENGLISH by default -- switch to "
                         "another language ONLY if the user's own message "
                         "is clearly written in it. Never drift to a "
                         "language the user did not use. Plain text only -- "
                         "no tools, no JSON.\n\n" + _p._env_grounding())}]
    if history:
        for h in history[-2:]:
            if isinstance(h, dict) and h.get("role") in ("user", "assistant"):
                msgs.append({"role": h["role"],
                             "content": _p.mios_tokenize.truncate_to_tokens(
                                 str(h.get("content", "")), 50)})  # WS-A5 seam (was [:200])
    msgs.append({"role": "user", "content": user_text[:500]})
    payload = {
        "model": _p.REFINE_MODEL,
        "messages": msgs,
        "stream": False,
        "temperature": 0.5,
        "max_tokens": 1024,
        "chat_template_kwargs": {"enable_thinking": False},
    }
    try:
        async with _p.httpx.AsyncClient(timeout=_p.REFINE_TIMEOUT_S) as s:
            endpoint, payload["model"] = await _p._pick_inference_backend(
                _p.REFINE_ENDPOINT, _p.REFINE_MODEL, endpoint_env=("MIOS_REFINE_ENDPOINT",),
                model_env=("MIOS_REFINE_MODEL",))
            r = await s.post(f"{endpoint}/chat/completions", json=payload,
                             headers=_p._inference_headers(endpoint))
            if r.status_code != 200:
                return ""
            body = r.json()
    except Exception:
        return ""
    msg = (((body.get("choices") or [{}])[0]).get("message")
           if isinstance(body, dict) else {}) or {}
    from mios_pipe.routing.fanout import _tc_sanitize_identity as _qc_scrub
    return _qc_scrub((msg.get("content") or msg.get("reasoning_content") or "").strip())

async def _rules_plan(user_text: str) -> bool:
    """True when no model has to plan this question: it is short, or a plan would take longer than the answer."""
    if _p.refine_intent is not _p._REAL_REFINE_INTENT:
        return False
    if (len(user_text) <= _p._planner.PLANNER_SHORT_PROMPT_CHARS
            and len(user_text.split()) <= _p._planner.PLANNER_SHORT_PROMPT_WORDS):
        return True
    try:
        from mios_lanes_resolver import is_compact_lane
        ep, _ = await _p._pick_inference_backend(
            _p.REFINE_ENDPOINT, _p.REFINE_MODEL,
            endpoint_env=("MIOS_REFINE_ENDPOINT",),
            model_env=("MIOS_REFINE_MODEL",))
        return is_compact_lane(ep)
    except Exception:
        return False


def _cpu_fast_refine(user_text: str, history: list = None) -> dict:
    """Zero-LLM refine plan for single-slot CPU lanes (preserves deterministic routes & domain hints)."""
    det = _p._deterministic_action_route(user_text)
    if det and det.get("tool") in (_p._FASTPATH_VERBS or ()) and det.get("intent") == "dispatch":
        return det
    try:
        w_det = _p.mios_refine._deterministic_located_weather_route(user_text)
        if w_det:
            return w_det
    except Exception:
        pass

    import sys
    text = (user_text or "").strip()
    low = re.sub(r"[\u2010-\u2015]", "-", text).lower()
    dom = _p._routed_domain_var.get(None) if _p._routed_domain_var is not None else None
    rd = getattr(sys.modules.get("mios_classify"), "_ROUTING_DOMAINS", None) or {}
    dom_verbs = list(((rd.get(dom) or {}).get("verbs") or [])) if dom else []

    if dom is None:
        return {
            "intent": "chat",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": [],
            "_needs_compute": False,
            "_cpu_fast": True,
        }

    if dom == "web":
        is_news = bool(re.search(r"\b(?:news|headlines?|breaking|trending|latest|today)\b", low))
        return {
            "intent": "agent",
            "refined_text": text,
            "web": True,
            "news": is_news,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "external",
            "hint_tools": (dom_verbs[:4] or ["web_search", "fetch_page"]),
            "_needs_compute": False,
            "_cpu_fast": True,
        }

    if dom == "system":
        _svc_m = re.search(r"\b([\w@.-]+\.service)\b", text, re.I)
        is_svc = bool(_svc_m or re.search(r"\bservices?\b", low))
        hints = ["service_status", "system"] if is_svc else ["system_status", "system", "container_status", "process_list"]
        out = {
            "intent": "agent",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": True,
            "state_scope": "live",
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": hints,
            "_needs_compute": False,
            "_cpu_fast": True,
        }
        if _svc_m:
            out["_target_service"] = _svc_m.group(1)
        try:
            _p.mios_refine._ground_system_read_plan(out)
        except Exception:
            pass
        return out

    if dom == "apps_windows":
        is_win_list = bool(
            re.search(r"\b(?:list|show|enumerate)\b.*\bwindows?\b|\bopen\s+windows?\b|\b(?:which|what)\s+windows?\b", low)
        )
        if is_win_list:
            return {
                "intent": "agent",
                "refined_text": text,
                "web": False,
                "news": False,
                "local_state": True,
                "state_scope": "live",
                "needs_location": False,
                "browser_action": False,
                "domain_type": "internal",
                "hint_tools": ["list_windows", "window_op"],
                "_needs_compute": False,
                "_cpu_fast": True,
            }
        is_concept_q = bool(
            re.match(r"^(?:can|could|does|do|is|will|would|what\s+is|what\s+does|how\s+does|how\s+to|explain)\b", low)
        )
        if is_concept_q:
            return {
                "intent": "chat",
                "refined_text": text,
                "web": False,
                "news": False,
                "local_state": False,
                "needs_location": False,
                "browser_action": False,
                "domain_type": "internal",
                "hint_tools": [],
                "_needs_compute": False,
                "_cpu_fast": True,
            }
        return {
            "intent": "agent",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": ["app_search", "launch_windows_app", "list_installed_apps", "apps"],
            "_needs_compute": False,
            "_cpu_fast": True,
        }

    if dom == "code_shell":
        hints: list[str] = []
        target_recipe = ""
        code_mode_on = False
        try:
            import mios_pipe.routing.toolexec as _tx
            rcat = getattr(_tx, "_RECIPE_CATALOG", None) or {}
            code_mode_on = bool(getattr(_tx, "CODE_MODE_ENABLE", False))
            low_dash = re.sub(r"[^\w-]+", "-", low)
            for rname in rcat:
                rk = str(rname).strip().lower()
                if rk and (rk in low_dash or rk.replace("-", " ") in low):
                    if not target_recipe:
                        target_recipe = str(rname).strip()
                    if not code_mode_on:
                        hints.append(f"mios_recipe__{rname}")
        except Exception:
            pass
        for h in ["os_recipe", "run_code", "powershell_run"]:
            if h not in hints:
                hints.append(h)
        out_cs = {
            "intent": "agent",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": hints[:5],
            "_needs_compute": False,
            "_cpu_fast": True,
        }
        if target_recipe:
            out_cs["_target_recipe"] = target_recipe
        return out_cs

    if dom == "files":
        return {
            "intent": "agent",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": ["find_file", "list_dir", "text_view", "file_edit"],
            "_needs_compute": False,
            "_cpu_fast": True,
        }

    if dom == "memory":
        is_write = bool(re.search(r"\b(?:remember|note|save|store|keep\s+in\s+mind|forget|update)\b", low))
        return {
            "intent": "agent" if is_write else "chat",
            "refined_text": text,
            "web": False,
            "news": False,
            "local_state": False,
            "needs_location": False,
            "browser_action": False,
            "domain_type": "internal",
            "hint_tools": (["memory", "remember"] if is_write else ["memory", "recall"]),
            "_needs_compute": False,
            "_cpu_fast": True,
        }

    return {
        "intent": "agent",
        "refined_text": text,
        "web": False,
        "news": False,
        "local_state": False,
        "needs_location": False,
        "browser_action": False,
        "domain_type": "internal",
        "hint_tools": dom_verbs[:5],
        "_needs_compute": False,
        "_cpu_fast": True,
    }


async def _is_memory_question(user_text: str, facts: str) -> bool:
    """FOCUSED yes/no judge (using REFINE_MODEL) to verify if the user's question
    is ACTUALLY asking for the retrieved facts, to prevent false-positive
    deterministic short-circuits. Robust to synonyms and weak structural overlaps."""
    if not facts or not facts.strip():
        return False
    try:
        msgs = [{"role": "system",
                 "content": ("You are a strict YES/NO judge. The user is asking a question. "
                             "Does the following saved fact directly answer the user's question? "
                             "Reply with ONLY 'YES' or 'NO'.\n\nFacts:\n" + facts)},
                {"role": "user", "content": (user_text or "")[:500]}]
        payload = {"model": _p.REFINE_MODEL, "messages": msgs,
                   "stream": False, "temperature": 0.1, "max_tokens": 10}
        async with _p.httpx.AsyncClient(timeout=3.0) as s:
            endpoint, payload["model"] = await _p._pick_inference_backend(
                _p.REFINE_ENDPOINT, _p.REFINE_MODEL, endpoint_env=("MIOS_REFINE_ENDPOINT",),
                model_env=("MIOS_REFINE_MODEL",))
            try:
                from mios_lanes_resolver import is_cpu_node_endpoint as _is_cpu_ep
                if _is_cpu_ep(endpoint):
                    endpoint, payload["model"] = await _p._pick_inference_backend(
                        _p.PLANNER_ENDPOINT, _p.ROUTER_MODEL,
                        endpoint_env=("MIOS_AGENT_PIPE_PLANNER_ENDPOINT",),
                        model_env=("MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"))
            except Exception:
                pass
            r = await s.post(f"{endpoint}/chat/completions", json=payload,
                             headers=_p._inference_headers(endpoint))
            if r.status_code == 200:
                _lm = (((r.json().get("choices") or [{}])[0]).get("message") or {})
                ans = str(_lm.get("content") or "").strip().upper()
                return "YES" in ans
    except Exception:  # noqa: BLE001
        pass
    return False

async def _ask_for_location(user_text: str) -> str:
    """Brief reply asking the user for their city when the request NEEDS their
 physical location but none was forwarded this session (
    "check the weather for tomorrow" must ASK, never fabricate a city -- it
    invented "San Fernando del Valle de Catamarca, Argentina"). GENERATED in the
    user's language; NEVER guesses a location. Falls back to a sane default."""
    _default_msg = ("I can help with that — but I don't have your location this session. "
                    "Which city or area should I use?")
    try:
        _loc_timeout = min(float(_p.REFINE_TIMEOUT_S or 1.5), 1.5)
        async def _query_loc() -> str:
            msgs = [{"role": "system", "content":
                     ("You are MiOS AI. The user's request needs their physical "
                      "location, but none was shared this session. Reply BRIEFLY (1-2 "
                      "sentences): say you can help but need their city/area, and ask "
                      "them to name it. Do NOT guess, assume, or state ANY city or "
                      "country. Reply in the user's language -- English by default, "
                      "match the user's language only if their message is clearly in "
                      "it. Plain text only.")},
                    {"role": "user", "content": (user_text or "")[:500] + " /no_think"}]
            payload = {"model": _p.REFINE_MODEL, "messages": msgs,
                       "stream": False, "temperature": 0.3, "max_tokens": 200}
            async with _p.httpx.AsyncClient(timeout=_loc_timeout) as s:
                endpoint, payload["model"] = await _p._pick_inference_backend(
                    _p.REFINE_ENDPOINT, _p.REFINE_MODEL, endpoint_env=("MIOS_REFINE_ENDPOINT",),
                    model_env=("MIOS_REFINE_MODEL",))
                r = await s.post(f"{endpoint}/chat/completions", json=payload,
                                 headers=_p._inference_headers(endpoint))
                if r.status_code == 200:
                    _lm = ((r.json().get("choices") or [{}])[0]).get("message") or {}
                    c = (_lm.get("content") or _lm.get("reasoning_content") or "").strip()
                    c = re.sub(r"<think>.*?</think>\s*", "", c,
                               flags=re.DOTALL | re.IGNORECASE).strip()
                    if c:
                        return c
            return ""
        c = await asyncio.wait_for(_query_loc(), timeout=_loc_timeout + 0.25)
        if c:
            return c
    except Exception:  # noqa: BLE001
        pass
    return _default_msg

_EXPLICIT_PLACE_PREP_RE = re.compile(
    r"\b(?:weather|forecast|restaurants?|things\s+to\s+do|directions\s+to)"
    r"(?:\s+(?:like|right\s+now|today|tonight|tomorrow|this\s+week|for\s+today|for\s+tomorrow))*\s+"
    r"(?:in|for|at|around|near|to)\s+"
    r"(?!me\b|here\b|my\b|the\b|this\b|today\b|tomorrow\b|now\b|home\b|local\b)([A-Za-z][A-Za-z .'-]{1,40})",
    re.I,
)
_EXPLICIT_LEADING_PREP_PLACE_RE = re.compile(
    r"^\s*(?:in|for|at|around|near)\s+"
    r"(?!me\b|here\b|my\b|the\b|this\b|a\b|an\b|our\b|your\b|today\b|tomorrow\b|tonight\b|now\b|"
    r"home\b|local\b|current\b|general\b|example\b|fact\b|short\b|brief\b|real\b|truth\b|"
    r"essence\b|practice\b|theory\b|particular\b|addition\b|case\b|order\b)"
    r"([A-Za-z][A-Za-z .'-]{1,40}?)(?:,|\s+(?:what|whats|what's|how|is|are|check|tell|show|get|give|weather|forecast)\b)",
    re.I,
)
_EXPLICIT_WEATHER_CITY_RE = re.compile(
    r"\b(?:weather|forecast)\s+"
    r"(?!today\b|tomorrow\b|tonight\b|now\b|right\b|report\b|reports\b|news\b|update\b|updates\b|"
    r"alert\b|alerts\b|warning\b|warnings\b|radar\b|map\b|maps\b|app\b|widget\b|api\b|data\b|"
    r"info\b|information\b|conditions?\b|forecast\b|weather\b|climate\b|patterns?\b|models?\b|"
    r"phenomen(?:a|on)\b|systems?\b|outlook\b|summary\b|status\b|check\b|service\b|station\b|channel\b|"
    r"accuracy\b|guide\b|help\b|details\b|overview\b|weekend\b|weekly\b|hourly\b|daily\b|"
    r"live\b|real\b|actual\b|current\b|local\b|locally\b|outside\b|indoors?\b|outdoors?\b|out\b|there\b|"
    r"everywhere\b|anywhere\b|somewhere\b|near\b|around\b|here\b|for\b|in\b|at\b|on\b|of\b|to\b|"
    r"from\b|with\b|without\b|is\b|are\b|was\b|were\b|be\b|will\b|would\b|can\b|could\b|should\b|"
    r"may\b|might\b|must\b|do\b|does\b|did\b|has\b|have\b|had\b|looks?\b|looking\b|seems?\b|feels?\b|"
    r"getting\b|going\b|doing\b|being\b|expected\b|supposed\b|this\b|that\b|next\b|like\b|"
    r"and\b|or\b|etc\b|please\b|thanks?\b|works?\b)"
    r"([A-Za-z][a-zA-Z.'-]{2,30})\b",
    re.I,
)
_EXPLICIT_CITY_BEFORE_WEATHER_RE = re.compile(
    r"\b(?!what\b|whats\b|what's\b|how\b|when\b|where\b|why\b|who\b|which\b|"
    r"this\b|that\b|these\b|those\b|my\b|your\b|our\b|their\b|his\b|her\b|its\b|the\b|a\b|an\b|"
    r"some\b|any\b|all\b|no\b|is\b|are\b|was\b|were\b|be\b|been\b|being\b|"
    r"can\b|could\b|would\b|will\b|shall\b|should\b|may\b|might\b|must\b|do\b|does\b|did\b|"
    r"get\b|give\b|check\b|show\b|tell\b|find\b|fetch\b|lookup\b|search\b|see\b|know\b|"
    r"explain\b|describe\b|define\b|predict\b|simulate\b|model\b|analyze\b|please\b|hey\b|hi\b|hello\b|"
    r"today(?:'?s)?\b|tomorrow(?:'?s)?\b|tonight(?:'?s)?\b|now\b|current(?:ly)?\b|local(?:ly)?\b|"
    r"nearby\b|here\b|there\b|home\b|outdoor\b|outside\b|live\b|real\b|actual\b|latest\b|recent\b|"
    r"upcoming\b|next\b|weekly\b|weekend\b|daily\b|hourly\b|monthly\b|extended\b|long\b|short\b|"
    r"detailed\b|full\b|quick\b|brief\b|general\b|overall\b|average\b|typical\b|normal\b|"
    r"good\b|bad\b|nice\b|great\b|warm\b|cold\b|hot\b|cool\b|mild\b|rainy\b|sunny\b|cloudy\b|"
    r"windy\b|snowy\b|stormy\b|foggy\b|humid\b|dry\b|wet\b|severe\b|extreme\b|hazardous\b|inclement\b|"
    r"tropical\b|marine\b|aviation\b|space\b|global\b|national\b|regional\b|world(?:wide)?\b|"
    r"city\b|area\b|town\b|village\b|weather\b|forecast\b|climate\b|temperature\b|rain\b|snow\b|"
    r"wind\b|storm\b|sky\b|air\b|season(?:al)?\b|spring\b|summer\b|fall\b|autumn\b|winter\b|"
    r"morning\b|afternoon\b|evening\b|night\b|day\b|week\b|month\b|year\b|"
    r"in\b|on\b|at\b|for\b|to\b|of\b|from\b|with\b|about\b|around\b|near\b|by\b|and\b|or\b|but\b|if\b|as\b)"
    r"([A-Za-z][a-zA-Z.'-]{2,30})(?:'s)?\s+(?:weather|forecast)\b",
    re.I,
)
_GREETING_LEAD_RE = re.compile(
    r"^(?:hey|hi|hello|yo|greetings|good\s+(?:morning|afternoon|evening|day)|"
    r"excuse\s+me|pardon\s+me|ok(?:ay)?|alright|dear(?:\s+[a-z0-9._-]+)?)"
    r"(?:\s+[a-z0-9._-]+){0,2}\s*[,;:!]+\s*",
    re.I,
)
_NON_LOCATION_CONCEPT_OR_CODE_RE = re.compile(
    r"(?:"
    r"\b(?:explain|describe|define|definition\s+of|meaning\s+of|concept\s+of|theory\s+of|science\s+of|history\s+of|overview\s+of)\b"
    r"|\bhow\s+(?:do|does|did|to)\b"
    r"|\bwhy\s+(?:do|does|did)\b"
    r"|\bwhy\s+(?:is|are)\s+(?:weather|forecasting|forecasts)\b"
    r"|\bwhat\s+(?:do|does|did)\s+.+\bmean\b"
    r"|\bwhat\s+(?:is|are)\s+(?:a|an)\s+"
    r"|\bwhat\s+(?:is|are)\s+(?:weather|forecasting|meteorology|climate)\b"
    r"(?=\s*(?:\?|$|(?:models?|patterns?|phenomena|systems?|fronts?|radars?|forecasting|versus|vs|and\s+climate|caused|made)\b))"
    r"|\b(?:weather|forecast)\s+(?:models?|phenomen(?:a|on)|patterns?|systems?|theory|science|algorithms?|apis?|widgets?|apps?)\b"
    r"|\b(?:write|create|build|code|implement|generate|develop|draft|program|script)\s+"
    r"(?:a|an|the|some|me\s+a)?\s*(?:[a-z0-9_+-]+\s+){0,2}"
    r"(?:python|js|javascript|typescript|bash|shell|rust|go|java|c\+\+|powershell|code|script|program|app|widget|api|cli|function|class|tool|scraper|bot)\b"
    r"|\b(?:in|using|with)\s+(?:python|javascript|typescript|bash|shell|rust|go|curl)\b"
    r")",
    re.I,
)

def _get_last_launch_attempt(session_key: Optional[str] = None) -> Optional[dict]:
    fn = getattr(_p.mios_oscontrol, "get_last_launch_attempt", None)
    if callable(fn):
        try:
            return fn(session_key)
        except Exception:
            return None
    return None

def _match_launch_followup(user_text: str, last_attempt: Optional[dict]) -> Optional[dict]:
    fn = getattr(_p.mios_routing, "match_launch_followup", None)
    if callable(fn):
        try:
            return fn(user_text, last_attempt)
        except Exception:
            return None
    return None

def _is_missing_location_turn(
    last_user_text: str,
    refined: Optional[dict],
    client_env: Optional[dict],
) -> tuple[bool, bool]:
    """Return (pure_missing_location, mixed_missing_location) using SSOT config."""
    loc = str((client_env or {}).get("location") or "").strip()
    if not loc:
        try:
            loc = str((_p._toml_section("identity") or {}).get("location") or "").strip()
        except Exception:
            loc = ""
    if loc:
        return False, False
    tl = (last_user_text or "").strip().lower()
    if not tl:
        return False, False
    needs_loc = bool((refined or {}).get("needs_location"))
    phrases: list[str] = []
    phrase_hit = False
    try:
        raw_phrases = (_p._toml_section("routing") or {}).get("location_sensitive_phrases") or []
        phrases = [str(p or "").strip().lower() for p in raw_phrases if str(p or "").strip()]
        for ps in phrases:
            if re.search(r"(?<![a-z0-9])" + re.escape(ps) + r"(?![a-z0-9])", tl):
                phrase_hit = True
                break
    except Exception:
        phrase_hit = False
    if not needs_loc and not phrase_hit:
        return False, False
    if (
        _EXPLICIT_PLACE_PREP_RE.search(last_user_text or "")
        or _EXPLICIT_LEADING_PREP_PLACE_RE.search(last_user_text or "")
        or _EXPLICIT_WEATHER_CITY_RE.search(last_user_text or "")
        or _EXPLICIT_CITY_BEFORE_WEATHER_RE.search(last_user_text or "")
    ):
        return False, False
    if not needs_loc and _NON_LOCATION_CONCEPT_OR_CODE_RE.search(last_user_text or ""):
        return False, False
    if isinstance(refined, dict):
        if (
            refined.get("needs_location") is False
            and not (
                refined.get("local_state")
                or refined.get("web")
                or refined.get("news")
                or refined.get("intent") == "multi_task"
            )
        ):
            return False, False
        is_mixed = bool(
            refined.get("local_state")
            or refined.get("news")
            or refined.get("intent") == "multi_task"
            or len(refined.get("tasks") or []) >= 2
            or str(refined.get("domain_type") or "").lower() == "both"
        )
    else:
        is_mixed = False
        tl_for_clauses = _GREETING_LEAD_RE.sub("", tl).strip() or tl
        clauses = [
            c.strip()
            for c in re.split(r"[,;]+|\b(?:and|also|plus|then)\b", tl_for_clauses)
            if c.strip()
        ]
        if len(clauses) >= 2:
            try:
                stopwords = {
                    str(w).strip().lower()
                    for w in ((_p._toml_section("search") or {}).get("anchor_stopwords") or [])
                    if str(w).strip()
                }
            except Exception:
                stopwords = set()
            for clause in clauses:
                if any(re.search(r"(?<![a-z0-9])" + re.escape(ps) + r"(?![a-z0-9])", clause) for ps in phrases):
                    continue
                c_toks = [w for w in re.findall(r"[a-z0-9]+", clause) if w not in stopwords]
                if len(c_toks) >= 2:
                    is_mixed = True
                    break
    if is_mixed:
        return False, True
    return True, False

def _location_prompt_response(
    reply: str, *, streaming: bool, chat_id: str, model: str
) -> Any:
    if streaming:
        async def _stream_loc() -> _p.AsyncGenerator[bytes, None]:
            yield _p._sse_chunk("", chat_id=chat_id, model=model, role="assistant")
            async for _b in _p._stream_answer(reply, chat_id=chat_id, model=model):
                yield _b
            yield _p._sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
            yield _p._sse_done()
        return _p.StreamingResponse(_stream_loc(), media_type="text/event-stream")
    return _p.JSONResponse(content={
        "id": chat_id,
        "object": "chat.completion",
        "created": int(time.time()),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": reply},
            "finish_reason": "stop",
        }],
    })

def _hints_write_action(refined: "Optional[dict]") -> bool:
    """True when refine hinted a state-changing (NON-read permission) verb -- the
    turn INTENDS an action, so the executor should be FORCED to emit the call
    rather than narrate it. Data-driven by verb permission (no English action-
    word list, per the no-hardcode binding). Skips chat-class turns."""
    if not isinstance(refined, dict):
        return False
    if refined.get("intent") not in ("agent", "multi_task", "dispatch"):
        return False
    for h in (refined.get("hint_tools") or []):
        perm = str((_p._VERB_CATALOG.get(str(h).strip()) or {}).get(
            "permission", "")).lower()
        if perm and perm != "read":
            return True
    return False

async def _needs_external_knowledge(user_text: str) -> bool:
    if not (user_text or "").strip():
        return False
    sys = (
        "A query about THIS local machine was received. Inspecting this machine "
        "reveals its OWN state + identity (which CPU/GPU/app/version it HAS, and live "
        "usage) but NOT external knowledge ABOUT those things. Decide, by MEANING not "
        "keywords: to FULLY answer the user, is EXTERNAL knowledge required that "
        "CANNOT be obtained by inspecting this machine -- e.g. a component's "
        "published or theoretical specifications, benchmarks, capabilities, ratings, "
        "reviews, prices, or whether an installed version is the newest? Examples: "
        "'what's open' / 'what GPU do I have' / 'list my games' / 'check service "
        "status' -> false (its own identity/state is the whole answer). 'the "
        "theoretical performance of my GPU' / 'is my installed X the latest version' "
        "/ 'how good is my CPU for AI' -> true (needs off-machine facts).")
    payload = {
        "model": _p.ROUTER_MODEL,
        "messages": [{"role": "system", "content": sys},
                     {"role": "user", "content": user_text[:2000]}],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "kgap", "strict": True, "schema": {
                "type": "object",
                "properties": {"needs_external": {"type": "boolean"}},
                "required": ["needs_external"], "additionalProperties": False}}},
        "chat_template_kwargs": {"enable_thinking": False},
        "temperature": 0.0, "max_tokens": 30, "stream": False,
    }
    try:
        async with _p.httpx.AsyncClient(timeout=_p.PLANNER_TIMEOUT_S) as s:
            endpoint, payload["model"] = await _p._pick_inference_backend(
                _p.PLANNER_ENDPOINT, _p.ROUTER_MODEL,
                endpoint_env=("MIOS_AGENT_PIPE_PLANNER_ENDPOINT",),
                model_env=("MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"))
            r = await s.post(f"{endpoint}/chat/completions", json=payload,
                             headers=_p._inference_headers(endpoint))
        if r.status_code != 200:
            return False
        content = ((r.json().get("choices") or [{}])[0].get("message", {})
                   .get("content") or "")
        return (_p._loads_lenient(content) or {}).get("needs_external") is True
    except Exception as e:  # noqa: BLE001 -- degrade-CLOSED (-> pure-local, unchanged)
        _p.log.debug("knowledge-gap judge failed (-> local-only): %s", e)
        return False

def _shadow_queue_tasks(tasks: list[dict],
                        session_id: Optional[str]) -> list[dict]:
    if not isinstance(tasks, list) or not tasks:
        return []
    out: list[dict] = []
    for i, t in enumerate(tasks):
        if not isinstance(t, dict):
            continue
        tid = (
            "mt-"
            + (session_id or "anon")[:12].replace(":", "")
            + "-"
            + f"{i:02d}"
        )
        title = str(t.get("title") or t.get("refined_text") or "")[:200]
        status = "in_progress" if i == 0 else "todo"
        prio = t.get("priority")
        prio_str = str(prio) if prio is not None else None
        detail = json.dumps({
            "hermes_task_id": tid,
            "priority": prio_str,
            "tags": ["multi_task", "agent-pipe-refined"],
            "session_id": session_id,
        }, default=str)
        _p._db_fire(_p._mios_pg.execute(
            "INSERT INTO kanban (id, title, status, detail) "
            "VALUES (%(id)s, %(title)s, %(status)s, %(detail)s::jsonb) "
            "ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, "
            "status = EXCLUDED.status, detail = EXCLUDED.detail, ts = now()",
            {"id": tid, "title": title, "status": status, "detail": detail},
            fetch=False))
        out.append({**t, "hermes_task_id": tid, "status": status})
    _p._db_fire(_p._db_post(_p._db_create("event", {
        "source": "mios-agent-pipe",
        "kind": "multi_task_queued",
        "severity": "info",
        "summary": f"queued {len(out)} tasks from refine",
        "payload": {"task_ids": [t["hermes_task_id"] for t in out],
                    "titles": [t.get("title", "") for t in out]},
    }, now_fields=("ts",))))
    return out
