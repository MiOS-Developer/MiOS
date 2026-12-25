// AI-hint: Carries out one desktop action (open, close, focus a window), compares the open windows before and after it, and answers only with what was verified.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol.py, src/mios-rs/mios-agent-pipe/src/routing/oscontrol_evidence.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use super::oscontrol_evidence::*;
// The tests answer these calls themselves.
#[cfg(test)]
use self::tests::fakes::*;
use crate::{
    app::{App, Part},
    ctx,
    dbwrite::{db_fire, session_literal, Create},
    http,
    kernel::config::{cfg_num, env_set},
    lifecycle::verity::PolishOptions,
    py,
    routing::{
        dci::Dci,
        sse::{sse_done, sse_response, Chunk},
        verbcatalog::VerbCatalog,
    },
    server::registries::{conv_key, VerbSets, LAUNCH_VERBS},
};
#[cfg(not(test))]
use crate::{
    context::scratchpad::scratchpad_note,
    dbwrite::{db_create, db_fire_post},
    dispatch::dispatch_mios_verb,
    lifecycle::verity::polish_response,
    memory::knowledge::store_knowledge,
    routing::{
        dci::critic_then_maybe_flow,
        jsonsalvage::loads_lenient,
        reflect::inline_satisfaction_check,
        sse::{sse_chunk, sse_status, sse_status_phase},
        turn::strip_think_tags,
    },
};
use axum::{http::StatusCode, response::IntoResponse, response::Response, Json};
use futures_util::{future::BoxFuture, StreamExt};
use serde_json::{json, Map, Value};
#[cfg(not(test))]
use std::path::Path;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::{sync::mpsc::UnboundedSender, task::JoinHandle};

/// The `MIOS_OS_CONTROL_*` settings; times are in seconds.
struct Limits {
    launch_verify_s: f64,
    launch_poll_s: f64,
    retry_attempts: i64,
    retry_settle_s: f64,
    reply_max_tokens: i64,
    enum_retry: i64,
    enum_timeout_s: f64,
    enum_retry_settle_s: f64,
}

impl Part for Limits {
    fn build(app: &App) -> Self {
        let float = |key: &str, default| cfg_num(app, &Value::Null, key, "", default);
        let int = |key: &str, default| cfg_num(app, &Value::Null, key, "", default);
        Limits {
            launch_verify_s: float("MIOS_OS_CONTROL_LAUNCH_VERIFY_S", 16.0),
            launch_poll_s: float("MIOS_OS_CONTROL_LAUNCH_POLL_S", 1.5),
            retry_attempts: int("MIOS_OS_CONTROL_RETRY", 2),
            retry_settle_s: float("MIOS_OS_CONTROL_RETRY_SETTLE_S", 1.2),
            reply_max_tokens: int("MIOS_OS_CONTROL_REPLY_MAX_TOKENS", 200),
            enum_retry: int("MIOS_OS_CONTROL_ENUM_RETRY", 2),
            enum_timeout_s: float("MIOS_OS_CONTROL_ENUM_TIMEOUT_S", 6.0),
            enum_retry_settle_s: float("MIOS_OS_CONTROL_ENUM_RETRY_SETTLE_S", 0.7),
        }
    }
}

fn seconds(s: f64) -> Duration {
    Duration::try_from_secs_f64(s.max(0.0)).unwrap_or(Duration::MAX)
}

fn is_launch(tool: &str) -> bool {
    LAUNCH_VERBS.contains(&tool)
}

/// The first of these fields that is set, as text; "" when none is.
fn first_set(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| &value[*key])
        .find(|value| py::truthy(value))
        .map_or_else(String::new, py::str)
}

/// The last launch of each conversation (`_LAST_LAUNCH_ATTEMPT`), emptied when `cap` conversations are held.
pub struct LaunchAttempts {
    cap: i64,
    /// Seconds; 0 or less keeps an attempt until the map is emptied.
    ttl_s: f64,
    by_conversation: Mutex<HashMap<String, Value>>,
}

impl Part for LaunchAttempts {
    fn build(app: &App) -> Self {
        let read = |key| env_set(app, key).map(Value::String);
        LaunchAttempts {
            cap: read("MIOS_LAST_WINDOW_CAP")
                .and_then(|v| py::int(&v))
                .unwrap_or(256),
            ttl_s: read("MIOS_LAST_LAUNCH_TTL_S")
                .and_then(|v| py::float(&v))
                .unwrap_or(600.0),
            by_conversation: Mutex::default(),
        }
    }
}

/// The keyword arguments of `_respond_os_control`.
#[derive(Clone, Copy, Debug)]
pub struct OsTurn<'a> {
    pub streaming: bool,
    pub chat_id: &'a str,
    pub model: &'a str,
    pub session_id: Option<&'a str>,
    pub last_user_text: &'a str,
    /// Empty when the request has no system message.
    pub persona_system: &'a str,
}

// ---- the open windows ----------------------------------------------------------------------------

async fn probe_endpoint(app: Arc<App>, endpoint: Endpoint) -> Result<Value, String> {
    let url = format!("{}/windows", endpoint.url);
    let timeout_s = 3.5;
    let data = if should_use_windows_interop(&app, &endpoint).await {
        interop_request(url, "GET", None, timeout_s, Some("ok")).await?
    } else {
        let reply = http::get(url).timeout(timeout_s).send().await;
        let reply = reply.map_err(|e| e.to_string())?;
        if reply.status != 200 {
            return Err(format!("HTTP {}", reply.status));
        }
        reply.json().await.map_err(|e| e.to_string())?
    };
    let mut found = probe_windows(&data, &endpoint.label)?;
    found["target_aliases"] = json!([endpoint.registration_id, endpoint.label]);
    found["registration_id"] = endpoint.registration_id.into();
    Ok(found)
}

async fn probe_verb(app: Arc<App>, verb: &str, source: &str) -> Result<Value, String> {
    let result = dispatch_mios_verb(&app, verb, &json!({}), None).await?;
    if !command_succeeded(&result) {
        let said = &result["stderr"];
        return Err(if py::truthy(said) {
            py::str(said)
        } else {
            format!("exit {}", py::str(&result["exit_code"]))
        });
    }
    let printed = py::str_or_empty(&result["output"]);
    let mut data = loads_lenient(printed.trim()).unwrap_or(Value::Null);
    if data["local"] == true {
        let operator = execution_target(&json!({"execution_target": result["operator_context"]}));
        if let Some(operator) = operator {
            match execution_target(&data) {
                Some(stated) if stated != operator => {
                    return Err("native probe target differs from its operator context".into());
                }
                Some(_) => {}
                None => data["execution_target"] = operator,
            }
        }
    }
    probe_windows(&data, source)
}

/// All probes as one snapshot: which windows are open in which desktop session, and which sessions there are.
fn merge_probes(probes: Vec<(String, Result<Value, String>)>) -> Value {
    let (mut windows_seen, mut found, mut errors) = (HashSet::new(), Vec::new(), Vec::new());
    let (mut sources, mut targets) = (Map::new(), Map::new());
    let (mut aliases, mut sessions) = (Map::new(), Map::new());
    for (label, probe) in probes {
        let probe = probe.and_then(|probe| {
            let known = probe["targets"].as_object().into_iter().flatten();
            for (id, target) in known {
                if targets.get(id).is_some_and(|held| held != target) {
                    return Err("Conflicting execution session identities".to_owned());
                }
            }
            Ok(probe)
        });
        sources.insert(label, probe.is_ok().into());
        let probe = match probe {
            Ok(probe) => probe,
            Err(why) => {
                errors.push(why);
                continue;
            }
        };
        for (id, target) in probe["targets"].as_object().into_iter().flatten() {
            targets.insert(id.clone(), target.clone());
        }
        let own = &probe["execution_target"];
        if let Some(id) = own["id"].as_str() {
            for alias in probe["target_aliases"].as_array().into_iter().flatten() {
                let alias = py::str(alias);
                // Two sessions under one name: the name means neither.
                let taken = aliases.get(&alias).is_some_and(|held| held != id);
                let means = if taken { Value::Null } else { id.into() };
                aliases.insert(alias, means);
            }
            let registration = &probe["registration_id"];
            sessions.insert(
                id.to_owned(),
                json!({"execution_target": own, "available": true, "registration_id": registration}),
            );
        }
        let listed = probe["session_inventory"]["sessions"].as_array();
        for row in listed.into_iter().flatten() {
            if execution_target(row).is_some() {
                let id = py::str(&row["execution_target"]["id"]);
                sessions.insert(id, row.clone());
            }
        }
        for window in windows(&probe) {
            let key = json!([
                window["_execution_target_id"],
                window_id(window),
                window["pid"],
                window["title"]
            ]);
            if windows_seen.insert(key.to_string()) {
                found.push(window.clone());
            }
        }
    }
    json!({
        "ok": sources.values().any(|ok| *ok == true),
        "count": found.len(),
        "windows": found,
        "sources": sources,
        "errors": errors,
        "targets": targets,
        "session_aliases": aliases,
        "session_inventory": {
            "sessions": sessions.into_values().collect::<Vec<_>>(),
            "errors": errors,
        },
    })
}

async fn snapshot_once(app: &Arc<App>) -> Value {
    let endpoints = load_oscontrol_endpoints(app).await;
    let registered = |id: &str| endpoints.iter().any(|e| e.registration_id == id);
    let has_executor = registered("os_control.executor_endpoint");
    let has_linux_gui = env_set(app, "HYPRLAND_INSTANCE_SIGNATURE").is_some();
    let is_wsl = Path::new("/mnt/c/Windows/System32/tasklist.exe").exists();
    let mut probes: Vec<(String, BoxFuture<'static, Result<Value, String>>)> = Vec::new();
    if !has_executor || registered("computer_use.executor_endpoint") || has_linux_gui || !is_wsl {
        let probe = probe_verb(app.clone(), "cu_window_list", "computer-use");
        probes.push(("computer-use".into(), Box::pin(probe)));
    }
    if is_wsl && !has_executor {
        let probe = probe_verb(app.clone(), "list_windows", "wsl");
        probes.push(("wsl".into(), Box::pin(probe)));
    }
    for endpoint in endpoints {
        let label = endpoint.label.clone();
        probes.push((label, Box::pin(probe_endpoint(app.clone(), endpoint))));
    }
    let started = Instant::now();
    let limit = seconds(app.part::<Limits>().enum_timeout_s);
    let running: Vec<_> = probes
        .into_iter()
        .map(|(label, probe)| (label, ctx::spawn_owned(probe)))
        .collect();
    let mut done = Vec::new();
    for (label, probe) in running {
        let left = limit.saturating_sub(started.elapsed());
        let answer = match tokio::time::timeout(left, probe).await {
            Ok(Ok(answer)) => answer.map_err(|why| format!("{label}: {why}")),
            Ok(Err(_)) => Err(format!("{label}: window probe failed")),
            Err(_) => Err(format!("{label}: window probe timed out")),
        };
        done.push((label, answer));
    }
    merge_probes(done)
}

async fn enumerate_windows(app: &Arc<App>) -> Value {
    let limits = app.part::<Limits>();
    let mut attempt = 0;
    loop {
        let snapshot = snapshot_once(app).await;
        if snapshot["ok"] == true || attempt >= limits.enum_retry {
            return snapshot;
        }
        attempt += 1;
        crate::info!(
            "window enumeration unavailable -> retry {attempt}/{}",
            limits.enum_retry
        );
        tokio::time::sleep(seconds(limits.enum_retry_settle_s)).await;
    }
}

/// Keep what an action changed, for later questions (knowledge) and for this chat's agents (scratchpad).
fn index_window_event(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    done: &Done,
    session_id: Option<&str>,
) {
    let target = first_arg(args, ["app", "title", "name", "url"]);
    let delta = window_delta_text(&done.changes);
    let query = format!("open desktop windows after {tool} {target}");
    let count = |snapshot: &Value| snapshot["count"].as_u64().unwrap_or(0);
    let answer = format!(
        "OS-control action `{tool}` (target={}).\n\
         Open windows BEFORE ({}): [{}].\n\
         Open windows AFTER ({}): [{}].\n\
         Delta: {delta}.",
        py::repr_str(&target),
        count(&done.before),
        win_titles(windows(&done.before)),
        count(&done.after),
        win_titles(windows(&done.after)),
    );
    let history = [json!({"tool": tool, "args": args})];
    store_knowledge(app, query.trim(), &answer, session_id, &history);
    let note = format!("{tool} {target} -> {delta}");
    scratchpad_note(app, "os-control", &note, "window", "action");
}

/// Centre the largest of these windows on each executor that can move windows; the titles of those moved.
async fn center_windows(app: &Arc<App>, windows: &[Value]) -> Vec<String> {
    let endpoints = load_oscontrol_endpoints(app).await;
    let interop = interop_endpoint(app).await;
    let mut best: Vec<(&str, i64, &Value, &Endpoint)> = Vec::new();
    for window in windows {
        let source = window["_source"].as_str().unwrap_or("");
        let by_interop = matches!(source, "wsl" | "computer-use");
        let endpoint = endpoints
            .iter()
            .rfind(|endpoint| endpoint.label == source)
            .or(interop.as_ref().filter(|_| by_interop));
        let size = |key: &str| py::int(&window[key]).unwrap_or(0);
        let (width, height) = (size("w"), size("h"));
        // Smaller ones are popups and tooltips.
        if !py::truthy(&window["hwnd"]) || width < 200 || height < 120 {
            continue;
        }
        let Some(endpoint) = endpoint else { continue };
        let area = width.saturating_mul(height);
        match best.iter_mut().find(|row| row.0 == source) {
            Some(row) if area >= row.1 => *row = (source, area, window, endpoint),
            Some(_) => {}
            None => best.push((source, area, window, endpoint)),
        }
    }
    let mut done = Vec::new();
    for (_, _, window, endpoint) in best {
        let url = format!("{}/window/center", endpoint.url);
        let body = json!({"hwnd": window["hwnd"]});
        let sent = if should_use_windows_interop(app, endpoint).await {
            let reply = interop_request(url, "POST", Some(&body), 5.0, None).await;
            reply.is_ok()
        } else {
            http::post(url, &body).timeout(5.0).send().await.is_ok()
        };
        if sent {
            done.push(first_set(window, &["title", "proc"]));
        }
    }
    done
}

// ---- the verdict ---------------------------------------------------------------------------------

fn action_outcome(tool: &str, args: &Value, result: &Value, verified: bool) -> String {
    let mut target = first_arg(args, ["name", "app", "title", "url"]);
    if target.is_empty() {
        target = "the requested target".into();
    }
    let target = normalize_target_text(&target);
    let action = tool.replace('_', " ");
    let launch = is_launch(tool);
    let dispatched = launch && is_dispatched_unconfirmed(result);
    if !command_succeeded(result) && !dispatched {
        let action = if launch {
            format!("open {target}")
        } else {
            action
        };
        let code = result
            .get("exit_code")
            .map_or_else(|| "unknown".into(), py::str);
        return format!("I couldn't {action}. The command failed (exit code {code}).");
    }
    match (verified, launch) {
        (true, true) => format!("{target} is open; its window was verified."),
        (true, false) => format!("Verified: {action} took effect for {target}."),
        (false, true) if dispatched => format!(
            "The launch request for {target} was dispatched, but its window has not appeared within the \
             verification timeout. Do not retry automatically; check open windows shortly if it is still starting."
        ),
        (false, true) => format!(
            "The launch command for {target} succeeded, but I couldn't verify its window. \
             I can't confirm that it opened."
        ),
        (false, false) => format!("I couldn't verify that {action} took effect for {target}."),
    }
}

/// A failed command or an unavailable window probe cannot verify an action.
fn verify_os_action(
    tool: &str,
    args: &Value,
    result: &Value,
    before: &Value,
    after: &Value,
) -> bool {
    let launch = is_launch(tool);
    if !command_succeeded(result) && !(launch && is_dispatched_unconfirmed(result)) {
        return false;
    }
    if !launch && tool != "close_window" {
        return true;
    }
    let destination = receipt_target(result);
    let before = target_snapshot(before, destination.as_ref());
    let after = target_snapshot(after, destination.as_ref());
    let blind = windows(&before).is_empty() && windows(&after).is_empty();
    if after["ok"] != true || blind {
        return false;
    }
    let target = os_target(args);
    let there = !target.is_empty()
        && windows(&after)
            .iter()
            .any(|window| win_hay(window).contains(&target));
    if launch {
        there
    } else {
        before["ok"] == true && !there
    }
}

// ---- the last launch of a conversation -----------------------------------------------------------

fn record_launch_attempt(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    status: &str,
    exit_code: i64,
    window_match: Option<String>,
    session_key: Option<&str>,
) {
    let chat = conv_key();
    let Some(key) = [chat.as_str(), session_key.unwrap_or("")]
        .into_iter()
        .map(str::trim)
        .find(|key| !key.is_empty())
    else {
        return;
    };
    let attempts = app.part::<LaunchAttempts>();
    let mut held = attempts
        .by_conversation
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if held.len() as i64 >= attempts.cap && !held.contains_key(key) {
        held.clear();
    }
    held.insert(
        key.to_owned(),
        json!({
            "verb": tool,
            "target_name": first_arg(args, ["name", "app", "title", "url"]),
            "args": args,
            "status": status,
            "exit_code": exit_code,
            "window_match": window_match,
            "timestamp": py::now(),
        }),
    );
}

/// The last launch of this conversation while it is fresh: `verb`, `target_name`, `args`, `status`, `exit_code`,
/// `window_match` and `timestamp`. Without a key, the request's own conversation.
pub fn get_last_launch_attempt(app: &Arc<App>, session_key: Option<&str>) -> Option<Value> {
    let chat = conv_key();
    let given = session_key.map(str::trim).filter(|key| !key.is_empty());
    let key = given.unwrap_or(chat.trim());
    let attempts = app.part::<LaunchAttempts>();
    let mut held = attempts
        .by_conversation
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let age = py::now() - held.get(key)?["timestamp"].as_f64()?;
    if attempts.ttl_s > 0.0 && age > attempts.ttl_s {
        held.remove(key);
        return None;
    }
    held.get(key).cloned()
}

// ---- one action ----------------------------------------------------------------------------------

/// Run the desktop verb `tool`, verify it, and answer as a chat completion, or as its event stream when `turn.streaming`.
pub fn respond_os_control<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    refined: Option<&'a Value>,
    turn: OsTurn<'a>,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let job = Job {
            tool: tool.to_owned(),
            args: args.clone(),
            refined: refined.cloned(),
            session_id: turn.session_id.map(str::to_owned),
            user_text: turn.last_user_text.to_owned(),
            persona: turn.persona_system.to_owned(),
        };
        if turn.streaming {
            return stream_action(app, job, turn);
        }
        match job.start(app, None).await {
            Ok(Some(Ok(text))) => Json(json!({
                "id": turn.chat_id,
                "object": "chat.completion",
                "created": py::now() as i64,
                "model": turn.model,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop",
                }],
            }))
            .into_response(),
            failed => {
                let why = match failed {
                    Ok(Some(answer)) => answer.err().unwrap_or_default(),
                    Ok(None) => "the sign-in ended".into(),
                    Err(broke) => broke.to_string(),
                };
                crate::error!("os-control {tool} failed: {why}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        }
    })
}

/// A step to show while the action runs: its emoji and label.
type Step = (&'static str, String);

/// One action with everything it needs of its request.
struct Job {
    tool: String,
    args: Value,
    refined: Option<Value>,
    session_id: Option<String>,
    user_text: String,
    persona: String,
}

impl Job {
    /// A task of its own: an action that has begun is finished and recorded even if the caller leaves. None when it was
    /// ended with the caller's sign-in.
    fn start(
        self,
        app: &Arc<App>,
        steps: Option<UnboundedSender<Step>>,
    ) -> JoinHandle<Option<Result<String, String>>> {
        let app = app.clone();
        ctx::spawn_held(async move { act(&app, &self, steps).await })
    }
}

fn stream_action(app: &Arc<App>, job: Job, turn: OsTurn) -> Response {
    let app = app.clone();
    let (chat_id, model) = (turn.chat_id.to_owned(), turn.model.to_owned());
    let text = ctx::stream(move |out| async move {
        for phase in ["prompt", "route"] {
            out.send(sse_status_phase(&app, &chat_id, &model, phase, false, None))
                .await;
        }
        let (step, mut steps) = tokio::sync::mpsc::unbounded_channel();
        let work = job.start(&app, Some(step));
        loop {
            match tokio::time::timeout(Duration::from_secs(5), steps.recv()).await {
                Err(_) => out.send(": keepalive\n\n").await,
                Ok(None) => break,
                Ok(Some((emoji, label))) => {
                    let label: String = label;
                    out.send(sse_status(
                        &app, &chat_id, &model, emoji, &label, false, None,
                    ))
                    .await;
                }
            }
        }
        let answer = match work.await {
            Ok(Some(Ok(text))) => text,
            _ => "I couldn't complete or verify the OS-control action.".into(),
        };
        let chunk = |content, role, finish_reason| {
            let parts = Chunk {
                content: Some(content),
                role,
                finish_reason,
                ..Chunk::default()
            };
            sse_chunk(parts, &chat_id, &model)
        };
        out.send(chunk("", Some("assistant"), None)).await;
        out.send(chunk(&answer, None, None)).await;
        out.send(sse_status_phase(
            &app,
            &chat_id,
            &model,
            "tool_done",
            true,
            None,
        ))
        .await;
        out.send(chunk("", None, Some("stop"))).await;
        out.send(sse_done()).await;
    });
    sse_response(text.map(Ok).boxed())
}

/// Dispatch to the desktop session the arguments name, if any, and check that the receipt names the same one.
async fn dispatch_selected(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
    session_id: Option<&str>,
    snapshot: &Value,
) -> Result<Value, String> {
    let refuse = |why: &str| json!({"success": false, "exit_code": 1, "output": "", "stderr": why});
    let asked = first_set(args, &["session", "target_session", "execution_target_id"]);
    let asked = asked.trim();
    let mut wanted = None;
    if !asked.is_empty() {
        if !is_launch(tool) && tool != "cu_window_list" {
            return Ok(refuse(
                "This action does not support explicit desktop session routing",
            ));
        }
        if !snapshot.is_null() {
            let alias = &snapshot["session_aliases"][asked];
            let targets = snapshot["targets"].as_object();
            let mut matches = targets.into_iter().flat_map(Map::values).filter(|target| {
                ["id", "session_id", "platform"]
                    .iter()
                    .any(|key| target[key] == asked)
                    || *alias == target["id"]
            });
            let (Some(target), None) = (matches.next(), matches.next()) else {
                return Ok(refuse(
                    "Requested desktop execution session is unavailable or ambiguous",
                ));
            };
            args["session"] = target["id"].clone();
            wanted = Some(target);
        }
    }
    let mut result = dispatch_mios_verb(app, tool, args, session_id).await?;
    let ran = command_succeeded(&result) || (is_launch(tool) && is_dispatched_unconfirmed(&result));
    if wanted.is_some() && ran && receipt_target(&result).as_ref() != wanted {
        result["success"] = false.into();
        result["exit_code"] = 1.into();
        result["stderr"] = "Dispatch receipt does not match the requested execution session".into();
    }
    Ok(result)
}

/// What an action did: the command's result, the windows around it and the verdict.
struct Done {
    result: Value,
    /// Null when the verb changes nothing, so nothing was compared.
    before: Value,
    after: Value,
    changes: WindowDiff,
    verified: bool,
    tries: i64,
}

/// Launch once, then look for the window until it is there or the time is up.
async fn launch(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
    session_id: Option<&str>,
    emit: &(impl Fn(&'static str, String) + Sync),
) -> Result<Done, String> {
    let limits = app.part::<Limits>();
    let target = os_target(args);
    let named = if target.is_empty() { tool } else { &target };
    emit("🚀", format!("opening {named}"));
    let mut before = enumerate_windows(app).await;
    let result = dispatch_selected(app, tool, args, session_id, &before).await?;
    let ran = command_succeeded(&result) || is_dispatched_unconfirmed(&result);
    let started = Instant::now();
    let nothing = || json!({"ok": false, "count": 0, "windows": [], "errors": []});
    let (mut after, mut verified, mut tries) = (nothing(), false, 0);
    if ran {
        loop {
            tries += 1;
            emit("🔍", "checking it opened".into());
            after = enumerate_windows(app).await;
            verified = verify_os_action(tool, args, &result, &before, &after);
            if verified || started.elapsed() >= seconds(limits.launch_verify_s) {
                break;
            }
            crate::info!(
                "os-control {tool} not yet confirmed (poll {tries}) -> wait {:.1}s",
                limits.launch_poll_s
            );
            tokio::time::sleep(seconds(limits.launch_poll_s)).await;
        }
    }
    let destination = receipt_target(&result);
    if ran || destination.is_some() {
        before = target_snapshot(&before, destination.as_ref());
    }
    if ran {
        after = target_snapshot(&after, destination.as_ref());
    }
    let changes = if after["ok"] == true {
        window_diff(&before, &after)
    } else {
        WindowDiff::default()
    };
    if verified {
        let ours: Vec<Value> = changes
            .opened
            .iter()
            .filter(|window| !target.is_empty() && win_hay(window).contains(&target))
            .cloned()
            .collect();
        if !ours.is_empty() {
            emit("🎯", "centering it".into());
            let moved = center_windows(app, &ours).await;
            if !moved.is_empty() {
                crate::info!("auto-centered launched window(s): {}", moved.join(", "));
            }
        }
    }
    Ok(Done {
        result,
        before,
        after,
        changes,
        verified,
        tries,
    })
}

/// Run a verb that opens nothing; one that changes windows is tried again while it succeeds without effect.
async fn run_verb(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
    session_id: Option<&str>,
    is_action: bool,
) -> Result<Done, String> {
    let limits = app.part::<Limits>();
    if !is_action {
        let result = dispatch_selected(app, tool, args, session_id, &Value::Null).await?;
        return Ok(Done {
            verified: py::truthy(&result["success"]),
            result,
            before: Value::Null,
            after: Value::Null,
            changes: WindowDiff::default(),
            tries: 1,
        });
    }
    let attempts = limits.retry_attempts.max(1);
    let mut tries = 0;
    loop {
        tries += 1;
        let before = enumerate_windows(app).await;
        let result = dispatch_selected(app, tool, args, session_id, &before).await?;
        let after = enumerate_windows(app).await;
        let verified = verify_os_action(tool, args, &result, &before, &after);
        if verified || !command_succeeded(&result) || tries >= attempts {
            return Ok(Done {
                changes: window_diff(&before, &after),
                result,
                before,
                after,
                verified,
                tries,
            });
        }
        crate::info!("os-control {tool} NOT verified (try {tries}/{attempts}) -> re-attempt");
        tokio::time::sleep(seconds(limits.retry_settle_s)).await;
    }
}

/// The answer's text. Err: the dispatch itself broke, so nothing is known.
async fn act(
    app: &Arc<App>,
    job: &Job,
    steps: Option<UnboundedSender<Step>>,
) -> Result<String, String> {
    let tool = job.tool.as_str();
    let emit = |emoji: &'static str, label: String| {
        if let Some(steps) = &steps {
            let _ = steps.send((emoji, label));
        }
    };
    let session_id = job.session_id.as_deref();
    let launches = is_launch(tool);
    let is_action = launches || app.part::<VerbSets>().os_control_action.contains(tool);
    let mut args = job
        .args
        .as_object()
        .cloned()
        .map_or(json!({}), Value::Object);
    if launches {
        for key in ["name", "app", "title"] {
            if let Some(Value::String(text)) = args.get_mut(key) {
                *text = normalize_target_text(text);
            }
        }
    }
    let mut done = if launches {
        launch(app, tool, &mut args, session_id, &emit).await?
    } else {
        let what = tool.replace("_window", "").replace('_', " ");
        let label = format!("{} {}", what.trim(), os_target(&args));
        emit("🪟", label.trim().to_owned());
        run_verb(app, tool, &mut args, session_id, is_action).await?
    };
    let ok = command_succeeded(&done.result);
    let unconfirmed = launches && is_dispatched_unconfirmed(&done.result);
    let effective = if is_action {
        (ok || unconfirmed) && done.verified
    } else {
        ok
    };
    let exit_code = py::int(&done.result["exit_code"]).unwrap_or(-1);
    let named = |windows: &[Value]| -> Vec<String> {
        windows
            .iter()
            .filter(|window| window.is_object())
            .map(|window| first_set(window, &["title", "proc"]))
            .collect()
    };
    if launches {
        let status = match (effective, unconfirmed) {
            (true, _) => "verified",
            (_, true) => "dispatched_unconfirmed",
            _ => "failed",
        };
        let window = named(&done.changes.opened)
            .iter()
            .map(|title| title.trim().to_owned())
            .find(|title| !title.is_empty());
        record_launch_attempt(app, tool, &args, status, exit_code, window, session_id);
    }
    if is_action {
        if tool == "close_window" {
            let destination = receipt_target(&done.result);
            done.before = target_snapshot(&done.before, destination.as_ref());
            done.after = target_snapshot(&done.after, destination.as_ref());
            done.changes = window_diff(&done.before, &done.after);
        }
        index_window_event(app, tool, &args, &done, session_id);
    }
    let result = &done.result;
    let output = py::str_or_empty(&result["output"]);
    let stderr = py::str_or_empty(&result["stderr"]);
    let reason = &result["taint_reason"];
    let row = json!({
        "tool": tool,
        "args": args,
        "result_preview": py::head(&output, 500),
        "success": ok,
        "latency_ms": py::int(&result["latency_ms"]).unwrap_or(0),
        "tainted": py::truthy(&result["tainted"]),
        "taint_reason": if py::truthy(reason) { reason } else { &Value::Null },
    });
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    let mut sql = db_create(app, "tool_call", &row, options);
    if let Some(session) = session_id.filter(|id| !id.is_empty()) {
        sql = format!(
            "{}, session = {};",
            sql.trim_end_matches(';'),
            session_literal(session)
        );
    }
    db_fire_post(app, sql);
    let inventory = &done.before["session_inventory"];
    let mut envelope = json!({
        "tool_call": {
            "id": format!("call_{}", (py::now() * 1000.0) as i64),
            "type": "function",
            "function": {"name": tool, "arguments": args},
        },
        "session_inventory": if py::truthy(inventory) { inventory.clone() } else { json!({}) },
        "tool_result": {
            "success": py::truthy(&result["success"]),
            "output": py::head(&output, 2000),
            "stderr": py::head(&stderr, 2000),
            "exit_code": exit_code,
        },
    });
    if is_action {
        let errors = |snapshot: &Value| snapshot["errors"].as_array().cloned().unwrap_or_default();
        envelope["window_change"] = json!({
            "verified": done.verified,
            "execution_target": receipt_target(result),
            "attempts": done.tries,
            "before_available": done.before["ok"] == true,
            "after_available": done.after["ok"] == true,
            "before_errors": errors(&done.before),
            "after_errors": errors(&done.after),
            "before_count": windows(&done.before).len(),
            "after_count": windows(&done.after).len(),
            "opened": named(&done.changes.opened),
            "closed": named(&done.changes.closed),
        });
    } else if app.part::<Dci>().enabled {
        let (app, text) = (app.clone(), job.user_text.clone());
        let (envelope, session) = (envelope.clone(), session_id.map(str::to_owned));
        db_fire(async move {
            critic_then_maybe_flow(&app, &text, &envelope, session.as_deref()).await;
        });
    }
    let symbol = match (effective, unconfirmed) {
        (true, _) => "✅",
        (_, true) => "🚀",
        _ => "⚠️",
    };
    let block = format!(
        "<details type=\"tool_calls\" done=\"true\">\n<summary>{symbol} `{tool}`</summary>\n\n\
         ```json\n{}\n```\n</details>",
        py::json(&envelope).pretty(2, false, true)
    );
    if is_action || !ok {
        // What was observed settles the answer; a model could only delay or contradict it.
        emit(symbol, "result ready".into());
        let outcome = action_outcome(tool, &args, result, effective);
        return Ok(format!("{outcome}\n\n{block}"));
    }
    let mut refined = job.refined.clone().filter(py::truthy).unwrap_or_else(|| {
        json!({
            "intent": "dispatch",
            "intended_outcome": format!("perform the {tool} action the operator asked for"),
            "refined_text": job.user_text,
        })
    });
    inline_satisfaction_check(app, session_id, &refined).await;
    let (output, stderr) = (output.trim(), stderr.trim());
    let mut source = format!(
        "exit_code={exit_code}\nstdout:\n{}\n",
        py::head(output, 1500)
    );
    if !stderr.is_empty() {
        source.push_str(&format!("stderr:\n{}\n", py::head(stderr, 600)));
    }
    emit(symbol, "writing the result".into());
    let request = format!(
        "The OS-control verb `{tool}` ran (result below). Reply in 1-3 \
         short sentences with exactly: (1) SUCCESS or failure -- grounded in \
         `verified` (verified=True means it took effect; if False after the \
         retries, say it did NOT and do not claim success); (2) the key DETAILS \
         (what opened/closed/was focused, the app/window name); (3) one or two \
         natural FOLLOW-UPS the operator might want next (e.g. focus it, move \
         it, close it, open another). No preamble, no invented coordinates, no \
         fabricated confirmation -- nothing beyond success + details + \
         follow-ups.\n\n{source}"
    );
    let limit = json!(app.part::<Limits>().reply_max_tokens);
    let options = PolishOptions {
        session_id,
        original_user_text: &job.user_text,
        persona_system: &job.persona,
        max_tokens: Some(&limit),
        ..PolishOptions::default()
    };
    let polished = polish_response(app, &request, Some(&mut refined), options)
        .await?
        .map_or_else(String::new, |text| strip_think_tags(&text));
    if polished.trim().is_empty() {
        return Ok(block);
    }
    Ok(format!("{polished}\n\n{block}"))
}

/// One line per fast-path verb for the refine prompt; empty when there are none (server.py's `_OS_CONTROL_VERBS_RENDERED`).
pub fn render_os_control_verbs(app: &Arc<App>) -> String {
    render(
        &app.part::<VerbSets>().fastpath,
        &app.part::<VerbCatalog>().verbs,
    )
}

fn render(verbs: &BTreeSet<String>, catalog: &Value) -> String {
    verbs
        .iter()
        .map(|name| {
            let row = &catalog[name];
            let sig = row.get("sig").map_or_else(String::new, py::str);
            let about = py::str_or_empty(&row["desc"]).trim().replace('\n', " ");
            format!("  {name}({sig}) -- {}", py::head(&about, 150))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
