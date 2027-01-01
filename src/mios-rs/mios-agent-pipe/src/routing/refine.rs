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
    use crate::routing::native_loop_step::{antifab_enable, guard_fabricated_execution};
    use axum::{
        body::Body,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Router,
    };
    use std::{
        collections::VecDeque,
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tower::ServiceExt;

    /// One part of a lane's reply.
    #[derive(Clone)]
    enum Piece {
        Text(String),
        /// Says nothing more and keeps the connection open.
        Hang,
        /// Goes on with deltas for ever.
        Drip,
        /// Cuts the connection.
        Cut,
    }
    use Piece::*;

    /// A refine model's server.
    #[derive(Clone)]
    struct Lane {
        status: u16,
        pieces: Vec<Piece>,
        asked: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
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
        fn new(status: u16, pieces: Vec<Piece>) -> Lane {
            Lane {
                status,
                pieces,
                asked: Arc::default(),
                closed: Arc::default(),
            }
        }
        fn says(content: &str) -> Lane {
            let reply = json!({"choices": [{"message": {"content": content}}]});
            Lane::new(200, vec![Text(reply.to_string())])
        }
        fn requests(&self) -> Vec<Value> {
            let asked = self.asked.lock().unwrap();
            asked.iter().map(|(_, body)| body.clone()).collect()
        }
        async fn port(&self) -> u16 {
            async fn reply(
                State(lane): State<Lane>,
                headers: HeaderMap,
                body: String,
            ) -> (StatusCode, Body) {
                let body = serde_json::from_str(&body).unwrap();
                lane.asked.lock().unwrap().push((headers, body));
                let state = (VecDeque::from(lane.pieces), Closed(lane.closed));
                let stream = futures_util::stream::unfold(state, |mut state| async move {
                    let piece = match state.0.front()? {
                        Drip => Drip,
                        _ => state.0.pop_front()?,
                    };
                    let sent = match piece {
                        Text(text) => Ok(text),
                        Hang => std::future::pending().await,
                        Drip => {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                            let blank =
                                json!({"choices": [{"index": 0, "delta": {"content": " "}}]});
                            Ok(format!("data: {blank}\n\n"))
                        }
                        Cut => {
                            // What was said before is on its way by then.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            Err(std::io::Error::other("cut"))
                        }
                    };
                    Some((sent, state))
                });
                (
                    StatusCode::from_u16(lane.status).unwrap(),
                    Body::from_stream(stream),
                )
            }
            let served = json!({"data": [{"id": "brain", "meta": {"n_ctx": 24576}}]});
            let routes = Router::new()
                .route("/v1/models", get(|| async { axum::Json(served) }))
                .route("/v1/chat/completions", post(reply))
                .with_state(self.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, routes).await });
            port
        }
        async fn url(&self) -> String {
            format!("http://127.0.0.1:{}/v1", self.port().await)
        }
        /// An App whose refine model is this lane.
        async fn app(&self, env: &[(&str, &str)]) -> Arc<App> {
            app_with(&self.url().await, env, "", &[])
        }
    }

    /// Verbs that only some cases need; the domains name them always.
    const MORE_VERBS: &str = "[verbs.launch_app]\nsection = 's'\npermission = 'write'\n\
        [verbs.process_list]\nsection = 's'\npermission = 'read'\n\
        [verbs.recall]\nsection = 's'\npermission = 'read'\n\
        [verbs.mios_apps]\nsection = 's'\npermission = 'read'\n\
        [verbs.untyped_status]\nsection = 's'\npermission = ''\n";

    /// An App with a few verbs, domains and phrases. An `endpoint` of "" leaves the choice to the lanes.
    fn app_with(endpoint: &str, env: &[(&str, &str)], toml: &str, fast: &[&str]) -> Arc<App> {
        let mut all = vec![
            ("MIOS_REFINE_ATTEMPTS", "1"),
            ("MIOS_REFINE_TIMEOUT_SECONDS", "5"),
            ("MIOS_PGVECTOR_ENABLE", "false"),
            ("MIOS_GPU_STATE_FILE", "/nonexistent"),
        ];
        if !endpoint.is_empty() {
            all.push(("MIOS_REFINE_ENDPOINT", endpoint));
            all.push(("MIOS_REFINE_MODEL", "small"));
        }
        all.extend_from_slice(env);
        let verb = |name: &str, permission: &str| {
            format!("[verbs.{name}]\nsection = 's'\npermission = '{permission}'\n")
        };
        let toml = [
            "[ports]\nagent_pipe = 8640\nllm_light = 8500\nllm_heavy = 8520\nhermes = 8720\n"
                .into(),
            verb("open_url", "write"),
            verb("open_app", "write"),
            verb("remember", "write"),
            verb("web_search", "read"),
            verb("system_status", "read") + "model_name = 'health_alias'\n",
            verb("service_restart", "write"),
            toml.into(),
        ]
        .concat();
        let app = App::for_test(&toml, &all);
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect();
        let fast = [&["open_url", "remember", "launch_app"], fast].concat();
        app.preset(VerbSets {
            fastpath: fast.into_iter().map(String::from).collect(),
            os_control_action: Default::default(),
            launch_triggers: ["open".to_owned()].into(),
        });
        app.preset(RoutingDomains {
            domains: json!({
                "system": {"desc": "", "verbs": ["system_status", "service_restart", "process_list",
                    "untyped_status", "unregistered_status"]},
                "web": {"desc": "", "verbs": ["web_search", "open_url", "remember", "launch_app"]},
                "memory": {"desc": "", "verbs": ["recall"]},
                "apps_windows": {"desc": "", "verbs": ["mios_apps"]},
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

    /// `refine_intent` for a request whose domain is known, so that nothing is classified.
    async fn refined(app: &Arc<App>, text: &str) -> Result<Option<Value>, String> {
        crate::ctx::scope(async {
            crate::ctx::set(enrich::RoutedDomain(Some("web".into())));
            refine_intent(app, text, &[], None, None).await
        })
        .await
    }

    fn changed(plan: &Value, changes: Value) -> Value {
        let mut plan = plan.clone();
        let changes = changes.as_object().unwrap().clone();
        plan.as_object_mut().unwrap().extend(changes);
        plan
    }

    /// The model's answers and the plans made of them.
    async fn plans() {
        let goal = "find all of my installed games; research all their ratings, review and launch \
                    the highest reviewed game I have installed";
        let chat = json!({"intent": "chat", "refined_text": "r", "reply": "Hi!", "web": false});
        let leak = changed(&chat, json!({"reply": "I was made by IBM"}));
        let promoted = json!({"intent": "dispatch", "reply": null});
        let two_words =
            json!({"intent": "dispatch", "tool": "web_search", "args": {"query": "two words"}});
        let chrome = json!({"intent": "dispatch", "refined_text": "open chrome", "tool": "launch_app",
            "args": {"name": "chrome"}});
        let epiphany = json!({"intent": "dispatch", "refined_text": "open epiphany",
            "tool": "launch_app", "args": {"name": "epiphany"}});
        let launch = json!({"intent": "dispatch", "tool": "launch_app"});
        let news = json!({"intent": "agent", "web": true, "news": "true", "local_state": false});
        // The request, the model's answer (a string is sent word for word), and the fields to look at in the plan;
        // null there means absent or null, and for the whole plan none.
        let mut cases = json!([
            ["hey there", chat, {"intent": "chat", "reply": "Hi!", "domain_type": null, "_model": "small",
                "web": false, "news": false, "local_state": false}],
            ["hey there", leak, {"intent": "chat", "reply": null}],
            ["git status", chat, promoted],
            ["mios-open-url https://www.wikipedia.org", chat, promoted],
            ["https://example.com", chat, promoted],
            [goal, chat, {"intent": "agent", "reply": null}],
            [goal, {"intent": "dispatch", "refined_text": goal, "tool": "open_app", "args": {"name": "game"}},
                {"intent": "agent", "tool": "open_app"}],
            ["click it at https://a.b", chat,
                {"intent": "agent", "browser_action": true, "domain_type": "external"}],
            ["search for cats on the web", chat, {"intent": "agent", "web": true}],
            ["please remember that Tom is a cat. then open x", chat,
                {"intent": "dispatch", "tool": "remember", "args": {"fact": "Tom is a cat"}}],
            ["play the best", {"intent": "dispatch", "args": {"x": "a\u{1c}b c d"}}, {"intent": "agent"}],
            ["play the best",
                {"intent": "dispatch", "tool": "open_app", "args": {"name": "the highest reviewed game"}},
                {"intent": "agent", "refined_text": "play the best"}],
            ["launch the highest reviewed game",
                {"intent": "dispatch", "refined_text": "launch the best game", "tool": "open_app",
                    "args": {"name": "the highest reviewed game on disk"}},
                {"intent": "agent", "refined_text": "launch the best game",
                    "args": {"name": "the highest reviewed game on disk"}}],
            ["save this", two_words, two_words],
            ["open chrome", chrome, chrome],
            // A fast-path verb's effect is checked later, so its words do not matter.
            ["open the best search engine",
                {"intent": "dispatch", "tool": "open_url", "args": {"url": "the best search engine today"}},
                {"intent": "dispatch", "tool": "open_url"}],
            ["open it", {"intent": "agent", "refined_text": "As an AI I cannot"}, {"refined_text": "open it"}],
            ["several", {"intent": "multi_task", "tasks": [{"title": "one"}]},
                {"intent": "agent", "_multi_step": true, "tasks": null}],
            ["status", {"intent": "agent", "local_state": "yes", "news": "true"},
                {"local_state": true, "news": true, "domain_type": "both"}],
            ["what's my cpu", {"intent": "agent", "local_state": true, "web": false, "news": false},
                {"local_state": true, "domain_type": "internal"}],
            ["status", {"intent": "agent", "domain_type": "external",
                    "hint_tools": ["System-Status", "made_up", 3, "system_status"]},
                {"hint_tools": ["System-Status", "system_status"], "local_state": true, "domain_type": "internal"}],
            ["status", {"intent": "agent", "hint_tools": ["service_restart"]},
                {"local_state": false, "domain_type": "external"}],
            // The tool belongs to another domain than the request.
            ["status", {"intent": "dispatch", "tool": "open_app", "args": {"name": "x"},
                    "hint_tools": ["open_app"], "web": true, "refined_text": "open x"},
                {"intent": "agent", "tool": null, "args": null, "hint_tools": null, "web": false,
                    "refined_text": "status"}],
            ["Do not inspect this computer; just say hello.",
                {"intent": "chat", "refined_text": "Say hello only", "reply": "Hello!", "local_state": false,
                    "web": false, "news": false, "hint_tools": []},
                {"intent": "chat", "local_state": false, "domain_type": null}],
            ["latest news on X", format!("```json\n{news}\n```"), {"intent": "agent", "web": true, "news": true}],
            ["open epiphany", format!("<think>the user wants a launch</think>{epiphany}"), launch],
            ["open epiphany", epiphany.to_string().trim_end_matches('}'), launch],
            ["hello", "<think>a {b}</think>\n```json\n{\"intent\": \"chat\"}\n```", {"intent": "chat"}],
            ["open x", "Sure, here is the plan: {\"intent\":\"dispatch\",\"tool\":\"open_url\",\"args\":{\"url\":\"https://x.com\"}}",
                {"intent": "dispatch", "tool": "open_url", "args": {"url": "https://x.com"}}],
            // No plan is made up from a useless answer, and the model is not asked again.
            ["open discord", "To open Discord I will launch_app(\"Discord\").", null],
            ["hello", "I'm sorry, I can't help with that.", null],
            ["hello", "<think>{}</think>", null],
            ["hello", "", null],
        ]);
        let cases = cases.as_array_mut().unwrap();

        // Whether a plan reads this machine is taken from the verbs it names, whatever its flags say.
        let read = json!({"intent": "agent", "refined_text": "report current CPU and RAM usage",
            "local_state": false, "web": false, "news": false, "domain_type": "external",
            "state_scope": "both", "hint_tools": ["system_status"], "tool": "system_status",
            "args": {"metric": ["cpu", "memory"]},
            "reply": "CPU usage: 12%, RAM usage: 34% (values will be fetched)."});
        let here = json!({"local_state": true, "domain_type": "internal", "web": false, "news": false,
            "hint_tools": ["system_status"], "args": {"metric": ["cpu", "memory"]}, "state_scope": "both"});
        cases.push(json!(["Show current CPU and RAM usage.", read, here]));
        let only = |verb: &str| json!({"hint_tools": [verb], "tool": verb});
        for (changes, local, domain) in [
            (
                json!({"hint_tools": [], "tool": "health_alias"}),
                true,
                "internal",
            ),
            (
                json!({"hint_tools": ["process_list"], "tool": null}),
                true,
                "internal",
            ),
            (json!({"web": true}), true, "both"),
            (json!({"news": true}), true, "both"),
            (
                json!({"hint_tools": ["unregistered_status"], "tool": null}),
                false,
                "external",
            ),
            (
                changed(&only("web_search"), json!({"web": true})),
                false,
                "external",
            ),
            (only("recall"), false, "external"),
            (only("mios_apps"), false, "external"),
            (only("service_restart"), false, "external"),
            (
                json!({"hint_tools": ["untyped_status"], "tool": null}),
                false,
                "external",
            ),
            (json!({"intent": "chat"}), false, "external"),
            (json!({"hint_tools": [], "tool": null}), false, "external"),
        ] {
            let answer = changed(&read, changes);
            let wanted = json!({"local_state": local, "domain_type": domain, "web": answer["web"],
                "news": answer["news"]});
            cases.push(json!(["Explain this request.", answer, wanted]));
        }

        // The same with other limits.
        let short = "[refine]\nchat_chars = 7\ndispatch_chars = 11\npromote_chars = 5\n";
        let one_word = "[refine]\ndispatch_arg_max_words = 1\n";
        cases.push(
            json!(["hey there", {"intent": "chat", "reply": "Hi!"}, {"intent": "agent"}, short]),
        );
        cases.push(json!(["save this", two_words, {"intent": "agent"}, one_word]));

        for case in cases {
            let (text, wanted) = (case[0].as_str().unwrap(), &case[2]);
            let content = case[1]
                .as_str()
                .map_or_else(|| case[1].to_string(), str::to_owned);
            let toml = format!("{MORE_VERBS}{}", case[3].as_str().unwrap_or_default());
            let lane = Lane::says(&content);
            let app = app_with(
                &lane.url().await,
                &[("MIOS_REFINE_ATTEMPTS", "3")],
                &toml,
                &[],
            );
            let got = refined(&app, text).await.unwrap();
            assert_eq!(lane.requests().len(), 1, "{text:?} and {content}");
            assert_eq!(got.is_none(), wanted.is_null(), "{text:?} and {content}");
            let got = got.unwrap_or_default();
            for (key, value) in wanted.as_object().into_iter().flatten() {
                assert_eq!(&got[key], value, "{key} for {text:?} and {content}: {got}");
            }
            assert_eq!(got["_elapsed_s"].is_number(), !wanted.is_null(), "{text:?}");
        }

        // The rest of the reply does not spoil the plan.
        let around = "\u{feff}{\"choices\": [{\"message\": {\"content\": \"{\\\"intent\\\": \\\"chat\\\"}\"}}], \
                      \"usage\": NaN, \"note\": \"\\ud83d\"}";
        let good = Lane::says("{\"intent\": \"chat\"}").pieces;
        for (label, status, pieces, intent) in [
            ("not JSON", 200, vec![Text("not json".into())], Value::Null),
            ("no choices", 200, vec![Text("{}".into())], Value::Null),
            ("an error status", 500, good, Value::Null),
            ("odd JSON", 200, vec![Text(around.into())], json!("chat")),
        ] {
            let lane = Lane::new(status, pieces);
            let app = lane.app(&[("MIOS_REFINE_ATTEMPTS", "3")]).await;
            let plan = refine_intent(&app, "hello", &[], None, None).await;
            assert_eq!(
                plan.unwrap().unwrap_or_default()["intent"],
                intent,
                "{label}"
            );
            assert_eq!(lane.requests().len(), 1, "{label}");
        }
    }

    /// What the lane is sent, and which lane it is.
    async fn requests() {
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

        // A processor lane gets the smaller schema, and a null text means the request's own.
        let lane = Lane::says(
            &json!({"intent": "chat", "refined_text": null, "web": false, "news": false,
            "local_state": false, "needs_location": false, "hint_tools": [], "tool": null, "args": null,
            "reply": "OK"})
            .to_string(),
        );
        let port = lane.port().await.to_string();
        let base = format!("http://localhost:{port}");
        let env = [("MIOS_PORTS_CPU_NODE", &*port)];
        let app = app_with(&format!("{base}/v1"), &env, "", &[]);
        let plan = refine_intent(&app, "Reply with OK", &[], None, None).await;
        let plan = plan.unwrap().unwrap();
        assert_eq!(
            (&plan["reply"], &plan["refined_text"]),
            (&json!("OK"), &json!("Reply with OK"))
        );
        let sent = lane.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]["response_format"]["json_schema"]["name"], "mios_refine_cpu",
            "the lane of the processor"
        );

        // The plan names the model and the lane that were used, and the lane gets its own credential only.
        for (label, pinned, model) in [
            ("a lane named by the settings", true, "small"),
            ("the lane that was picked", false, "brain"),
        ] {
            let lane = Lane::says("{\"intent\": \"chat\", \"reply\": \"ready\"}");
            let port = lane.port().await.to_string();
            let base = format!("http://localhost:{port}");
            let mut env = vec![
                ("MIOS_AGENT_PIPE_BACKEND", "http://127.0.0.1:1/v1"),
                ("MIOS_AGENT_PIPE_BACKEND_KEY", "cpu-secret"),
            ];
            let mut endpoint = format!("{base}/v1");
            if !pinned {
                endpoint.clear();
                env.extend([
                    ("MIOS_PORTS_LLM_LIGHT", &*port),
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "brain"),
                    ("MIOS_AI_MODEL", "stack"),
                ]);
            }
            let agent = format!(
                "[agents.stage]\nendpoint = '{base}/v1'\n\
                 auth.header_template = 'X-Node-Key: stage-secret'\n"
            );
            let app = app_with(&endpoint, &env, &agent, &[]);
            let plan = refine_intent(&app, "hello", &[], None, None).await;
            let plan = plan.unwrap().unwrap();
            assert_eq!(
                (&plan["_model"], &plan["_endpoint"]),
                (&json!(model), &json!(base)),
                "{label}"
            );
            let asked = lane.asked.lock().unwrap();
            assert_eq!(asked.len(), 1, "{label}");
            let (headers, sent) = &asked[0];
            assert_eq!(sent["model"], model, "{label}");
            assert_eq!(headers["x-node-key"], "stage-secret", "{label}");
            assert!(!headers.contains_key("authorization"), "{label}");
        }

        // Some requests need no model.
        let weather = "what's the weather in Austin, TX?";
        let open = json!({"intent": "dispatch", "tool": "open_app", "args": {"name": "OBS"},
            "_deterministic": true});
        let off = [("MIOS_REFINE_ENABLE", "false")];
        for (label, text, env, fast, wanted) in [
            (
                "located weather",
                weather,
                &[][..],
                &[][..],
                deterministic_located_weather_route(weather),
            ),
            ("a plain action", "open OBS", &[], &["open_app"], Some(open)),
            ("switched off", "hello", &off, &[], None),
        ] {
            let lane = Lane::says("{}");
            let endpoint = lane.url().await;
            let app = app_with(&endpoint, env, "", fast);
            let history = [json!({"role": "user", "content": text})];
            let plan = refine_intent(&app, text, &history, None, None).await;
            assert_eq!(plan, Ok(wanted), "{label}");
            assert!(lane.requests().is_empty(), "{label}");
        }
        // An action whose verb is not on the fast path does need one.
        for (text, fast) in [
            ("open OBS", &[][..]),
            ("explain how to configure OBS", &["open_app"]),
        ] {
            let lane = Lane::says("{\"intent\": \"chat\", \"reply\": \"normal path\"}");
            let endpoint = lane.url().await;
            refined(&app_with(&endpoint, &[], "", fast), text)
                .await
                .unwrap();
            assert_eq!(lane.requests().len(), 1, "{text}");
        }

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

    fn data(value: Value) -> Piece {
        Text(format!("data: {value}\n\n"))
    }

    /// Streamed answers, their events, and the ways a stream ends.
    async fn streams() {
        let content = "{\"intent\": \"chat\", \"reply\": \"ready\"}";
        let delta = data(json!({"model": "served", "choices": [{"index": 0,
            "delta": {"reasoning_content": "Because.", "content": content}}]}));
        let end = data(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}));
        let done = Text("data: [DONE]\n\n".into());
        let no_thinking = json!({"enable_thinking": false});
        for (label, pieces, template, last) in [
            (
                "thinking shown",
                vec![delta.clone(), end.clone(), done.clone()],
                None,
                "done",
            ),
            (
                "thinking off",
                vec![delta.clone(), end.clone(), done.clone()],
                Some(&no_thinking),
                "done",
            ),
            (
                "no finish",
                vec![delta.clone(), done.clone()],
                None,
                "error",
            ),
            ("a cut connection", vec![delta.clone(), Cut], None, "error"),
        ] {
            let lane = Lane::new(200, pieces);
            let app = lane.app(&[]).await;
            let (sink, events) = recorder();
            let plan = refine_intent(&app, "hello", &[], Some(sink), template)
                .await
                .unwrap();
            assert_eq!(plan.is_some(), last == "done", "{label}");
            if let Some(plan) = plan {
                assert_eq!(plan["reply"], "ready", "{label}");
            }
            let events = events.lock().unwrap().clone();
            let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
            assert_eq!(kinds, ["start", "reasoning", "content", last], "{label}");
            assert_eq!(events[0]["model"], "small", "{label}");
            assert_eq!(events[1]["text"], "Because.", "{label}");
            assert_eq!(events[2]["text"], content, "{label}");
            for event in &events {
                assert_eq!(event["lane"], "refine", "{label}: {event}");
                assert_eq!(event["attempt"], 0, "{label}: {event}");
            }
            assert!(
                events[1..3].iter().all(|e| e["model"] == "served"),
                "{label}"
            );
            let sent = &lane.requests()[0];
            assert_eq!(sent["stream"], true, "{label}");
            assert_eq!(
                sent["chat_template_kwargs"]["enable_thinking"],
                template.is_none(),
                "{label}"
            );
            assert_eq!(
                sent.get("response_format").is_some(),
                template.is_some(),
                "{label}"
            );
            let budget = if template.is_some() { 200 } else { 700 };
            assert_eq!(sent["max_tokens"], budget, "{label}");
        }

        // The total deadline ends a silent stream and one that never stops, and nothing is tried again.
        let limit = [
            ("MIOS_REFINE_TIMEOUT_SECONDS", "1"),
            ("MIOS_REFINE_ATTEMPTS", "2"),
        ];
        for (label, last, most) in [("silent", Hang, 3), ("endless", Drip, usize::MAX)] {
            let lane = Lane::new(200, vec![delta.clone(), last]);
            let app = lane.app(&limit).await;
            let (sink, events) = recorder();
            let began = Instant::now();
            assert_eq!(
                refine_intent(&app, "hello", &[], Some(sink), None).await,
                Ok(None),
                "{label}"
            );
            let took = began.elapsed();
            assert!(
                (Duration::from_millis(900)..Duration::from_secs(3)).contains(&took),
                "{label}: {took:?}"
            );
            assert_eq!(lane.requests().len(), 1, "{label}");
            let seen = events.lock().unwrap().clone();
            assert_eq!(seen[0]["kind"], "start", "{label}");
            assert!(seen.len() <= most, "{label}: {}", seen.len());
            assert!(most == 3 || seen.len() > 5, "{label}: {}", seen.len());

            // A caller that goes away ends the stream; its events came while the lane was still sending.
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
            let ended = tokio::time::timeout(Duration::from_secs(5), wait).await;
            assert!(ended.is_ok(), "{label}: the connection stays open");
        }

        // A receiver that stopped reading holds neither the turn nor the lane, however the lane ends.
        for (label, pieces) in [
            ("stall", vec![delta.clone(), Hang]),
            ("done", vec![delta.clone(), end.clone(), done.clone()]),
            ("error", vec![Cut]),
        ] {
            let lane = Lane::new(200, pieces);
            let app = lane.app(&limit).await;
            let plan = refine_intent(&app, "hello", &[], Some(sse::stopped_sink()), None);
            let plan = tokio::time::timeout(Duration::from_secs(3), plan).await;
            assert_eq!(plan, Ok(Ok(None)), "a stopped receiver: {label}");
            let wait = async {
                while lane.closed.load(Ordering::SeqCst) < 1 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let ended = tokio::time::timeout(Duration::from_secs(5), wait).await;
            assert!(
                ended.is_ok(),
                "a stopped receiver: {label}: the connection stays open"
            );
        }

        // A dead lane is tried again.
        let app = app_with(
            "http://127.0.0.1:1/v1",
            &[("MIOS_REFINE_ATTEMPTS", "2")],
            "",
            &[],
        );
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
            [("start", 0), ("error", 0), ("start", 1), ("error", 1)],
            "a dead lane"
        );
        assert_eq!(events[3]["error"], "refine_transport_error");
    }

    /// The status and body of a whole chat turn.
    async fn chat(app: &Arc<App>, body: Value) -> (StatusCode, Value) {
        let request = axum::http::Request::post("/v1/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let routes = crate::routing::chat::router().with_state(app.clone());
        let reply = crate::ctx::scope(routes.oneshot(request)).await.unwrap();
        let status = reply.status();
        let body = axum::body::to_bytes(reply.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// No question is too short for the refine model.
    const ALWAYS_REFINE: &str = "[planner]\nshort_prompt_chars = 0\nshort_prompt_words = 0\n";

    /// The plan's dates decide which articles a news question is answered from.
    async fn dated_news() {
        let (today, zone) = ("2026-11-03", "America/New_York");
        let bin = tempfile::tempdir().unwrap();
        let prose = "The source presents a fictional dated report with methods and limitations. \
                     Its publication date is separate from the event it describes. "
            .repeat(4);
        let mut results = Vec::new();
        for (name, published, event) in [
            ("today", "2026-11-03T09:00:00-05:00", "2024-08-15"),
            ("week", "2026-10-28", today),
            ("historical", "2024-02-10", today),
        ] {
            let title = format!("Synthetic {name} report");
            // A search date is no proof of publication.
            results.push(
                json!({"url": format!("https://dates.invalid/{name}"), "title": title,
                "publishedDate": today, "content": "A search date is not publication proof."}),
            );
            let document = json!({"published_date": published, "event_dates": [event],
                "document_type": "article", "title": title, "article_text": prose,
                "fetched_at": "2026-11-03T18:00:00Z", "content": "Article bytes", "links": []});
            std::fs::write(bin.path().join(name), document.to_string()).unwrap();
        }
        let found = json!({"results": results}).to_string();
        std::fs::write(bin.path().join("found"), found).unwrap();
        for (name, script) in [
            (
                "mios-web-search",
                "dir=$(dirname \"$0\"); echo \"$*\" >> \"$dir/searched\"; cat \"$dir/found\"",
            ),
            (
                "mios-web-extract",
                "for last; do :; done; cat \"$(dirname \"$0\")/${last##*/}\"",
            ),
        ] {
            let path = bin.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", bin.path().display());
        let env = [
            ("PATH", path.as_str()),
            ("MIOS_WEB_RESEARCH_TIME_RANGE", "month"),
            ("MIOS_WEB_RESEARCH_RECENCY_RANGE", "month"),
            ("MIOS_WEB_RESEARCH_FETCH_N", "3"),
            ("MIOS_WEB_RESEARCH_PASSES", "1"),
            ("MIOS_WEB_RESEARCH_CRAWL_MAX", "0"),
            ("MIOS_WEB_RESEARCH_MIN_CHARS", "300"),
        ];
        // Agents that an automatic council would ask; the evidence is not theirs to rewrite.
        let agents: String = ["heavy", "cpu", "llamaswap"]
            .map(|name| {
                format!("[agents.{name}]\nendpoint = 'http://127.0.0.1:1/v1'\nmodel = 'm'\nlane = 'cpu'\n")
            })
            .concat();
        let toml = format!("{ALWAYS_REFINE}{agents}");
        let window = |start: &str, end: &str| json!({"start_date": start, "end_date": end, "timezone": zone});
        let day = window(today, today);
        // The request, the model's dates, the articles shown, and the period searched (null: no search).
        let cases = json!([
            ["current day", "what is new today?", day, ["today"], "day"],
            ["weekly", "reports from the preceding week", window("2026-10-26", "2026-11-01"), ["week"], ""],
            ["historical", "reports from the historical interval", window("2024-02-01", "2024-02-29"),
                ["historical"], ""],
            ["current day without the model's dates", "what is new today?", null, ["today"], "day"],
            ["unspecified", "show reports", null, ["today", "week"], "month"],
            ["incomplete", "reports from an unresolved interval",
                {"start_date": today, "end_date": null, "timezone": zone}, [], null],
            ["reversed", "reports for an invalid interval", window(today, "2026-10-01"), [], null],
            ["future", "reports with future publication dates", window("2026-11-04", "2026-11-05"), [], null],
            ["invalid calendar", "reports for an impossible date", window("2026-02-30", today), [], null],
            ["invalid timezone", "reports for an unsupported timezone",
                {"start_date": today, "end_date": today, "timezone": "Invalid/Fixture"}, [], null],
        ]);
        for case in cases.as_array().unwrap() {
            let [label, query, asked, articles, range] = &case.as_array().unwrap()[..] else {
                panic!("{case}")
            };
            let label = label.as_str().unwrap();
            let answer = json!({"intent": "chat", "news": true, "web": true, "local_state": false,
                "refined_text": query, "target_agent": null, "hint_tools": [], "reply": null,
                "tasks": null, "requested_time_window": asked});
            let lane = Lane::says(&answer.to_string());
            let endpoint = lane.url().await;
            let mut env = env.to_vec();
            env.push(("MIOS_AGENT_PIPE_BACKEND", &endpoint));
            let app = app_with(&endpoint, &env, &toml, &[]);
            let log = bin.path().join("searched");
            let _ = std::fs::remove_file(&log);
            let body = json!({"model": "public", "store": false,
                "messages": [{"role": "user", "content": query}],
                "variables": {"CURRENT_DATE": today, "CURRENT_TIMEZONE": zone}});
            let (status, reply) = chat(&app, body).await;
            assert_eq!(status, 200, "{label}: {reply}");
            let evidence = reply["mios_news_evidence"].as_array();
            let shown: Vec<_> = evidence
                .unwrap_or_else(|| panic!("{label}: {reply}"))
                .iter()
                .map(|row| row["url"].as_str().unwrap().rsplit('/').next().unwrap())
                .collect();
            assert_eq!(json!(shown), *articles, "{label}: {reply}");
            let text = py::str(&reply["choices"][0]["message"]["content"]);
            let searched = std::fs::read_to_string(&log).unwrap_or_default();
            match range.as_str() {
                None => {
                    assert_eq!(searched, "", "{label}");
                    let honest = "No default search period was substituted";
                    assert!(text.contains(honest), "{label}: {text}");
                }
                Some(range) => {
                    let used = searched.split_once("--time-range ");
                    let used = used.map_or("", |(_, rest)| rest.split(' ').next().unwrap());
                    assert_eq!(used, range, "{label}: {searched}");
                    let dates = if label.starts_with("current day") {
                        &day
                    } else {
                        asked
                    };
                    assert_eq!(&reply["mios_news_window"], dates, "{label}");
                    let interval = "Interpreted publication-date interval";
                    let none = "No explicit date interval was specified";
                    let (says, never) = if dates.is_null() {
                        (none, interval)
                    } else {
                        (interval, "configured month")
                    };
                    assert!(text.contains(says), "{label}: {text}");
                    assert!(!text.contains(never), "{label}: {text}");
                    assert!(!text.contains("haven't verified"), "{label}: {text}");
                    for key in ["start_date", "end_date"] {
                        let date = dates[key].as_str().unwrap_or("reports");
                        assert!(searched.contains(date), "{label}: {searched}");
                    }
                }
            }
            // The refine model is the only one that is asked.
            let sent = lane.requests();
            assert_eq!(sent.len(), 1, "{label}: {sent:?}");
            let schema = &sent[0]["response_format"]["json_schema"]["schema"];
            let field = &schema["properties"]["requested_time_window"];
            let required = schema["required"].as_array().unwrap();
            assert!(required.contains(&json!("requested_time_window")));
            assert_eq!(field["type"], json!(["object", "null"]));
            assert_eq!(field["additionalProperties"], false);
            assert_eq!(
                field["required"],
                json!(["start_date", "end_date", "timezone"])
            );
            let system = sent[0]["messages"][0]["content"].as_str().unwrap();
            for part in [
                "REQUESTED PUBLICATION WINDOW",
                "CURRENT_DATE: 2026-11-03",
                "CURRENT_TIMEZONE: America/New_York",
            ] {
                assert!(system.contains(part), "{label}: {part}");
            }
        }
    }

    /// The model's own reply is the answer unless it claims that a tool has run.
    async fn claimed_tool_results() {
        let (claim, reversed) = (
            "{\"success\": true, \"tool\": \"launch_app\"}",
            "{\"tool\": \"launch_app\", \"success\": true}",
        );
        let prose = "Sure, I can help you open that application.";
        for (reply, enable, shown) in [
            ("🤝 open_app output: {\"path\": \"/tmp\"}", "true", false),
            (claim, "true", false),
            (reversed, "true", false),
            (prose, "true", true),
            // Without a reply there is nothing to show.
            ("", "true", false),
            (reversed, "false", true),
        ] {
            let answer = json!({"intent": "chat", "refined_text": "hey there", "reply": reply,
                "web": false, "news": false, "local_state": false});
            let lane = Lane::says(&answer.to_string());
            let endpoint = lane.url().await;
            let env = [
                ("MIOS_AGENT_PIPE_BACKEND", &*endpoint),
                ("MIOS_VERITY_ANTIFAB_ENABLE", enable),
            ];
            let app = app_with(&endpoint, &env, ALWAYS_REFINE, &[]);
            let body = json!({"model": "public", "store": false,
                "messages": [{"role": "user", "content": "hey there"}]});
            let (_, got) = chat(&app, body).await;
            let text = &got["choices"][0]["message"]["content"];
            assert_eq!(*text == reply, shown, "{reply} ({enable}): {got}");
            assert_eq!(lane.requests().len() == 1, shown, "{reply} ({enable})");
        }
    }

    #[tokio::test]
    async fn the_models_answer_becomes_a_checked_plan() {
        plans().await;
        requests().await;
        streams().await;
        dated_news().await;
        claimed_tool_results().await;
    }

    #[test]
    fn some_plans_and_checks_need_no_model() {
        // A weather question needs a place and nothing else.
        for (text, found) in [
            ("what's the weather in Austin, TX?", true),
            ("Paris weather tomorrow?", true),
            ("Berlin's forecast", true),
            ("forecast like today for St. John's.", true),
            ("weather for tomorrow in Oslo", true),
            ("İzmir weather", true),
            ("weather in Aydın", true),
            ("Balıkesir's weather", true),
            ("", false),
            ("how do weather models work?", false),
            ("what's the weather?", false),
            ("weather in the city", false),
            ("current weather", false),
            ("whats weather", false),
            ("weather today at home", false),
            ("weather in Rome and Paris", false),
        ] {
            let plan = deterministic_located_weather_route(text);
            let wanted = found.then(|| json!(["agent", text, true, false, true]));
            let plan = plan.map(|plan| {
                let keys = [
                    "intent",
                    "refined_text",
                    "web",
                    "_needs_compute",
                    "_deterministic",
                ];
                json!(keys.map(|key| plan[key].clone()))
            });
            assert_eq!(plan, wanted, "{text}");
        }

        // A tool-call block in the history becomes one line.
        let sessions = json!({"session_inventory": {"sessions": vec![json!({"id": "s"}); 80]},
            "tool_call": {"function": {"name": "open_app", "arguments": {"name": "demo"}}},
            "tool_result": {"exit_code": 69}, "window_change": {"verified": false}});
        let launched = format!(
            "<details type=\"tool_calls\" done=\"true\">\n<summary>🚀 `open_app`</summary>\n\n\
             ```json\n{sessions}\n```\n</details>\n\n\
             The launch request for demo was dispatched, but its window has not appeared yet."
        );
        for (text, wanted) in [
            (
                "a\n\n\n\n<details type=\"tool_calls\" done=\"true\">\n<summary>ran  `x`</summary>\n```json\n\
                 {\"tool_call\":{\"function\":{\"arguments\":{\"title\":\"demo\"}}},\"tool_result\":{\"exit_code\":69},\
                 \"window_change\":{\"verified\":false}}\n```\n</details>\n\n<details type='tool_calls'>z</details>b",
                "a\n\n[ran `x`, target=demo, exit=69, verified=False]\n\n[tool_calls]b",
            ),
            (
                &launched,
                "[🚀 `open_app`, target=demo, exit=69, verified=False]\n\n\
                 The launch request for demo was dispatched, but its window has not appeared yet.",
            ),
            (" plain\n\n\n\n", " plain\n\n\n\n"),
        ] {
            assert_eq!(compact_history_content(text), wanted, "{text}");
        }

        // The full prompt quotes the configured limits.
        for (toml, quoted) in [
            ("", ["(~ <40 chars:", "(~ <60 chars:", "LONG (>100 chars)"]),
            (
                "[refine]\nchat_chars = 7\npromote_chars = '9'\n",
                ["(~ <7 chars:", "(~ <60 chars:", "LONG (>9 chars)"],
            ),
            (
                "[refine]\nchat_chars = 7\ndispatch_chars = 11\npromote_chars = 5\n",
                ["(~ <7 chars:", "(~ <11 chars:", "LONG (>5 chars)"],
            ),
        ] {
            let prompt = refine_system(&App::for_test(toml, &[]));
            for quoted in quoted {
                assert!(prompt.contains(quoted), "{quoted} with {toml:?}");
            }
            assert!(prompt.ends_with(time_window::REQUESTED_TIME_WINDOW_PROMPT));
        }
        assert!(py::len(SYSTEM_LITE) < 2000, "the short prompt has grown");

        // Without domains nothing says which verbs read this machine.
        let read = json!({"intent": "agent", "local_state": false, "domain_type": "external",
            "hint_tools": ["system_status"], "tool": "system_status"});
        let verb = "[verbs.system_status]\nsection = 's'\npermission = 'read'\n";
        let domain = "[routing.domains.system]\nverbs = ['system_status']\n";
        let grounded = changed(
            &read,
            json!({"local_state": true, "domain_type": "internal"}),
        );
        let off = [("MIOS_PGVECTOR_ENABLE", "false")];
        for (toml, wanted) in [(verb, &read), (&format!("{verb}{domain}"), &grounded)] {
            let mut plan = read.clone();
            ground_system_read_plan(&App::for_test(toml, &off), &mut plan);
            assert_eq!(&plan, wanted, "{toml}");
        }

        // A recipe that never ran leaves no output in the answer.
        assert_eq!(
            guard_fabricated_execution(
                "You can do that with a recipe.\n\n🤝 skill:foo output: {\"steps\": 3}",
                false,
                &json!([]),
                true
            ),
            "You can do that with a recipe."
        );
        for (value, on) in [("false", false), ("true", true)] {
            let app = App::for_test("", &[("MIOS_VERITY_ANTIFAB_ENABLE", value)]);
            assert_eq!(antifab_enable(&app), on, "{value}");
        }
    }
}
