// AI-hint: The tool loop behind every lane: asks the model, runs the tools it calls, retries failures, and stops at its round, time and repetition limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/secondary_loop.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs
use crate::{
    access::authn,
    app::App,
    dbwrite::{db_create, db_fire_post, Create},
    http::{self, Timeout},
    info,
    kernel::{config::toml_section, httpclient},
    py,
    routing::{
        endpoints::endpoint_supports_parallel_tools,
        jsonsalvage::{loads_lenient, whole_characters},
        lanes_resolver::is_cpu_node_endpoint,
        reflect,
        sse::{self, EventSink},
        toolexec::{self, Push},
        verbcatalog::VerbCatalog,
    },
    server::settings::Settings,
    warning,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::time::{timeout, Instant};

const DISCLAIMERS: [&str; 20] = [
    "not available",
    "no data",
    "no information",
    "no specific",
    "provided context",
    "i cannot",
    "i can't",
    "unable to",
    "i do not have",
    "i don't have",
    "use my search",
    "use your search",
    "knowledge is current",
    "as of my knowledge",
    "no relevant",
    "could not find",
    "couldn't find",
    "no news",
    "try a different",
    "would you like me to",
];

const TOOL_NUDGE: &str = "You DID NOT call a tool. You are NOT knowledge-frozen and you DO have live \
tools (e.g. web_search) \u{2014} do not disclaim, do not say 'no data' or 'use my tools'. CALL the relevant tool \
NOW to fetch what you need, then answer from the real results.";

const REPLAN_NUDGE: &str = "One of your previous tool results reported a FAILURE or an UNVERIFIED outcome \
(the action did not actually take effect). Re-attempt that step now with a tool call. If it genuinely cannot \
succeed, say so plainly -- NEVER report success for an action that did not complete.";

const OUT_OF_ROUNDS: &str = "SYSTEM ALERT: You have exhausted the maximum number of tool calls for this turn. \
Do NOT make any more tool calls. Summarize the information you have gathered and provide a final answer to the \
user now.";

/// The arguments of `v1_secondary_tool_loop`.
pub struct ToolLoop<'a> {
    /// The lane's base URL, without `/chat/completions`.
    pub endpoint: &'a str,
    pub model: &'a str,
    pub headers: &'a [(String, String)],
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    pub timeout: Timeout,
    /// Short progress notes.
    pub push: Push<'a>,
    pub allow_write: bool,
    /// Applies to the first round only.
    pub tool_choice: Option<Value>,
    /// Each round of this session is saved as a checkpoint row.
    pub session_id: Option<&'a str>,
    /// As the caller wrote it: a lane judges odd values itself.
    pub max_tokens: Option<Value>,
    /// How many action categories the request has; 0 is a lookup, which a processor lane ends after two rounds.
    pub action_steps: usize,
    /// Some streams the model's reply as `{"kind", "text", "model", "round", ...}` events; None waits for it whole.
    pub on_delta: Option<EventSink>,
    /// The request's `chat_template_kwargs`, used only with `on_delta`.
    pub chat_template_kwargs: Option<Value>,
    /// Lets a processor lane think before it calls a tool.
    pub keep_thinking: bool,
}

/// The conversation after the loop, and what Python left in `terminal_response`.
pub struct LoopEnd {
    pub messages: Vec<Value>,
    /// The model's finished answer (not yet in `messages`); None when the caller must still ask for one.
    pub answer: Option<Map<String, Value>>,
    /// Of the last completion received (`_finish_reason`).
    pub finish_reason: Option<String>,
    /// The lane failed or its reply was cut off (`_backend_failed`).
    pub backend_failed: bool,
}

/// A tool call's name and sorted arguments as one text, equal for repeated calls.
pub fn tool_call_sig(call: &Value) -> String {
    let args = match &call["function"]["arguments"] {
        Value::String(text) => loads_lenient(text).unwrap_or_default(),
        args => args.clone(),
    };
    format!(
        "{}\0{}",
        call_name(call),
        py::json(&args).dumps(true, false)
    )
}

fn call_name(call: &Value) -> String {
    py::str_or_empty(&call["function"]["name"])
}

fn looks_like_disclaimer(text: &str) -> bool {
    let text = text.to_lowercase();
    DISCLAIMERS.iter().any(|mark| text.contains(mark))
}

/// Whether a tool result reports a failed or unverified action. An empty result is not a failure.
fn failed(message: &Value) -> bool {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r#"(?i)"success"\s*:\s*false|not[ _]verified|text_not_delivered|text_mismatch"#,
            "|dispatch error|no_verifiable_target|tool_execution_failed"
        ))
    });
    let text = py::str_or_empty(&message["content"]);
    if text.is_empty() {
        return false;
    }
    loads_lenient(&text).is_some_and(|result| {
        result.get("success") == Some(&Value::Bool(false)) || result.get("error").is_some()
    }) || MARKS.is_match(&text)
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

fn has_write_verb(app: &App, calls: &[Value]) -> bool {
    let catalog = app.part::<VerbCatalog>();
    calls.iter().any(|call| {
        let permission = &catalog.verbs[call_name(call).trim()]["permission"];
        ["write", "interactive"].contains(&py::str_or_empty(permission).to_lowercase().as_str())
    })
}

/// Whether the last `window` rounds were all the same (Python's `history[-window:]`, also for 0 and below).
fn stuck(history: &[Vec<String>], window: i64) -> bool {
    let len = history.len();
    let size = usize::try_from(window.unsigned_abs()).unwrap_or(usize::MAX);
    let from = if window > 0 {
        let Some(from) = len.checked_sub(size) else {
            return false;
        };
        from
    } else {
        size.min(len)
    };
    let last = &history[from..];
    !last.is_empty() && last.iter().all(|round| *round == last[0])
}

/// The content of the first message of `role`, "" when it has none.
fn content_of<'m>(mut messages: impl Iterator<Item = &'m Value>, role: &str) -> String {
    messages
        .find(|message| message["role"] == role)
        .map(|message| py::str_or_empty(&message["content"]))
        .unwrap_or_default()
}

fn user(text: impl Into<String>) -> Value {
    json!({"role": "user", "content": text.into()})
}

struct Limits {
    reflexion: bool,
    no_progress_window: i64,
    max_failures: i64,
    budget_s: f64,
    /// At least 1.
    rounds: i64,
    replans: i64,
    /// The lane is this machine's processor, whose few tokens a second allow only a short turn.
    cpu: bool,
}

impl Limits {
    /// Err for a setting that is not a number.
    fn of(app: &Arc<App>, endpoint: &str, action_steps: usize) -> Result<Limits, String> {
        let table = toml_section(app, "agent_pipe");
        let bad = |key: &str| format!("[agent_pipe].{key} is not a number");
        let int = |key: &str, default: i64| match table.get(key) {
            Some(value) => py::int(value).ok_or_else(|| bad(key)),
            None => Ok(default),
        };
        let settings = app.part::<Settings>();
        let reflexion = table
            .get("reflexion_enable")
            .map_or("true".into(), py::str)
            .trim()
            .to_lowercase();
        let mut limits = Limits {
            reflexion: !["false", "0", "no", "off"].contains(&reflexion.as_str()),
            no_progress_window: int("no_progress_window", 3)?,
            max_failures: int("max_consecutive_failures", 3)?,
            budget_s: match table.get("wall_clock_budget_s") {
                // JSON cannot hold TOML's `inf`, so no limit arrives as null.
                Some(Value::Null) => f64::INFINITY,
                Some(value) => py::float(value).ok_or_else(|| bad("wall_clock_budget_s"))?,
                None => 300.0,
            },
            rounds: int("tool_max_iters", settings.secondary_tool_max_iters)?.max(1),
            replans: int("replan_max", settings.secondary_replan_max)?,
            cpu: is_cpu_node_endpoint(app, endpoint),
        };
        if limits.cpu {
            limits.budget_s = limits.budget_s.max(165.0);
            limits.reflexion = false;
            // An action goes on until the model calls no more tools ("install X and then launch it"); a lookup needs
            // one round.
            if action_steps == 0 {
                limits.rounds = limits.rounds.min(2);
            }
            limits.replans = 0;
        }
        Ok(limits)
    }
}

/// A second look at a failed step by the monitor model: why it failed and what to try instead. "" when it is off or
/// gives nothing.
async fn diagnose(app: &Arc<App>, failure: &str, goal: &str) -> String {
    let settings = app.part::<Settings>();
    if !settings.daemon_diagnose_enable {
        return String::new();
    }
    let prompt = format!(
        "You are the MiOS pipeline MONITOR. A step just FAILED.\n\
         User goal: {}\n\
         Failed step result: {}\n\
         In 1-2 sentences: WHY did it likely fail, and what DIFFERENT, concrete tool action should be tried next to \
         fulfil the goal? Be specific and actionable. If it genuinely cannot succeed, say so plainly.",
        py::head(goal, 400),
        py::head(failure, 600)
    );
    let body = json!({
        "model": settings.daemon_diagnose_model,
        "messages": [user(prompt)],
        "stream": false,
        "max_tokens": 220,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let request = http::Request::new(
        "POST",
        format!("{}/chat/completions", settings.daemon_diagnose_endpoint),
    )
    .header("Content-Type", "application/json")
    .body(py::dumps(&body))
    .timeout(30.0);
    let reply = match httpclient::post(app, request).await {
        Ok(reply) if reply.status == 200 => reply.json().await.unwrap_or_default(),
        _ => return String::new(),
    };
    let text = py::str_or_empty(&reply["choices"][0]["message"]["content"]);
    py::head(text.trim(), 500).to_owned()
}

/// What a processor lane gets for its last round: the question and the tool results alone.
fn summary_request(messages: &[Value]) -> Vec<Value> {
    let results: Vec<String> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| {
            let text = py::str_or_empty(&message["content"]);
            let name = Some(py::str_or_empty(&message["name"])).filter(|name| !name.is_empty());
            let name = name.as_deref().unwrap_or("tool");
            let text = py::head(text.trim(), 1800);
            (!text.is_empty()).then(|| format!("[{name}]\n{text}"))
        })
        .collect();
    let mut system = content_of(messages.iter(), "system");
    if !system.is_empty() {
        system = format!("{}\n\n", py::head(&system, 600));
    }
    system.push_str(
        "Summarize the verified tool result concisely in 1-2 short sentences (max 60 words). \
         Do not emit tool calls or XML tags.",
    );
    vec![
        json!({"role": "system", "content": system}),
        user(format!(
            "{}\n\nVERIFIED TOOL OUTPUT:\n{}",
            content_of(messages.iter().rev(), "user"),
            results.join("\n\n")
        )),
    ]
}

/// The body of one round's request, and whether it offers the tools. A processor lane gets no tools in its last round
/// once one has run and the last batch did not fail.
fn round_body(
    app: &Arc<App>,
    turn: &ToolLoop<'_>,
    limits: &Limits,
    messages: &[Value],
    round: i64,
    ran_tools: bool,
    last_failed: bool,
) -> (Value, bool) {
    let last = limits.cpu && round >= limits.rounds - 1 && ran_tools && !last_failed;
    let offered = !last && !turn.tools.is_empty();
    let mut body = json!({
        "model": turn.model,
        "messages": if last { summary_request(messages) } else { messages.to_vec() },
        "stream": false,
    });
    if offered {
        body["tools"] = turn.tools.into();
        body["parallel_tool_calls"] = endpoint_supports_parallel_tools(app, turn.endpoint).into();
        if let Some(choice) = &turn.tool_choice {
            if round == 0 && py::truthy(choice) {
                body["tool_choice"] = choice.clone();
            }
        }
    } else if turn.on_delta.is_none() {
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
    }
    if turn.on_delta.is_some() {
        body = sse::visible_thinking_payload(body, None, turn.chat_template_kwargs.as_ref());
    }
    // A processor's few tokens go to the tool call: a model that thinks first is cut off before it names a tool.
    if limits.cpu && offered && !turn.keep_thinking {
        if !body["chat_template_kwargs"].is_object() {
            body["chat_template_kwargs"] = json!({});
        }
        body["chat_template_kwargs"]["enable_thinking"] = false.into();
    }
    let max_tokens = turn.max_tokens.clone();
    let max_tokens = max_tokens.or(limits.cpu.then(|| 240.into()));
    let thinks = body["chat_template_kwargs"]["enable_thinking"] == true;
    if !offered && limits.cpu && ran_tools && !thinks {
        let asked = max_tokens
            .as_ref()
            .and_then(py::int)
            .filter(|n| *n != 0)
            .unwrap_or(150);
        body["max_tokens"] = asked.min(150).into();
    } else if let Some(max_tokens) = max_tokens {
        body["max_tokens"] = max_tokens;
    }
    (body, offered)
}

/// The model's message and its finish reason. `remaining` seconds bound a streamed reply; one waited for whole has the
/// request's own time limit.
async fn ask(
    app: &Arc<App>,
    turn: &ToolLoop<'_>,
    headers: &[(String, String)],
    body: &Value,
    round: i64,
    remaining: f64,
) -> Result<(Map<String, Value>, Option<String>), String> {
    let url = format!("{}/chat/completions", turn.endpoint);
    let mut reply = if let Some(sink) = turn.on_delta.clone() {
        let numbered: EventSink = Arc::new(move |mut event| {
            if let Some(event) = event.as_object_mut() {
                event.insert("round".into(), round.into());
            }
            sink(event)
        });
        let finishes = ["stop", "tool_calls"];
        let reading = sse::collect_chat_stream(
            app,
            &url,
            body,
            headers.to_vec(),
            turn.timeout,
            numbered,
            &finishes,
        );
        timeout(seconds(remaining), reading)
            .await
            .map_err(|_| "out of time")?
            .map_err(|why| why.to_string())?
    } else {
        let request = http::Request::new("POST", url)
            .headers(headers.to_vec())
            .body(py::dumps(body))
            .timeout(turn.timeout);
        let reply = httpclient::post(app, request)
            .await
            .map_err(|why| why.to_string())?;
        if reply.status != 200 {
            return Err(format!("status {}", reply.status));
        }
        reply.json().await.map_err(|why| why.to_string())?
    };
    let choice = match reply.get_mut("choices").map(Value::take) {
        Some(Value::Array(mut choices)) if !choices.is_empty() => choices.swap_remove(0),
        None | Some(Value::Null | Value::Array(_)) if reply.is_object() => json!({}),
        _ => return Err("the reply is not a completion".into()),
    };
    let finish = choice["finish_reason"].as_str().map(str::to_owned);
    match &choice["message"] {
        Value::Object(message) => Ok((message.clone(), finish)),
        empty if choice.is_object() && !py::truthy(empty) => Ok((Map::new(), finish)),
        _ => Err("the reply has no message".into()),
    }
}

fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::MAX)
}

/// The model's reasoning, from its own field or from `<think>` tags.
fn thinking(message: &Map<String, Value>, content: &str) -> String {
    static THINK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?is)<think>(.*?)</think>"));
    let field = message.get("reasoning_content").map(py::str_or_empty);
    field.filter(|text| !text.is_empty()).unwrap_or_else(|| {
        let found = THINK.captures(content);
        found.map_or(String::new(), |found| found[1].trim().to_owned())
    })
}

/// `content` without the tool calls that were written into it.
fn without_calls(content: &str) -> String {
    static WRITTEN: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"(?is)<tool_call>.*?</tool_call>",
            r"(?is)```(?:json)?\s*\{.*?\}\s*```",
            r"(?is)<function=.*?</function>",
        ]
        .map(pattern)
    });
    let mut text = content.to_owned();
    for written in WRITTEN.iter() {
        text = written.replace_all(&text, "").into_owned();
    }
    text.trim().to_owned()
}

/// Ask for a corrected step after a failure and add it to the conversation. False ends the loop.
async fn reflect_on(
    app: &Arc<App>,
    turn: &ToolLoop<'_>,
    call: &Value,
    result: &Value,
    messages: &mut Vec<Value>,
) -> bool {
    let args = match &call["function"]["arguments"] {
        Value::String(text) if !text.is_empty() => {
            serde_json::from_str(&whole_characters(text)).unwrap_or_else(|_| text.as_str().into())
        }
        args if py::truthy(args) => args.clone(),
        _ => json!({}),
    };
    let node = json!({"tool": call["function"]["name"], "args": args});
    let said = py::str_or_empty(&result["content"]);
    let result = json!({"exit_code": "?", "stderr": said, "output": said});
    let plan = json!({"summary": "Sub-agent tool execution"});
    (turn.push)(" \u{1f9e0}[Reflecting]");
    let fix = reflect::reflect_on_step_failure(app, &node, &result, &plan, turn.session_id).await;
    let Some(fix) = fix.filter(|fix| py::truthy(&fix["tool"])) else {
        info!("Reflexion returned no correction (unfixable) -> terminating");
        messages.push(user(
            "SYSTEM ALERT: Reflection determined the failure is unfixable. Terminating loop.",
        ));
        return false;
    };
    let mut rationale = py::str_or_empty(&fix["rationale"]);
    if rationale.is_empty() {
        rationale = "Correcting failed step".into();
    }
    (turn.push)(&format!(
        "\n\n\u{1f916} Reflexion correction: {rationale}\n"
    ));
    let Some(args) = fix.get("args") else {
        warning!("Failed to run structured reflexion: the correction has no args");
        return false;
    };
    let tool = py::str(&fix["tool"]);
    messages.push(user(format!(
        "SYSTEM REFLEXION: A tool call failed. Corrective action suggested: tool={tool}, args={}. \
         Analyze and proceed with this revised approach.",
        py::dumps(args)
    )));
    let event = json!({
        "source": "mios-agent-pipe",
        "kind": "reflexion_retry",
        "severity": "warning",
        "summary": format!("Triggering structured reflexion: retry {tool}"),
        "session_id": turn.session_id,
        "act_type": "challenge",
    });
    db_fire_post(app, db_create(app, "event", &event, STAMPED));
    true
}

const STAMPED: Create<'static> = Create {
    now_fields: &["ts"],
    extra: "",
    passport_sign: true,
    mirror: true,
};

/// Keep the conversation after `round` in the session table.
fn save_checkpoint(app: &Arc<App>, session: &str, round: i64, messages: &[Value]) {
    let key = format!("{session}:superstep_{round}");
    let quoted = key.replace('\\', "\\\\").replace('\'', "\\'");
    db_fire_post(app, format!("DELETE FROM session WHERE id = '{quoted}'"));
    let row = json!({
        "id": key,
        "kind": "checkpoint",
        "owui_chat_id": session,
        "meta": {"messages": messages, "superstep_idx": round},
    });
    db_fire_post(app, db_create(app, "session", &row, STAMPED));
    info!("Saved ReAct superstep checkpoint {key}");
}

pub fn v1_secondary_tool_loop<'a>(
    app: &'a Arc<App>,
    turn: ToolLoop<'a>,
) -> BoxFuture<'a, Result<LoopEnd, String>> {
    Box::pin(run(app, turn))
}

async fn run(app: &Arc<App>, turn: ToolLoop<'_>) -> Result<LoopEnd, String> {
    let push = turn.push;
    let limits = Limits::of(app, turn.endpoint, turn.action_steps)?;
    let session = turn.session_id.filter(|session| !session.is_empty());
    let mut headers = turn.headers.to_vec();
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    authn::apply_outbound_auth(app, &mut headers, turn.endpoint);

    let mut end = LoopEnd {
        messages: turn.messages.to_vec(),
        answer: None,
        finish_reason: None,
        backend_failed: false,
    };
    let mut seen = HashSet::new();
    let mut failed_sigs = HashSet::new();
    let (mut sig_history, mut name_history) = (Vec::new(), Vec::new());
    let (mut nudged, mut last_failed) = (false, false);
    let (mut replans, mut failures) = (0, 0);
    let started = Instant::now();
    let remaining = || limits.budget_s - started.elapsed().as_secs_f64();

    for round in 0..limits.rounds {
        let messages = &mut end.messages;
        if remaining() <= 0.0 {
            warning!(
                "secondary tool-loop hit wall-clock budget {:.1}s -> terminating",
                limits.budget_s
            );
            messages.push(user(format!(
                "SYSTEM ALERT: You have exceeded the maximum execution time budget of {} seconds for this turn. \
                 Do NOT make any more tool calls. Summarize the information you have gathered and provide a final \
                 answer to the user now.",
                mios_runtime::support::float_repr(limits.budget_s)
            )));
            return Ok(end);
        }

        let (body, offered) = round_body(
            app,
            &turn,
            &limits,
            messages,
            round,
            !seen.is_empty(),
            last_failed,
        );
        let answer = ask(app, &turn, &headers, &body, round, remaining()).await;
        let answer = answer.and_then(|(message, finish)| {
            end.finish_reason.clone_from(&finish);
            let finish = finish.unwrap_or_default();
            if !["stop", "tool_calls"].contains(&finish.as_str()) {
                return Ok((message, finish));
            }
            match message.get("content") {
                None | Some(Value::Null | Value::String(_)) => Ok((message, finish)),
                Some(_) => Err("the reply's content is not text".into()),
            }
        });
        let (mut message, finish) = match answer {
            Ok(answer) => answer,
            Err(why) => {
                end.backend_failed = true;
                warning!("v1 secondary tool-loop call failed: {why}");
                // No callback may extend the turn's budget.
                if remaining() > 0.0 {
                    let event = json!({"kind": "error", "model": turn.model,
                        "error": "inference_unavailable", "round": round});
                    let telling = sse::emit_stream_event(turn.on_delta.as_ref(), event);
                    let _ = timeout(seconds(remaining()), telling).await;
                }
                return Ok(end);
            }
        };
        if !["stop", "tool_calls"].contains(&finish.as_str()) {
            end.backend_failed = true;
            warning!("v1 tool-loop incomplete completion: finish_reason={finish:?}");
            return Ok(end);
        }
        let mut content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if turn.on_delta.is_none() {
            let thought = thinking(&message, &content);
            if !thought.is_empty() {
                push(&format!(
                    "\n\n\u{1f916} {} thinking:\n{thought}\n",
                    turn.model
                ));
            }
        }

        let mut calls = match message.get("tool_calls") {
            Some(calls) if offered && py::truthy(calls) => calls
                .as_array()
                .filter(|calls| calls.iter().all(Value::is_object))
                .cloned()
                .ok_or("the reply's tool_calls are malformed")?,
            _ => Vec::new(),
        };
        if calls.is_empty() && offered && toolexec::unfinished_tool_text(app, &content, turn.tools)
        {
            calls = toolexec::rescue_tool_calls(app, &content, turn.tools);
            if !calls.is_empty() {
                push(" \u{1f6df}");
                content = without_calls(&content);
                message.insert("content".into(), content.clone().into());
            }
        }
        if calls.is_empty() {
            if finish != "stop" {
                end.backend_failed = true;
                return Ok(end);
            }
            if offered && !nudged && looks_like_disclaimer(&content) {
                nudged = true;
                push(" \u{1faa4}");
                messages.push(json!({"role": "assistant", "content": content}));
                messages.push(user(TOOL_NUDGE));
                continue;
            }
            if last_failed && replans < limits.replans {
                replans += 1;
                last_failed = false;
                push(&format!(" \u{1f501}{replans}"));
                info!(
                    "tool-loop: a verb failed and the model gave up -> nudge {replans} of {}",
                    limits.replans
                );
                let goal = content_of(turn.messages.iter(), "user");
                let failure = messages
                    .iter()
                    .rev()
                    .filter(|message| message["role"] == "tool")
                    .map(|message| py::str_or_empty(&message["content"]))
                    .find(|text| !text.trim().is_empty())
                    .unwrap_or_default();
                let mut nudge = REPLAN_NUDGE.to_owned();
                let diagnosis = diagnose(app, &failure, &goal).await;
                if !diagnosis.is_empty() {
                    push(" \u{1fa7a}");
                    info!("daemon-diagnose: {}", py::head(&diagnosis, 140));
                    nudge.push_str("\n\nMONITOR DIAGNOSIS (a second perspective): ");
                    nudge.push_str(&diagnosis);
                }
                messages.push(json!({"role": "assistant", "content": content}));
                messages.push(user(nudge));
                continue;
            }
            if !content.trim().is_empty() {
                end.answer = Some(message);
            }
            return Ok(end);
        }

        let sigs: Vec<String> = calls.iter().map(tool_call_sig).collect();
        if sigs.iter().all(|sig| seen.contains(sig)) {
            return Ok(end);
        }
        seen.extend(sigs.iter().cloned());
        let sorted = |mut texts: Vec<String>| {
            texts.sort();
            texts
        };
        sig_history.push(sorted(sigs.clone()));
        name_history.push(sorted(calls.iter().map(call_name).collect()));
        for (history, what) in [
            (&sig_history, "identical tool calls"),
            (&name_history, "identical tool names"),
        ] {
            if stuck(history, limits.no_progress_window) {
                warning!(
                    "tool-loop runaway detected: {what} in {} rounds",
                    limits.no_progress_window
                );
                messages.push(user(format!(
                    "SYSTEM ALERT: Runaway loop detected (repeated {what}). Terminating loop."
                )));
                return Ok(end);
            }
        }

        let (refused, active): (Vec<_>, Vec<_>) = calls
            .iter()
            .cloned()
            .zip(sigs)
            .partition(|(_, sig)| failed_sigs.contains(sig));
        let (active, active_sigs): (Vec<Value>, Vec<String>) = active.into_iter().unzip();
        messages.push(json!({"role": "assistant", "content": content, "tool_calls": calls}));

        let (mut results, mut ran_read) = (Vec::new(), false);
        if !active.is_empty() {
            if turn.on_delta.is_some() {
                // Every lane shows its tool use where its thinking shows, under its own heading.
                for call in &active {
                    let mut name = call_name(call);
                    if name.is_empty() {
                        name = "?".into();
                    }
                    let args = py::str_or_empty(&call["function"]["arguments"]);
                    let event = json!({"kind": "reasoning", "model": turn.model, "round": round,
                        "text": format!("\n\u{1f527} {name}({})\n", py::head(&args, 400))});
                    sse::emit_stream_event(turn.on_delta.as_ref(), event).await;
                }
            }
            (results, ran_read) =
                toolexec::exec_tool_calls(app, &active, push, turn.allow_write).await;
        }
        for (call, sig) in refused {
            warning!("tool-loop intercepting blacklisted tool call: {sig:?}");
            results.push(json!({
                "role": "tool",
                "tool_call_id": call["id"],
                "name": call["function"]["name"],
                "content": py::dumps(&json!({
                    "success": false,
                    "error": "tool_execution_failed: This exact tool call previously failed in this turn. \
                              Do not retry the same call.",
                })),
            }));
        }
        messages.extend(results.iter().cloned());

        if results.iter().any(failed) {
            last_failed = true;
            failures += 1;
            let mut first = None;
            for (call, sig) in active.iter().zip(active_sigs) {
                let result = results
                    .iter()
                    .find(|result| result["tool_call_id"] == call["id"]);
                if let Some(result) = result.filter(|result| failed(result)) {
                    failed_sigs.insert(sig);
                    first = first.or(Some((call, result)));
                }
            }
            if limits.reflexion {
                if failures >= limits.max_failures {
                    warning!(
                        "tool-loop hit max_consecutive_failures={} -> terminating",
                        limits.max_failures
                    );
                    messages.push(user(
                        "SYSTEM ALERT: Maximum consecutive tool failures reached. Terminating loop.",
                    ));
                    return Ok(end);
                }
                if let Some((call, result)) = first {
                    if !reflect_on(app, &turn, call, result, messages).await {
                        return Ok(end);
                    }
                }
            }
        } else if !last_failed || has_write_verb(app, &calls) {
            last_failed = false;
            failures = 0;
        }

        if let Some(session) = session {
            save_checkpoint(app, session, round, messages);
        }
        if !ran_read {
            return Ok(end);
        }
    }
    warning!(
        "secondary tool-loop hit its limit of {} rounds -> returning a partial turn",
        limits.rounds
    );
    end.messages.push(user(OUT_OF_ROUNDS));
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ctx,
        routing::chat::{ReplayActive, ReplayLlmQueue, ReplayQueue, ReplayToolQueue},
    };
    use std::sync::Mutex;

    const BAD: &str = r#"{"success": false}"#;
    const GOOD: &str = r#"{"success": true, "n": 1}"#;

    fn call(id: &str, args: &str) -> Value {
        json!({"id": id, "type": "function", "function": {"name": "look", "arguments": args}})
    }

    fn says(text: &str) -> Value {
        json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]})
    }

    fn calls(calls: &[Value]) -> Value {
        json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": calls},
            "finish_reason": "tool_calls"}]})
    }

    fn app(settings: &str) -> Arc<App> {
        let toml = format!(
            "[ports]\nagent_pipe = 8640\ncpu_node = 8530\n[agent_pipe]\n{settings}\n\
             [verbs.look]\nsection = 'x'\npermission = 'read'\n"
        );
        let nowhere = "http://127.0.0.1:1/v1";
        App::for_test(
            &toml,
            &[
                ("MIOS_DB_URL", "http://127.0.0.1:1"),
                ("MIOS_DAEMON_ENDPOINT", nowhere),
                ("MIOS_REFINE_ENDPOINT", nowhere),
                ("MIOS_REFINE_MODEL", "r"),
            ],
        )
    }

    fn start() -> [Value; 2] {
        [json!({"role": "system", "content": "sys"}), user("go")]
    }

    fn turn<'a>(
        messages: &'a [Value],
        tools: &'a [Value],
        push: Push<'a>,
        endpoint: &'a str,
    ) -> ToolLoop<'a> {
        ToolLoop {
            endpoint,
            model: "m",
            headers: &[],
            messages,
            tools,
            timeout: 5.0.into(),
            push,
            allow_write: false,
            tool_choice: None,
            session_id: None,
            max_tokens: None,
            action_steps: 0,
            on_delta: None,
            chat_template_kwargs: None,
            keep_thinking: false,
        }
    }

    /// One turn whose model replies and tool results come from the replay queues. Returns its end, its new messages
    /// (role and text) and its progress notes.
    async fn replay(
        settings: &str,
        replies: Vec<Value>,
        results: &[&str],
    ) -> (LoopEnd, Vec<(String, String)>, Vec<String>) {
        let rows = |key: &str, values: Vec<Value>| {
            ReplayQueue::new(
                values
                    .into_iter()
                    .map(|v| json!({"meta": {key: v}}))
                    .collect(),
            )
        };
        let model = rows("completion", replies);
        let tools = rows("output", results.iter().map(|text| json!(text)).collect());
        let left = model.clone();
        let app = app(settings);
        let notes = Mutex::new(Vec::new());
        let push = |text: &str| notes.lock().unwrap().push(text.to_owned());
        let end = ctx::scope(async {
            ctx::set(ReplayActive(true));
            ctx::set(ReplayLlmQueue(model));
            ctx::set(ReplayToolQueue(tools));
            let offered = [json!({"type": "function", "function": {"name": "look"}})];
            let messages = start();
            let turn = turn(&messages, &offered, &push, "http://127.0.0.1:1/v1");
            v1_secondary_tool_loop(&app, turn).await.unwrap()
        })
        .await;
        assert_eq!(left.pop(), None, "every recorded reply was asked for");
        let added = end.messages[2..].iter();
        let added = added.map(|m| (py::str(&m["role"]), py::str(&m["content"])));
        let added = added.collect();
        (end, added, notes.into_inner().unwrap())
    }

    fn answer(end: &LoopEnd) -> Option<&str> {
        end.answer.as_ref()?["content"].as_str()
    }

    #[tokio::test]
    async fn a_disclaimer_is_nudged_once() {
        let mut second = says("X is so, no news.");
        second["choices"][0]["message"]["reasoning_content"] = "hm".into();
        let (end, added, notes) = replay("", vec![says("I cannot, no data."), second], &[]).await;
        assert_eq!(answer(&end), Some("X is so, no news."));
        assert_eq!(end.finish_reason.as_deref(), Some("stop"));
        assert_eq!(added[1], ("user".into(), TOOL_NUDGE.into()));
        assert_eq!(notes, [" \u{1faa4}", "\n\n\u{1f916} m thinking:\nhm\n"]);
        assert_eq!(added.len(), 2);
    }

    #[tokio::test]
    async fn giving_up_after_a_failure_gets_a_diagnosis_and_another_try() {
        let replies = vec![
            calls(&[call("1", "{}")]),
            says("I stop."),
            says("Try another path."),
            says("<think> t </think>Done."),
        ];
        let (end, added, notes) = replay("reflexion_enable = false", replies, &[BAD]).await;
        assert_eq!(answer(&end), Some("<think> t </think>Done."));
        assert_eq!(
            added[3].1,
            format!(
                "{REPLAN_NUDGE}\n\nMONITOR DIAGNOSIS (a second perspective): Try another path."
            )
        );
        let expected = [
            " \u{1f501}1",
            " \u{1fa7a}",
            "\n\n\u{1f916} m thinking:\nt\n",
        ];
        assert_eq!(notes, expected);
    }

    #[tokio::test]
    async fn a_correction_is_followed_and_the_failed_call_is_not_run_again() {
        let fix = says(r#"{"tool":"look","args":{"q":"b"},"rationale":"why"}"#);
        let again = calls(&[call("2", r#"{"q": "\u00e9"}"#), call("3", r#"{"q":"b"}"#)]);
        let replies = vec![
            calls(&[call("1", "{\"q\":\"\u{e9}\"}")]),
            fix,
            again,
            says("Fine."),
            says("No idea why."),
            says("Really fine."),
        ];
        let (end, added, notes) = replay("no_progress_window = 5", replies, &[BAD, GOOD]).await;
        assert_eq!(answer(&end), Some("Really fine."));
        let texts: Vec<_> = added.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(
            texts[2],
            "SYSTEM REFLEXION: A tool call failed. Corrective action suggested: tool=look, \
            args={\"q\": \"b\"}. Analyze and proceed with this revised approach."
        );
        assert_eq!(texts[4], GOOD);
        assert_eq!(
            texts[5],
            "{\"success\": false, \"error\": \"tool_execution_failed: This exact tool call \
            previously failed in this turn. Do not retry the same call.\"}"
        );
        assert_eq!(notes[0], " \u{1f9e0}[Reflecting]");
        assert_eq!(notes[1], "\n\n\u{1f916} Reflexion correction: why\n");
    }

    #[tokio::test]
    async fn every_limit_ends_the_turn_without_an_answer() {
        let one = || calls(&[call("1", "{}")]);
        let two = || calls(&[call("2", r#"{"q":2}"#)]);
        let half =
            json!({"choices": [{"message": {"content": "Half"}, "finish_reason": "length"}]});
        let cases = [
            ("no_progress_window = 2", vec![one(), two()], vec![GOOD, GOOD],
                "SYSTEM ALERT: Runaway loop detected (repeated identical tool names). Terminating loop."),
            ("", vec![one(), says(r#"{"tool":""}"#)], vec![BAD],
                "SYSTEM ALERT: Reflection determined the failure is unfixable. Terminating loop."),
            ("max_consecutive_failures = 1", vec![one()], vec![BAD],
                "SYSTEM ALERT: Maximum consecutive tool failures reached. Terminating loop."),
            ("tool_max_iters = 1", vec![one()], vec![GOOD], OUT_OF_ROUNDS),
            ("", vec![one(), one()], vec![GOOD], GOOD),
            ("", vec![half], vec![], ""),
            ("wall_clock_budget_s = 0", vec![], vec![],
                "SYSTEM ALERT: You have exceeded the maximum execution time budget of 0.0 seconds for this turn. \
                 Do NOT make any more tool calls. Summarize the information you have gathered and provide a final \
                 answer to the user now."),
        ];
        for (settings, replies, results, last) in cases {
            let (end, added, _) = replay(settings, replies, &results).await;
            assert!(end.answer.is_none(), "{settings}");
            let text = added.last().map_or("", |(_, text)| text);
            assert_eq!(text, last, "{settings}");
            assert_eq!(end.backend_failed, added.is_empty(), "{settings}");
        }
    }

    #[tokio::test]
    async fn only_a_state_changing_success_clears_a_failure() {
        let settings = |permission: &str| {
            format!(
                "reflexion_enable = false\nno_progress_window = 9\n\
                 [verbs.next]\nsection = 'x'\npermission = '{permission}'"
            )
        };
        let mut second = call("2", "{}");
        second["function"]["name"] = "next".into();
        let replies = || {
            vec![
                calls(&[call("1", "{}")]),
                calls(std::slice::from_ref(&second)),
                says("Done."),
            ]
        };
        let (end, _, notes) = replay(&settings("Write"), replies(), &[BAD, GOOD]).await;
        assert_eq!((answer(&end), notes.len()), (Some("Done."), 0));
        let more = [replies(), vec![says("Why."), says("Really done.")]].concat();
        let (end, _, notes) = replay(&settings("read"), more, &[BAD, GOOD]).await;
        assert_eq!(answer(&end), Some("Really done."));
        assert_eq!(notes, [" \u{1f501}1", " \u{1fa7a}"]);
    }

    #[tokio::test]
    async fn a_written_call_is_run() {
        let written = "Now <tool_call>{\"name\":\"look\",\"arguments\":{\"q\":1}}</tool_call>";
        let (end, added, notes) = replay("", vec![says(written), says("Got it.")], &[GOOD]).await;
        assert_eq!(answer(&end), Some("Got it."));
        assert_eq!((added[0].1.as_str(), added[1].1.as_str()), ("Now", GOOD));
        assert_eq!(notes, [" \u{1f6df}"]);
    }

    #[test]
    fn a_processor_lane_summarizes_without_tools_in_its_last_round() {
        let app = app("tool_max_iters = 9");
        let at = "http://localhost:8530/v1";
        let tools = [json!({"type": "function", "function": {"name": "look"}})];
        let mut messages = start().to_vec();
        let first = messages.clone();
        let mut turn = turn(&first, &tools, &|_| (), at);
        let limits = Limits::of(&app, at, 0).unwrap();
        assert_eq!(
            (limits.rounds, limits.replans, limits.reflexion),
            (2, 0, false)
        );
        assert_eq!(Limits::of(&app, at, 1).unwrap().rounds, 9);
        let (body, offered) = round_body(&app, &turn, &limits, &messages, 0, false, false);
        assert!(offered);
        assert_eq!(body["max_tokens"], 240);
        assert_eq!(
            body["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        messages.push(json!({"role": "tool", "name": "look", "content": GOOD}));
        let (body, offered) = round_body(&app, &turn, &limits, &messages, 1, true, false);
        assert!(!offered);
        assert_eq!(
            py::dumps(&body),
            r#"{"model": "m", "messages": [{"role": "system", "content": "sys\n\nSummarize the verified tool result concisely in 1-2 short sentences (max 60 words). Do not emit tool calls or XML tags."}, {"role": "user", "content": "go\n\nVERIFIED TOOL OUTPUT:\n[look]\n{\"success\": true, \"n\": 1}"}], "stream": false, "chat_template_kwargs": {"enable_thinking": false}, "max_tokens": 150}"#
        );
        assert!(round_body(&app, &turn, &limits, &messages, 1, true, true).1);
        turn.tools = &[];
        for asked in [json!(300), json!(1.5), json!("12"), json!([])] {
            turn.max_tokens = Some(asked.clone());
            let (body, _) = round_body(&app, &turn, &limits, &messages, 0, false, false);
            assert_eq!(body["max_tokens"], asked);
        }
    }

    #[derive(Clone, Copy)]
    enum Ending {
        Whole,
        Stall,
        Break,
    }

    /// A streamed turn whose reply starts with `piece`.
    async fn stream_turn(
        piece: &'static str,
        ending: Ending,
        budget: &str,
    ) -> (LoopEnd, Vec<Value>, Duration) {
        use axum::{body::Body, routing::post, Router};
        let reply = move || async move {
            Body::from_stream(futures_util::stream::unfold(0, move |n| async move {
                match (n, ending) {
                    (0, _) => Some((Ok(format!("data: {piece}\n\n")), 1)),
                    (1, Ending::Whole) => Some((Ok("data: [DONE]\n\n".into()), 2)),
                    (1, Ending::Break) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Some((Err(std::io::Error::other("private detail")), 2))
                    }
                    (_, Ending::Stall) => std::future::pending().await,
                    _ => None,
                }
            }))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = Router::new().route("/v1/chat/completions", post(reply));
        tokio::spawn(async move { axum::serve(listener, server).await });
        let app = app(budget);
        let messages = start();
        let tools = [json!({"type": "function", "function": {"name": "look"}})];
        let mut turn = turn(&messages, &tools, &|_| (), &at);
        let events = Arc::new(Mutex::new(Vec::new()));
        let kept = events.clone();
        turn.on_delta = Some(Arc::new(move |event| {
            kept.lock().unwrap().push(event);
            Box::pin(async {})
        }));
        let began = Instant::now();
        let end = v1_secondary_tool_loop(&app, turn).await.unwrap();
        let events = events.lock().unwrap().clone();
        (end, events, began.elapsed())
    }

    #[tokio::test]
    async fn a_broken_stream_reports_within_the_budget() {
        let first = r#"{"choices":[{"delta":{"content":"First"}}]}"#;
        let (end, events, _) = stream_turn(first, Ending::Break, "").await;
        assert!(end.backend_failed && end.answer.is_none());
        assert_eq!(
            (&events[0]["text"], &events[0]["round"]),
            (&json!("First"), &json!(0))
        );
        let error =
            json!({"kind": "error", "model": "m", "error": "inference_unavailable", "round": 0});
        assert_eq!(events[1..], [error]);
        let (end, events, took) =
            stream_turn(first, Ending::Stall, "wall_clock_budget_s = 0.3").await;
        assert!(end.backend_failed && events.len() == 1, "{events:?}");
        assert!(took < Duration::from_secs(4), "{took:?}");
    }

    #[tokio::test]
    async fn a_streamed_tool_call_is_shown_with_the_reasoning() {
        let piece = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"1","type":"function",
            "function":{"name":"nope","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
        let piece = Box::leak(piece.replace('\n', "").into_boxed_str());
        let (end, events, _) = stream_turn(piece, Ending::Whole, "").await;
        let shown = json!({"kind": "reasoning", "model": "m", "round": 0, "text": "\n\u{1f527} nope({})\n"});
        assert_eq!(events, [shown]);
        // An unknown tool is skipped, which ends the turn for a final answer without tools.
        assert_eq!(end.messages.len(), 4);
        assert_eq!(end.messages[2]["tool_calls"][0]["id"], "1");
        assert!(end.answer.is_none() && !end.backend_failed);
    }

    #[test]
    fn signatures_failures_and_windows() {
        let sig =
            |args: Value| tool_call_sig(&json!({"function": {"name": "web", "arguments": args}}));
        assert_eq!(
            sig(json!({"q": "x", "n": 3})),
            "web\0{\"n\": 3, \"q\": \"x\"}"
        );
        assert_eq!(
            sig(json!({"q": "x", "n": 3})),
            sig(json!(r#"{"n": 3, "q": "x"}"#))
        );
        assert_eq!(tool_call_sig(&json!({})), "\0null");
        for (text, expected) in [
            (BAD, true),
            ("dispatch error: text_not_delivered", true),
            (r#"{"error": null}"#, true),
            (r#"{"success": true, "data": []}"#, false),
            ("", false),
        ] {
            assert_eq!(failed(&json!({"content": text})), expected, "{text}");
        }
        assert!(looks_like_disclaimer(
            "I cannot find that, no data available."
        ));
        assert!(!looks_like_disclaimer(
            "Here is the concrete answer you asked for."
        ));
        let rounds = |names: &[&str]| -> Vec<Vec<String>> {
            names.iter().map(|name| vec![name.to_string()]).collect()
        };
        for (names, window, expected) in [
            (vec!["a", "b", "b"], 2, true),
            (vec!["a", "b", "b"], 3, false),
            (vec!["b"], 2, false),
            (vec!["b"], 0, true),
            (vec!["a", "b"], -1, true),
            (vec!["b"], -1, false),
        ] {
            assert_eq!(
                stuck(&rounds(&names), window),
                expected,
                "{names:?} {window}"
            );
        }
        let bad = Limits::of(&app("replan_max = 'x'"), "http://h/v1", 0);
        assert!(bad.is_err_and(|why| why.contains("replan_max")));
        let endless = Limits::of(&app("wall_clock_budget_s = inf"), "http://h/v1", 0);
        assert!(endless.unwrap().budget_s.is_infinite());
    }
}
