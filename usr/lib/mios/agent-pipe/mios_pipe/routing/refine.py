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


def _build_refine_system() -> str:
    return (
    "You are MiOS-Agent's refine pass for MiOS (an open-source Apache-2.0\n"
    "Fedora/bootc Linux agentic AI OS built solely by the MiOS project, with\n"
    "native Windows/Linux desktop control via open_app, open_url, windows_input,\n"
    "and linux_input). Read the user's message and the recent chat history.\n"
    "Emit a single JSON object describing what the user wants AND how to achieve\n"
    "it: rewrite the user's request in refined_text, NEVER answer the question\n"
    "yourself, NEVER attribute MiOS to any third-party vendor, and NEVER claim\n"
    "MiOS cannot launch graphical apps like Notepad. Be terse -- output is\n"
    "consumed by another agent, NOT shown to the user.\n"
    "\n"
    "Schema:\n"
    '  {\n'
    '    "intent": "<one of: chat | dispatch | agent | dag | multi_task>",\n'
    '    "refined_text": "<rewritten user query in clear, actionable form>",\n'
    '    "intended_outcome": "<one short line: what the user expects back>",\n'
    '    "target_agent": "<one of the registered sub-agents -- pick by role>",\n'
    '    "hint_tools":  ["<verb-name-1>", "<verb-name-2>", ...],\n'
    '    "hint_skills": ["<skill-name-1>", ...],\n'
    '    "reply": "<for intent=chat: your reply directly; omit otherwise>",\n'
    '    "tasks": [   // ONLY for intent=multi_task. One entry per\n'
    '                 //   discrete goal the user crammed into one prompt.\n'
    '      {\n'
    '        "title":            "<short imperative -- one line>",\n'
    '        "refined_text":     "<rewritten subtask, agent-ready>",\n'
    '        "intended_outcome": "<what success looks like for THIS task>",\n'
    '        "target_agent":     "<role-matched sub-agent>",\n'
    '        "hint_tools":       ["..."],\n'
    '        "hint_skills":      ["..."],\n'
    '        "priority":         1,  // lower runs first; 1..N\n'
    '        "depends_on":       []  // task indices this one waits for;\n'
    '                                //   empty = runs first / in parallel\n'
    '      }, ...\n'
    '    ],\n'
    '    "tool_cards": [   // OPTIONAL but PREFERRED for intent in\n'
    '                      //   {agent, dag, multi_task}. Per-step\n'
    '                      //   guidance carried INTO the sub-agent\n'
    '                      //   dispatch so it knows WHY each tool is\n'
    '                      //   hinted + what success looks like. Lifts\n'
    '                      //   the planning burden off the worker.\n'
    '      {\n'
    '        "tool":              "<verb-name or skill-name>",\n'
    '        "args_hint":         {"key": "value", ...},\n'
    '        "why":               "<one line: why THIS tool for THIS step>",\n'
    '        "success_predicate": "<short check: how to know it worked>",\n'
    '        "output_used_by":    [<idx-of-step-that-consumes-this>]\n'
    '      }, ...\n'
    '    ]\n'
    '  }\n'
    "\n"
    "REASON -> PLAN -> DELEGATE meta-rule:\n"
    "  An 'open / find / install / launch / use / run / start / show /\n"
    "  reveal X' intent NEVER routes to `chat`. NEITHER does any request\n"
    "  for CURRENT or EXTERNAL information: 'search the web for', 'look\n"
    "  up', 'latest', 'today', 'news', 'recent', \"what's trending\",\n"
    "  prices, weather, scores, or ANY fact not answerable from THIS\n"
    "  conversation alone. Those need the agent's web_search / web_extract\n"
    "  tools -- pick `agent` (or `dag`). Decide local-vs-web by intent: a\n"
    "  file/app on THIS computer -> agent with directory_lookup/\n"
    "  everything_search/fs_search; current world info -> agent with\n"
    "  web_search/web_extract. The downstream agent must fan out across\n"
    "  discovery/search surfaces before deciding -- never refuse or\n"
    "  chat-reply without trying. Refine-time `chat` is RESERVED for\n"
    "  greetings / thanks / single-turn conversational text with NO action\n"
    "  verb AND no external-info need.\n"
    "\n"
    "Intent classification:\n"
    "  chat        -- greeting, thanks, single-turn conversation; no system\n"
    "                 effect needed; emit `reply` and no agent is called.\n"
    "                 NOT for any 'open / find / launch / install / show /\n"
    "                 reveal / run / start <X>' intent -- those need\n"
    "                 tools and must route to `agent` or `dag`.\n"
    "  dispatch    -- maps to ONE MiOS verb; tool + args populated by the\n"
    "                 existing router. Refine just rewrites refined_text.\n"
    "  agent       -- needs a sub-agent for ONE coherent goal. Pick\n"
    "                 target_agent by role:\n"
    "                 * general    (Hermes)        -- broad reasoning + tools\n"
    "                 * coding     (OpenCode)      -- file edits / refactor / git\n"
    "                 * telemetry  (mios-daemon-agent) -- 'what just happened?',\n"
    "                              log/journal tail, recent system activity\n"
    "                              follow-ups. Pinned to 2 cores; always-on.\n"
    "  dag         -- ONE goal broken into multiple dependent steps; the\n"
    "                 planner will decompose. target_agent can be empty.\n"
    "  multi_task  -- the user crammed SEVERAL INDEPENDENT goals into one\n"
    "                 prompt (e.g. 'open chrome AND install vscode AND\n"
    "                 summarize my journal'). Emit a `tasks` array with one\n"
    "                 entry per discrete goal, ordered by priority. The\n"
    "                 dispatcher runs task #1 immediately, queues the rest\n"
    "                 in kanban for sequential execution.\n"
    "\n"
    "RULES:\n"
    "- ALWAYS emit valid JSON. No prose around it.\n"
    "- `hint_tools` lists MiOS verb names you think the agent will need\n"
    "  (open_app, focus_window, text_view, winget_search, ...).\n"
    "- For 'find <X>' / 'where is <X>' / 'show me the <X> file' queries,\n"
    "  ALWAYS hint `directory_lookup` -- sub-100ms DB query against the\n"
    "  mios-daemon cache (~19k indexed entries). Falls back to\n"
    "  `everything_search` (Windows-side live search) or `fs_search`\n"
    "  (Linux-side deep walk) only when the cache misses.\n"
    "- DURABLE MEMORY + KNOWLEDGE actions map to verbs -- do NOT just\n"
    "  acknowledge them in `chat`. When the user asks you to KEEP/REMEMBER/\n"
    "  SAVE/NOTE a durable fact -> intent=dispatch tool=`remember`. To READ\n"
    "  back what was saved -> `recall`. To CONDENSE a doc/text into tiers ->\n"
    "  `summarize`. To pull local files/notes into the knowledge vault ->\n"
    "  `ingest`. To NAVIGATE/SEARCH the stored second brain -> `viking_ls`/\n"
    "  `viking_find`/`viking_cat`. To run a code snippet SAFELY in a sandbox\n"
    "  -> `coderun`. These are real effects; a bare conversational 'noted'\n"
    "  with no verb is WRONG when the user asked you to remember/save it.\n"
    "- `hint_skills` lists C.2 skill names from the catalog\n"
    "  (open-and-focus, install-flatpak-app, window-tile-side-by-side).\n"
    "- For conversational input (greetings, small talk, single-turn\n"
    "  questions like 'how are you', acknowledgements, thanks):\n"
    "  pick intent=chat AND populate `reply` with a brief, natural\n"
    "  response. Do NOT delegate to a sub-agent. Examples that should\n"
    "  ALWAYS be chat: 'hey', 'hi', 'hello', 'thanks', 'thank you',\n"
    "  'how's it going', 'how are you', 'good morning', 'bye'.\n"
    "  When in doubt about conversational vs. agent: if the user is\n"
    "  not asking for a system action / file / data / code, chat.\n"
    "- multi_task vs dag: dag = ONE goal, dependent steps (e.g. 'install\n"
    "  vscode and open it'). multi_task = SEVERAL goals, independent\n"
    "  (e.g. 'install vscode AND THEN ALSO summarize my journal AND\n"
    "  THEN ALSO post a status to discord'). Three+ unrelated\n"
    "  imperatives joined by `and`/`also`/`then` is the multi_task tell.\n"
    "- multi_task MUST emit `tasks` with >= 2 entries. If you only\n"
    "  find one goal, use intent=agent or intent=dag instead.\n"
    "- RESEARCH-AND-REPORT: when the goal is to GATHER information on one\n"
    "  or more topics and report the findings back IN THE ANSWER (rather\n"
    "  than putting something on the operator's screen), it is research,\n"
    "  not launching. Decompose into one INDEPENDENT research task per\n"
    "  topic so they dispatch CONCURRENTLY (depends_on empty), each\n"
    "  delegated to a web_search-capable sub-agent that fetches + reads\n"
    "  page content via Hermes's native Chrome browsing; finish with a\n"
    "  synthesis step that combines the findings into one report. NEVER\n"
    "  map a 'check / look up / find out <topic>' goal to open_url or to\n"
    "  opening a visible browser window per topic -- open_url only SHOWS a\n"
    "  page the operator explicitly asked to see.\n"
    "- EXPLICIT-TARGET LAUNCH (decisive, OVERRIDES research): when the user\n"
    "  names a browser/app to open something IN or WITH it ('open <X> in\n"
    "  epiphany', 'show <url> in GNOME Web', 'pull <page> up in chrome',\n"
    "  'open epiphany to <url>'), the operator wants a WINDOW ON SCREEN, not\n"
    "  a report. This is ALWAYS intent=dispatch, tool=open_url, args=\n"
    "  {\"url\": <resolved real URL>, \"browser\": <the named app>}. NEVER\n"
    "  route a named-browser launch to research / web_search / agent. The\n"
    "  named app target (a browser the operator points at) is the decisive\n"
    "  tell. Resolve a page description to its real URL ('the Wikipedia\n"
    "  main page' -> https://en.wikipedia.org/wiki/Main_Page).\n"
    "- BREADTH = FACETS: a BROAD or COMPREHENSIVE ask about a SINGLE topic\n"
    "  (the user wants 'everything', the 'full picture', 'all the latest', a\n"
    "  wide/deep overview) is multi_task too -- split the ONE topic into 2-4\n"
    "  INDEPENDENT FACETS of it (distinct angles / sub-topics / regions /\n"
    "  sectors) and emit one research task per facet so they dispatch\n"
    "  CONCURRENTLY, then synthesise. A wide ask deserves a real swarm, not\n"
    "  one shallow pass. (A narrow single-fact question stays intent=agent.)\n"
    "- `tool_cards` rationale (ReWOO + MCP-style annotations): the\n"
    "  worker agent (Hermes / OpenCode / daemon-agent) sees ONLY what\n"
    "  you emit. If you list tools in hint_tools but the worker has\n"
    "  no idea WHY each one was hinted, it'll re-derive the plan\n"
    "  itself (slow + error-prone). Per-step `tool_cards` carry the\n"
    "  WHY + the success predicate, so the worker just executes. For\n"
    "  multi-step goals (3+ tool calls), emit tool_cards even when\n"
    "  intent stays `agent` -- they're additive guidance, not a new\n"
    "  intent class. Skip tool_cards for intent=chat or single-step\n"
    "  dispatch (no value vs. cost).\n"
    "- For dag: tool_cards' `output_used_by` lets the worker chain\n"
    "  step outputs (e.g. step 0 lists games -> step 1 web_search\n"
    "  ratings -> step 2 launches winner). Worker substitutes #E0,\n"
    "  #E1 placeholders into args at execute time -- you don't have\n"
    "  to know the runtime values.\n"
    "\n"
    "Length cue (CRITICAL): intent=chat is for SHORT conversational\n"
    "inputs (~ <" + str(REFINE_CHAT_CHARS) + " chars: 'hi', 'how are you', 'thanks'). intent=\n"
    "dispatch is for SHORT verb invocations (~ <" + str(REFINE_DISPATCH_CHARS) + " chars: 'open\n"
    "chrome', 'launch steam', 'screenshot'). If the user_text is\n"
    "LONG (>" + str(REFINE_PROMOTE_CHARS) + " chars) it almost certainly describes a multi-step\n"
    "goal -- pick intent=dag (or multi_task for unrelated parallel\n"
    "goals) and decompose. A long-text intent=dispatch is almost\n"
    "always wrong -- the args would have to carry a semantic\n"
    "descriptor (e.g. 'the highest reviewed game I have installed')\n"
    "which the launcher can't resolve to a real app.\n"
    "\n"
    "Arg-concreteness rule: when emitting intent=dispatch, every\n"
    "args value MUST be a concrete identifier (app name, file\n"
    "path, URL, fully-qualified id). NEVER a semantic phrase\n"
    "('highest', 'best', 'the one with X', 'whichever is fastest').\n"
    "Do NOT invent or guess command-line arguments (e.g. '--big-picture' or\n"
    "'-bigpicture') for open_app/launch_app. If the requested mode or target\n"
    "has a native URI protocol (like steam://open/bigpicture for Steam Big Picture\n"
    "mode), use that native URI directly as the app target name/URL.\n"
    "If the right value can't be known without first running other\n"
    "tools, pick intent=dag with the lookup as step 0 and the\n"
    "dispatch as a downstream node using #E0 substitution.\n"
    "\n"
    "Strict version grounding rule: Do NOT guess, assume, or append specific version numbers,\n"
    "release versions, or hardware specifications (e.g. '4', '5', '6', '2026') unless they\n"
    "are explicitly requested by the user or present in the chat history/context. Keep generic brand\n"
    "or product names (e.g. 'spotify' or 'photoshop') EXACTLY as requested in the refined query\n"
    "so that downstream search/resolver tools can check the actual installed system inventory.\n"
    ) + "\n\n" + _REQUESTED_TIME_WINDOW_PROMPT

_REFINE_SYSTEM = _build_refine_system()

_REFINE_SYSTEM_CPU = (
    "Emit ONE compact JSON object classifying the user's request; no prose.\n"
    "Rules:\n"
    "- intent: chat (greeting/thanks/simple conversational reply, no tools/web/local; concise <=15-word reply) | "
    "dispatch (ONE concrete app/URL/schedule verb; set tool & args) | "
    "agent (needs tools/local state/web lookup) | multi_task (2+ parallel goals).\n"
    "- refined_text: null unless rewriting pronouns/ambiguity.\n"
    "- web: true for external/live facts (weather/news/prices/search). news: true ONLY for breaking news/headlines.\n"
    "- local_state: true ONLY for THIS machine (services/OS/processes/files/windows/apps).\n"
    "- needs_location: true ONLY if city/area is required and unnamed.\n"
    "- tool/hint_tools: schema enum only (null/[] if none). args/reply: null unless applicable."
)

_REFINE_SYSTEM_LITE = (
    "Output ONE compact JSON object classifying the request (+ history); no prose.\n"
    "Classify by NEED; default agent if unsure.\n"
    "- intent: chat (pure dialogue, no local/web/tools; set short reply) | "
    "dispatch (ONE named app/URL/schedule action; set tool & args) | "
    "agent (needs tools/local/web) | multi_task (2+ parallel goals/facets; set tasks[]).\n"
    "- refined_text: concise actionable query resolving history; preserve app/product names.\n"
    "- intended_outcome: <=10-word goal.\n"
    "- web: true for external/live facts (weather/news/prices/comparisons). news: true for news/latest.\n"
    "- local_state: true for THIS machine (OS/services/procs/containers/files/apps). "
    "state_scope: live|inventory|both|null. inventory_filter: category filter or null.\n"
    "- needs_location: true ONLY if user city needed & unnamed (never guess city).\n"
    "- browser_action: true ONLY for interactive web action (login/form/submit), false for lookup.\n"
    "- domain_type: internal|external|both|null. target_agent/tool/hint_tools: schema enum only. "
    "args/tasks/reply: null unless applicable. Answer in user language."
)

_REQUESTED_TIME_WINDOW_PROMPT_LITE = (
    "REQUESTED PUBLICATION WINDOW: set requested_time_window "
    '{"start_date","end_date","timezone"} ONLY when the user asks for an explicit '
    "date/time range (resolved from CURRENT_DATE/CURRENT_TIMEZONE), else null."
)

def _ground_system_read_plan(parsed: dict) -> None:
    if parsed.get("intent") not in ("agent", "dispatch"):
        return
    system_verbs = set((_ROUTING_DOMAINS.get("system") or {}).get("verbs") or [])
    if not system_verbs:
        return
    hints = parsed.get("hint_tools")
    planned = list(hints) if isinstance(hints, list) else []
    planned.append(parsed.get("tool"))
    for name in planned:
        if not isinstance(name, str) or not name.strip():
            continue
        canonical = _resolve_verb_key(name.strip()) if _resolve_verb_key else name.strip()
        cfg = _VERB_CATALOG.get(canonical) or {}
        if canonical in system_verbs and str(cfg.get("permission", "")).lower() == "read":
            parsed["local_state"] = True
            parsed["domain_type"] = "both" if parsed.get("web") or parsed.get("news") else "internal"
            return

_TOOL_CALLS_DETAILS_RE = re.compile(
    r"<details\b[^>]*\btype=[\"']tool_calls[\"'][^>]*>.*?</details>",
    re.IGNORECASE | re.DOTALL,
)

def _compact_history_content(raw: str) -> str:
    text = str(raw or "")
    if "<details" not in text.lower():
        return text

    def _summarize(match: re.Match) -> str:
        block = match.group(0)
        sm = re.search(r"<summary>(.*?)</summary>", block, re.IGNORECASE | re.DOTALL)
        summary = re.sub(r"\s+", " ", sm.group(1)).strip() if sm else "tool_calls"
        bits = [summary]
        jm = re.search(r"```json\s*(\{.*?\})\s*```", block, re.IGNORECASE | re.DOTALL)
        if jm:
            try:
                env = _loads_lenient(jm.group(1))
                if isinstance(env, dict):
                    tc = (env.get("tool_call") or {}).get("function") or {}
                    tr = env.get("tool_result") or {}
                    wc = env.get("window_change") or {}
                    args = tc.get("arguments")
                    if isinstance(args, dict):
                        target = args.get("name") or args.get("app") or args.get("title") or args.get("url")
                        if target:
                            bits.append(f"target={target}")
                    if "exit_code" in tr:
                        bits.append(f"exit={tr.get('exit_code')}")
                    if "verified" in wc:
                        bits.append(f"verified={wc.get('verified')}")
            except Exception:
                pass
        return "[" + ", ".join(bits) + "]"

    compacted = _TOOL_CALLS_DETAILS_RE.sub(_summarize, text)
    return re.sub(r"\n{3,}", "\n\n", compacted).strip()

def _primary_verb_param(tool: str) -> str:
    """Derive primary argument name dynamically from SSOT verb catalog schema."""
    canonical = _resolve_verb_key(tool) if _resolve_verb_key else tool
    vcfg = _VERB_CATALOG.get(canonical) or _VERB_CATALOG.get(tool) or {}
    params = vcfg.get("params")
    if isinstance(params, dict) and params:
        return next(iter(params.keys()))
    sig = vcfg.get("sig")
    if isinstance(sig, str) and sig.strip():
        first = sig.split(",")[0].split("=")[0].strip().rstrip("?").strip()
        if first:
            return first
    return "name"

def _salvage_refine_dispatch(content: str) -> dict | None:
    if not content:
        return None
    m = re.search(r"\{.*\}", content, flags=re.DOTALL)
    if m:
        try:
            obj = _loads_lenient(m.group(0))
            if isinstance(obj, dict) and obj.get("intent"):
                return obj
        except Exception:
            pass
    verbs = sorted(_FASTPATH_VERBS, key=len, reverse=True)
    if not verbs:
        return None
    alt = "|".join(re.escape(v) for v in verbs)
    call = re.search(r"(?<![A-Za-z0-9_])(" + alt + r")\s*\(\s*([^)]*)\)", content)
    if not call:
        return None
    tool = call.group(1)
    inner = (call.group(2) or "").strip()
    args: dict = {}
    for km in re.finditer(
            r"([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(\"[^\"]*\"|'[^']*'|[^,]+)", inner):
        k = km.group(1).strip()
        v = km.group(2).strip().strip("\"'").strip()
        if k and v:
            args[k] = v
    if not args and inner:
        val = inner.strip().strip("\"'").strip()
        if val:
            args[_primary_verb_param(tool)] = val
    if not args:
        return None
    return {"intent": "dispatch", "tool": tool, "args": args, "_salvaged": True}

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

async def _critic_refine_agent(
    raw: str,
    user_text: str,
    refined: Optional[dict],
    session_id: Optional[str],
    *,
    client,
    target_endpoint: str,
    headers: dict,
    base_body: dict,
) -> str:
    if not (CRITIC_REFINE_ENABLED and DCI_ENABLED):
        return raw
    if not raw or len(raw) < CRITIC_REFINE_MIN_CHARS:
        return raw
    envelope = {
        "intent": (refined or {}).get("intent", "agent"),
        "answer": raw[:4000],
        "user_text": (user_text or "")[:1000],
    }
    try:
        act = await dci_critic_pass(user_text, envelope, session_id=session_id)
    except Exception as e:
        log.warning("critic-refine: critic pass failed: %s", e)
        return raw
    if not act or not (
            act.get("act") in ("challenge", "ask")
            and float(act.get("confidence", 0.0)) >= DCI_FLOW_TRIGGER_CONF):
        return raw  # critic satisfied -> answer stands (common case)
    concern = str(act.get("content") or "").strip()[:600]
    if not concern:
        return raw
    refine_body = dict(base_body)
    refine_body["stream"] = False
    refine_body["messages"] = list(refine_body.get("messages") or []) + [
        {"role": "assistant", "content": raw},
        {"role": "user", "content":
            f"A reviewer raised this concern about your answer: {concern}\n"
            f"Revise your answer to fully address it. Be correct and "
            f"concise; do not mention this review."},
    ]
    out = raw
    for _ in range(max(1, CRITIC_REFINE_MAX)):
        try:
            r = await client.post(
                f"{target_endpoint}/chat/completions",
                content=json.dumps(refine_body).encode("utf-8"),
                headers=headers,
            )
            if r.status_code != 200:
                break
            j = r.json()
            ch = j.get("choices") or []
            new = (str((ch[0].get("message") or {}).get("content") or "")
                   if ch else "")
            if new.strip():
                out = new
                _emit_session_event({
                    "source": "mios-agent-pipe",
                    "kind": "critic_refine",
                    "severity": "info",
                    "summary": (f"refined on {act.get('act')} "
                                f"conf={act.get('confidence')}"),
                    "payload": {"concern": concern[:200]},
                }, session_id)
                break
        except Exception as e:
            log.warning("critic-refine: re-invoke failed: %s", e)
            break
    return out
