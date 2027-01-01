// AI-hint: Runs one MiOS tool for a turn: approval, privilege, quota, taint and quarantine gates, then the launcher broker; also serves /v1/dispatch.
// AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py, src/mios-rs/mios-agent-pipe/src/dispatch/route.rs, src/mios-rs/mios-agent-pipe/src/routing/dispatch_cmd.rs, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{watch, Semaphore},
    time::timeout,
};

use crate::{
    access::{
        firewall::{
            classify_verb_taint, is_external_url, note_untrusted, read_untrusted,
            session_is_tainted,
        },
        hitl::{self, Gates, Verdict},
        hitlflow::{action_hash, hitl_gate, hitl_is_approved, hitl_record_pending, pending_hash},
        policy::{
            dispatch_pdp_reason, dispatch_quota_reason, hitl_arbiter_verdict, hitl_block_reason,
            match_user_cfg, DispatchAgent, HitlApproved,
        },
        quarantine,
    },
    app::{App, Part},
    argval::{strip, validate_enum_args},
    context::{
        grounding::current_date_str,
        scratchpad::{has_tainted, sqlite_vec_enable},
    },
    ctx,
    dbwrite::{db_create, db_fire_post, Create},
    http,
    memory::memory::letta_dispatch_handler,
    py,
    routing::{
        agentreg::AgentRegistry,
        chat::{InExecToolCalls, RecordActive, ReplayActive, ReplayToolQueue},
        dispatch_cmd::{build_dispatch_cmd, sandbox_profile, sandbox_wrap_cmd},
        jsonsalvage::loads_lenient,
        ruleof2::{self, normalize_mode, Mode},
        toolcatalogue::{
            annotate_unavailable, approval_reason, approval_required, operates_desktop, time_limit,
        },
        toolconflict::ConflictGate,
        verbcatalog::{resolve_verb_key, VerbCatalog},
    },
    server::{enrich::trace_span, registries::conv_key, settings::Settings},
};

mod route;

pub use route::router;

/// `_proposal_var`: the first call of this turn that was held for a person's approval; unset when none was.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub tool: String,
    /// Always an object.
    pub args: Value,
    /// The `pending_hash` of the call.
    pub action_hash: String,
}

/// `_recency_ctx_var`: what a turn about news adds to its web searches; unset for other turns.
#[derive(Clone, Debug, PartialEq)]
pub struct RecencyCtx {
    pub time_range: String,
    pub fanout: i64,
}

/// `mios_callers.without`: what the calling program may not do ("desktop"), from its `mios_callers::WITHOUT` header.
/// The layer that admits this machine's own callers sets it for the whole request; it only ever takes away.
#[derive(Clone, Debug, PartialEq)]
pub struct Without(pub String);

/// `mios_callers.passed_on`: a request made for the caller, with its `Without`. It comes from the server's own account,
/// so what the caller may not do would be allowed again by whoever answers it, here or on another machine.
pub fn on_behalf(request: http::Request) -> http::Request {
    match ctx::get::<Without>() {
        Some(Without(without)) if !without.is_empty() => {
            request.header(mios_runtime::shared::mios_callers::WITHOUT, without)
        }
        _ => request,
    }
}

/// The calls in flight, and how many web searches may run at once.
struct Dispatching {
    calls: Mutex<HashMap<String, watch::Receiver<Option<Value>>>>,
    web: Semaphore,
}

impl Part for Dispatching {
    fn build(app: &App) -> Self {
        let at_once = app.part::<Settings>().web_concurrency.max(1);
        let at_once = usize::try_from(at_once).unwrap_or(usize::MAX);
        Dispatching {
            calls: Mutex::default(),
            web: Semaphore::new(at_once.min(Semaphore::MAX_PERMITS)),
        }
    }
}

impl Dispatching {
    fn calls(&self) -> MutexGuard<'_, HashMap<String, watch::Receiver<Option<Value>>>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Takes a call off the list when it ends, also when it is cancelled.
struct Leading<'a> {
    list: &'a Dispatching,
    key: &'a str,
}

impl Drop for Leading<'_> {
    fn drop(&mut self) {
        self.list.calls().remove(self.key);
    }
}

fn event(app: &Arc<App>, source: &str, kind: &str, severity: &str, summary: &str, payload: Value) {
    let row = json!({
        "source": source,
        "kind": kind,
        "severity": severity,
        "summary": summary,
        "payload": payload,
    });
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db_fire_post(app, db_create(app, "event", &row, options));
}

/// `DispatchAgent`, or "".
fn acting_agent() -> String {
    ctx::get::<DispatchAgent>().map_or_else(String::new, |agent| agent.0)
}

/// The tool without an argument list a model put after its name, or quotes around it.
fn normalize_tool_name(tool: &str) -> &str {
    let mut text = strip(tool);
    if text.ends_with(')') {
        let line = text.rfind('\n').map_or(0, |at| at + 1);
        if let Some(at) = text[line..].find('(') {
            text = &text[..line + at];
        }
    }
    strip(text).trim_matches(['`', '\'', '"'])
}

/// Whether this very call is the one a person approved for this turn.
pub(crate) fn approved_now(hash: &str) -> bool {
    ctx::get::<HitlApproved>().is_some_and(|approved| approved.0 == hash)
}

/// Holds a call for a person's approval: stored, and proposed for this turn when it is the first.
fn held(app: &Arc<App>, tool: &str, args: &Value, session: Option<&str>, reason: &str) -> Value {
    let none = json!({});
    let args = if args.is_null() { &none } else { args };
    let hash = pending_hash(tool, args);
    let chat = conv_key();
    let scope = Some(chat.as_str()).filter(|chat| !chat.is_empty());
    hitl_record_pending(app, tool, args, &hash, scope.or(session));
    if ctx::get::<Proposal>().is_none() {
        ctx::set(Proposal {
            tool: tool.to_owned(),
            args: args.clone(),
            action_hash: hash,
        });
    }
    json!({
        "success": false,
        "output": "",
        "stderr": reason,
        "exit_code": 126,
        "hitl_blocked": true,
    })
}

/// A call that did not run, as a tool result.
fn failed(tool: &str, args: &Value, why: &str, exit_code: i64, latency_ms: i64) -> Value {
    json!({
        "success": false,
        "tool": tool,
        "args": args,
        "output": "",
        "stderr": why,
        "exit_code": exit_code,
        "latency_ms": latency_ms,
    })
}

/// What a call says that `has_inexact_number` stops.
pub(crate) const INEXACT: &str = "a number in the arguments is too large to be passed on exactly";

/// Whether a number here may be a rounded one: every reader turns a whole number beyond 64 bits into the nearest float.
/// Two different calls would then share one hash, and a person's yes to the one would release the other.
pub(crate) fn has_inexact_number(value: &Value) -> bool {
    match value {
        Value::Number(number) if number.is_f64() => {
            number.as_f64().is_some_and(|n| n.abs() >= 2f64.powi(63))
        }
        Value::Array(rows) => rows.iter().any(has_inexact_number),
        Value::Object(rows) => rows.values().any(has_inexact_number),
        _ => false,
    }
}

fn refuse_inexact(tool: &str, args: &Value) -> Option<Value> {
    let why = format!("{tool} did not run: {INEXACT}; send it as text.");
    has_inexact_number(args).then(|| failed(tool, args, &why, 126, 0))
}

/// `result` with these fields added.
fn marked(mut result: Value, fields: &[(&str, Value)]) -> Value {
    for (key, value) in fields {
        result[*key] = value.clone();
    }
    result
}

/// Runs a tool with every gate, joining an identical call already in flight. A refused or failed tool is an `Ok`
/// result with `success: false`; `Err` is the text of an exception, such as an argument that is not a number.
pub fn dispatch_mios_verb<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move {
        let in_loop = ctx::get::<InExecToolCalls>().unwrap_or_default().0;
        let key = resolve_verb_key(app, tool);
        if !in_loop && ctx::get::<ReplayActive>().unwrap_or_default().0 {
            return Ok(replayed(&key));
        }
        let result = live(app, tool, args, session_id).await?;
        let result = annotate_unavailable(app, result);
        if !in_loop && ctx::get::<RecordActive>().unwrap_or_default().0 {
            record(app, &key, args, session_id, &result);
        }
        Ok(result)
    })
}

/// The next recorded result of the turn that is replayed.
fn replayed(tool: &str) -> Value {
    let Some(row) = ctx::get::<ReplayToolQueue>().and_then(|queue| queue.0.pop()) else {
        crate::warning!("No recorded tool response in queue for direct dispatch: {tool}");
        return json!({
            "success": false,
            "output": format!("(error: no recorded tool response found in replay log for {tool})"),
        });
    };
    let meta = &row["meta"];
    let output = Some(&meta["output"]).filter(|output| py::truthy(output));
    let output = output.cloned().unwrap_or_else(|| "".into());
    crate::info!(
        "Replayed tool call (direct dispatch): {tool} -> {}",
        py::head(&py::str(&output), 200)
    );
    json!({"success": meta.get("success").is_none_or(py::truthy), "output": output})
}

fn record(app: &Arc<App>, tool: &str, args: &Value, session_id: Option<&str>, result: &Value) {
    let output = [&result["output"], &result["result"]]
        .into_iter()
        .find(|output| py::truthy(output))
        .map_or_else(String::new, py::str);
    let session = session_id.filter(|id| !id.is_empty());
    let row = json!({
        "id": format!("session:tool:{}", py::head(&py::uuid_hex(), 24)),
        "kind": "tool_io",
        "owui_chat_id": session.map_or_else(conv_key, str::to_owned),
        "meta": {
            "tool": tool,
            "args": if args.is_object() { args.clone() } else { json!({}) },
            "output": output,
            "success": result.get("success").is_none_or(py::truthy),
        },
    });
    let options = Create {
        now_fields: &["ts"],
        passport_sign: false,
        ..Create::default()
    };
    db_fire_post(app, db_create(app, "session", &row, options));
    crate::info!("Recorded tool call (direct dispatch) in session: {tool}");
}

/// `[computer_use].require_approval`: desktop input waits for the operator, whoever asks for it. A yes in the chat or
/// through /v1/hitl/approve releases it.
async fn computer_use_hold(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    session_id: Option<&str>,
) -> Option<String> {
    if !approval_required(app, tool, args) {
        return None;
    }
    let hash = pending_hash(tool, args);
    let chat = conv_key();
    let scope = Some(chat.as_str()).filter(|chat| !chat.is_empty());
    if approved_now(&hash) || hitl_is_approved(app, scope.or(session_id), &hash).await {
        return None;
    }
    let catalog = app.part::<VerbCatalog>();
    let shown = py::str_or_empty(&catalog.verbs[tool]["model_name"]);
    Some(approval_reason(tool, &shown))
}

/// Why this agent may not run this verb without a person's approval.
fn privilege_hold(app: &Arc<App>, tool: &str) -> Option<String> {
    let agent = acting_agent();
    let agent = agent.trim();
    if agent.is_empty() {
        return None;
    }
    let cfg = app.part::<AgentRegistry>().get(agent).unwrap_or_default();
    let catalog = app.part::<VerbCatalog>();
    let is = |value: &Value, name: &str, default: &str| {
        if py::truthy(value) {
            value == name
        } else {
            default == name
        }
    };
    let holds = is(&catalog.verbs[tool]["tier"], "destructive", "routine")
        && is(&cfg["privilege_group"], "routine", "routine");
    let verdict = if holds { "hitl" } else { "allow" };
    event(
        app,
        "agent-pipe",
        "acl_decision",
        "info",
        &format!("ACL decision for {agent} calling {tool}: {verdict}"),
        json!({"agent": agent, "verb": tool, "verdict": verdict}),
    );
    holds.then(|| {
        format!(
            "ACL block: agent '{agent}' lacks privilege to run destructive verb '{tool}' without HITL approval."
        )
    })
}

/// A search about news says which month it is, how fresh the results must be, and asks enough sources.
fn add_recency(app: &Arc<App>, args: &mut Map<String, Value>) {
    let Some(recency) = ctx::get::<RecencyCtx>() else {
        return;
    };
    let text = |args: &Map<String, Value>, key: &str| {
        strip(&args.get(key).map_or_else(String::new, py::str_or_empty)).to_owned()
    };
    if app.part::<Settings>().native_loop_date_in_query {
        let query = text(args, "query");
        let today = current_date_str();
        let month = py::head(&today, 7);
        if !query.is_empty() && !query.contains(month) {
            args.insert("query".into(), format!("{query} {month}").into());
        }
    }
    if text(args, "time_range").is_empty() && !recency.time_range.is_empty() {
        args.insert("time_range".into(), recency.time_range.into());
    }
    let asked = args.get("fanout").filter(|fanout| py::truthy(fanout));
    // When the turn asks for none, even an unreadable number in the call stays.
    let enough = match asked.map_or(Some(0), py::int) {
        Some(asked) => asked >= recency.fanout,
        None => recency.fanout == 0,
    };
    if !enough {
        args.insert("fanout".into(), recency.fanout.into());
    }
}

async fn live(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    session_id: Option<&str>,
) -> Result<Value, String> {
    // Resolved as the command is built from it, or a gate would look for another name.
    let tool = &resolve_verb_key(app, normalize_tool_name(tool));
    let mut args = readable(args)?;
    if let Value::Object(args) = &mut args {
        args.retain(|_, value| !value.is_null());
    }
    if let Some(refused) = refuse_inexact(tool, &args) {
        return Ok(refused);
    }

    let without = ctx::get::<Without>().map_or_else(String::new, |without| without.0);
    if without.contains("desktop") && operates_desktop(app, tool, &args) {
        let why = format!("{tool}: this program may use the tools, but not operate the desktop");
        return Ok(json!({"success": false, "output": "", "exit_code": 126, "stderr": why}));
    }
    let mut hold = privilege_hold(app, tool);
    if hold.is_none() {
        hold = hitl_block_reason(app, tool, Some(&args));
    }
    if hold.is_none() {
        hold = hitl_arbiter_verdict(app, tool, &args).await;
    }
    if hold.is_none() {
        hold = computer_use_hold(app, tool, &args, session_id).await;
    }
    if let Some(reason) = hold {
        return Ok(held(app, tool, &args, session_id, &reason));
    }
    if let (true, Value::Object(args)) = (tool == "web_search", &mut args) {
        add_recency(app, args);
    }
    if !app.part::<Settings>().dispatch_dedup {
        return bounded(app, tool, &args, session_id).await;
    }

    let list = app.part::<Dispatching>();
    let key = format!("{}\0{}", conv_key(), action_hash(tool, &args));
    let (send, receive) = watch::channel(None);
    let running = {
        let mut calls = list.calls();
        let running = calls.get(&key).cloned();
        if running.is_none() {
            calls.insert(key.clone(), receive);
        }
        running
    };
    if let Some(mut running) = running {
        let shared = running.wait_for(Option::is_some).await;
        // A cancelled call may already have acted, so it is not run a second time.
        let shared = shared.ok().and_then(|shared| shared.clone());
        let shared = shared.unwrap_or_else(|| {
            let why = "dispatch error: the identical call already running was cancelled";
            failed(tool, &args, why, -1, 0)
        });
        event(
            app,
            "mios-agent-pipe",
            "action_repeat_dedup",
            "info",
            &format!("single-flight collapse: {tool}"),
            json!({"tool": tool, "mode": "concurrent_single_flight"}),
        );
        return Ok(marked(shared, &[("deduped", true.into())]));
    }
    let _leading = Leading {
        list: &list,
        key: &key,
    };
    let result = bounded(app, tool, &args, session_id).await;
    let shared = match &result {
        Ok(result) => result.clone(),
        Err(why) => failed(tool, &args, &format!("dispatch error: {why}"), -1, 0),
    };
    send.send_replace(Some(shared));
    result
}

/// Null stands for arguments that could not be read. It stays null, so that no tool that uses arguments runs without.
fn readable(args: &Value) -> Result<Value, String> {
    match args {
        Value::Object(_) | Value::Null => Ok(args.clone()),
        _ => Err("the arguments of a tool must be an object".into()),
    }
}

/// Waits its turn: the verb's conflict group, and for a web search the shared limit.
async fn bounded(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    session_id: Option<&str>,
) -> Result<Value, String> {
    let named = Map::from_iter([("verb".to_owned(), tool.into())]);
    let span = trace_span(app, "dispatch", named);
    let gate = app.part::<ConflictGate>();
    let _turn = gate.guard(tool).await;
    let list = app.part::<Dispatching>();
    let mut _place = None;
    if tool == "web_search" {
        // Searches that start together would trip the engines' rate limits.
        let jitter = app.part::<Settings>().web_dispatch_jitter_s * rand::random::<f64>();
        if let Ok(jitter) = Duration::try_from_secs_f64(jitter) {
            tokio::time::sleep(jitter).await;
        }
        _place = list.web.acquire().await.ok();
    }
    let result = dispatch_mios_verb_inner(app, tool, args, session_id).await;
    match &result {
        Ok(_) => span.ok(),
        Err(_) => span.fail("ValueError"),
    }
    result
}

/// One step of a desktop task: skips replay, call sharing, the tool conflict guard and the computer-use approval
/// of `dispatch_mios_verb`, and keeps the other gates.
pub fn dispatch_mios_verb_inner<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move {
        let mut args = readable(args)?;
        if let Some(refused) = refuse_inexact(tool, &args) {
            return Ok(refused);
        }
        let result = checked(app, normalize_tool_name(tool), &mut args, session_id).await?;
        if py::truthy(&result["tainted"]) && !py::truthy(&result["firewall_blocked"]) {
            let reason = py::str_or_empty(&result["taint_reason"]);
            let reason = if reason.is_empty() { tool } else { &reason };
            note_untrusted(app, &conversation_of(session_id), reason);
        }
        let stderr = py::str_or_empty(&result["stderr"]);
        let says = |marks: &[&str]| marks.iter().any(|mark| stderr.contains(mark));
        let verdict = if says(&["firewall_block"]) {
            "block"
        } else if py::truthy(&result["hitl_blocked"])
            || py::truthy(&result["quarantine_blocked"])
            || says(&["hitl", "quarantine"])
        {
            "hitl"
        } else if says(&["quota_block", "pdp_block"]) {
            "block"
        } else {
            "allow"
        };
        event(
            app,
            "agent-pipe",
            "firewall_decision",
            if verdict == "allow" { "info" } else { "high" },
            &format!("firewall decision: {tool} -> {verdict}"),
            json!({"tool": tool, "args": args, "verdict": verdict, "session_id": session_id}),
        );
        Ok(result)
    })
}

/// The gates every call passes, then the call itself. Scripts in `args` end up as they ran.
async fn checked(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
    session_id: Option<&str>,
) -> Result<Value, String> {
    if let Some(result) = letta_dispatch_handler(app, tool, args, session_id).await {
        return Ok(result);
    }
    let session = session_id.filter(|id| !id.is_empty());
    if let Some(why) = dispatch_pdp_reason(app, tool) {
        event(
            app,
            "agent-pipe",
            "pdp_block",
            "high",
            py::head(&why, 200),
            json!({"tool": tool, "args": args, "agent": acting_agent()}),
        );
        let refused = failed(tool, args, &format!("pdp_block: {why}"), 126, 0);
        return Ok(marked(refused, &[("pdp_blocked", true.into())]));
    }
    if let Some(why) = dispatch_quota_reason(app, tool) {
        event(
            app,
            "agent-pipe",
            "quota_block",
            "warn",
            py::head(&why, 200),
            json!({"tool": tool, "user": match_user_cfg(app).0}),
        );
        let refused = failed(tool, args, &format!("quota_block: {why}"), 429, 0);
        return Ok(marked(refused, &[("quota_blocked", true.into())]));
    }
    let settings = app.part::<Settings>();
    if session.is_some() && settings.high_privilege_verbs.contains(tool) {
        let (tainted, chain) = session_is_tainted(app, session).await;
        if tainted {
            event(
                app,
                "agent-pipe",
                "firewall_block",
                "high",
                &format!("refused {tool} (tainted session)"),
                json!({"tool": tool, "args": args, "taint_chain": chain}),
            );
            let why = format!("firewall_block: {tool} refused -- upstream taint: {chain}");
            let reason = format!("firewall_block:{}", py::head(&chain, 200));
            return Ok(marked(
                failed(tool, args, &why, -1, 0),
                &[("tainted", true.into()), ("taint_reason", reason.into())],
            ));
        }
    }
    let mut hold = hitl_block_reason(app, tool, Some(args));
    if hold.is_none() {
        hold = hitl_arbiter_verdict(app, tool, args).await;
    }
    if let Some(why) = hold {
        let refused = failed(tool, args, &why, 126, 0);
        return Ok(marked(refused, &[("hitl_blocked", true.into())]));
    }
    if let Some(refused) = hitl_gate(app, tool, args, session_id).await {
        return Ok(refused);
    }
    if let Some(refused) = rule_of_two_gate(app, tool, args, session).await {
        return Ok(refused);
    }
    if let Some(refused) = quarantine_gate(app, tool, args, session).await {
        return Ok(refused);
    }
    if let Some(why) = validate_enum_args(app, tool, args) {
        return Ok(failed(tool, args, &why, -1, 0));
    }
    let Some(cmd) = build_dispatch_cmd(app, tool, args)? else {
        return Ok(failed(tool, args, &not_built(app, tool, args), -1, 0));
    };
    run(app, tool, args, cmd, session_id).await
}

/// Why there is no command for this call.
fn not_built(app: &Arc<App>, tool: &str, args: &Value) -> String {
    let catalog = app.part::<VerbCatalog>();
    let names = |rows: &Value| -> Vec<Value> {
        let rows = rows.as_object().into_iter().flat_map(Map::keys);
        rows.map(|name| name.as_str().into()).collect()
    };
    let shown = py::repr_str(tool);
    let Some(verb) = catalog.verbs.get(tool) else {
        let mut known = names(&catalog.verbs);
        known.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        known.truncate(10);
        return format!(
            "unknown verb {shown} (not in [verbs.*] catalog of mios.toml; visible verbs: {}...)",
            py::repr(&known.into())
        );
    };
    let params = verb["params"].as_object().into_iter().flatten();
    let required: Vec<Value> = params
        .filter(|(_, cfg)| cfg.is_object() && cfg.get("default").is_none())
        .map(|(name, _)| name.as_str().into())
        .collect();
    format!(
        "verb {shown} known but dispatch rejected: args={} required={} (check arg names; paths get \
         auto-basenamed; name equal to a known verb is refused as a defensive check against planner \
         emitting the probe tool name as the launch target)",
        py::repr(&names(args).into()),
        py::repr(&required.into())
    )
}

/// The chat's own tool calls name no session, so the conversation key stands in for it.
fn conversation_of(session: Option<&str>) -> String {
    let session = session.filter(|id| !id.is_empty());
    session.map_or_else(conv_key, str::to_owned)
}

async fn read_untrusted_before(app: &Arc<App>, session: Option<&str>) -> bool {
    let scope = conversation_of(session);
    !scope.is_empty()
        && (!read_untrusted(app, &scope).is_empty()
            || session_is_tainted(app, Some(&scope)).await.0)
}

/// Records one of the two injection gates that a call ran into.
fn gate_event(app: &Arc<App>, gate: &str, tool: &str, args: &Value, verdict: Value, blocked: bool) {
    let (name, why) = if gate == "rule_of_two" {
        let why = "holds all 3 (untrusted-input + sensitive-access + state-change)";
        ("rule-of-two", why)
    } else {
        let why =
            "-- untrusted content drives a privileged (sensitive-read OR state-change) action";
        ("quarantine", why)
    };
    let (kind, severity, did) = if blocked {
        ("block", "high", "BLOCK")
    } else {
        ("audit", "warn", "audit")
    };
    event(
        app,
        "agent-pipe",
        &format!("{gate}_{kind}"),
        severity,
        &format!("{name} {did}: {tool} {why}"),
        json!({"tool": tool, "args": args, gate: verdict, "agent": acting_agent()}),
    );
}

/// What both injection gates do with a call they caught: only recorded in audit mode, else held unless a person
/// approved this very call.
fn caught(
    app: &Arc<App>,
    gate: &str,
    tool: &str,
    args: &Value,
    session: Option<&str>,
    verdict: Value,
    mode: Mode,
) -> Option<Value> {
    if mode == Mode::Audit {
        gate_event(app, gate, tool, args, verdict, false);
        return None;
    }
    let hash = pending_hash(tool, args);
    let gates = Gates {
        ro2_block: gate == "rule_of_two",
        quarantine_block: gate == "quarantine",
        approved: approved_now(&hash),
        ..Gates::default()
    };
    if hitl::decide(gates) != Verdict::Block {
        return None;
    }
    hitl_record_pending(app, tool, args, &hash, Some(&conversation_of(session)));
    gate_event(app, gate, tool, args, verdict, true);
    let refused = hitl::block_result(tool, args, &hash);
    Some(marked(
        refused,
        &[(format!("{gate}_blocked").as_str(), true.into())],
    ))
}

/// Whether the ledger of tool calls or the session's own scratchpad holds untrusted text.
async fn session_tainted(app: &Arc<App>, session: Option<&str>) -> bool {
    if read_untrusted_before(app, session).await {
        return true;
    }
    let Some(id) = session.filter(|_| sqlite_vec_enable(app)) else {
        return false;
    };
    let dir = app.env().get("MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR");
    has_tainted(app, id, dir.map_or("/tmp", String::as_str)).await
}

async fn rule_of_two_gate(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    session: Option<&str>,
) -> Option<Value> {
    let mode = normalize_mode(&app.part::<Settings>().rule_of_two_mode);
    if mode == Mode::Off {
        return None;
    }
    let catalog = app.part::<VerbCatalog>();
    let verb = &catalog.verbs[tool];
    let tainted = session_tainted(app, session).await;
    let tier = py::str_or_empty(&verb["permission"]);
    let verdict = ruleof2::evaluate(tainted, &tier, py::truthy(&verb["sensitive"]), mode);
    if !verdict.all_three() {
        return None;
    }
    let verdict = verdict.to_dict();
    caught(app, "rule_of_two", tool, args, session, verdict, mode)
}

async fn quarantine_gate(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    session: Option<&str>,
) -> Option<Value> {
    let mode = normalize_mode(&app.part::<Settings>().quarantine_mode);
    if mode == Mode::Off {
        return None;
    }
    let catalog = app.part::<VerbCatalog>();
    let verb = &catalog.verbs[tool];
    let tainted = session_tainted(app, session).await;
    let mut tier = py::str_or_empty(&verb["permission"]);
    let url = args.get("url").map_or_else(String::new, py::str);
    if ruleof2::is_state_change(&tier) || (tool == "open_url" && is_external_url(app, &url)) {
        tier = "write".into();
    }
    let verdict = quarantine::evaluate(tainted, &tier, py::truthy(&verb["sensitive"]), mode);
    if !verdict.bites() {
        return None;
    }
    let verdict = verdict.to_dict();
    caught(app, "quarantine", tool, args, session, verdict, mode)
}

/// An I/O error as Python words it.
pub(crate) fn os_error(error: &io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => {
            let text = text.strip_suffix(&format!(" (os error {code})"));
            let text = text.map_or_else(|| error.to_string(), str::to_owned);
            format!("[Errno {code}] {text}")
        }
        None => text,
    }
}

/// The broker's answer to one line, as far as it came; `wait` is the longest silence.
async fn ask_broker(socket: &str, line: &str, wait: Duration) -> io::Result<String> {
    let mut answer = Vec::new();
    let talk = async {
        let mut broker = timeout(wait, UnixStream::connect(socket)).await??;
        timeout(wait, broker.write_all(line.as_bytes())).await??;
        let mut part = vec![0; 65536];
        loop {
            match timeout(wait, broker.read(&mut part)).await?? {
                0 => return Ok::<_, io::Error>(()),
                got => answer.extend_from_slice(&part[..got]),
            }
        }
    };
    match talk.await {
        Err(why) if why.kind() != io::ErrorKind::TimedOut => Err(why),
        _ => Ok(strip(&String::from_utf8_lossy(&answer)).to_owned()),
    }
}

/// Has the launcher broker run `cmd` and reads its receipt.
async fn run(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    cmd: String,
    session_id: Option<&str>,
) -> Result<Value, String> {
    let settings = app.part::<Settings>();
    let socket = &settings.launcher_sock;
    if !tokio::fs::try_exists(socket).await.unwrap_or(false) {
        let why = format!("broker socket missing at {socket}");
        return Ok(failed(tool, args, &why, -1, 0));
    }
    let profile = sandbox_profile(app, tool);
    let cmd = sandbox_wrap_cmd(app, tool, cmd, &profile, session_id).await;
    let started = Instant::now();
    let latency_ms = || i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let limit = app.env().get("MIOS_BROKER_TIMEOUT_S");
    let limit = limit.map_or("60", String::as_str);
    let limit = py::float(&limit.into())
        .ok_or_else(|| format!("MIOS_BROKER_TIMEOUT_S is not a number: {limit}"))?;
    let catalog = app.part::<VerbCatalog>();
    let limit = time_limit(app, catalog.verbs.get(tool), limit);
    let limit = Duration::try_from_secs_f64(limit).map_err(|why| why.to_string())?;
    let raw = match ask_broker(socket, &format!("CAPTURE_JSON: {cmd}\n"), limit).await {
        Ok(raw) => raw,
        Err(why) => {
            let why = format!("broker: {}", os_error(&why));
            return Ok(marked(
                failed(tool, args, &why, -1, latency_ms()),
                &[("tainted", false.into()), ("taint_reason", "".into())],
            ));
        }
    };
    let latency_ms = latency_ms();
    let Some(receipt) = loads_lenient(&raw).filter(py::truthy) else {
        let why = if raw.is_empty() {
            "broker: empty response"
        } else {
            &raw
        };
        return Ok(failed(tool, args, why, -1, latency_ms));
    };
    let mut exit_code = match receipt.get("exit_code") {
        None => (-1).into(),
        Some(code) => py::integer(code)
            .ok_or_else(|| format!("the broker's exit code is no number: {}", py::repr(code)))?,
    };
    let (tainted, taint_reason) = classify_verb_taint(app, tool, Some(args));
    let output = py::str_or_empty(&receipt["stdout"]);
    let stderr = py::str_or_empty(&receipt["stderr"]);
    let (mut output, mut stderr) = (output.as_str(), py::head(&stderr, 2000));
    // A list of windows is JSON that names the session it is about: whole or not at all.
    if !["cu_window_list", "list_windows"].contains(&tool) {
        output = py::head(output, 6000);
    } else if py::len(output) > 1_048_576 {
        (exit_code, output) = (1.into(), "");
        stderr = "Window/session receipt exceeds its safety bound";
    }
    let mut result = json!({
        "success": exit_code == json!(0),
        "tool": tool,
        "args": args,
        "output": output,
        "stderr": stderr,
    });
    if let Some(context) = receipt["operator_context"].as_object() {
        let known = ["id", "platform", "session_id", "backend"];
        let context = context
            .iter()
            .filter(|(key, value)| known.contains(&key.as_str()) && value.is_string())
            .map(|(key, value)| (key.clone(), value.clone()));
        result["operator_context"] = Value::Object(context.collect());
    }
    Ok(marked(
        result,
        &[
            ("exit_code", exit_code),
            ("latency_ms", latency_ms.into()),
            ("tainted", tainted.into()),
            ("taint_reason", taint_reason.into()),
            ("sandbox", profile.to_dict()),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::{route::unquote, *};
    use crate::{
        auth::Scope,
        dbwrite::session_literal,
        routing::dispatch_cmd::tests::{app_with_every_field, shipped},
        server::registries::ConvKey,
    };
    use axum::{extract::Request, http::header::CONTENT_TYPE, routing::post, Json};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        net::{TcpListener, UnixListener},
    };
    use tower::ServiceExt;

    const TOML: &str = r#"
        [ai]
        hitl_arbiter_fail = "open"
        hitl_arbiter_url = "http://127.0.0.1:1"
        [computer_use]
        require_approval = true
        approval_verbs = ["pc_type"]
        [agents]
        plain = {}
        trusted = {}
        [verbs]
        _defaults.section = "Test"
        look.cmd = "look {what=all}"
        restart = {cmd = "restart", tier = "destructive"}
        open_url = {cmd = "open {url!}", permission = "write"}
        pc_type = {cmd = "type {text!}", permission = "read"}
        danger = {cmd = "danger", permission = "write", sensitive = true}
        peek = {cmd = "peek", permission = "read", sensitive = true}
        cu_window_list.cmd = "windows"
        list_windows.cmd = "windows"
        size = {cmd = "{n!}", params = {n = {type = "integer"}, m = {default = 1}}}
    "#;

    type Seen = Arc<Mutex<Vec<String>>>;

    /// A broker and a database of the test's own, and what they were sent.
    struct Host {
        app: Arc<App>,
        asked: Seen,
        written: Seen,
        _folder: tempfile::TempDir,
    }

    impl Host {
        /// `answer` turns a command into the broker's reply, None for silence. The session "dirty" is tainted.
        async fn new(env: &[(&str, &str)], answer: fn(&str) -> Option<String>) -> Host {
            let folder = tempfile::tempdir().unwrap();
            let socket = folder.path().join("launcher.sock");
            let broker = UnixListener::bind(&socket).unwrap();
            let (asked, written) = (Seen::default(), Seen::default());
            let log = asked.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = broker.accept().await {
                    let log = log.clone();
                    tokio::spawn(async move {
                        let mut stream = BufReader::new(stream);
                        let mut line = String::new();
                        stream.read_line(&mut line).await.unwrap();
                        let cmd = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                        log.lock().unwrap().push(cmd.to_owned());
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        match answer(cmd) {
                            Some(reply) => drop(stream.write_all(reply.as_bytes()).await),
                            None => std::future::pending().await,
                        }
                    });
                }
            });
            let log = written.clone();
            let sql = move |body: String| async move {
                let rows = if body.contains("FROM tool_call") && body.contains("session = dirty") {
                    json!([{"tool": "crawl", "taint_reason": "crawl_external"}])
                } else {
                    json!([])
                };
                log.lock().unwrap().push(body);
                Json(json!([{ "result": rows }]))
            };
            let database = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", database.local_addr().unwrap());
            let routes = axum::Router::new().route("/sql", post(sql));
            tokio::spawn(async move { axum::serve(database, routes).await });
            let mut all = vec![
                ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
                ("MIOS_DB_URL", &url),
                ("MIOS_PGVECTOR_ENABLE", "false"),
            ];
            all.extend(env);
            Host {
                app: app_with_every_field(TOML, &all),
                asked,
                written,
                _folder: folder,
            }
        }

        async fn call(&self, tool: &str, args: Value, session: Option<&str>) -> Value {
            dispatch_mios_verb(&self.app, tool, &args, session)
                .await
                .unwrap()
        }

        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }

        /// Waits until a statement with all these texts was sent to the database.
        async fn wrote(&self, texts: &[&str]) {
            for _ in 0..200 {
                let sent = self.written.lock().unwrap().clone();
                if sent.iter().any(|sql| texts.iter().all(|t| sql.contains(t))) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{texts:?} not in {:#?}", self.written.lock().unwrap());
        }
    }

    fn fine(cmd: &str) -> Option<String> {
        Some(json!({"stdout": cmd, "stderr": "", "exit_code": 0}).to_string())
    }

    /// The commands of the image's verbs, and that a hostile argument stays one word of them.
    #[test]
    fn the_shipped_verbs_build_the_declared_commands() {
        let app = app_with_every_field(&shipped("usr/share/mios/mios.toml"), &[]);
        let search = |words: &str| Some(format!("mios-web-search -n 5 --fanout 2 '{words}'"));
        let launch = |name: &str| {
            let set = "MIOS_EXECUTION_SESSION='' MIOS_LAUNCH_POSITION=default";
            Some(format!("{set} mios-launch {name}"))
        };
        let is = |command: &str| Some(command.to_owned());
        let edit = |content: &str, command: &str| {
            Some(format!(
                "echo {content} | base64 -d | mios-text-edit {command} --content -"
            ))
        };
        let rows = [
            (
                "web_search",
                json!({"query": "hello world"}),
                search("hello world"),
            ),
            (
                "web_search",
                json!({"query": "a; rm -rf /"}),
                search("a; rm -rf /"),
            ),
            (
                "web_search",
                json!({"query": "$(id) `id` && reboot"}),
                search("$(id) `id` && reboot"),
            ),
            (
                "open_url",
                json!({"url": "https://x.test"}),
                is("mios-open-url https://x.test"),
            ),
            (
                "open_url",
                json!({"url": "$(id)"}),
                is("mios-open-url '$(id)'"),
            ),
            (
                "pc_key",
                json!({"key": "Enter"}),
                is("mios-pc-control key Enter"),
            ),
            (
                "pc_key",
                json!({"key": "Ctrl+S"}),
                is("mios-pc-control key-combo Ctrl+S"),
            ),
            (
                "pc_key",
                json!({"key": "; id"}),
                is("mios-pc-control key '; id'"),
            ),
            (
                "pc_click",
                json!({"x": 10, "y": 20, "button": "right"}),
                is("mios-pc-control click 10 20 right"),
            ),
            (
                "pc_click",
                json!({"x": 1, "y": 2, "button": "evil;id"}),
                is("mios-pc-control click 1 2 left"),
            ),
            (
                "text_insert",
                json!({"path": "p", "line": 3, "content": "c"}),
                edit("Yw==", "insert p --line 3"),
            ),
            (
                "text_create",
                json!({"path": "a;b", "content": "x"}),
                edit("eA==", "create 'a;b'"),
            ),
            ("pkg", json!({"action": "bogus"}), None),
            (
                "pkg",
                json!({"action": "search", "backend": "apt", "query": "x"}),
                None,
            ),
            (
                "pkg",
                json!({"action": "search", "backend": "flatpak", "query": "`id`"}),
                is("mios-flatpak search '`id`' -n 10"),
            ),
            ("open_app", json!({"name": "mios-apps"}), None),
            (
                "open_app",
                json!({"name": "epiphany; id"}),
                launch("'epiphany; id'"),
            ),
            ("open_app", json!({"name": "$(id)"}), launch("'$(id)'")),
            (
                "open_app",
                json!({"name": "/usr/bin/foo.desktop"}),
                launch("foo"),
            ),
            (
                "window_op",
                json!({"op": "resize", "width": 0, "height": 5}),
                None,
            ),
            ("powershell_run", json!({"script": ""}), None),
            ("system_status", json!({}), is("mios-system-status")),
            ("no_such_verb", json!({}), None),
            ("no_such_verb;id", json!({}), None),
        ];
        for (tool, args, wanted) in &rows {
            let command = build_dispatch_cmd(&app, tool, &mut args.clone());
            assert_eq!(command.as_ref(), Ok(wanted), "{tool} {args}");
        }
        // Every case the configuration declares is among them, refused or not as it says.
        let declared = &app.test_toml().unwrap()["tests"]["dispatch_golden"]["case"];
        let declared = declared.as_array().unwrap();
        assert!(!declared.is_empty());
        for case in declared {
            let same = |row: &&(&str, Value, _)| case["verb"] == row.0 && case["args"] == row.1;
            let row = rows.iter().find(same);
            let (.., wanted) = row.unwrap_or_else(|| panic!("no row for {case}"));
            assert_eq!(wanted.is_none(), case["reject"] == true, "{case}");
        }
    }

    #[test]
    fn names_and_keys_are_read_as_the_python_reads_them() {
        for (given, wanted) in [
            ("open_url(url='x')", "open_url"),
            (" `web_search` ", "web_search"),
            ("a(b\nc(d)", "a(b\nc"),
            ("a(b)\n", "a"),
            ("f(x)y", "f(x)y"),
            ("\"x(1)\"", "x(1)"),
            ("", ""),
            ("'tool'", "tool"),
            ("tool(a(b))", "tool"),
            ("tool(a\nb)", "tool(a\nb)"),
            ("tool(a)\nsecond(b)", "tool(a)\nsecond"),
            ("tool(()\r\n", "tool"),
        ] {
            assert_eq!(normalize_tool_name(given), wanted, "{given:?}");
        }
        assert_eq!(unquote("Pat%20Ex%C3%A9%zz%4"), "Pat Exé%zz%4");
    }

    #[tokio::test]
    async fn the_brokers_receipt_is_the_result() {
        let host = Host::new(&[("MIOS_BROKER_TIMEOUT_S", "0.3")], |cmd| {
            let long = "x".repeat(1_048_577);
            Some(match cmd {
                "look all" => json!({
                    "stdout": "é".repeat(7000), "stderr": "why", "exit_code": 126,
                    "operator_context": {"id": "i", "session_id": 4, "other": "o", "backend": "b"},
                })
                .to_string(),
                "look text" => "no JSON".into(),
                "look nothing" => String::new(),
                "look silent" => return None,
                "windows" => json!({"stdout": "y".repeat(7000), "exit_code": 0}).to_string(),
                _ => json!({"stdout": long, "exit_code": 0}).to_string(),
            })
        })
        .await;
        let result = host.call("look(what='x')", json!({}), None).await;
        let keys: Vec<_> = result.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "success",
                "tool",
                "args",
                "output",
                "stderr",
                "operator_context",
                "exit_code",
                "latency_ms",
                "tainted",
                "taint_reason",
                "sandbox"
            ]
        );
        assert_eq!(result["output"], "é".repeat(6000));
        assert_eq!(
            result["operator_context"],
            json!({"id": "i", "backend": "b"})
        );
        assert_eq!(
            (&result["success"], &result["exit_code"], &result["stderr"]),
            (&json!(false), &json!(126), &json!("why"))
        );
        for (what, why) in [
            ("text", "no JSON"),
            ("nothing", "broker: empty response"),
            ("silent", "broker: empty response"),
        ] {
            let result = host.call("look", json!({ "what": what }), None).await;
            assert_eq!(
                (&result["stderr"], &result["exit_code"]),
                (&json!(why), &json!(-1))
            );
        }
        let windows = host.call("cu_window_list", json!({}), None).await;
        assert_eq!(windows["output"], "y".repeat(7000));
        assert_eq!(host.asked().len(), 5);
        let refused = host.call("size", json!({"m": 2}), None).await;
        let why = py::str(&refused["stderr"]);
        assert!(why.starts_with(
            "verb 'size' known but dispatch rejected: args=['m'] required=['n'] (check arg names;"
        ));
        // What is left of a whole number beyond 64 bits, for the call and for a step of a desktop task.
        for n in [
            json!(1.2345678901234568e20),
            json!({"a": [2f64.powi(63)]}),
            json!(-2f64.powi(63)),
        ] {
            let args = json!({"text": n, "n": n});
            let step = dispatch_mios_verb_inner(&host.app, "size", &args, None);
            for result in [
                host.call("pc_type", args.clone(), None).await,
                step.await.unwrap(),
            ] {
                assert_eq!(
                    (&result["exit_code"], &result["hitl_blocked"]),
                    (&json!(126), &Value::Null)
                );
                assert!(py::str(&result["stderr"]).contains(INEXACT), "{result}");
            }
        }
        let exact = json!([u64::MAX, i64::MIN, 9.2e18, "123456789012345678901"]);
        assert!(!has_inexact_number(&exact));
        let unknown = host.call("zz", json!({}), None).await;
        assert!(py::str(&unknown["stderr"]).ends_with(
            "visible verbs: ['cu_window_list', 'danger', 'list_windows', 'look', 'open_url', \
             'pc_type', 'peek', 'restart', 'size']...)"
        ));
        assert_eq!(host.asked(), [""; 0]);
    }

    #[tokio::test]
    async fn arguments_that_could_not_be_read_reach_only_a_tool_without_any() {
        let host = Host::new(&[], fine).await;
        let ask = |tool| dispatch_mios_verb(&host.app, tool, &Value::Null, Some("s1"));
        let why = ask("look").await.unwrap_err();
        assert_eq!(why, "the arguments of the call are not a JSON object");
        assert_eq!(host.asked(), [""; 0]);
        assert_eq!(ask("peek").await.unwrap()["output"], "peek");
        let unknown = ask("nope").await.unwrap();
        assert!(py::str(&unknown["stderr"]).starts_with("unknown verb 'nope'"));
        ctx::scope(async {
            assert_eq!(ask("pc_type").await.unwrap()["hitl_blocked"], true);
            assert_eq!(ctx::get::<Proposal>().unwrap().args, json!({}));
        })
        .await;
    }

    #[tokio::test]
    async fn an_exit_code_is_never_capped() {
        let host = Host::new(&[], |cmd| {
            let code = cmd.strip_prefix("look ").unwrap_or_default();
            Some(format!(r#"{{"stdout": "", "exit_code": {code}}}"#))
        })
        .await;
        for (code, shown, success) in [
            ("18446744073709551615", json!(u64::MAX), false),
            // Python keeps the digits; a JSON value here has only the nearest float for them.
            ("99999999999999999999", json!(1e20), false),
            ("-0.5", json!(0), true),
            ("true", json!(1), false),
        ] {
            let result = host.call("look", json!({ "what": code }), None).await;
            assert_eq!(
                (&result["exit_code"], &result["success"]),
                (&shown, &json!(success)),
                "{code}"
            );
        }
    }

    #[tokio::test]
    async fn a_receipt_too_large_or_a_dead_broker_is_a_failure() {
        let host = Host::new(&[], |_| {
            Some(json!({"stdout": "x".repeat(1_048_577), "exit_code": 0}).to_string())
        })
        .await;
        let result = host.call("list_windows", json!({}), None).await;
        assert_eq!(
            (&result["output"], &result["exit_code"]),
            (&json!(""), &json!(1))
        );
        assert_eq!(result["success"], false);
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("gone");
        let path = socket.to_str().unwrap();
        let app = app_with_every_field(TOML, &[("MIOS_LAUNCHER_SOCK", path)]);
        let none = json!({});
        let ask = || dispatch_mios_verb_inner(&app, "look", &none, None);
        let missing = ask().await.unwrap();
        assert_eq!(
            missing["stderr"],
            format!("broker socket missing at {path}")
        );
        drop(UnixListener::bind(&socket).unwrap());
        let dead = ask().await.unwrap();
        assert_eq!(dead["stderr"], "broker: [Errno 111] Connection refused");
        assert_eq!(dead["taint_reason"], "");
    }

    #[tokio::test]
    async fn untrusted_content_stops_a_privileged_verb() {
        let added = "[security]\nfirewall_high_privilege_verbs = [\"open_url\"]\n";
        let mut host = Host::new(&[], fine).await;
        let env: Vec<_> = host.app.env().iter().collect();
        let env: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        host.app = app_with_every_field(&format!("{TOML}\n{added}"), &env);
        let args = json!({"url": "https://x.test"});
        let result = host.call("open_url", args.clone(), Some("dirty")).await;
        assert_eq!(
            result["stderr"],
            "firewall_block: open_url refused -- upstream taint: crawl:crawl_external"
        );
        assert_eq!(
            result["taint_reason"],
            "firewall_block:crawl:crawl_external"
        );
        assert!(host.asked().is_empty());
        host.wrote(&["firewall_block", "taint_chain"]).await;
        host.wrote(&["firewall_decision", "-> block"]).await;
        // Its own page taints the clean session it opens in.
        let result = host.call("open_url", args, Some("clean")).await;
        assert_eq!(result["taint_reason"], "external_open_url:https://x.test");
        assert_eq!(host.asked(), ["open https://x.test"]);
    }

    #[tokio::test]
    async fn the_injection_gates_hold_observe_or_let_an_approved_call_pass() {
        let ro2 = "MIOS_SECURITY_RULE_OF_TWO_MODE";
        let quarantine = "MIOS_SECURITY_QUARANTINE_MODE";
        for (env, tool, session, flag) in [
            (
                (ro2, "enforce"),
                "danger",
                Some("dirty"),
                "rule_of_two_blocked",
            ),
            ((ro2, "enforce"), "danger", Some("clean"), ""),
            ((ro2, "enforce"), "danger", None, ""),
            ((ro2, "enforce"), "peek", Some("dirty"), ""),
            (
                (quarantine, "enforce"),
                "peek",
                Some("dirty"),
                "quarantine_blocked",
            ),
            ((quarantine, "audit"), "peek", Some("dirty"), ""),
        ] {
            let host = Host::new(&[env], fine).await;
            let result = host.call(tool, json!({}), session).await;
            assert_eq!(
                result["success"],
                flag.is_empty(),
                "{env:?} {tool} {result}"
            );
            assert_eq!(host.asked().len(), usize::from(flag.is_empty()));
            if env.1 == "audit" {
                host.wrote(&["quarantine_audit", "quarantine audit: peek -- untrusted"])
                    .await;
            }
            if flag.is_empty() {
                continue;
            }
            assert_eq!(result[flag], true);
            host.wrote(&["CREATE pending_action", &pending_hash(tool, &json!({}))])
                .await;
            for (approved, passes) in [(tool, true), ("other", false)] {
                let hash = pending_hash(approved, &json!({}));
                let result = ctx::scope(async {
                    ctx::set(HitlApproved(hash));
                    host.call(tool, json!({}), session).await
                });
                assert_eq!(result.await["success"], passes, "{tool} {approved}");
            }
        }

        // The chat's own calls name no session: what its conversation read counts.
        for (mode, reader, reads, writer, held) in [
            ("enforce", "web", None, "web", true),
            ("audit", "web", None, "web", false),
            ("enforce", "web", None, "web#fork:x", true),
            ("enforce", "web#fork:x", None, "web", true),
            ("enforce", "web", None, "other", false),
            ("enforce", "", None, "", false),
            // A named session is noted in place of the conversation.
            ("enforce", "web", Some("s1"), "web", false),
            ("enforce", "other", Some("web"), "web", true),
            // Known from the database alone.
            ("enforce", "other", None, "dirty", true),
        ] {
            for (gate, event) in [(ro2, "rule_of_two"), (quarantine, "quarantine")] {
                let case = format!("{gate} {mode}: {reader:?} {reads:?} read, {writer:?} writes");
                let host = Host::new(&[(gate, mode)], fine).await;
                let result = ctx::scope(async {
                    ctx::set(ConvKey(reader.into()));
                    let page = json!({"url": "https://x.test"});
                    let page = host.call("open_url", page, reads).await;
                    assert_eq!(page["tainted"], true, "{case}");
                    ctx::set(ConvKey(writer.into()));
                    host.call("danger", json!({}), None).await
                })
                .await;
                assert_eq!(result["success"], !held, "{case}");
                assert_eq!(result[format!("{event}_blocked")] == true, held, "{case}");
                assert_eq!(host.asked().len(), 2 - usize::from(held), "{case}");
                if held {
                    let scope = format!("session = {};", session_literal(writer));
                    host.wrote(&["CREATE pending_action", &scope]).await;
                    host.wrote(&[&format!("{event}_block")]).await;
                } else if mode == "audit" {
                    host.wrote(&[&format!("{event}_audit")]).await;
                } else {
                    host.wrote(&["firewall_decision", "danger -> allow"]).await;
                    let written = host.written.lock().unwrap();
                    let recorded = written.iter().any(|sql| sql.contains(event));
                    assert!(!recorded, "{case}: {written:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_held_call_is_proposed_once_and_never_reaches_the_broker() {
        let host = Host::new(&[], fine).await;
        // The registry's loader does not keep this key, so the row is given it here.
        let registry = host.app.part::<AgentRegistry>();
        let mut agents = (*registry.all()).clone();
        agents.get_mut("trusted").unwrap()["privilege_group"] = "privileged".into();
        registry.replace(agents);
        ctx::scope(async {
            ctx::set(DispatchAgent(" plain ".into()));
            let result = host.call("restart", json!({"a": null}), None).await;
            assert_eq!(
                result,
                json!({"success": false, "output": "", "stderr": "ACL block: agent 'plain' lacks privilege to \
                       run destructive verb 'restart' without HITL approval.", "exit_code": 126, "hitl_blocked": true})
            );
            let typed = json!({"text": "hi"});
            let result = host.call("pc_type", typed.clone(), None).await;
            assert_eq!(result["hitl_blocked"], true);
            assert!(host.asked().is_empty());
            let first = Proposal {
                tool: "restart".into(),
                args: json!({}),
                action_hash: pending_hash("restart", &json!({})),
            };
            assert_eq!(ctx::get::<Proposal>(), Some(first));
            ctx::set(HitlApproved(pending_hash("pc_type", &typed)));
            assert_eq!(host.call("pc_type", typed.clone(), None).await["success"], true);
            ctx::set(Without("desktop".into()));
            let result = host.call("pc_type", typed, None).await;
            assert_eq!((&result["exit_code"], &result["output"]), (&json!(126), &json!("")));
            ctx::set(DispatchAgent("trusted".into()));
            assert_eq!(host.call("restart", json!({}), None).await["success"], true);
        })
        .await;
        assert_eq!(host.asked(), ["type hi", "restart"]);
        host.wrote(&["acl_decision", "calling restart: allow"])
            .await;
    }

    #[tokio::test]
    async fn identical_calls_share_one_run() {
        let host = Host::new(&[], fine).await;
        let (one, two) = (json!({"what": "a", "n": 1}), json!({"n": 1, "what": "a"}));
        let (first, second, other) = tokio::join!(
            host.call("look", one.clone(), None),
            host.call("look", two.clone(), None),
            host.call("look", json!({"what": "b"}), None),
        );
        assert_eq!(
            (&first["deduped"], &second["deduped"]),
            (&json!(null), &json!(true))
        );
        assert_eq!(
            (&second["output"], &other["output"]),
            (&json!("look a"), &json!("look b"))
        );
        assert_eq!(host.asked().len(), 2);
        host.wrote(&["action_repeat_dedup"]).await;

        // The first caller gives up; the action it started is not run again for the second.
        let app = host.app.clone();
        let leader = tokio::spawn(async move {
            dispatch_mios_verb(&app, "look", &one, None).await.unwrap();
        });
        while host.asked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (result, ()) = tokio::join!(host.call("look", two, None), async {
            tokio::task::yield_now().await;
            leader.abort();
        });
        assert_eq!(
            (&result["success"], &result["deduped"]),
            (&json!(false), &json!(true))
        );
        assert_eq!(host.asked().len(), 1);
        assert!(host.app.part::<Dispatching>().calls().is_empty());
    }

    #[tokio::test]
    async fn a_search_about_news_is_dated_fresh_and_wide() {
        let app = app_with_every_field("", &[]);
        let month = py::head(&current_date_str(), 7).to_owned();
        ctx::scope(async {
            let run = |args: Value| {
                let mut args = args.as_object().cloned().unwrap();
                add_recency(&app, &mut args);
                Value::Object(args)
            };
            let asked = json!({"query": "news"});
            assert_eq!(run(asked.clone()), asked);
            ctx::set(RecencyCtx {
                time_range: "day".into(),
                fanout: 4,
            });
            assert_eq!(
                run(json!({"query": " news ", "fanout": "x"})),
                json!({"query": format!("news {month}"), "fanout": 4, "time_range": "day"})
            );
            let own =
                json!({"query": format!("news of {month}-01"), "time_range": "week", "fanout": 9});
            assert_eq!(run(own.clone()), own);
        })
        .await;
    }

    #[tokio::test]
    async fn a_replayed_turn_reaches_nothing_and_a_recorded_one_is_stored() {
        let host = Host::new(&[], fine).await;
        ctx::scope(async {
            ctx::set(RecordActive(true));
            host.call("look", json!({}), Some("s1")).await;
            host.wrote(&["CREATE session", "tool_io", "\"s1\"", "look all"])
                .await;
            host.asked();
            ctx::set(ReplayActive(true));
            let rows = vec![json!({"meta": {"output": "then", "success": false}})];
            ctx::set(ReplayToolQueue(crate::routing::chat::ReplayQueue::new(
                rows,
            )));
            assert_eq!(
                host.call("look", json!({}), None).await,
                json!({"success": false, "output": "then"})
            );
            let empty = host.call("look", json!({}), None).await;
            assert!(py::str(&empty["output"]).starts_with("(error: no recorded tool response"));
            assert!(host.asked().is_empty());
        })
        .await;
    }

    async fn send(
        app: &Arc<App>,
        body: &str,
        headers: &[(&str, &str)],
        from: Option<Scope>,
    ) -> (u16, String) {
        let mut request = Request::post("/v1/dispatch").header(CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request
            .body(axum::body::Body::from(body.to_owned()))
            .unwrap();
        if let Some(scope) = from {
            request.extensions_mut().insert(scope);
        }
        let response = router()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn the_route_answers_bad_requests_as_before() {
        let app = app_with_every_field(TOML, &[]);
        let missing =
            r#"{"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}"#;
        for (body, status, answer) in [
            ("", 422, missing),
            ("null", 422, missing),
            (
                "[1]",
                422,
                r#"{"detail":[{"type":"dict_type","loc":["body"],"msg":"Input should be a valid dictionary","input":[1]}]}"#,
            ),
            (
                r#"{"tool": " look ", "conversation": "a; b"}"#,
                400,
                r#"{"success":false,"tool":"look","args":{},"output":"","stderr":"look did not run: the conversation key may hold only letters, digits and . _ : - (at most 200).","exit_code":126,"latency_ms":0}"#,
            ),
            (
                r#"{"tool": "pc_type", "args": {"text": 123456789012345678901}, "conversation": 123456789012345678901}"#,
                200,
                r#"{"success":false,"tool":"pc_type","args":{"text":1.2345678901234568e+20},"output":"","stderr":"pc_type did not run: a number in the arguments is too large to be passed on exactly; send it as text.","exit_code":126,"latency_ms":0}"#,
            ),
        ] {
            assert_eq!(
                send(&app, body, &[], None).await,
                (status, answer.to_owned())
            );
        }
        let (status, answer) = send(&app, "{\"a\":\n nope}", &[], None).await;
        assert_eq!(status, 422);
        assert!(answer.starts_with(r#"{"detail":[{"type":"json_invalid","loc":["body","#));
        assert_eq!(send(&app, "\u{feff}null", &[], None).await.1, missing);
        let (_, answer) = send(&app, r#"{"tool": "é",}"#, &[], None).await;
        assert!(answer.contains(r#""loc":["body",12]"#), "{answer}");
        assert!(answer.contains("Illegal trailing comma before end of object"));
        // What no `Value` holds is refused only where it would be read.
        let deep = "[".repeat(200) + &"]".repeat(200);
        for odd in ["NaN", "1e400", r#""\ud800""#, &deep] {
            let body = format!(r#"{{"tool": "x", "conversation": "a b", "more": {odd}}}"#);
            assert_eq!(send(&app, &body, &[], None).await.0, 400, "{body}");
        }
        for (tool, named) in [
            ("NaN", "nan"),
            ("[NaN]", "[nan]"),
            (r#"{"a": -1e400}"#, "{'a': -inf}"),
            ("123456789012345678901", "123456789012345678901"),
        ] {
            let (status, answer) = send(&app, &format!(r#"{{"tool": {tool}}}"#), &[], None).await;
            assert_eq!(status, 200, "{answer}");
            assert!(answer.contains(&format!(r#""tool":"{named}""#)), "{answer}");
        }
        for odd in [r#""\ud800""#, "[NaN]", r#"{"a": 1e400}"#] {
            let body = format!(r#"{{"tool": "x", "conversation": {odd}}}"#);
            assert_eq!(send(&app, &body, &[], None).await.0, 400, "{body}");
        }
        for odd in [
            r#"{"tool": "x", "args": {"a": NaN}}"#,
            r#"{"tool": "\ud800"}"#,
            r#"{"tool": "x", "args": {"a": ["\ud800"]}}"#,
            "[NaN]",
        ] {
            assert_eq!(send(&app, odd, &[], None).await.0, 422, "{odd}");
        }
        let odd = r#"{"tool": "size", "args": [1], "session_id": "s; DROP"}"#;
        assert_eq!(send(&app, odd, &[], None).await.0, 400);
    }

    #[tokio::test]
    async fn a_front_end_names_its_person_and_the_chat_carries_the_taint() {
        let host = Host::new(&[], fine).await;
        let body =
            r#"{"tool": "open_url", "args": {"url": "https://x.test"}, "conversation": "owui:c1"}"#;
        let (status, answer) = send(&host.app, body, &[], Some(Scope::default())).await;
        assert_eq!(
            status, 403,
            "a caller nobody can prove, for nobody: {answer}"
        );
        assert!(host.asked().is_empty());
        let person = [("x-openwebui-user-name", "Pat%20Example")];
        let (status, answer) = send(&host.app, body, &person, Some(Scope::default())).await;
        assert_eq!(status, 200, "{answer}");
        let result: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(result["output"], "open https://x.test");
        host.wrote(&["CREATE tool_call", "tainted = true", "session = owui:c1"])
            .await;
        let desktop = r#"{"tool": "pc_type", "args": {"text": "x"}}"#;
        // What the gate read from the headers stays, whatever the first of them says.
        let headers = [person[0], ("mios-without", "x")];
        let (_, answer) = ctx::scope(async {
            ctx::set(Without("desktop".into()));
            send(&host.app, desktop, &headers, Some(Scope::default())).await
        })
        .await;
        assert!(answer.contains("but not operate the desktop"), "{answer}");
        // Only the gate reads the header.
        let headers = [person[0], headers[1], ("mios-without", "")];
        let (_, answer) = send(&host.app, desktop, &headers, Some(Scope::default())).await;
        assert!(!answer.contains("but not operate the desktop"), "{answer}");
    }
}
