# AI-hint: Intent-refinement system prompt, grounding, history compaction, and salvage helpers extracted from refine.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/refine.py
from __future__ import annotations
import re
from . import refine as _p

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
    "inputs (~ <" + str(_p.REFINE_CHAT_CHARS) + " chars: 'hi', 'how are you', 'thanks'). intent=\n"
    "dispatch is for SHORT verb invocations (~ <" + str(_p.REFINE_DISPATCH_CHARS) + " chars: 'open\n"
    "chrome', 'launch steam', 'screenshot'). If the user_text is\n"
    "LONG (>" + str(_p.REFINE_PROMOTE_CHARS) + " chars) it almost certainly describes a multi-step\n"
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
    ) + "\n\n" + _p._REQUESTED_TIME_WINDOW_PROMPT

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
    system_verbs = set((_p._ROUTING_DOMAINS.get("system") or {}).get("verbs") or [])
    if not system_verbs:
        return
    hints = parsed.get("hint_tools")
    planned = list(hints) if isinstance(hints, list) else []
    planned.append(parsed.get("tool"))
    for name in planned:
        if not isinstance(name, str) or not name.strip():
            continue
        canonical = _p._resolve_verb_key(name.strip()) if _p._resolve_verb_key else name.strip()
        cfg = _p._VERB_CATALOG.get(canonical) or {}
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
                env = _p._loads_lenient(jm.group(1))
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
    canonical = _p._resolve_verb_key(tool) if _p._resolve_verb_key else tool
    vcfg = _p._VERB_CATALOG.get(canonical) or _p._VERB_CATALOG.get(tool) or {}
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
            obj = _p._loads_lenient(m.group(0))
            if isinstance(obj, dict) and obj.get("intent"):
                return obj
        except Exception:
            pass
    verbs = sorted(_p._FASTPATH_VERBS, key=len, reverse=True)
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

async def _critic_refine_agent(
    raw: str,
    user_text: str,
    refined: _p.Optional[dict],
    session_id: _p.Optional[str],
    *,
    client,
    target_endpoint: str,
    headers: dict,
    base_body: dict,
) -> str:
    if not (_p.CRITIC_REFINE_ENABLED and _p.DCI_ENABLED):
        return raw
    if not raw or len(raw) < _p.CRITIC_REFINE_MIN_CHARS:
        return raw
    envelope = {
        "intent": (refined or {}).get("intent", "agent"),
        "answer": raw[:4000],
        "user_text": (user_text or "")[:1000],
    }
    try:
        act = await _p.dci_critic_pass(user_text, envelope, session_id=session_id)
    except Exception as e:
        _p.log.warning("critic-refine: critic pass failed: %s", e)
        return raw
    if not act or not (
            act.get("act") in ("challenge", "ask")
            and float(act.get("confidence", 0.0)) >= _p.DCI_FLOW_TRIGGER_CONF):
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
    for _ in range(max(1, _p.CRITIC_REFINE_MAX)):
        try:
            r = await client.post(
                f"{target_endpoint}/chat/completions",
                content=_p.json.dumps(refine_body).encode("utf-8"),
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
                _p._emit_session_event({
                    "source": "mios-agent-pipe",
                    "kind": "critic_refine",
                    "severity": "info",
                    "summary": (f"refined on {act.get('act')} "
                                f"conf={act.get('confidence')}"),
                    "payload": {"concern": concern[:200]},
                }, session_id)
                break
        except Exception as e:
            _p.log.warning("critic-refine: re-invoke failed: %s", e)
            break
    return out
