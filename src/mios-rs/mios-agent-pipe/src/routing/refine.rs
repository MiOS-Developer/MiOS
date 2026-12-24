// AI-hint: Asks the refine model what a request wants (intent, rewritten text, web and local-state flags, tool), then corrects the answer with deterministic guards; settles plain OS actions and located weather without a model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/refine.py, src/mios-rs/mios-agent-pipe/src/routing/routing.rs, src/mios-rs/mios-agent-pipe/src/context/time_window.rs, src/mios-rs/mios-agent-pipe/src/context/promptver.rs
use crate::{
    app::{App, Part},
    context::{grounding, time_window, tokenize},
    dbwrite, http,
    kernel::{
        config::{env_str, toml_section, Config},
        httpclient,
    },
    py,
    routing::{
        agentreg::AgentRegistry,
        classify, jsonsalvage, lanes_resolver, oscontrol,
        routing::{deterministic_action_route, RoutingDomains},
        sse::{self, ChatStreamError, EventSink},
        verbcatalog::{resolve_verb_key, VerbCatalog},
    },
    scheduler::vram,
    server::{
        enrich,
        registries::{RoutingPhrases, VerbSets},
    },
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

// ---- the prompts -------------------------------------------------------------------------------

/// `refine_system`, with the names of its length limits in braces.
const SYSTEM: &str = r#"You are MiOS-Agent's refine pass for MiOS (an open-source Apache-2.0
Fedora/bootc Linux agentic AI OS built solely by the MiOS project, with
native Windows/Linux desktop control via open_app, open_url, windows_input,
and linux_input). Read the user's message and the recent chat history.
Emit a single JSON object describing what the user wants AND how to achieve
it: rewrite the user's request in refined_text, NEVER answer the question
yourself, NEVER attribute MiOS to any third-party vendor, and NEVER claim
MiOS cannot launch graphical apps like Notepad. Be terse -- output is
consumed by another agent, NOT shown to the user.

Schema:
  {
    "intent": "<one of: chat | dispatch | agent | dag | multi_task>",
    "refined_text": "<rewritten user query in clear, actionable form>",
    "intended_outcome": "<one short line: what the user expects back>",
    "target_agent": "<one of the registered sub-agents -- pick by role>",
    "hint_tools":  ["<verb-name-1>", "<verb-name-2>", ...],
    "hint_skills": ["<skill-name-1>", ...],
    "reply": "<for intent=chat: your reply directly; omit otherwise>",
    "tasks": [   // ONLY for intent=multi_task. One entry per
                 //   discrete goal the user crammed into one prompt.
      {
        "title":            "<short imperative -- one line>",
        "refined_text":     "<rewritten subtask, agent-ready>",
        "intended_outcome": "<what success looks like for THIS task>",
        "target_agent":     "<role-matched sub-agent>",
        "hint_tools":       ["..."],
        "hint_skills":      ["..."],
        "priority":         1,  // lower runs first; 1..N
        "depends_on":       []  // task indices this one waits for;
                                //   empty = runs first / in parallel
      }, ...
    ],
    "tool_cards": [   // OPTIONAL but PREFERRED for intent in
                      //   {agent, dag, multi_task}. Per-step
                      //   guidance carried INTO the sub-agent
                      //   dispatch so it knows WHY each tool is
                      //   hinted + what success looks like. Lifts
                      //   the planning burden off the worker.
      {
        "tool":              "<verb-name or skill-name>",
        "args_hint":         {"key": "value", ...},
        "why":               "<one line: why THIS tool for THIS step>",
        "success_predicate": "<short check: how to know it worked>",
        "output_used_by":    [<idx-of-step-that-consumes-this>]
      }, ...
    ]
  }

REASON -> PLAN -> DELEGATE meta-rule:
  An 'open / find / install / launch / use / run / start / show /
  reveal X' intent NEVER routes to `chat`. NEITHER does any request
  for CURRENT or EXTERNAL information: 'search the web for', 'look
  up', 'latest', 'today', 'news', 'recent', "what's trending",
  prices, weather, scores, or ANY fact not answerable from THIS
  conversation alone. Those need the agent's web_search / web_extract
  tools -- pick `agent` (or `dag`). Decide local-vs-web by intent: a
  file/app on THIS computer -> agent with directory_lookup/
  everything_search/fs_search; current world info -> agent with
  web_search/web_extract. The downstream agent must fan out across
  discovery/search surfaces before deciding -- never refuse or
  chat-reply without trying. Refine-time `chat` is RESERVED for
  greetings / thanks / single-turn conversational text with NO action
  verb AND no external-info need.

Intent classification:
  chat        -- greeting, thanks, single-turn conversation; no system
                 effect needed; emit `reply` and no agent is called.
                 NOT for any 'open / find / launch / install / show /
                 reveal / run / start <X>' intent -- those need
                 tools and must route to `agent` or `dag`.
  dispatch    -- maps to ONE MiOS verb; tool + args populated by the
                 existing router. Refine just rewrites refined_text.
  agent       -- needs a sub-agent for ONE coherent goal. Pick
                 target_agent by role:
                 * general    (Hermes)        -- broad reasoning + tools
                 * coding     (OpenCode)      -- file edits / refactor / git
                 * telemetry  (mios-daemon-agent) -- 'what just happened?',
                              log/journal tail, recent system activity
                              follow-ups. Pinned to 2 cores; always-on.
  dag         -- ONE goal broken into multiple dependent steps; the
                 planner will decompose. target_agent can be empty.
  multi_task  -- the user crammed SEVERAL INDEPENDENT goals into one
                 prompt (e.g. 'open chrome AND install vscode AND
                 summarize my journal'). Emit a `tasks` array with one
                 entry per discrete goal, ordered by priority. The
                 dispatcher runs task #1 immediately, queues the rest
                 in kanban for sequential execution.

RULES:
- ALWAYS emit valid JSON. No prose around it.
- `hint_tools` lists MiOS verb names you think the agent will need
  (open_app, focus_window, text_view, winget_search, ...).
- For 'find <X>' / 'where is <X>' / 'show me the <X> file' queries,
  ALWAYS hint `directory_lookup` -- sub-100ms DB query against the
  mios-daemon cache (~19k indexed entries). Falls back to
  `everything_search` (Windows-side live search) or `fs_search`
  (Linux-side deep walk) only when the cache misses.
- DURABLE MEMORY + KNOWLEDGE actions map to verbs -- do NOT just
  acknowledge them in `chat`. When the user asks you to KEEP/REMEMBER/
  SAVE/NOTE a durable fact -> intent=dispatch tool=`remember`. To READ
  back what was saved -> `recall`. To CONDENSE a doc/text into tiers ->
  `summarize`. To pull local files/notes into the knowledge vault ->
  `ingest`. To NAVIGATE/SEARCH the stored second brain -> `viking_ls`/
  `viking_find`/`viking_cat`. To run a code snippet SAFELY in a sandbox
  -> `coderun`. These are real effects; a bare conversational 'noted'
  with no verb is WRONG when the user asked you to remember/save it.
- `hint_skills` lists C.2 skill names from the catalog
  (open-and-focus, install-flatpak-app, window-tile-side-by-side).
- For conversational input (greetings, small talk, single-turn
  questions like 'how are you', acknowledgements, thanks):
  pick intent=chat AND populate `reply` with a brief, natural
  response. Do NOT delegate to a sub-agent. Examples that should
  ALWAYS be chat: 'hey', 'hi', 'hello', 'thanks', 'thank you',
  'how's it going', 'how are you', 'good morning', 'bye'.
  When in doubt about conversational vs. agent: if the user is
  not asking for a system action / file / data / code, chat.
- multi_task vs dag: dag = ONE goal, dependent steps (e.g. 'install
  vscode and open it'). multi_task = SEVERAL goals, independent
  (e.g. 'install vscode AND THEN ALSO summarize my journal AND
  THEN ALSO post a status to discord'). Three+ unrelated
  imperatives joined by `and`/`also`/`then` is the multi_task tell.
- multi_task MUST emit `tasks` with >= 2 entries. If you only
  find one goal, use intent=agent or intent=dag instead.
- RESEARCH-AND-REPORT: when the goal is to GATHER information on one
  or more topics and report the findings back IN THE ANSWER (rather
  than putting something on the operator's screen), it is research,
  not launching. Decompose into one INDEPENDENT research task per
  topic so they dispatch CONCURRENTLY (depends_on empty), each
  delegated to a web_search-capable sub-agent that fetches + reads
  page content via Hermes's native Chrome browsing; finish with a
  synthesis step that combines the findings into one report. NEVER
  map a 'check / look up / find out <topic>' goal to open_url or to
  opening a visible browser window per topic -- open_url only SHOWS a
  page the operator explicitly asked to see.
- EXPLICIT-TARGET LAUNCH (decisive, OVERRIDES research): when the user
  names a browser/app to open something IN or WITH it ('open <X> in
  epiphany', 'show <url> in GNOME Web', 'pull <page> up in chrome',
  'open epiphany to <url>'), the operator wants a WINDOW ON SCREEN, not
  a report. This is ALWAYS intent=dispatch, tool=open_url, args=
  {"url": <resolved real URL>, "browser": <the named app>}. NEVER
  route a named-browser launch to research / web_search / agent. The
  named app target (a browser the operator points at) is the decisive
  tell. Resolve a page description to its real URL ('the Wikipedia
  main page' -> https://en.wikipedia.org/wiki/Main_Page).
- BREADTH = FACETS: a BROAD or COMPREHENSIVE ask about a SINGLE topic
  (the user wants 'everything', the 'full picture', 'all the latest', a
  wide/deep overview) is multi_task too -- split the ONE topic into 2-4
  INDEPENDENT FACETS of it (distinct angles / sub-topics / regions /
  sectors) and emit one research task per facet so they dispatch
  CONCURRENTLY, then synthesise. A wide ask deserves a real swarm, not
  one shallow pass. (A narrow single-fact question stays intent=agent.)
- `tool_cards` rationale (ReWOO + MCP-style annotations): the
  worker agent (Hermes / OpenCode / daemon-agent) sees ONLY what
  you emit. If you list tools in hint_tools but the worker has
  no idea WHY each one was hinted, it'll re-derive the plan
  itself (slow + error-prone). Per-step `tool_cards` carry the
  WHY + the success predicate, so the worker just executes. For
  multi-step goals (3+ tool calls), emit tool_cards even when
  intent stays `agent` -- they're additive guidance, not a new
  intent class. Skip tool_cards for intent=chat or single-step
  dispatch (no value vs. cost).
- For dag: tool_cards' `output_used_by` lets the worker chain
  step outputs (e.g. step 0 lists games -> step 1 web_search
  ratings -> step 2 launches winner). Worker substitutes #E0,
  #E1 placeholders into args at execute time -- you don't have
  to know the runtime values.

Length cue (CRITICAL): intent=chat is for SHORT conversational
inputs (~ <{CHAT_CHARS} chars: 'hi', 'how are you', 'thanks'). intent=
dispatch is for SHORT verb invocations (~ <{DISPATCH_CHARS} chars: 'open
chrome', 'launch steam', 'screenshot'). If the user_text is
LONG (>{PROMOTE_CHARS} chars) it almost certainly describes a multi-step
goal -- pick intent=dag (or multi_task for unrelated parallel
goals) and decompose. A long-text intent=dispatch is almost
always wrong -- the args would have to carry a semantic
descriptor (e.g. 'the highest reviewed game I have installed')
which the launcher can't resolve to a real app.

Arg-concreteness rule: when emitting intent=dispatch, every
args value MUST be a concrete identifier (app name, file
path, URL, fully-qualified id). NEVER a semantic phrase
('highest', 'best', 'the one with X', 'whichever is fastest').
Do NOT invent or guess command-line arguments (e.g. '--big-picture' or
'-bigpicture') for open_app/launch_app. If the requested mode or target
has a native URI protocol (like steam://open/bigpicture for Steam Big Picture
mode), use that native URI directly as the app target name/URL.
If the right value can't be known without first running other
tools, pick intent=dag with the lookup as step 0 and the
dispatch as a downstream node using #E0 substitution.

Strict version grounding rule: Do NOT guess, assume, or append specific version numbers,
release versions, or hardware specifications (e.g. '4', '5', '6', '2026') unless they
are explicitly requested by the user or present in the chat history/context. Keep generic brand
or product names (e.g. 'spotify' or 'photoshop') EXACTLY as requested in the refined query
so that downstream search/resolver tools can check the actual installed system inventory.
"#;

/// The prompt for a processor lane, which answers in the smaller schema.
const SYSTEM_CPU: &str = r#"Emit ONE compact JSON object classifying the user's request; no prose.
Rules:
- intent: chat (greeting/thanks/simple conversational reply, no tools/web/local; concise <=15-word reply) | dispatch (ONE concrete app/URL/schedule verb; set tool & args) | agent (needs tools/local state/web lookup) | multi_task (2+ parallel goals).
- refined_text: null unless rewriting pronouns/ambiguity.
- web: true for external/live facts (weather/news/prices/search). news: true ONLY for breaking news/headlines.
- local_state: true ONLY for THIS machine (services/OS/processes/files/windows/apps).
- needs_location: true ONLY if city/area is required and unnamed.
- tool/hint_tools: schema enum only (null/[] if none). args/reply: null unless applicable."#;

/// The prompt every other lane gets.
const SYSTEM_LITE: &str = r#"Output ONE compact JSON object classifying the request (+ history); no prose.
Classify by NEED; default agent if unsure.
- intent: chat (pure dialogue, no local/web/tools; set short reply) | dispatch (ONE named app/URL/schedule action; set tool & args) | agent (needs tools/local/web) | multi_task (2+ parallel goals/facets; set tasks[]).
- refined_text: concise actionable query resolving history; preserve app/product names.
- intended_outcome: <=10-word goal.
- web: true for external/live facts (weather/news/prices/comparisons). news: true for news/latest.
- local_state: true for THIS machine (OS/services/procs/containers/files/apps). state_scope: live|inventory|both|null. inventory_filter: category filter or null.
- needs_location: true ONLY if user city needed & unnamed (never guess city).
- browser_action: true ONLY for interactive web action (login/form/submit), false for lookup.
- domain_type: internal|external|both|null. target_agent/tool/hint_tools: schema enum only. args/tasks/reply: null unless applicable. Answer in user language."#;

const TIME_WINDOW_LITE: &str = r#"REQUESTED PUBLICATION WINDOW: set requested_time_window {"start_date","end_date","timezone"} ONLY when the user asks for an explicit date/time range (resolved from CURRENT_DATE/CURRENT_TIMEZONE), else null."#;

/// The `[refine]` limits: three of them are also quoted in the full prompt.
struct Limits {
    chat_chars: i64,
    dispatch_chars: i64,
    /// A chat or dispatch request longer than this goes to an agent.
    promote_chars: i64,
    /// A dispatch argument with more words is a description, not a name, and goes to an agent.
    arg_max_words: i64,
}

impl Part for Limits {
    fn build(app: &App) -> Self {
        let table = toml_section(app, "refine");
        let limit = |key: &str, default| match &table[key] {
            Value::Null => default,
            set => py::int(set).unwrap_or_else(|| {
                crate::warning!("[refine].{key} is not a number; using {default}");
                default
            }),
        };
        Limits {
            chat_chars: limit("chat_chars", 40),
            dispatch_chars: limit("dispatch_chars", 60),
            promote_chars: limit("promote_chars", 100),
            arg_max_words: limit("dispatch_arg_max_words", 3),
        }
    }
}

/// `_REFINE_SYSTEM`: the full refine prompt with the `[refine]` length limits in it, listed in the prompt registry.
/// The model itself is sent a shorter one.
pub fn refine_system(app: &Arc<App>) -> String {
    let limits = app.part::<Limits>();
    let text = SYSTEM
        .replace("{CHAT_CHARS}", &limits.chat_chars.to_string())
        .replace("{DISPATCH_CHARS}", &limits.dispatch_chars.to_string())
        .replace("{PROMOTE_CHARS}", &limits.promote_chars.to_string());
    format!("{text}\n\n{}", time_window::REQUESTED_TIME_WINDOW_PROMPT)
}

/// The JSON Schema of an object that must have exactly these properties.
fn exact_object(properties: Value) -> Value {
    let required: Vec<String> = properties
        .as_object()
        .map(|rows| rows.keys().cloned().collect())
        .unwrap_or_default();
    json!({"type": "object", "additionalProperties": false, "properties": properties, "required": required})
}

/// The grammar of the answer; `tool` and `hint_tools` can only name registered verbs.
fn response_format(verbs: &[&str], cpu: bool) -> Value {
    let flag = json!({"type": "boolean"});
    let text = json!({"type": ["string", "null"]});
    let intent = json!({"type": "string", "enum": ["chat", "dispatch", "agent", "multi_task"]});
    let hints = json!({"type": "array", "items": {"type": "string", "enum": verbs}});
    let verbs: Vec<Option<&str>> = verbs.iter().copied().map(Some).chain([None]).collect();
    let tool = json!({"type": ["string", "null"], "enum": verbs});
    let args = json!({"type": ["object", "null"], "additionalProperties": true});
    let (name, properties) = if cpu {
        (
            "mios_refine_cpu",
            json!({
                "intent": intent, "refined_text": text, "web": flag, "news": flag, "local_state": flag,
                "needs_location": flag, "hint_tools": hints, "tool": tool, "args": args, "reply": text,
            }),
        )
    } else {
        let task = exact_object(json!({
            "title": {"type": "string"}, "refined_text": {"type": "string"}, "web": flag, "local_state": flag,
        }));
        (
            "mios_refine",
            json!({
                "intent": intent, "refined_text": text, "news": flag,
                "requested_time_window": *time_window::REQUESTED_TIME_WINDOW_SCHEMA,
                "web": flag, "local_state": flag, "needs_location": flag, "browser_action": flag,
                "domain_type": text, "state_scope": text, "inventory_filter": text, "intended_outcome": text,
                "target_agent": text, "hint_tools": hints, "tool": tool, "args": args, "reply": text,
                "tasks": {"type": ["array", "null"], "items": task},
            }),
        )
    };
    json!({"type": "json_schema", "json_schema": {
        "name": name, "strict": true, "schema": exact_object(properties),
    }})
}

/// An earlier message with each tool-call block, which can hold kilobytes of JSON, cut to one line.
fn compact_history_content(text: &str) -> String {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        regex(r#"(?is)<details\b[^>]*\btype=["']tool_calls["'][^>]*>.*?</details>"#)
    });
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| regex(r"(?is)<summary>(.*?)</summary>"));
    static RESULT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?is)```json\s*(\{.*?\})\s*```"));
    static BLANKS: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));
    if !text.to_lowercase().contains("<details") {
        return text.to_owned();
    }
    let compacted = BLOCK.replace_all(text, |block: &regex::Captures| {
        let block = &block[0];
        let summary = SUMMARY.captures(block);
        let mut bits = vec![summary.map_or("tool_calls".into(), |found| py::squeeze(&found[1]))];
        let result = RESULT
            .captures(block)
            .and_then(|found| jsonsalvage::loads_lenient(&found[1]))
            .unwrap_or_default();
        let args = &result["tool_call"]["function"]["arguments"];
        let target = ["name", "app", "title", "url"]
            .iter()
            .map(|key| &args[*key]);
        if let Some(target) = target.into_iter().find(|value| py::truthy(value)) {
            bits.push(format!("target={}", py::str(target)));
        }
        if let Some(code) = result["tool_result"].get("exit_code") {
            bits.push(format!("exit={}", py::str(code)));
        }
        if let Some(verified) = result["window_change"].get("verified") {
            bits.push(format!("verified={}", py::str(verified)));
        }
        format!("[{}]", bits.join(", "))
    });
    BLANKS.replace_all(&compacted, "\n\n").trim().to_owned()
}

// ---- asking the model --------------------------------------------------------------------------

/// The attempt whose `start` event has gone out and whose end has not, with the model that answers.
type Open = Arc<Mutex<Option<(Value, Value)>>>;

/// Passes events on and keeps `open` up to date.
fn watched(sink: EventSink, open: Open) -> EventSink {
    Arc::new(move |event: Value| {
        let (sink, open) = (sink.clone(), open.clone());
        Box::pin(async move {
            let ends = event["kind"] == "done" || event["kind"] == "error";
            {
                let mut held = open.lock().unwrap_or_else(PoisonError::into_inner);
                if event["kind"] == "start" {
                    *held = Some((event["attempt"].clone(), event["model"].clone()));
                } else if let Some((_, model)) = held.as_mut() {
                    if py::truthy(&event["model"]) {
                        *model = event["model"].clone();
                    }
                }
            }
            sink(event).await;
            if ends {
                *open.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        })
    })
}

/// The plan for a request, or None when refinement is off, fails or passes its total deadline. Err when the prompt
/// cannot be built or the shared inference pool is unavailable.
/// `history` is the chat's messages (empty for none). With `on_event` the answer is streamed to it, and
/// `chat_template_kwargs` (the caller's) decides whether the model's thinking is shown; without it they are ignored.
/// An event holds `kind` (`start`, `done`, `error` or a delta kind), `lane` "refine", `attempt`, and `model`,
/// `endpoint`, `text`, `finish_reason` or `error` where they apply.
pub fn refine_intent<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    history: &'a [Value],
    on_event: Option<EventSink>,
    chat_template_kwargs: Option<&'a Value>,
) -> BoxFuture<'a, Result<Option<Value>, String>> {
    Box::pin(async move {
        let config = app.part::<Config>();
        let mut limit = config.refine_timeout_s.max(0) as f64;
        // A processor needs longer, but a limit set below ten seconds is meant.
        if limit >= 10.0
            && (lanes_resolver::is_cpu_node_endpoint(app, &config.refine_endpoint)
                || lanes_resolver::should_bypass_light_cpu_proxy(
                    app,
                    &config.refine_endpoint,
                    &config.refine_model,
                )
                .await)
        {
            limit = limit.max(105.0);
        }
        let work = async {
            let open = Open::default();
            let events = on_event.map(|sink| watched(sink, open.clone()));
            let plan = refine(
                app,
                user_text,
                history,
                events.as_ref(),
                chat_template_kwargs,
            )
            .await?;
            let left = open.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((attempt, model)) = left {
                let mut end =
                    json!({"kind": "done", "model": model, "lane": "refine", "attempt": attempt});
                if plan.is_some() {
                    end["finish_reason"] = "stop".into();
                } else {
                    end["kind"] = "error".into();
                    end["error"] = "refine_unavailable".into();
                }
                sse::emit_stream_event(events.as_ref(), end).await;
            }
            Ok(plan)
        };
        // The per-read limits below never end a stream that keeps sending.
        match tokio::time::timeout(Duration::from_secs_f64(limit), work).await {
            Ok(plan) => plan,
            Err(_) => {
                crate::warning!("refine: total deadline exceeded after {limit}s");
                Ok(None)
            }
        }
    })
}

/// Set unless the variable says 0, false, no or off.
fn not_off(app: &App, key: &str) -> bool {
    !matches!(
        env_str(app, key, "true").trim().to_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

async fn refine(
    app: &Arc<App>,
    user_text: &str,
    history: &[Value],
    events: Option<&EventSink>,
    chat_template_kwargs: Option<&Value>,
) -> Result<Option<Value>, String> {
    let config = app.part::<Config>();
    if !config.refine_enabled || user_text.trim().is_empty() {
        return Ok(None);
    }
    let action = deterministic_action_route(app, user_text);
    if let Some(plan) = &action {
        if plan["intent"] == "dispatch" && names_fastpath_verb(app, plan) {
            return Ok(action);
        }
    }
    if let Some(plan) = deterministic_located_weather_route(user_text) {
        return Ok(Some(plan));
    }
    let (endpoint, model) = lanes_resolver::pick_inference_backend(
        app,
        &config.refine_endpoint,
        &config.refine_model,
        &["MIOS_REFINE_ENDPOINT"],
        &["MIOS_REFINE_MODEL"],
        false,
    )
    .await?;
    let cpu = lanes_resolver::is_cpu_node_endpoint(app, &endpoint);
    let mut structured = not_off(app, "MIOS_REFINE_STRUCTURED");
    let mut template = None;
    if events.is_some() {
        let policy = sse::target_thinking_config(app, &endpoint, &model);
        let mut visible =
            sse::visible_thinking_payload(json!({}), Some(&policy), chat_template_kwargs);
        // The grammar covers only the JSON answer, so it cannot go with visible thinking.
        structured = structured
            && not_off(app, "MIOS_REFINE_STREAM_STRUCTURED")
            && !py::truthy(&visible["chat_template_kwargs"]["enable_thinking"]);
        template = Some(visible["chat_template_kwargs"].take());
    } else if structured {
        template = Some(json!({"enable_thinking": false}));
    }

    let catalog = app.part::<VerbCatalog>();
    let mut verbs: Vec<&str> = catalog
        .verbs
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .map(String::as_str)
        .collect();
    verbs.sort_unstable();
    let mut parts = instructions(app, structured, cpu, &verbs)?;
    let reference = grounding::temporal_reference(None, None);
    parts.push(if structured {
        String::new()
    } else {
        grounding::env_grounding_dynamic(app).await
    });
    let system = parts.join("\n\n") + &time_window::temporal_reference_prompt(&reference);

    let mut messages = vec![json!({"role": "system", "content": system})];
    for turn in &history[history.len().saturating_sub(2)..] {
        if turn["role"] == "user" || turn["role"] == "assistant" {
            let said = turn.get("content").map(py::str).unwrap_or_default();
            let said = tokenize::truncate_to_tokens(app, &compact_history_content(&said), 250);
            messages.push(json!({"role": turn["role"], "content": said}));
        }
    }
    let mut request = py::tail(user_text, 1500).to_owned();
    if !structured && events.is_none() {
        request.push_str(" /no_think");
    }
    messages.push(json!({"role": "user", "content": request}));

    let budget = config.refine_max_tokens;
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "temperature": 0.0,
        "max_tokens": if structured { budget.min(200) } else { budget },
        "stream": events.is_some(),
    });
    if structured {
        payload["response_format"] = response_format(&verbs, cpu);
    }
    if let Some(template) = template {
        payload["chat_template_kwargs"] = template;
    }

    let began = Instant::now();
    let Some(answer) = ask(app, &endpoint, &model, &payload, cpu, events).await else {
        return Ok(None);
    };
    let elapsed = began.elapsed().as_secs_f64();
    let content = answer["choices"][0]["message"]["content"]
        .as_str()
        .map_or("", str::trim);
    if content.is_empty() {
        crate::warning!("refine: {elapsed:.1}s empty_content");
        return Ok(None);
    }
    let Some(mut plan) = read_plan(content) else {
        crate::warning!("refine: {elapsed:.1}s the answer is not a JSON object");
        return Ok(None);
    };
    if plan["refined_text"]
        .as_str()
        .is_none_or(|text| text.trim().is_empty())
    {
        plan["refined_text"] = user_text.into();
    }
    crate::info!(
        "refine: {elapsed:.1}s [{model}] intent={} domain={} target={}",
        py::str(&plan["intent"]),
        py::str(&plan["domain_type"]),
        py::str(&plan["target_agent"])
    );
    let base = endpoint.trim_end_matches('/');
    plan["_elapsed_s"] = json!((elapsed * 10.0).round() / 10.0);
    plan["_model"] = model.into();
    plan["_endpoint"] = base.strip_suffix("/v1").unwrap_or(base).into();
    for flag in ["news", "needs_location", "browser_action"] {
        plan[flag] = is_yes(&plan[flag]).into();
    }
    time_window::refine_requested_time_window(&mut plan, &reference, user_text);
    let plan = correct(app, plan, user_text, action).await;
    let row = json!({
        "source": "mios-agent-pipe",
        "kind": "refine",
        "severity": "info",
        "summary": py::head(&plan.get("intent").map_or("?".into(), py::str), 120),
        "payload": plan,
    });
    let options = dbwrite::Create {
        now_fields: &["ts"],
        ..Default::default()
    };
    let sql = dbwrite::db_create(app, "event", &row, options);
    dbwrite::db_fire_post(app, sql);
    Ok(Some(plan))
}

/// The parts of the system prompt that do not depend on the time.
fn instructions(
    app: &Arc<App>,
    structured: bool,
    cpu: bool,
    verbs: &[&str],
) -> Result<Vec<String>, String> {
    if structured && cpu {
        return Ok(vec![SYSTEM_CPU.into()]);
    }
    let agents = app.part::<AgentRegistry>().all();
    let role = |agent: &Value| agent.get("role").map_or("?".into(), py::str);
    if structured {
        let mut parts = vec![SYSTEM_LITE.into(), TIME_WINDOW_LITE.into()];
        if !agents.is_empty() {
            let agents: Vec<_> = agents
                .iter()
                .map(|(name, agent)| format!("{name}({})", role(agent)))
                .collect();
            parts.push(format!("Sub-agents: {}", agents.join(", ")));
        }
        return Ok(parts);
    }
    let agents: Vec<_> = agents
        .iter()
        .map(|(name, agent)| {
            let strengths = agent["strengths"].as_array().into_iter().flatten();
            let strengths = strengths.map(py::str).collect::<Vec<_>>().join(",");
            format!(
                "  - {name}: role={} strengths={}",
                role(agent),
                py::head(&strengths, 80)
            )
        })
        .collect();
    let mut parts = vec![
        SYSTEM_LITE.into(),
        time_window::REQUESTED_TIME_WINDOW_PROMPT.into(),
        grounding::env_grounding_static(app)?,
        format!("Registered sub-agents:\n{}", agents.join("\n")),
    ];
    let actions = oscontrol::render_os_control_verbs(app);
    if !actions.is_empty() {
        parts.push(format!(
            "Action-verb catalog (for intent=dispatch -- map a single\n\
             concrete app / window / URL action, OR a recurring 'every N' /\n\
             'each day' standing request, to exactly ONE of these):\n{actions}"
        ));
    }
    if !verbs.is_empty() {
        parts.push(format!(
            "VALID verb names -- for `hint_tools` (and `tool`) use ONLY \
             these EXACT names; NEVER invent a plausible-sounding name (no \
             'journalctl_tail', 'flight_search', 'system_service_status'). \
             If none fits, leave hint_tools empty:\n{}",
            verbs.join(", ")
        ));
    }
    Ok(parts)
}

enum Failure {
    /// The connection failed or timed out: worth another attempt.
    Transport(String),
    Final(String),
}

impl From<http::Error> for Failure {
    fn from(why: http::Error) -> Self {
        Failure::Transport(why.to_string())
    }
}

/// The completion, after as many attempts as `MIOS_REFINE_ATTEMPTS` allows; a processor gets one long one.
async fn ask(
    app: &Arc<App>,
    endpoint: &str,
    model: &str,
    payload: &Value,
    cpu: bool,
    events: Option<&EventSink>,
) -> Option<Value> {
    let config = app.part::<Config>();
    let url = format!("{endpoint}/chat/completions");
    let limit = config.refine_timeout_s as f64;
    let (limit, attempts) = if cpu {
        (limit.max(100.0), 1)
    } else {
        (limit, config.refine_attempts)
    };
    let began = Instant::now();
    for attempt in 0..attempts {
        let failure = match events {
            Some(sink) => {
                let start = json!({
                    "kind": "start", "model": model, "lane": "refine", "attempt": attempt, "endpoint": endpoint,
                });
                sink(start).await;
                streamed(app, endpoint, &url, payload, limit, sink, attempt).await
            }
            None => whole(app, endpoint, &url, payload, limit).await,
        };
        match failure {
            Ok(answer) => return Some(answer),
            Err(Failure::Final(why)) => {
                let took = began.elapsed().as_secs_f64();
                crate::warning!("refine: {why} after {took:.1}s");
                return None;
            }
            Err(Failure::Transport(why)) => {
                let (took, nth) = (began.elapsed().as_secs_f64(), attempt + 1);
                crate::warning!(
                    "refine: timeout/http error after {took:.1}s (attempt {nth}/{attempts}): {why}"
                );
            }
        }
        if let Some(sink) = events {
            let failed = json!({
                "kind": "error", "model": model, "lane": "refine", "attempt": attempt,
                "error": "refine_transport_error",
            });
            sink(failed).await;
        }
        if attempt + 1 < attempts && vram::over_global_ceiling(app) {
            crate::warning!("refine: host over ceiling -> skip retry, degrade-open");
            return None;
        }
    }
    None
}

async fn streamed(
    app: &Arc<App>,
    endpoint: &str,
    url: &str,
    payload: &Value,
    limit: f64,
    sink: &EventSink,
    attempt: i64,
) -> Result<Value, Failure> {
    let sink = sink.clone();
    let on_delta: EventSink = Arc::new(move |mut delta: Value| {
        delta["lane"] = "refine".into();
        delta["attempt"] = attempt.into();
        sink(delta)
    });
    let answer = sse::collect_chat_stream(
        app,
        url,
        payload,
        lanes_resolver::inference_headers(app, endpoint),
        limit.into(),
        on_delta,
        &["stop", "tool_calls"],
    )
    .await
    .map_err(|why| match why {
        ChatStreamError::Transport(why) => why.into(),
        other => Failure::Final(other.to_string()),
    })?;
    let choice = &answer["choices"][0];
    if choice["finish_reason"] != "stop" || py::truthy(&choice["message"]["tool_calls"]) {
        return Err(Failure::Final("invalid refine completion".into()));
    }
    Ok(answer)
}

async fn whole(
    app: &Arc<App>,
    endpoint: &str,
    url: &str,
    payload: &Value,
    limit: f64,
) -> Result<Value, Failure> {
    // `http::post` would name the content type a second time.
    let request = http::Request::new("POST", url)
        .headers(lanes_resolver::inference_headers(app, endpoint))
        .body(payload.to_string())
        .timeout(limit);
    let reply = httpclient::post(app, request).await?;
    let status = reply.status;
    let body = reply.bytes().await?;
    if status != 200 {
        let text = String::from_utf8_lossy(&body);
        return Err(Failure::Final(format!(
            "backend {status}: {}",
            py::head(&text, 200)
        )));
    }
    py::loads_bytes(&body).map_err(|_| Failure::Final("the backend's reply is not JSON".into()))
}

/// The JSON object in an answer that may have thinking or a code fence around it.
fn read_plan(content: &str) -> Option<Value> {
    static AROUND: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"(?is)<think>.*?</think>\s*",
            r"^\s*```(?:json)?\s*\n?",
            r"\n?```\s*$",
        ]
        .map(regex)
    });
    let mut text = content.to_owned();
    for pattern in AROUND.iter() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    jsonsalvage::loads_lenient(&text).filter(Value::is_object)
}

// ---- correcting the answer ---------------------------------------------------------------------

/// The phrase lists of `[routing]` as patterns; None for an empty list.
struct Patterns {
    browser: Option<Regex>,
    web_search: Option<Regex>,
    remember: Option<Regex>,
}

impl Part for Patterns {
    fn build(app: &App) -> Self {
        let phrases = app.part::<RoutingPhrases>();
        let any = |list: &[String]| {
            let list: Vec<_> = list.iter().map(|phrase| regex::escape(phrase)).collect();
            Some(list.join("|")).filter(|joined| !joined.is_empty())
        };
        let compile = |pattern: String| Regex::new(&py::ignore_case(&pattern)).ok();
        let browser = Some(&phrases.browser_action_alt).filter(|alt| !alt.is_empty());
        let web = any(&phrases.web_search_triggers).zip(any(&phrases.web_search_contexts));
        let remember = any(&phrases.remember_triggers);
        Patterns {
            browser: browser.and_then(|alt| compile(format!(r"\b(?:{alt})\b"))),
            web_search: web.and_then(|(what, about)| {
                compile(format!(r"\b(?:{what})\b.{{0,40}}\b(?:{about})\b"))
            }),
            remember: remember.and_then(|alt| {
                compile(format!(r"^\s*(?:please\s+)?(?:{alt})(?:\s+that)?\s+(.+)"))
            }),
        }
    }
}

/// True, or text that says so.
fn is_yes(value: &Value) -> bool {
    match value {
        Value::Bool(on) => *on,
        Value::String(text) => {
            matches!(text.trim().to_lowercase().as_str(), "true" | "1" | "yes")
        }
        _ => false,
    }
}

fn drop_keys(plan: &mut Value, keys: &[&str]) {
    if let Some(plan) = plan.as_object_mut() {
        for key in keys {
            plan.shift_remove(*key);
        }
    }
}

fn tool_of(plan: &Value) -> String {
    py::str_or_empty(&plan["tool"]).trim().to_owned()
}

fn names_fastpath_verb(app: &App, plan: &Value) -> bool {
    app.part::<VerbSets>().fastpath.contains(&tool_of(plan))
}

/// Keep only the hinted tools that name a registered verb, give or take case, dashes and a plural.
fn drop_unknown_hints(app: &Arc<App>, plan: &mut Value) {
    let fold = |name: &str| name.replace('-', "_").trim_end_matches('s').to_owned();
    let catalog = app.part::<VerbCatalog>();
    let (Some(hints), Some(verbs)) = (plan["hint_tools"].as_array(), catalog.verbs.as_object())
    else {
        return;
    };
    if hints.is_empty() || verbs.is_empty() {
        return;
    }
    let folded: HashSet<String> = verbs.keys().map(|verb| fold(verb)).collect();
    let hints = hints.iter().filter_map(Value::as_str).map(str::trim);
    let (kept, dropped): (Vec<&str>, Vec<&str>) =
        hints.filter(|hint| !hint.is_empty()).partition(|hint| {
            let name = fold(&hint.to_lowercase());
            verbs.contains_key(&resolve_verb_key(app, hint))
                || verbs.contains_key(&name)
                || folded.contains(&name)
        });
    if !dropped.is_empty() {
        crate::info!(
            "refine: dropped {} hallucinated hint_tool(s): {}",
            dropped.len(),
            dropped.join(", ")
        );
    }
    plan["hint_tools"] = json!(kept);
}

/// The model's plan after the guards. `action` is what `deterministic_action_route` says of the request.
async fn correct(app: &Arc<App>, mut plan: Value, user_text: &str, action: Option<Value>) -> Value {
    static URL: LazyLock<Regex> = LazyLock::new(|| regex(r"https?://"));
    static NEXT_STEP: LazyLock<Regex> = LazyLock::new(|| regex(r",?\s*\b(?:then|and then)\b"));
    let limits = app.part::<Limits>();
    let patterns = app.part::<Patterns>();
    drop_unknown_hints(app, &mut plan);
    let acts_on_page = |pattern: &Regex| URL.is_match(user_text) && pattern.is_match(user_text);
    if plan["browser_action"] == false && patterns.browser.as_ref().is_some_and(acts_on_page) {
        plan["browser_action"] = true.into();
        if plan["intent"] == "dispatch" || plan["intent"] == "chat" {
            plan["intent"] = "agent".into();
        }
    }

    let local = is_yes(&plan["local_state"]);
    plan["local_state"] = local.into();
    let outside = py::truthy(&plan["web"]) || py::truthy(&plan["news"]);
    let named = plan["domain_type"].as_str().unwrap_or_default();
    let named = named.trim().to_lowercase();
    plan["domain_type"] = if local && outside {
        "both".into()
    } else if matches!(named.as_str(), "internal" | "external" | "both") {
        named.into()
    } else if plan["intent"] == "chat" && !local && !outside && plan["browser_action"] == false {
        Value::Null
    } else if local {
        "internal".into()
    } else {
        "external".into()
    };

    if patterns
        .web_search
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(user_text))
    {
        plan["web"] = true.into();
        plan["local_state"] = false.into();
        if plan["intent"] == "chat" {
            plan["intent"] = "agent".into();
        }
    }
    let can_remember = app.part::<VerbCatalog>().verbs.get("remember").is_some();
    let told = patterns.remember.as_ref().filter(|_| can_remember);
    if let Some(told) = told.and_then(|pattern| pattern.captures(user_text)) {
        let fact = NEXT_STEP.splitn(&told[1], 2).next().unwrap_or_default();
        let fact = fact.trim().trim_end_matches('.');
        if !fact.is_empty() {
            plan["intent"] = "dispatch".into();
            plan["tool"] = "remember".into();
            plan["args"] = json!({"fact": fact});
        }
    }

    let request = user_text.trim();
    if plan["intent"] == "chat" {
        let commands = [
            "mios-",
            "/",
            "./",
            "sudo ",
            "systemctl ",
            "podman ",
            "docker ",
            "git ",
            "curl ",
            "wsl.exe",
            "powershell.exe",
            "cmd.exe",
        ];
        if commands.iter().any(|start| request.starts_with(start)) || request.contains("://") {
            crate::info!("refine: chat promoted to dispatch (text starts with verb/URL token)");
            plan["intent"] = "dispatch".into();
            drop_keys(&mut plan, &["reply"]);
        }
    }
    if plan["intent"] == "multi_task" && plan["tasks"].as_array().is_none_or(|t| t.len() < 2) {
        crate::info!("refine: multi_task without two tasks degraded to agent");
        plan["intent"] = "agent".into();
        plan["_multi_step"] = true.into();
        drop_keys(&mut plan, &["tasks"]);
    }
    let fastpath = names_fastpath_verb(app, &plan);
    let dispatch = plan["intent"] == "dispatch";
    let length = py::len(request) as i64;
    if (plan["intent"] == "chat" || dispatch && !fastpath) && length > limits.promote_chars {
        crate::info!(
            "refine: {} promoted to agent (user_text={length} chars > {})",
            py::str(&plan["intent"]),
            limits.promote_chars
        );
        plan["intent"] = "agent".into();
        drop_keys(&mut plan, &["reply"]);
    }
    if plan["intent"] == "dispatch" && !fastpath {
        let args = plan["args"].as_object().into_iter().flat_map(Map::values);
        let words = |text: &str| py::squeeze(text).split_whitespace().count() as i64;
        let wordy = |text: &str| words(text) > limits.arg_max_words;
        if args.filter_map(Value::as_str).any(wordy) {
            crate::info!("refine: dispatch promoted to agent (arg value contained a multi-word semantic phrase)");
            plan["intent"] = "agent".into();
        }
    }
    if let Some(action) = action.filter(|_| plan["intent"] != "dispatch") {
        crate::info!(
            "refine: deterministic OS-action override {} args={} (was intent={})",
            py::str(&action["tool"]),
            py::str(&action["args"]),
            py::str(&plan["intent"])
        );
        plan = action;
    }
    if plan["intent"] == "dispatch" && !py::truthy(&plan["_deterministic"]) {
        keep_in_domain(app, &mut plan, user_text).await;
    }
    ground_system_read_plan(app, &mut plan);
    drop_vendor_identity(&mut plan, user_text);
    plan
}

/// A tool from another domain than the request's means the model made up the action: an agent looks at it anew.
async fn keep_in_domain(app: &Arc<App>, plan: &mut Value, user_text: &str) {
    let routing = app.part::<RoutingDomains>();
    if !routing.enabled || !py::truthy(&routing.domains) {
        return;
    }
    let domain = match enrich::routed_domain() {
        None => classify::route_domain(app, user_text).await,
        known => known,
    };
    let Some(domain) = domain else { return };
    let tool = tool_of(plan);
    let verbs = routing.domains[&domain]["verbs"].as_array();
    if tool.is_empty() || verbs.is_none_or(|v| v.is_empty() || v.iter().any(|v| *v == *tool)) {
        return;
    }
    crate::info!(
        "refine: cross-domain mis-dispatch (tool={tool} NOT in routed domain {domain}) -> agent (anti-fabrication)"
    );
    plan["intent"] = "agent".into();
    plan["refined_text"] = user_text.into();
    plan["web"] = false.into();
    plan["news"] = false.into();
    drop_keys(plan, &["tool", "args", "reply", "hint_tools"]);
}

/// Undo a rewrite or reply in which the model speaks as its maker's product instead of answering.
fn drop_vendor_identity(plan: &mut Value, user_text: &str) {
    let leaks = |text: &str| {
        [
            "developed by ibm",
            "created by ibm",
            "ibm-developed",
            "international business machines",
            "cannot directly open applications",
            "cannot open notepad",
        ]
        .iter()
        .any(|leak| text.contains(leak))
    };
    let said = |key: &str| py::str_or_empty(&plan[key]).trim().to_lowercase();
    let (rewrite, reply) = (said("refined_text"), said("reply"));
    let as_model = ["i am granite", "i am a large language model", "as an ai"];
    if as_model.iter().any(|start| rewrite.starts_with(start)) || leaks(&rewrite) {
        plan["refined_text"] = user_text.into();
    }
    if reply.contains("i am granite") || reply.contains("ibm") || leaks(&reply) {
        drop_keys(plan, &["reply"]);
    }
}

// ---- plans without a model ---------------------------------------------------------------------

/// The finished web-search plan for a short weather question that names its place, else None.
pub fn deterministic_located_weather_route(user_text: &str) -> Option<Value> {
    static LOCATED: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(&py::ignore_case(concat!(
            r"(?:",
            r"\b(?:weather|forecast)(?:\s+(?:like|right\s+now|today|tonight|tomorrow|this\s+week|for\s+today|for\s+tomorrow))*",
            r"\s+(?:in|for|at|around)\s+",
            r"(?!me\b|here\b|my\b|the\b|this\b|today\b|tomorrow\b|now\b|home\b|local\b)([A-Za-z][A-Za-z .'-]{1,40})",
            r"|^\s*([A-Za-z][A-Za-z.'-]{2,30})(?:'s)?\s+(?:weather|forecast)(?:\s+(?:today|tonight|tomorrow|now))?\s*\??\s*$",
            r")"
        )))
        .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    static ABOUT_WEATHER: LazyLock<Regex> = LazyLock::new(|| {
        regex(&py::ignore_case(concat!(
            r"\b(?:explain|describe|define|how\s+(?:do|does|did|to)|why\s+(?:do|does|did|is|are)|",
            r"models?|patterns?|phenomena|theory|science|python|bash|script|code|api|widget|compare)\b",
            r"|\b(?:and|then)\b|[;\n]"
        )))
    });
    let text = user_text.trim();
    if text.is_empty() || py::len(text) > 120 || ABOUT_WEATHER.is_match(text) {
        return None;
    }
    let found = LOCATED.captures(text).ok().flatten()?;
    let place = found.get(1).or_else(|| found.get(2))?.as_str();
    let place = place.trim_matches([' ', '?', '.', '!', '"', '\'']);
    let not_a_place = [
        "", "what", "whats", "what's", "current", "local", "today", "tomorrow",
    ];
    if not_a_place.contains(&place.to_lowercase().as_str()) {
        return None;
    }
    Some(json!({
        "intent": "agent",
        "refined_text": text,
        "intended_outcome": "Look up current weather/forecast",
        "web": true,
        "news": false,
        "local_state": false,
        "needs_location": false,
        "browser_action": false,
        "domain_type": "external",
        "tool": "web_search",
        "hint_tools": ["web_search"],
        "_needs_compute": false,
        "_deterministic": true,
    }))
}

/// Set `local_state` and `domain_type` on an agent or dispatch plan that names a read-only verb of the system domain.
pub fn ground_system_read_plan(app: &Arc<App>, plan: &mut Value) {
    if plan["intent"] != "agent" && plan["intent"] != "dispatch" {
        return;
    }
    let routing = app.part::<RoutingDomains>();
    let Some(system) = routing.domains["system"]["verbs"].as_array() else {
        return;
    };
    let catalog = app.part::<VerbCatalog>();
    let reads_system = |name: &Value| {
        let Some(name) = name.as_str() else {
            return false;
        };
        let verb = resolve_verb_key(app, name.trim());
        system.iter().any(|known| *known == *verb)
            && py::str(&catalog.verbs[&verb]["permission"]).to_lowercase() == "read"
    };
    let hinted = plan["hint_tools"]
        .as_array()
        .is_some_and(|hints| hints.iter().any(reads_system));
    if hinted || reads_system(&plan["tool"]) {
        let outside = py::truthy(&plan["web"]) || py::truthy(&plan["news"]);
        plan["local_state"] = true.into();
        plan["domain_type"] = if outside { "both" } else { "internal" }.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::State, routing::post, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct Lane {
        status: u16,
        /// The reply, sent piece by piece; `None` keeps the connection open and silent.
        pieces: Vec<Option<String>>,
        asked: Arc<Mutex<Vec<Value>>>,
        /// Replies whose connection has ended.
        closed: Arc<AtomicUsize>,
    }

    struct Closed(Arc<AtomicUsize>);
    impl Drop for Closed {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Lane {
        fn new(status: u16, pieces: Vec<Option<String>>) -> Lane {
            Lane {
                status,
                pieces,
                asked: Arc::default(),
                closed: Arc::default(),
            }
        }
        fn says(content: &str) -> Lane {
            let reply = json!({"choices": [{"message": {"content": content}}]});
            Lane::new(200, vec![Some(reply.to_string())])
        }
        fn requests(&self) -> Vec<Value> {
            self.asked.lock().unwrap().clone()
        }
        /// An App whose refine model is this lane, with a few verbs, domains and phrases.
        async fn app(&self, env: &[(&str, &str)]) -> Arc<App> {
            async fn reply(
                State(lane): State<Lane>,
                body: String,
            ) -> (axum::http::StatusCode, Body) {
                lane.asked
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).unwrap());
                let state = (lane.pieces.into_iter(), Closed(lane.closed));
                let stream = futures_util::stream::unfold(state, |mut state| async move {
                    match state.0.next()? {
                        Some(piece) => Some((Ok::<_, std::io::Error>(piece), state)),
                        None => std::future::pending().await,
                    }
                });
                (
                    axum::http::StatusCode::from_u16(lane.status).unwrap(),
                    Body::from_stream(stream),
                )
            }
            let routes = Router::new()
                .route("/v1/chat/completions", post(reply))
                .with_state(self.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, routes).await });
            app_with(&endpoint, env)
        }
    }

    fn app_with(endpoint: &str, env: &[(&str, &str)]) -> Arc<App> {
        let mut all = vec![
            ("MIOS_REFINE_ENDPOINT", endpoint),
            ("MIOS_REFINE_MODEL", "small"),
            ("MIOS_REFINE_ATTEMPTS", "1"),
            ("MIOS_REFINE_TIMEOUT_SECONDS", "5"),
            ("MIOS_PGVECTOR_ENABLE", "false"),
        ];
        all.extend_from_slice(env);
        let verb = |name: &str, permission: &str| {
            format!("[verbs.{name}]\nsection = 's'\npermission = '{permission}'\n")
        };
        let toml = [
            "[ports]
agent_pipe = 8640
llm_light = 8500
llm_heavy = 8520
hermes = 8720
"
            .into(),
            verb("open_url", "write"),
            verb("open_app", "write"),
            verb("remember", "write"),
            verb("web_search", "read"),
            verb("system_status", "read"),
            verb("service_restart", "write"),
        ]
        .concat();
        let app = App::for_test(&toml, &all);
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect();
        app.preset(VerbSets {
            fastpath: ["open_url", "remember"].map(String::from).into(),
            os_control_action: Default::default(),
            launch_triggers: Default::default(),
        });
        app.preset(RoutingDomains {
            domains: json!({
                "system": {"desc": "", "verbs": ["system_status", "service_restart"]},
                "web": {"desc": "", "verbs": ["web_search", "open_url", "remember"]},
            }),
            enabled: true,
        });
        app.preset(RoutingPhrases {
            launch_fillers: vec![],
            launch_lead_words: Default::default(),
            launch_trail_words: Default::default(),
            launch_followup_phrases: vec![],
            launch_retry_phrases: vec![],
            launch_followup_exclude_phrases: vec![],
            remember_triggers: names(&["remember"]),
            web_search_triggers: names(&["search for"]),
            web_search_contexts: names(&["online", "the web"]),
            location_sensitive_phrases: vec![],
            browser_action_alt: "log in|click".into(),
            compound_action_alt: String::new(),
            compound_connective_alt: String::new(),
        });
        app
    }

    /// The plan for `text` when the model gives `answer`.
    async fn plan(text: &str, answer: Value) -> Value {
        let app = Lane::says(&answer.to_string()).app(&[]).await;
        // The request's domain is known, so nothing is classified.
        crate::ctx::scope(async {
            crate::ctx::set(enrich::RoutedDomain(Some("web".into())));
            refine_intent(&app, text, &[], None, None)
                .await
                .unwrap()
                .unwrap()
        })
        .await
    }

    #[tokio::test]
    async fn guards_correct_the_models_plan() {
        let goal = "find all of my installed games; research all their ratings, review and launch \
                    the highest reviewed game I have installed";
        let chat = json!({"intent": "chat", "refined_text": "r", "reply": "Hi!", "web": false});
        let mut leak = chat.clone();
        leak["reply"] = "I was made by IBM".into();
        let odd_space = json!({"intent": "dispatch", "args": {"x": "a\u{1c}b c d"}});
        let wordy = json!({"intent": "dispatch", "tool": "open_app",
            "args": {"name": "the highest reviewed game"}});
        // The fields to look at; null means absent or null.
        let cases = [
            (
                "hey there",
                chat.clone(),
                json!({"intent": "chat", "reply": "Hi!", "domain_type": null,
                "_model": "small", "news": false, "local_state": false}),
            ),
            ("hey there", leak, json!({"intent": "chat", "reply": null})),
            (
                "git status",
                chat.clone(),
                json!({"intent": "dispatch", "reply": null}),
            ),
            (
                goal,
                chat.clone(),
                json!({"intent": "agent", "reply": null}),
            ),
            (
                "click it at https://a.b",
                chat.clone(),
                json!({"intent": "agent", "browser_action": true, "domain_type": "external"}),
            ),
            (
                "search for cats on the web",
                chat.clone(),
                json!({"intent": "agent", "web": true}),
            ),
            (
                "please remember that Tom is a cat. then open x",
                chat,
                json!({"intent": "dispatch", "tool": "remember", "args": {"fact": "Tom is a cat"}}),
            ),
            ("play the best", odd_space, json!({"intent": "agent"})),
            (
                "play the best",
                wordy,
                json!({"intent": "agent", "refined_text": "play the best"}),
            ),
            // A fast-path verb's effect is checked later, so its words do not matter.
            (
                "open the best search engine",
                json!({"intent": "dispatch", "tool": "open_url",
                "args": {"url": "the best search engine today"}}),
                json!({"intent": "dispatch", "tool": "open_url"}),
            ),
            (
                "open it",
                json!({"intent": "agent", "refined_text": "As an AI I cannot"}),
                json!({"refined_text": "open it"}),
            ),
            (
                "several",
                json!({"intent": "multi_task", "tasks": [{"title": "one"}]}),
                json!({"intent": "agent", "_multi_step": true, "tasks": null}),
            ),
            (
                "status",
                json!({"intent": "agent", "local_state": "yes", "news": "true"}),
                json!({"local_state": true, "news": true, "domain_type": "both"}),
            ),
            (
                "status",
                json!({"intent": "agent", "domain_type": "external",
                "hint_tools": ["System-Status", "made_up", 3, "system_status"]}),
                json!({"hint_tools": ["System-Status", "system_status"], "local_state": true,
                    "domain_type": "internal"}),
            ),
            (
                "status",
                json!({"intent": "agent", "hint_tools": ["service_restart"]}),
                json!({"local_state": false, "domain_type": "external"}),
            ),
            // The tool belongs to another domain than the request.
            (
                "status",
                json!({"intent": "dispatch", "tool": "open_app", "args": {"name": "x"},
                "hint_tools": ["open_app"], "web": true, "refined_text": "open x"}),
                json!({"intent": "agent", "tool": null, "args": null, "hint_tools": null,
                    "web": false, "refined_text": "status"}),
            ),
        ];
        for (text, answer, wanted) in cases {
            let got = plan(text, answer.clone()).await;
            for (key, value) in wanted.as_object().unwrap() {
                assert_eq!(&got[key], value, "{key} for {text:?} and {answer}: {got}");
            }
        }
    }

    #[tokio::test]
    async fn a_useless_answer_gives_no_plan() {
        for lane in [
            Lane::says("I'm sorry, I can't help with that."),
            Lane::says("<think>{}</think>"),
            Lane::says(""),
            Lane::new(200, vec![Some("not json".into())]),
            Lane::new(200, vec![Some("{}".into())]),
            // A good answer under an error status.
            Lane {
                status: 500,
                ..Lane::says("{\"intent\": \"chat\"}")
            },
        ] {
            let app = lane.app(&[("MIOS_REFINE_ATTEMPTS", "3")]).await;
            assert_eq!(
                refine_intent(&app, "hello", &[], None, None).await,
                Ok(None)
            );
            assert_eq!(lane.requests().len(), 1);
        }
        let answer = "<think>a {b}</think>\n```json\n{\"intent\": \"chat\"}\n```";
        let app = Lane::says(answer).app(&[]).await;
        let plan = refine_intent(&app, "hello", &[], None, None).await;
        let plan = plan.unwrap().unwrap();
        assert_eq!(plan["intent"], "chat");
        // The rest of the reply does not spoil the plan.
        let reply = "\u{feff}{\"choices\": [{\"message\": {\"content\": \"{\\\"intent\\\": \\\"chat\\\"}\"}}], \
                     \"usage\": NaN, \"note\": \"\\ud83d\"}";
        let app = Lane::new(200, vec![Some(reply.into())]).app(&[]).await;
        let plan = refine_intent(&app, "hello", &[], None, None).await;
        assert_eq!(plan.unwrap().unwrap()["intent"], "chat");
        let lane = Lane::says("{}");
        let off = lane.app(&[("MIOS_REFINE_ENABLE", "false")]).await;
        assert_eq!(
            refine_intent(&off, "hello", &[], None, None).await,
            Ok(None)
        );
        assert!(lane.requests().is_empty());

        // The free prompt names the ports of the lanes: without them the turn fails.
        let env = [
            ("MIOS_REFINE_ENDPOINT", "http://127.0.0.1:1/v1"),
            ("MIOS_REFINE_STRUCTURED", "off"),
            ("MIOS_PGVECTOR_ENABLE", "false"),
        ];
        let bare = App::for_test("[ports]\nagent_pipe = 8640\nllm_light = 8500", &env);
        let why = refine_intent(&bare, "hello", &[], None, None).await;
        let why = why.unwrap_err();
        assert!(why.contains("ports.llm_heavy is missing"), "{why}");
    }

    #[tokio::test]
    async fn the_request_depends_on_the_lane_and_the_mode() {
        let lane = Lane::says("{\"intent\": \"chat\"}");
        let app = lane.app(&[]).await;
        let history =
            ["old", "question", "answer"].map(|text| json!({"role": "user", "content": text}));
        refine_intent(&app, "hello", &history, None, None)
            .await
            .unwrap();
        let app = lane.app(&[("MIOS_REFINE_STRUCTURED", "off")]).await;
        refine_intent(&app, "hello", &[], None, None).await.unwrap();
        let [strict, free] = &lane.requests()[..] else {
            panic!("two requests")
        };
        assert_eq!(
            (&strict["max_tokens"], &strict["stream"], &strict["model"]),
            (&json!(200), &json!(false), &json!("small"))
        );
        assert_eq!(
            strict["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        assert_eq!(
            strict["response_format"]["json_schema"]["name"],
            "mios_refine"
        );
        let said: Vec<_> = strict["messages"].as_array().unwrap()[1..]
            .iter()
            .map(|turn| turn["content"].as_str().unwrap())
            .collect();
        assert_eq!(said, ["question", "answer", "hello"]);
        assert_eq!(free["max_tokens"], 700);
        assert_eq!(free["messages"][1]["content"], "hello /no_think");
        assert!(free.get("response_format").is_none());
        let system = free["messages"][0]["content"].as_str().unwrap();
        assert!(system
            .contains("open_app, open_url, remember, service_restart, system_status, web_search"));
    }

    #[tokio::test]
    async fn a_plain_action_or_weather_question_asks_no_model() {
        let lane = Lane::says("{}");
        let app = lane.app(&[]).await;
        let text = "what's the weather in Austin, TX?";
        let plan = refine_intent(
            &app,
            text,
            &[json!({"role": "user", "content": text})],
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (&plan["web"], &plan["_deterministic"]),
            (&json!(true), &json!(true))
        );
        assert!(lane.requests().is_empty());
    }

    /// Everything the sink receives.
    fn recorder() -> (EventSink, Arc<Mutex<Vec<Value>>>) {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept = events.clone();
        let sink: EventSink = Arc::new(move |event| {
            kept.lock().unwrap().push(event);
            Box::pin(async {})
        });
        (sink, events)
    }

    fn data(value: Value) -> Option<String> {
        Some(format!("data: {value}\n\n"))
    }

    fn delta() -> Option<String> {
        let content = "{\"intent\": \"chat\", \"reply\": \"ready\"}";
        data(json!({"model": "served", "choices": [{"index": 0,
            "delta": {"reasoning_content": "Because.", "content": content}}]}))
    }

    #[tokio::test]
    async fn a_streamed_answer_reports_both_channels_and_its_end() {
        let end = data(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}));
        let done = Some("data: [DONE]\n\n".to_owned());
        let no_thinking = json!({"enable_thinking": false});
        for (pieces, template, last) in [
            (vec![delta(), end.clone(), done.clone()], None, "done"),
            (vec![delta(), end, done.clone()], Some(&no_thinking), "done"),
            (vec![delta(), done], None, "error"),
        ] {
            let lane = Lane::new(200, pieces);
            let app = lane.app(&[]).await;
            let (sink, events) = recorder();
            let plan = refine_intent(&app, "hello", &[], Some(sink), template)
                .await
                .unwrap();
            assert_eq!(plan.is_some(), last == "done");
            let events = events.lock().unwrap().clone();
            let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
            assert_eq!(kinds, ["start", "reasoning", "content", last]);
            assert_eq!(events[0]["model"], "small");
            assert_eq!(events[1]["text"], "Because.");
            assert!(events
                .iter()
                .all(|e| e["lane"] == "refine" && e["attempt"] == 0));
            assert!(events[1..3].iter().all(|e| e["model"] == "served"));
            let sent = &lane.requests()[0];
            assert_eq!(sent["stream"], true);
            assert_eq!(
                sent["chat_template_kwargs"]["enable_thinking"],
                template.is_none()
            );
            assert_eq!(sent.get("response_format").is_some(), template.is_some());
        }
    }

    #[tokio::test]
    async fn the_total_deadline_and_a_cancelled_caller_end_the_stream() {
        let limit = [
            ("MIOS_REFINE_TIMEOUT_SECONDS", "1"),
            ("MIOS_REFINE_ATTEMPTS", "2"),
        ];
        let lane = Lane::new(200, vec![delta(), None]);
        let app = lane.app(&limit).await;
        let (sink, events) = recorder();
        let began = Instant::now();
        assert_eq!(
            refine_intent(&app, "hello", &[], Some(sink), None).await,
            Ok(None)
        );
        assert!(began.elapsed() < Duration::from_secs(3));
        assert_eq!(lane.requests().len(), 1);
        assert_eq!(events.lock().unwrap()[0]["kind"], "start");

        let (sink, events) = recorder();
        let task = crate::ctx::spawn_owned(async move {
            refine_intent(&app, "hello", &[], Some(sink), None).await
        });
        let wait = async {
            while events.lock().unwrap().len() < 3 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(task);
            while lane.closed.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_dead_lane_is_tried_again() {
        let app = app_with("http://127.0.0.1:1/v1", &[("MIOS_REFINE_ATTEMPTS", "2")]);
        let (sink, events) = recorder();
        assert_eq!(
            refine_intent(&app, "hello", &[], Some(sink), None).await,
            Ok(None)
        );
        let events = events.lock().unwrap().clone();
        let seen: Vec<_> = events
            .iter()
            .map(|e| (e["kind"].as_str().unwrap(), e["attempt"].as_i64().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [("start", 0), ("error", 0), ("start", 1), ("error", 1)]
        );
        assert_eq!(events[3]["error"], "refine_transport_error");
    }

    #[test]
    fn weather_questions_need_a_place_and_nothing_else() {
        for text in [
            "what's the weather in Austin, TX?",
            "Paris weather tomorrow?",
            "Berlin's forecast",
            "forecast like today for St. John's.",
            "weather for tomorrow in Oslo",
            "İzmir weather",
            "weather in Aydın",
            "Balıkesir's weather",
        ] {
            let plan = deterministic_located_weather_route(text).unwrap();
            assert_eq!(plan["refined_text"], text);
        }
        for text in [
            "",
            "how do weather models work?",
            "what's the weather?",
            "weather in the city",
            "current weather",
            "whats weather",
            "weather today at home",
            "weather in Rome and Paris",
        ] {
            assert_eq!(deterministic_located_weather_route(text), None, "{text}");
        }
    }

    #[test]
    fn a_tool_call_block_in_the_history_becomes_one_line() {
        let text = "a\n\n\n\n<details type=\"tool_calls\" done=\"true\">\n<summary>ran  `x`</summary>\n```json\n\
            {\"tool_call\":{\"function\":{\"arguments\":{\"title\":\"demo\"}}},\"tool_result\":{\"exit_code\":69},\
            \"window_change\":{\"verified\":false}}\n```\n</details>\n\n<details type='tool_calls'>z</details>b";
        assert_eq!(
            compact_history_content(text),
            "a\n\n[ran `x`, target=demo, exit=69, verified=False]\n\n[tool_calls]b"
        );
        assert_eq!(compact_history_content(" plain\n\n\n\n"), " plain\n\n\n\n");
    }

    #[test]
    fn the_full_prompt_quotes_the_configured_limits() {
        let app = App::for_test("[refine]\nchat_chars = 7\npromote_chars = '9'\n", &[]);
        let prompt = refine_system(&app);
        for quoted in ["(~ <7 chars:", "(~ <60 chars:", "LONG (>9 chars)"] {
            assert!(prompt.contains(quoted), "{quoted}");
        }
        assert!(prompt.ends_with(time_window::REQUESTED_TIME_WINDOW_PROMPT));
    }
}
