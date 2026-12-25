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
            py::loads(&whole_characters(text)).unwrap_or_else(|_| text.as_str().into())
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
    use axum::{body::Body, http::StatusCode, response::IntoResponse, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn call(id: &str, name: &str, q: &str) -> Value {
        let args = json!({ "q": q }).to_string();
        json!({"id": id, "type": "function", "function": {"name": name, "arguments": args}})
    }

    fn says(text: &str) -> Value {
        json!({"content": text})
    }

    fn calls(calls: &[Value]) -> Value {
        json!({"content": "", "tool_calls": calls})
    }

    fn look(id: &str, q: &str) -> Value {
        calls(&[call(id, "look", q)])
    }

    fn tools(names: &[&str]) -> Vec<Value> {
        let tool = |name| json!({"type": "function", "function": {"name": name}});
        names.iter().map(tool).collect()
    }

    /// What the model reads of a `look` that failed (every command with "bad" in it does).
    const BAD: &str = "tool 1: {\"error\": {\"message\": \"verb execution failed\", \"type\": \
                       \"invalid_request_error\", \"code\": \"tool_execution_failed\"}}";

    /// And of one that did not.
    fn good(id: &str, q: &str) -> String {
        format!("tool {id}: look {q}")
    }

    /// `text` with what the tools printed in place of the executor's envelope around it, which holds a duration.
    fn printed(text: &str) -> String {
        static ENVELOPE: LazyLock<Regex> = LazyLock::new(|| {
            pattern(r#"\{\\*"success\\*": true, .*?"output\\*": \\*"(.*?)\\*", .*?\}\}"#)
        });
        ENVELOPE.replace_all(text, "$1").into_owned()
    }

    fn app(settings: &str, env: &[(&str, &str)]) -> Arc<App> {
        let toml = format!(
            "[ai]\nhitl_arbiter_fail = 'open'\nhitl_arbiter_url = 'http://127.0.0.1:1'\n\
             [verbs]\n_defaults.section = 'x'\nlook = {{cmd = 'look {{q}}', permission = 'read'}}\n\
             change = {{cmd = 'change {{q}}', permission = 'Write'}}\n\
             [ports]\nagent_pipe = 8640\ncpu_node = 8530\n[agent_pipe]\n{settings}"
        );
        App::for_test(&toml, env)
    }

    fn turn<'a>(endpoint: &'a str, messages: &'a [Value], tools: &'a [Value]) -> ToolLoop<'a> {
        ToolLoop {
            endpoint,
            model: "m",
            headers: &[],
            messages,
            tools,
            timeout: 5.0.into(),
            push: &|_| (),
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

    fn start() -> [Value; 2] {
        [json!({"role": "system", "content": "sys"}), user("go")]
    }

    /// Counts the streamed replies that are over or that the loop has let go of.
    struct Closed(Arc<AtomicUsize>);

    impl Drop for Closed {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn until(done: impl Fn() -> bool) -> bool {
        for _ in 0..500 {
            if done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// Everything one turn did, and the requests it sent, for `replies` of the model in order. null is a refused
    /// request. A list is a streamed reply: its pieces, where null is its proper end, "stall" never goes on, "break"
    /// cuts the connection and any other text is waited for in an event. `how` holds what the caller asks for; with
    /// `room`, no more events than that are ever taken.
    async fn run_turn(
        label: &Value,
        settings: &str,
        how: &Value,
        replies: Vec<Value>,
    ) -> (Value, Vec<Value>) {
        let (asked, events, commands, notes) = <(
            Arc<Mutex<Vec<Value>>>,
            Arc<Mutex<Vec<Value>>>,
            Arc<Mutex<Vec<String>>>,
            Mutex<Vec<String>>,
        )>::default();
        let closed = Arc::new(AtomicUsize::new(0));
        let streams = replies.iter().filter(|reply| reply.is_array()).count();
        let expected = replies.len();

        let row = label.to_string();
        let (log, sent, over) = (asked.clone(), events.clone(), closed.clone());
        let model = move |body: String| async move {
            let body: Value = serde_json::from_str(&body).unwrap();
            let streamed = body["stream"] == true;
            let mut log = log.lock().unwrap();
            log.push(body);
            let reply = replies.get(log.len() - 1).cloned();
            let Some(mut reply) = reply.filter(|reply| !reply.is_null()) else {
                let whole = json!({"choices": [{"message": says("No."), "finish_reason": "stop"}]});
                return (StatusCode::SERVICE_UNAVAILABLE, whole.to_string()).into_response();
            };
            assert_eq!(streamed, reply.is_array(), "{row}: streamed");
            let Value::Array(pieces) = reply else {
                if reply.get("choices").is_none() && !reply.is_string() {
                    let finish =
                        ["stop", "tool_calls"][usize::from(reply["tool_calls"].is_array())];
                    reply = json!({"choices": [{"message": reply, "finish_reason": finish}]});
                }
                return reply.to_string().into_response();
            };
            let state = (pieces.into_iter(), sent, Closed(over));
            Body::from_stream(futures_util::stream::unfold(
                state,
                |mut state| async move {
                    loop {
                        let sent = match state.0.next()? {
                            Value::String(what) if what == "stall" => std::future::pending().await,
                            Value::String(what) if what == "break" => {
                                Err(std::io::Error::other("private detail"))
                            }
                            Value::String(text) => {
                                let shown =
                                    || state.1.lock().unwrap().iter().any(|e| e["text"] == *text);
                                assert!(until(shown).await, "{text:?} was not passed on");
                                continue;
                            }
                            piece if piece.is_null() => Ok("data: [DONE]\n\n".to_owned()),
                            piece => Ok(format!("data: {piece}\n\n")),
                        };
                        return Some((sent, state));
                    }
                },
            ))
            .into_response()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let server = Router::new().route("/v1/chat/completions", axum::routing::post(model));
        tokio::spawn(async move { axum::serve(listener, server).await });

        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = tokio::net::UnixListener::bind(&socket).unwrap();
        let log = commands.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                let line = line
                    .trim_end()
                    .trim_start_matches("CAPTURE_JSON: ")
                    .to_owned();
                let reply = json!({"stdout": line, "exit_code": i32::from(line.contains("bad"))});
                log.lock().unwrap().push(line);
                stream
                    .write_all(reply.to_string().as_bytes())
                    .await
                    .unwrap();
            }
        });

        let at = format!("http://localhost:{port}/v1");
        let diagnose = (how["diagnose"] != false).to_string();
        let cpu = if how["cpu"] == true { &port } else { "8530" };
        let app = app(
            settings,
            &[
                ("MIOS_DB_URL", "http://127.0.0.1:1"),
                ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
                ("MIOS_REFINE_ENDPOINT", &at),
                ("MIOS_REFINE_MODEL", "r"),
                ("MIOS_DAEMON_ENDPOINT", &at),
                ("MIOS_DAEMON_MODEL", "d"),
                ("MIOS_DAEMON_DIAGNOSE", &diagnose),
                ("MIOS_PORTS_CPU_NODE", cpu),
            ],
        );
        let (messages, offered) = (start(), tools(&["look", "change"]));
        let offered = &offered[..if how["tools"] == false { 0 } else { 2 }];
        let push = |text: &str| {
            // How a tool's own use is announced is the executor's matter.
            if !text.starts_with(" \u{1f527}") && !text.starts_with("\n\n\u{1f91d}") {
                notes.lock().unwrap().push(text.to_owned());
            }
        };
        let mut turn = turn(&at, &messages, offered);
        turn.push = &push;
        turn.allow_write = how["allow_write"] == true;
        turn.tool_choice = how.get("tool_choice").cloned();
        turn.max_tokens = how.get("max_tokens").cloned();
        if streams > 0 {
            let (kept, room) = (events.clone(), how["room"].as_u64().unwrap_or(99));
            turn.on_delta = Some(Arc::new(move |event| {
                let mut kept = kept.lock().unwrap();
                if kept.len() as u64 >= room {
                    return Box::pin(std::future::pending());
                }
                kept.push(event);
                Box::pin(async {})
            }));
        }
        // Less than the request's own five seconds.
        let limit = [60.0, 4.0][usize::from(settings.contains("wall_clock"))];
        let end = timeout(seconds(limit), v1_secondary_tool_loop(&app, turn)).await;
        let end = end
            .unwrap_or_else(|_| panic!("{label}: out of time"))
            .unwrap();
        let requests = asked.lock().unwrap().len();
        assert_eq!(requests, expected, "{label}: requests");
        let let_go = until(|| closed.load(Ordering::SeqCst) == streams).await;
        assert!(let_go, "{label}: a reply is left open");
        assert_eq!(end.messages[..2], messages);
        let added = end.messages[2..].iter().map(|message| {
            let text = py::str_or_empty(&message["content"]);
            let mut who = py::str(&message["role"]);
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                who = format!("{who} +{}", py::str(&call["id"]));
            }
            if who == "tool" {
                who = format!("tool {}", py::str(&message["tool_call_id"]));
            }
            format!("{who}: {}", printed(&text))
        });
        let done = json!({
            "answer": end.answer.map(|message| message["content"].clone()),
            "finish": end.finish_reason,
            "failed": end.backend_failed,
            "added": added.collect::<Vec<_>>(),
            "commands": *commands.lock().unwrap(),
            "notes": *notes.lock().unwrap(),
            "events": *events.lock().unwrap(),
        });
        let asked = asked.lock().unwrap().clone();
        (done, asked)
    }

    /// One turn a row: its label, settings, what the caller asks for, the model's replies and what comes of it. What a
    /// row leaves out is as in `usual`; `asked` names the requests to compare by their place.
    #[tokio::test]
    async fn a_turn_does_what_its_replies_and_limits_say() {
        let usual = json!({"answer": null, "finish": "stop", "failed": false, "added": [], "commands": [], "notes": [],
            "events": []});
        let alert = |text: &str| format!("user: SYSTEM ALERT: {text} Terminating loop.");
        let nudge = format!("user: {TOOL_NUDGE}");
        let replan = format!("user: {REPLAN_NUDGE}");
        let diagnosed =
            format!("{replan}\n\nMONITOR DIAGNOSIS (a second perspective): Try another path.");
        let asks_monitor = format!(
            "You are the MiOS pipeline MONITOR. A step just FAILED.\nUser goal: go\nFailed step result: {}\nIn 1-2 \
             sentences: WHY did it likely fail, and what DIFFERENT, concrete tool action should be tried next to \
             fulfil the goal? Be specific and actionable. If it genuinely cannot succeed, say so plainly.",
            BAD.replacen("tool 1: ", "", 1)
        );
        let written = "<tool_call>{\"name\":\"look\",\"arguments\":{\"q\":1}}</tool_call>";
        let example = format!("Literal syntax: `{written}`");
        let escaped =
            json!({"id": "2", "function": {"name": "look", "arguments": r#"{"q": "bad \u00e9"}"#}});
        let fix = says(r#"{"tool":"look","args":{"q":"b"},"rationale":"why"}"#);
        let whole = json!([
            ["a plain answer ends the turn", "", {}, [says("A plain final answer.")], {"answer": "A plain final answer."}],
            ["a disclaimer is nudged once", "", {},
                [says("I cannot, no data."), {"content": "X is so, no news.", "reasoning_content": "hm"}],
                {"answer": "X is so, no news.", "added": ["assistant: I cannot, no data.", nudge],
                 "notes": [" \u{1faa4}", "\n\n\u{1f916} m thinking:\nhm\n"]}],
            ["no tools, no nudge", "", {"tools": false}, [says("I cannot, no data.")], {"answer": "I cannot, no data."}],
            ["giving up after a failure gets a diagnosis and another try", "reflexion_enable = false", {},
                [look("1", "bad"), says("I stop."), says("Try another path."), says("<think> t </think>Done.")],
                {"answer": "<think> t </think>Done.", "commands": ["look bad"],
                 "added": ["assistant +1: ", BAD, "assistant: I stop.", diagnosed],
                 "notes": [" \u{1f501}1", " \u{1fa7a}", "\n\n\u{1f916} m thinking:\nt\n"],
                 "asked": {"2": {"model": "d", "messages": [user(asks_monitor)], "stream": false, "max_tokens": 220,
                    "chat_template_kwargs": {"enable_thinking": false}}}}],
            ["another try without a diagnosis, once", "reflexion_enable = false\nreplan_max = 1", {"diagnose": false},
                [look("1", "bad"), says("I stop."), look("1", "bad too"), says("It failed.")],
                {"answer": "It failed.", "commands": ["look bad", "look 'bad too'"], "notes": [" \u{1f501}1"],
                 "added": ["assistant +1: ", BAD, "assistant: I stop.", replan, "assistant +1: ", BAD]}],
            ["a correction is followed and the failed call is not run again", "no_progress_window = 5", {},
                [look("1", "bad \u{e9}"), fix, calls(&[escaped, call("3", "look", "b")]), says("Fine."),
                 says("Try another path."), says("Really fine.")],
                {"answer": "Really fine.", "commands": ["look 'bad \u{e9}'", "look b"],
                 "added": ["assistant +1: ", BAD, "user: SYSTEM REFLEXION: A tool call failed. Corrective action \
                    suggested: tool=look, args={\"q\": \"b\"}. Analyze and proceed with this revised approach.",
                    "assistant +2 +3: ", good("3", "b"), "tool 2: {\"success\": false, \"error\": \
                    \"tool_execution_failed: This exact tool call previously failed in this turn. Do not retry the same \
                    call.\"}", "assistant: Fine.", diagnosed],
                 "notes": [" \u{1f9e0}[Reflecting]", "\n\n\u{1f916} Reflexion correction: why\n", " \u{1f501}1",
                    " \u{1fa7a}"]}],
            ["a written call is run", "", {}, [says(&format!("Now {written}")), says("Got it.")],
                {"answer": "Got it.", "commands": ["look 1"], "notes": [" \u{1f6df}"],
                 "added": ["assistant +rescue0: Now", good("rescue0", "1")]}],
            ["an example of a call is an answer", "", {}, [says(&example)], {"answer": example}],
            ["a write is refused", "", {}, [calls(&[call("1", "change", "x")])],
                {"finish": "tool_calls", "added": ["assistant +1: ", "tool 1: (skipped change: not a read-only tool)"]}],
            ["a successful write clears a failure", "reflexion_enable = false", {"allow_write": true},
                [look("1", "bad"), calls(&[call("2", "change", "x")]), says("Done.")],
                {"answer": "Done.", "commands": ["look bad", "change x"],
                 "added": ["assistant +1: ", BAD, "assistant +2: ", good("2", "x").replace("look", "change")]}],
            ["a successful read does not", "reflexion_enable = false", {"allow_write": true},
                [look("1", "bad"), look("2", "x"), says("Done."), says("Try another path."), says("Really done.")],
                {"answer": "Really done.", "commands": ["look bad", "look x"], "notes": [" \u{1f501}1", " \u{1fa7a}"],
                 "added": ["assistant +1: ", BAD, "assistant +2: ", good("2", "x"), "assistant: Done.", diagnosed]}],
            ["the same tool again and again", "no_progress_window = 2", {}, [look("1", "a"), look("2", "b")],
                {"finish": "tool_calls", "commands": ["look a"], "added": ["assistant +1: ", good("1", "a"),
                    alert("Runaway loop detected (repeated identical tool names).")]}],
            ["the same call again and again", "no_progress_window = 1", {}, [look("1", "a")],
                {"finish": "tool_calls", "added": [alert("Runaway loop detected (repeated identical tool calls).")]}],
            ["no new call", "", {}, [look("1", "a"), look("2", "a")],
                {"finish": "tool_calls", "commands": ["look a"], "added": ["assistant +1: ", good("1", "a")]}],
            ["unfixable", "", {}, [look("1", "bad"), says(r#"{"tool":""}"#)],
                {"finish": "tool_calls", "commands": ["look bad"], "notes": [" \u{1f9e0}[Reflecting]"],
                 "added": ["assistant +1: ", BAD, alert("Reflection determined the failure is unfixable.")]}],
            ["too many failures", "max_consecutive_failures = 1", {}, [look("1", "bad")],
                {"finish": "tool_calls", "commands": ["look bad"],
                 "added": ["assistant +1: ", BAD, alert("Maximum consecutive tool failures reached.")]}],
            ["too many rounds", "tool_max_iters = 1", {}, [look("1", "a")],
                {"finish": "tool_calls", "commands": ["look a"],
                 "added": ["assistant +1: ", good("1", "a"), format!("user: {OUT_OF_ROUNDS}")]}],
            ["no time", "wall_clock_budget_s = 0", {}, [],
                {"finish": null, "added": ["user: SYSTEM ALERT: You have exceeded the maximum execution time budget of \
                    0.0 seconds for this turn. Do NOT make any more tool calls. Summarize the information you have \
                    gathered and provide a final answer to the user now."]}],
            ["a blank answer is none", "", {}, [says(" ")], {}],
            ["a refused request", "", {}, [null], {"finish": null, "failed": true}],
            ["a reply that is no completion", "", {}, ["no"], {"finish": null, "failed": true}],
            ["an answer that is no text", "", {}, [{"content": ["A"]}], {"failed": true}],
        ]);
        let mut rows = whole.as_array().unwrap().clone();
        for finish in [
            json!(null),
            json!("length"),
            json!("content_filter"),
            json!("tool_calls"),
        ] {
            for (tools, message) in [
                (true, says("Half")),
                (false, says("Half")),
                (true, look("1", "x")),
            ] {
                // Calls that came whole are the one thing "tool_calls" is right for.
                if finish == "tool_calls" && message["tool_calls"].is_array() {
                    continue;
                }
                let half = json!({"choices": [{"message": message, "finish_reason": finish}]});
                let how = json!({ "tools": tools });
                rows.push(json!(["an incomplete reply", "", how, [half], {"finish": finish, "failed": true}]));
            }
        }

        let offered = tools(&["look", "change"]);
        let [system, go] = start();
        let own = json!([{"id": "own", "type": "function", "function": {"name": "look", "arguments": "{\"q\":\"x\"}"}}]);
        let found = good("own", "x").replacen("tool own: ", "", 1);
        let short = "sys\n\nSummarize the verified tool result concisely in 1-2 short sentences (max 60 words). Do not \
                     emit tool calls or XML tags.";
        let piece = |delta: Value, finish: Value| json!({"model": "served", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        let part = |part: Value| piece(json!({ "tool_calls": [part] }), Value::Null);
        let first = piece(says("First"), Value::Null);
        let event = |round: i64, kind: &str, model: &str, text: &str| json!({"kind": kind, "text": text, "model": model, "round": round});
        let told = event(0, "content", "served", "First");
        let bodies = json!([
            ["a processor lane answers from the results alone", "tool_max_iters = 9", {"cpu": true},
                [calls(own.as_array().unwrap()), says("X is active.")],
                {"answer": "X is active.", "commands": ["look x"], "added": ["assistant +own: ", good("own", "x")],
                 "asked": {
                    "0": {"model": "m", "messages": [system, go], "stream": false, "tools": offered,
                        "parallel_tool_calls": false, "chat_template_kwargs": {"enable_thinking": false},
                        "max_tokens": 240},
                    "1": {"model": "m", "messages": [{"role": "system", "content": short},
                            {"role": "user", "content": format!("go\n\nVERIFIED TOOL OUTPUT:\n[look]\n{found}")}],
                        "stream": false, "chat_template_kwargs": {"enable_thinking": false}, "max_tokens": 150}}}],
            ["a processor lane without tools keeps the caller's limit", "",
                {"cpu": true, "tools": false, "max_tokens": 300}, [says("ok")],
                {"answer": "ok", "asked": {"0": {"model": "m", "messages": [system, go], "stream": false,
                    "chat_template_kwargs": {"enable_thinking": false}, "max_tokens": 300}}}],
            ["a streamed call goes round", "", {"max_tokens": 17, "tool_choice": "required"},
                [[piece(json!({"reasoning_content": "Checking."}), json!(null)),
                    part(json!({"index": 0, "id": "own", "type": "function",
                        "function": {"name": "look", "arguments": "{\"q\":"}})),
                    part(json!({"index": 0, "function": {"arguments": "\"x\"}"}})),
                    piece(json!({}), json!("tool_calls")), null],
                 [piece(json!({"reasoning_content": "Positive.", "content": "X is "}), json!(null)), "X is ",
                    piece(says("active."), json!("stop")), null]],
                {"answer": "X is active.", "commands": ["look x"], "added": ["assistant +own: ", good("own", "x")],
                 "events": [event(0, "reasoning", "served", "Checking."),
                    event(0, "reasoning", "m", "\n\u{1f527} look({\"q\":\"x\"})\n"),
                    event(1, "reasoning", "served", "Positive."), event(1, "content", "served", "X is "),
                    event(1, "content", "served", "active.")],
                 "asked": {
                    "0": {"model": "m", "messages": [system, go], "stream": true, "tools": offered,
                        "parallel_tool_calls": false, "tool_choice": "required",
                        "chat_template_kwargs": {"enable_thinking": true}, "max_tokens": 17},
                    "1": {"model": "m", "messages": [system, go, {"role": "assistant", "content": "", "tool_calls": own},
                            {"role": "tool", "tool_call_id": "own", "name": "look", "content": found}],
                        "stream": true, "tools": offered, "parallel_tool_calls": false,
                        "chat_template_kwargs": {"enable_thinking": true}, "max_tokens": 17}}}],
            ["a streamed call of an unknown tool", "", {},
                [[part(json!({"index": 0, "id": "1", "type": "function",
                    "function": {"name": "nope", "arguments": "{}"}})), piece(json!({}), json!("tool_calls")), null]],
                {"finish": "tool_calls", "added": ["assistant +1: ", "tool 1: (skipped nope: not a read-only tool)"],
                 "events": [event(0, "reasoning", "m", "\n\u{1f527} nope({})\n")]}],
            ["a broken stream is reported", "", {}, [[first, "First", "break"]],
                {"finish": null, "failed": true, "events": [told, {"kind": "error", "model": "m",
                    "error": "inference_unavailable", "round": 0}]}],
            ["a stalled stream ends with the budget", "wall_clock_budget_s = 1", {"room": 1}, [[first, "stall"]],
                {"finish": null, "failed": true, "events": [told]}],
            ["a report nobody takes ends with the budget", "wall_clock_budget_s = 1", {"room": 1},
                [[first, "First", "break"]], {"finish": null, "failed": true, "events": [told]}],
        ]);
        rows.extend(bodies.as_array().unwrap().iter().cloned());

        for row in rows {
            let [label, settings, how, replies, want] = &row.as_array().unwrap()[..] else {
                panic!("a row has five parts: {row}")
            };
            let replies = replies.as_array().unwrap().clone();
            let (got, asked) = run_turn(label, settings.as_str().unwrap(), how, replies).await;
            let mut expected = usual.clone();
            for (name, value) in want.as_object().unwrap() {
                if name != "asked" {
                    expected[name] = value.clone();
                }
            }
            assert_eq!(got, expected, "{label} {how}");
            for (at, body) in want["asked"].as_object().into_iter().flatten() {
                let at: usize = at.parse().unwrap();
                // As text, because the order of the fields counts too.
                let sent = printed(&py::dumps(&asked[at]));
                assert_eq!(sent, py::dumps(body), "{label}: request {at}");
            }
        }
    }

    #[test]
    fn signatures_failures_windows_and_requests_of_a_round() {
        let sig =
            |args: Value| tool_call_sig(&json!({"function": {"name": "web", "arguments": args}}));
        let web = "web\0{\"n\": 3, \"q\": \"x\"}";
        for (label, got, want) in [
            ("sorted", sig(json!({"q": "x", "n": 3})), web),
            ("in another order", sig(json!({"n": 3, "q": "x"})), web),
            ("as text", sig(json!(r#"{"q": "x", "n": 3}"#)), web),
            (
                "another tool",
                tool_call_sig(&json!({"function": {"name": "open_url"}})),
                "open_url\0null",
            ),
            ("nothing", tool_call_sig(&json!({})), "\0null"),
        ] {
            assert_eq!(got, want, "signature: {label}");
        }
        for (text, expected) in [
            (r#"{"success": false}"#, true),
            ("dispatch error: text_not_delivered", true),
            (r#"{"error": null}"#, true),
            ("Dispatch Error", true),
            ("text_not_delivered", true),
            ("text_mismatch", true),
            ("it is not verified", true),
            ("no_verifiable_target", true),
            ("tool_execution_failed", true),
            (r#"log: "success" : false"#, true),
            (r#"{"success": true, "data": []}"#, false),
            ("", false),
        ] {
            assert_eq!(
                failed(&json!({"role": "tool", "content": text})),
                expected,
                "failure: {text}"
            );
        }
        for (text, expected) in [
            ("I cannot find that, no data available.", true),
            ("NO DATA", true),
            ("Here is the concrete answer you asked for.", false),
            ("", false),
        ] {
            assert_eq!(looks_like_disclaimer(text), expected, "disclaimer: {text}");
        }
        for (names, window, expected) in [
            (vec!["a", "b", "b"], 2, true),
            (vec!["a", "b", "b"], 3, false),
            (vec!["b"], 2, false),
            (vec!["b"], 0, true),
            (vec!["a", "b"], -1, true),
            (vec!["b"], -1, false),
        ] {
            let rounds: Vec<_> = names.iter().map(|name| vec![name.to_string()]).collect();
            assert_eq!(
                stuck(&rounds, window),
                expected,
                "stuck: {names:?} {window}"
            );
        }

        let bad = Limits::of(&app("replan_max = 'x'", &[]), "http://h/v1", 0);
        assert!(bad.is_err_and(|why| why.contains("replan_max")));
        let endless = Limits::of(&app("wall_clock_budget_s = inf", &[]), "http://h/v1", 0);
        assert!(endless.unwrap().budget_s.is_infinite());

        // A processor lane: a lookup has two rounds, and the last one offers tools again only after a failure.
        let (app, at) = (app("tool_max_iters = 9", &[]), "http://localhost:8530/v1");
        let (messages, tools) = (start(), tools(&["look"]));
        let mut turn = turn(at, &messages, &tools);
        let limits = Limits::of(&app, at, 0).unwrap();
        assert_eq!(
            (limits.rounds, limits.replans, limits.reflexion),
            (2, 0, false),
            "a processor lane's lookup"
        );
        let action = Limits::of(&app, at, 1).unwrap();
        assert_eq!(action.rounds, 9, "a processor lane's action");
        for (round, ran, last_failed, offers) in [
            (0, false, false, true),
            (0, true, false, true),
            (1, false, false, true),
            (1, true, false, false),
            (1, true, true, true),
        ] {
            let (body, offered) =
                round_body(&app, &turn, &limits, &messages, round, ran, last_failed);
            let label = format!("round {round}, ran {ran}, failed {last_failed}");
            assert_eq!(
                (offered, body.get("tools").is_some()),
                (offers, offers),
                "{label}"
            );
        }
        for (keep, thinks) in [(false, json!(false)), (true, Value::Null)] {
            turn.keep_thinking = keep;
            let (body, _) = round_body(&app, &turn, &limits, &messages, 0, false, false);
            let set = &body["chat_template_kwargs"]["enable_thinking"];
            assert_eq!(*set, thinks, "thinking kept: {keep}");
        }
        turn.tools = &[];
        for asked in [json!(300), json!(1.5), json!("12"), json!([])] {
            turn.max_tokens = Some(asked.clone());
            let (body, _) = round_body(&app, &turn, &limits, &messages, 0, false, false);
            assert_eq!(body["max_tokens"], asked, "the caller's limit {asked}");
        }
    }
}
