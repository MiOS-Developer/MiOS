// AI-hint: One bounded call to another agent: admission, token budgets, failover, KV-slot paging and round-robin decoding.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/agent_call.py, src/mios-rs/mios-agent-pipe/src/streaming.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
mod kv;
#[cfg(test)]
pub(crate) mod tests;

pub use kv::KvResident;

use crate::{
    access::{
        authn::{apply_outbound_auth, apply_priority_body, load_backend_key},
        policy::DispatchAgent,
    },
    app::{App, Part},
    context::tokenize::{count_messages, count_text},
    ctx,
    dispatch::Without,
    http::{self, Timeout},
    kernel::{
        config::{dispatch_num, env_set, env_str, hostport, toml_section, Config},
        httpclient,
    },
    lifecycle::verity::recover_final_answer,
    observability::cost::{CostLedger, CostModel},
    py,
    routing::{
        agentreg::AgentRegistry,
        endpoints::endpoint_is_llamacpp,
        secondary_loop::{v1_secondary_tool_loop, LoopEnd, ToolLoop},
        sse::{collect_chat_stream, visible_thinking_payload, EventSink},
        toolexec::unfinished_tool_text,
        turn::{strip_think_tags, NodeLive},
        web_research::{harvest_sub_sources, src_turn_key},
    },
    scheduler::{
        admission::priority_gate,
        preempt::{decide, Action, PreemptScheduler, Quantum},
        sched::{agent_offload_engine, lane_sem_key, Permit, PriorityGate},
        vram::{dispatch_priority, model_active, ActiveModel},
    },
    server::{
        enrich::{
            current_trace_id, hop_via_headers, is_remote_endpoint, should_health_probe,
            SRC_TURN_HEADER,
        },
        registries::{agent_binding, conv_key, is_slow_lane_ep, opt_int_mb, strip_agent_chrome},
    },
    streaming::{StreamEvent, StreamSink, StreamTag},
    vram_scheduler::{admit, endpoint_sem, lane_sem},
};
use futures_util::{
    future::{BoxFuture, Shared},
    FutureExt,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;

/// Marks a request to a helper agent that has tools of its own: it may not write.
const READ_ONLY: (&str, &str) = ("X-MiOS-Read-Only", "1");
/// How far back the token budgets look.
const BUDGET_WINDOW: Duration = Duration::from_secs(3600);
const MAX_FAILOVERS: usize = 3;

type Headers = Vec<(String, String)>;

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `_autonomous_var`: the turn was started by a schedule or rule, not a person. Unset means false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Autonomous(pub bool);

/// `_autonomous_source_var`: which schedule or rule started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomousSource(pub Option<String>);

/// server.py's `_kv_fork_parent_var`: the conversation whose KV cache a parallel node may fork. Unset or empty means none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvForkParent(pub String);

// ---- settings and state ------------------------------------------------------------------------

struct Knobs {
    probed: Timeout,
    tool_loop: bool,
    predict_cap: i64,
    predict_cap_slow: i64,
    kv_paging: bool,
    kv_timeout_s: f64,
    kv_fork: bool,
    kv_slots_dir: String,
    /// Round-robin decoding is on, and so is the priority queue that gives it a meaning.
    rr: bool,
    rr_quantum_s: f64,
    rr_slice_tokens: i64,
    rr_slice_timeout_s: f64,
    cost: bool,
}

impl Part for Knobs {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let word = |table: &Value, env: &str, key: &str, default: &str| {
            env_set(app, env)
                .or_else(|| table.get(key).map(py::str))
                .unwrap_or_else(|| default.to_owned())
                .trim()
                .to_lowercase()
        };
        let off = |text: &str| matches!(text, "false" | "0" | "no" | "off");
        let switch = |table: &Value, env: &str, key: &str| {
            let text = word(table, env, key, "false");
            !text.is_empty() && !off(&text)
        };
        let seconds = |env: &str, default: f64| {
            env_set(app, env)
                .and_then(|text| py::float(&Value::String(text)))
                .unwrap_or(default)
        };
        let dispatch = &config.dispatch;
        let queue = word(
            dispatch,
            "MIOS_PRIORITY_QUEUE",
            "priority_queue_enable",
            "true",
        );
        Knobs {
            probed: Timeout {
                connect: Some(seconds("MIOS_AGENT_HEALTHGATE_CONNECT_S", 6.0)),
                read: Some(seconds("MIOS_AGENT_HEALTHGATE_READ_S", 120.0)),
            },
            tool_loop: !matches!(
                env_str(app, "MIOS_SECONDARY_TOOL_LOOP", "true")
                    .to_lowercase()
                    .as_str(),
                "false" | "0" | "no"
            ),
            predict_cap: dispatch_num(app, "MIOS_LLM_NUM_PREDICT_CAP", "llm_num_predict_cap", 2048),
            predict_cap_slow: dispatch_num(
                app,
                "MIOS_LLM_NUM_PREDICT_CAP_CPU",
                "llm_num_predict_cap_cpu",
                512,
            ),
            kv_paging: config.kv_slot_persist
                && !off(&word(
                    dispatch,
                    "MIOS_KV_PAGING",
                    "kv_paging_enable",
                    "true",
                )),
            kv_timeout_s: dispatch_num(app, "MIOS_KV_PAGING_TIMEOUT", "kv_paging_timeout", 12.0),
            kv_fork: switch(dispatch, "MIOS_KV_FORK", "kv_fork_enable"),
            kv_slots_dir: env_set(app, "MIOS_KV_SLOTS_DIR")
                .unwrap_or_else(|| py::str_or_empty(&dispatch["kv_slots_dir"]))
                .trim()
                .to_owned(),
            rr: switch(dispatch, "MIOS_RR_ENABLE", "rr_enable")
                && matches!(queue.as_str(), "1" | "true" | "yes"),
            rr_quantum_s: dispatch_num(app, "MIOS_RR_QUANTUM_S", "rr_quantum_s", 8.0),
            rr_slice_tokens: dispatch_num(app, "MIOS_RR_SLICE_TOKENS", "rr_slice_tokens", 512),
            rr_slice_timeout_s: dispatch_num(
                app,
                "MIOS_RR_SLICE_TIMEOUT_S",
                "rr_slice_timeout_s",
                120.0,
            ),
            cost: switch(
                &toml_section(app, "cost"),
                "MIOS_COST_ACCOUNTING_ENABLE",
                "enable",
            ),
        }
    }
}

/// `[budget].<key>` as it is now.
fn budget(app: &App, key: &str, default: i64) -> i64 {
    toml_section(app, "budget")
        .get(key)
        .and_then(py::int)
        .unwrap_or(default)
}

/// `[ai.host_thresholds].<key>` as it is now.
fn threshold(app: &App, key: &str) -> Option<Value> {
    toml_section(app, "ai")["host_thresholds"].get(key).cloned()
}

/// Tokens used lately, by conversation or by the source of autonomous work.
#[derive(Default)]
struct Spent(Mutex<HashMap<String, VecDeque<(Instant, i64)>>>);

impl Spent {
    fn total(&self, key: &str) -> i64 {
        let mut held = lock(&self.0);
        let Some(uses) = held.get_mut(key) else {
            return 0;
        };
        while uses
            .front()
            .is_some_and(|(at, _)| at.elapsed() > BUDGET_WINDOW)
        {
            uses.pop_front();
        }
        uses.iter().map(|(_, tokens)| tokens).sum()
    }

    fn add(&self, key: &str, tokens: i64) {
        lock(&self.0)
            .entry(key.to_owned())
            .or_default()
            .push_back((Instant::now(), tokens));
    }
}

type Answer = Result<(String, String), String>;

struct InFlight {
    answer: Shared<BoxFuture<'static, Answer>>,
    subscribers: usize,
}

#[derive(Default)]
struct Calls {
    in_flight: Mutex<HashMap<String, InFlight>>,
    /// Held while a call looks at the host and joins the queue of its lane.
    entering: tokio::sync::Mutex<()>,
    sessions: Spent,
    autonomous: Spent,
}

impl Part for Calls {
    fn build(_app: &App) -> Self {
        Calls::default()
    }
}

/// One caller's share of a call in flight; when the last one goes, the call is cancelled.
struct Subscriber {
    calls: Arc<Calls>,
    key: String,
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        let last = {
            let mut calls = lock(&self.calls.in_flight);
            match calls.get_mut(&self.key) {
                Some(call) if call.subscribers > 1 => {
                    call.subscribers -= 1;
                    None
                }
                _ => calls.remove(&self.key),
            }
        };
        // Outside the lock: ending the call may drop other subscribers.
        drop(last);
    }
}

/// `_dispatch_depth_var` of agent_call.py: calls made from inside a call's own tool loop.
#[derive(Clone, Copy)]
struct CallDepth(i64);

// ---- small helpers -----------------------------------------------------------------------------

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The first choice of a completion, null when it has none.
fn first_choice(reply: &Value) -> Result<&Value, String> {
    let choices = &reply["choices"];
    let message = &choices[0]["message"];
    let valid = reply.is_object()
        && (choices[0].is_object() || !py::truthy(choices))
        && (message.is_object() || !py::truthy(message));
    valid
        .then_some(&choices[0])
        .ok_or_else(|| "the reply is not a chat completion".to_owned())
}

/// `str(first or second or "")`
fn text_of(first: &str, second: &Value) -> String {
    match first {
        "" => py::str_or_empty(second),
        first => first.to_owned(),
    }
}

fn set_header(headers: &mut Headers, name: &str, value: impl Into<String>) {
    headers.retain(|(have, _)| !have.eq_ignore_ascii_case(name));
    headers.push((name.to_owned(), value.into()));
}

fn read_only(headers: &[(String, String)]) -> Headers {
    let mut headers = headers.to_vec();
    set_header(&mut headers, READ_ONLY.0, READ_ONLY.1);
    headers
}

/// The credential, turn, recursion and trace headers of a request to `ep`.
/// Where a helper agent is reached: nowhere, when this caller may not have everything done for it and the agent is
/// Hermes. Hermes has MiOS tools of its own and never hears of the limit.
fn helper_binding(app: &Arc<App>, cfg: &Value, engine: Option<&str>) -> (String, String) {
    let (ep, model) = agent_binding(app, cfg, engine);
    let limited = ctx::get::<Without>().is_some_and(|without| !without.0.is_empty());
    if limited && hostport(&ep) == app.part::<Config>().hermes_worker_hostport {
        return (String::new(), model);
    }
    (ep, model)
}

fn outgoing_headers(app: &Arc<App>, headers: &[(String, String)], ep: &str) -> Headers {
    let mut headers = headers.to_vec();
    apply_outbound_auth(app, &mut headers, ep);
    let turn = src_turn_key();
    if !turn.is_empty() {
        set_header(&mut headers, SRC_TURN_HEADER, turn);
    }
    for (name, value) in hop_via_headers(app) {
        set_header(&mut headers, &name, value);
    }
    let trace = current_trace_id();
    if !trace.is_empty() {
        set_header(&mut headers, "X-MiOS-Trace", trace);
    }
    headers
}

/// A health-gated agent gets the short limits; any other may take as long as it needs.
fn call_timeout(app: &Arc<App>, cfg: &Value) -> Timeout {
    if should_health_probe(cfg) {
        return app.part::<Knobs>().probed;
    }
    Timeout {
        connect: None,
        read: None,
    }
}

/// The request to forward, without this service's own fields and with a limit on its length. A slow lane gets
/// a much lower one, so that a runaway answer cannot hold it for minutes.
fn outgoing_body(
    app: &Arc<App>,
    body: &Value,
    ep: &str,
    stream: bool,
) -> Result<Map<String, Value>, String> {
    let mut out = body.as_object().cloned().unwrap_or_default();
    out.insert("stream".into(), stream.into());
    let options = out.shift_remove("options").unwrap_or_default();
    for key in ["_allow_write", "_keep_thinking", "num_ctx", "think"] {
        out.shift_remove(key);
    }
    if !out.get("max_tokens").is_some_and(py::truthy) {
        let wanted = &options["num_predict"];
        let limit = if py::truthy(wanted) {
            py::int(wanted).ok_or("num_predict is not a number")?
        } else if is_slow_lane_ep(app, ep) {
            app.part::<Knobs>().predict_cap_slow
        } else {
            app.part::<Knobs>().predict_cap
        };
        out.insert("max_tokens".into(), limit.into());
    }
    Ok(out)
}

/// Keep the system messages and the last four others.
fn trim_history(body: &mut Value) {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return;
    };
    if messages.len() <= 5 {
        return;
    }
    let (mut kept, others): (Vec<_>, Vec<_>) = messages
        .iter()
        .filter(|message| message.is_object())
        .cloned()
        .partition(|message| matches!(message["role"].as_str(), Some("system" | "developer")));
    kept.extend_from_slice(&others[others.len().saturating_sub(4)..]);
    body["messages"] = kept.into();
}

/// Take a health-gated agent out of routing until it is probed again.
fn trip_breaker(app: &Arc<App>, name: &str, cfg: &Value) {
    if !name.is_empty() && should_health_probe(cfg) {
        app.part::<NodeLive>().mark(name, false);
    }
}

// ---- the host's own load -----------------------------------------------------------------------

/// Total and busy processor time when it was last read.
#[derive(Default)]
struct CpuTimes(Mutex<Option<(u64, u64)>>);

impl Part for CpuTimes {
    fn build(_app: &App) -> Self {
        CpuTimes::default()
    }
}

fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    // user nice system idle iowait irq softirq steal; the guest times after them are part of user and nice
    let times: Vec<u64> = line
        .split_whitespace()
        .take(8)
        .map_while(|ticks| ticks.parse().ok())
        .collect();
    let total: u64 = times.iter().sum();
    Some((total, total - times.get(3)? - times.get(4)?))
}

/// Percent busy since the last call; 0 the first time.
fn cpu_load(app: &Arc<App>) -> f64 {
    let Some(now) = std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|stat| cpu_times(&stat))
    else {
        return 0.0;
    };
    match lock(&app.part::<CpuTimes>().0).replace(now) {
        Some(then) if now.0 > then.0 => {
            now.1.saturating_sub(then.1) as f64 * 100.0 / (now.0 - then.0) as f64
        }
        _ => 0.0,
    }
}

/// Percent of the graphics memory in use; 0 when it cannot be read or there is more than one card.
async fn gpu_vram_usage(app: &Arc<App>) -> f64 {
    let mut command = tokio::process::Command::new("nvidia-smi");
    command
        .args([
            "--query-gpu=memory.used,memory.total",
            "--format=csv,nounits,noheader",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = app.env().get("PATH") {
        command.env("PATH", path);
    }
    let Ok(Ok(said)) = tokio::time::timeout(Duration::from_secs(3), command.output()).await else {
        return 0.0;
    };
    let said_text = String::from_utf8_lossy(&said.stdout);
    let numbers: Vec<f64> = said_text
        .split(',')
        .map_while(|number| number.trim().parse().ok())
        .collect();
    match numbers[..] {
        [used, total] if said.status.success() && total > 0.0 => used / total * 100.0,
        _ => 0.0,
    }
}

/// Whether a call to the heavy lane should be admitted as a light one because the host is under pressure.
async fn over_host_limits(app: &Arc<App>, name: &str) -> bool {
    let limit = |key: &str, default: f64| {
        threshold(app, key)
            .as_ref()
            .and_then(py::float)
            .unwrap_or(default)
    };
    let (cpu, vram) = (cpu_load(app), gpu_vram_usage(app).await);
    let (max_cpu, max_vram) = (
        limit("max_cpu_percent", 85.0),
        limit("max_vram_percent", 90.0),
    );
    let over = cpu > max_cpu || vram > max_vram;
    if over {
        crate::info!(
            "Host pressure exceeded (CPU: {cpu:.1}% > {max_cpu:.1}% or VRAM: {vram:.1}% > {max_vram:.1}%). Degrading heavy dispatch {name} to light lane."
        );
    }
    over
}

// ---- one call, waited for ----------------------------------------------------------------------

/// `(name, text)` of the agent that answered, which is another one after failover; the text is empty when none did
/// or the call was shed. Equal calls in flight share one request. Err when the dispatch depth is used up.
pub fn call_agent_complete<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    prefer_cpu: bool,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move {
        // The scope takes the place of resetting the depth.
        ctx::scope(join_or_start(app, name, cfg, body, headers, prefer_cpu)).await
    })
}

async fn join_or_start(
    app: &Arc<App>,
    name: &str,
    cfg: &Value,
    body: &Value,
    headers: &[(String, String)],
    prefer_cpu: bool,
) -> Answer {
    let depth = ctx::get::<CallDepth>().map_or(0, |depth| depth.0);
    let max_depth = budget(app, "max_dispatch_depth", 5);
    if depth >= max_depth {
        crate::warning!("Max dispatch depth exceeded ({depth} >= {max_depth}) for agent {name}");
        return Err(format!("Max dispatch depth exceeded ({depth}/{max_depth})"));
    }
    ctx::set(CallDepth(depth + 1));

    let calls = app.part::<Calls>();
    let mut body = body.clone();
    let session = conv_key();
    let session_limit = budget(app, "conversation_token_ceil", 2_000_000);
    if !session.is_empty() && session_limit > 0 {
        let used = calls.sessions.total(&session);
        if used > session_limit {
            crate::warning!("Conversation token budget exceeded ({used} > {session_limit}) for session {session}. Trimming history.");
            trim_history(&mut body);
        }
    }
    let autonomous = ctx::get::<Autonomous>().is_some_and(|on| on.0);
    let origin = ctx::get::<AutonomousSource>().and_then(|source| source.0);
    let source = autonomous.then(|| {
        origin
            .clone()
            .filter(|source| !source.is_empty())
            .unwrap_or_else(|| "autonomous".to_owned())
    });
    if let Some(source) = &source {
        let limit = budget(app, "autonomous_token_ceil", 400_000);
        let used = calls.autonomous.total(source);
        if limit > 0 && used > limit {
            crate::warning!("Autonomous source {source} token budget exceeded ({used} > {limit}). Trimming history.");
            trim_history(&mut body);
        }
    }

    // One call at a time looks at the host and joins the queue of its lane: the first asked is the first served.
    let entering = calls.entering.lock().await;
    let mut engine = prefer_cpu.then(|| agent_offload_engine(app, cfg)).flatten();
    let (mut ep, mut model) = agent_binding(app, cfg, engine.as_deref());
    let big_model =
        threshold(app, "big_ram_model").map_or("mios-heavy".to_owned(), |v| py::str(&v));
    let heavy_port = format!(":{}", env_str(app, "MIOS_PORTS_LLM_HEAVY", "8520"));
    let heavy = model == big_model
        || matches!(engine.as_deref(), Some("vllm" | "sglang"))
        || ep.contains(&heavy_port);
    if heavy && over_host_limits(app, name).await {
        engine = Some("cpu".to_owned());
        (ep, model) = agent_binding(app, cfg, engine.as_deref());
        if model.is_empty() {
            model = threshold(app, "small_ram_model")
                .map_or("granite4.1:8b".to_owned(), |v| py::str(&v));
        }
    }

    let request = json!({
        "endpoint": ep, "agent": name, "model": model, "body": body, "headers": headers,
        "session": session, "autonomous_source": origin,
    });
    let key = format!(
        "{:x}",
        Sha256::digest(py::json(&request).compact(true, true))
    );
    let lane = engine.clone().unwrap_or_else(|| lane_sem_key(app, cfg));
    let job = Job {
        app: app.clone(),
        name: name.to_owned(),
        cfg: cfg.clone(),
        body,
        headers: headers.to_vec(),
        prefer_cpu,
        engine,
        ep,
        model,
        lane,
        priority: if autonomous {
            -100.0
        } else {
            dispatch_priority(app, cfg)
        },
        session,
        source,
    };
    let answer = {
        let joined = lock(&calls.in_flight).get_mut(&key).map(|call| {
            call.subscribers += 1;
            call.answer.clone()
        });
        joined.unwrap_or_else(|| {
            let task = ctx::spawn_in_order(job.run());
            let answer = async move { task.await.unwrap_or_else(|why| Err(why.to_string())) }
                .boxed()
                .shared();
            let call = InFlight {
                answer: answer.clone(),
                subscribers: 1,
            };
            lock(&calls.in_flight).insert(key.clone(), call);
            answer
        })
    };
    let _subscriber = Subscriber {
        calls: calls.clone(),
        key,
    };
    drop(entering);
    answer.await
}

/// A call as its own task runs it, for everyone who asked for the same.
struct Job {
    app: Arc<App>,
    name: String,
    cfg: Value,
    body: Value,
    headers: Headers,
    prefer_cpu: bool,
    engine: Option<String>,
    ep: String,
    model: String,
    lane: String,
    priority: f64,
    session: String,
    /// Which schedule or rule pays for it, for an autonomous call.
    source: Option<String>,
}

impl Job {
    async fn run(self) -> Answer {
        let (name, text) = self.dispatch().await?;
        let tokens = count_messages(&self.app, list(&self.body["messages"]), None)
            + count_text(&self.app, &text);
        let calls = self.app.part::<Calls>();
        if !self.session.is_empty() {
            calls.sessions.add(&self.session, tokens);
        }
        if let Some(source) = &self.source {
            calls.autonomous.add(source, tokens);
        }
        Ok((name, text))
    }

    async fn dispatch(&self) -> Answer {
        let app = &self.app;
        let est_mb = opt_int_mb(&self.cfg["vram_mb"]);
        let admitted = admit(app, &self.ep, &self.model, self.priority, est_mb, false).await;
        if admitted.is_err() {
            crate::info!(
                "SLO shed: best_effort fan-out {} dropped under contention",
                self.name
            );
            return Ok((self.name.clone(), String::new()));
        }
        if self.round_robin() {
            let text = Decoding::new(self, est_mb).await?.run().await;
            return Ok((self.name.clone(), strip_agent_chrome(&text)));
        }
        // Always gate, then endpoint, then lane: another order could deadlock with round-robin decoding.
        let _turn = priority_gate(app, self.priority).await;
        let _endpoint = endpoint_sem(app, &self.ep).acquire().await;
        let _lane = lane_sem(app, &self.lane).acquire().await;
        let active = model_active(app, &self.ep, &self.model, est_mb).await;
        let started = Instant::now();
        let (name, text) = complete(
            app,
            &self.name,
            &self.cfg,
            &self.body,
            &self.headers,
            self.prefer_cpu,
            0,
        )
        .await;
        drop(active);
        self.record_cost(started, &text);
        Ok((name, strip_agent_chrome(&text)))
    }

    /// Slicing needs saved slots, and a plain completion: a tool loop cannot be cut in the middle.
    fn round_robin(&self) -> bool {
        self.app.part::<Knobs>().rr
            && !py::truthy(&self.body["tools"])
            && py::truthy(&self.body["messages"])
            && !self.ep.is_empty()
            && endpoint_is_llamacpp(&self.app, &self.ep, &self.cfg, self.engine.as_deref())
    }

    fn record_cost(&self, started: Instant, text: &str) {
        let app = &self.app;
        if !app.part::<Knobs>().cost {
            return;
        }
        app.part::<CostLedger>()
            .record(&app.part::<CostModel>().estimate(
                &lane_sem_key(app, &self.cfg),
                started.elapsed().as_secs_f64(),
                count_messages(app, list(&self.body["messages"]), None),
                count_text(app, text),
                is_remote_endpoint(&self.ep),
            ));
    }
}

enum Reply {
    /// Final, even when it is empty.
    Text(String),
    /// Why the next agent must be asked instead.
    Retry(String),
}

/// Ask this agent, then the ones named in its `failover_agents`.
fn complete<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    prefer_cpu: bool,
    failovers: usize,
) -> BoxFuture<'a, (String, String)> {
    Box::pin(async move {
        ctx::set(DispatchAgent(name.to_owned()));
        let headers = read_only(headers);
        let engine = prefer_cpu.then(|| agent_offload_engine(app, cfg)).flatten();
        let (ep, model) = helper_binding(app, cfg, engine.as_deref());
        let reason = if ep.is_empty() {
            "no endpoint".to_owned()
        } else {
            let lane = Lane {
                app,
                cfg,
                engine: engine.as_deref(),
                ep: &ep,
                model: &model,
            };
            match lane.ask(name, body, &headers).await {
                Ok(Reply::Text(text)) => return (name.to_owned(), text),
                Ok(Reply::Retry(reason)) => reason,
                Err(why) => {
                    crate::info!("fanout secondary {name} failed: {why}");
                    trip_breaker(app, name, cfg);
                    "exception".to_owned()
                }
            }
        };
        if failovers < MAX_FAILOVERS {
            for next in list(&cfg["failover_agents"])
                .iter()
                .filter_map(Value::as_str)
            {
                let agents = app.part::<AgentRegistry>().all();
                let Some(next_cfg) = agents.get(next).filter(|cfg| cfg.is_object()) else {
                    continue;
                };
                let (from, text) =
                    complete(app, next, next_cfg, body, &headers, false, failovers + 1).await;
                if !text.trim().is_empty() {
                    crate::info!("failover: {name} -> {next} ({reason}) ok");
                    return (from, text);
                }
            }
        }
        (name.to_owned(), String::new())
    })
}

/// Where one agent answers: `ep` is not empty.
struct Lane<'a> {
    app: &'a Arc<App>,
    cfg: &'a Value,
    engine: Option<&'a str>,
    ep: &'a str,
    model: &'a str,
}

impl Lane<'_> {
    async fn ask(
        &self,
        name: &str,
        body: &Value,
        headers: &[(String, String)],
    ) -> Result<Reply, String> {
        let app = self.app;
        let mut payload = outgoing_body(app, body, self.ep, false)?;
        payload
            .entry("chat_template_kwargs")
            .or_insert_with(|| json!({"enable_thinking": false}));
        let mut payload = Value::Object(payload);
        apply_priority_body(&mut payload);
        if !self.model.is_empty() {
            payload["model"] = self.model.into();
        }
        let headers = outgoing_headers(app, headers, self.ep);
        self.fork_conversation(name).await;

        let paged = self.page_in().await;
        self.generate(body, payload, &headers, paged).await
    }

    /// The slot is saved and given back as soon as the model is done with it. On a transport error, or when the
    /// caller has gone, the optional snapshot is skipped.
    async fn generate(
        &self,
        body: &Value,
        mut payload: Value,
        headers: &[(String, String)],
        paged: Option<kv::Paged<'_>>,
    ) -> Result<Reply, String> {
        let app = self.app;
        let tools = list(&body["tools"]);
        let tool_loop = app.part::<Knobs>().tool_loop && !tools.is_empty();
        let timeout = call_timeout(app, self.cfg);
        let model = py::str_or_empty(&payload["model"]);
        let max_tokens = py::int(&payload["max_tokens"]);
        let save = async move {
            if let Some(paged) = paged {
                paged.save().await;
            }
        };
        let finished = |text: String, messages: Value| async move {
            if !unfinished_tool_text(app, &text, tools) {
                return text;
            }
            recover_final_answer(app, self.ep, &model, headers, &messages, &text, max_tokens).await
        };
        if tool_loop {
            let session = conv_key();
            let end = v1_secondary_tool_loop(
                app,
                ToolLoop {
                    endpoint: self.ep,
                    model: &text_of(&py::str_or_empty(&payload["model"]), &self.cfg["model"]),
                    headers,
                    messages: list(&payload["messages"]),
                    tools,
                    timeout,
                    push: &|_| {},
                    allow_write: false,
                    tool_choice: None,
                    session_id: Some(session.as_str()).filter(|session| !session.is_empty()),
                    max_tokens: payload
                        .get("max_tokens")
                        .filter(|limit| !limit.is_null())
                        .cloned(),
                    action_steps: 0,
                    on_delta: None,
                    chat_template_kwargs: None,
                    keep_thinking: false,
                },
            )
            .await?;
            if end.backend_failed {
                save.await;
                return Ok(Reply::Retry("tool loop backend failed".to_owned()));
            }
            payload["messages"] = end.messages.into();
            if let Some(answer) = end.answer {
                let answer = Value::Object(answer);
                let content = py::str_or_empty(&answer["content"]);
                if !content.trim().is_empty() {
                    let content = finished(content, payload["messages"].take()).await;
                    harvest_sub_sources(app, &json!({"choices": [{"message": answer}]}), &content);
                    save.await;
                    return Ok(Reply::Text(strip_think_tags(&content)));
                }
            }
            // The loop used up its rounds: without tools the model can only answer.
            if let Some(payload) = payload.as_object_mut() {
                for key in ["tools", "tool_choice", "parallel_tool_calls"] {
                    payload.shift_remove(key);
                }
            }
        }
        let request = http::Request::new("POST", format!("{}/chat/completions", self.ep))
            .headers(headers.to_vec())
            .body(py::dumps(&payload))
            .timeout(timeout);
        let response = httpclient::post(app, request)
            .await
            .map_err(|why| why.to_string())?;
        let status = response.status;
        let reply = response.bytes().await.map_err(|why| why.to_string())?;
        save.await;
        if status != 200 {
            return Ok(Reply::Retry(format!("http {status}")));
        }
        let reply = py::loads_bytes(&reply)?;
        let choice = first_choice(&reply)?;
        let finish = &choice["finish_reason"];
        if finish != "stop" && (!finish.is_null() || tool_loop) {
            return Ok(Reply::Retry("incomplete final completion".to_owned()));
        }
        let message = &choice["message"];
        if py::truthy(&message["tool_calls"]) {
            return Ok(Reply::Retry(
                "final completion requested unexecuted tools".to_owned(),
            ));
        }
        let content = finished(
            py::str_or_empty(&message["content"]),
            payload["messages"].take(),
        )
        .await;
        harvest_sub_sources(app, &reply, &content);
        Ok(Reply::Text(strip_think_tags(&content)))
    }
}

// ---- one call, streamed ------------------------------------------------------------------------

/// The streaming call itself; the caller (`streaming::call_agent_stream`) already holds the admission and lane limits.
/// The text is empty when it failed, which `q` has then been told.
pub fn call_agent_stream_inner<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    q: Arc<dyn StreamSink>,
    prefer_cpu: bool,
) -> BoxFuture<'a, (String, String)> {
    Box::pin(async move {
        ctx::set(DispatchAgent(name.to_owned()));
        let engine = prefer_cpu.then(|| agent_offload_engine(app, cfg)).flatten();
        let (ep, model) = helper_binding(app, cfg, engine.as_deref());
        let lane = ["_stream_lane", "lane"]
            .iter()
            .map(|key| py::str_or_empty(&cfg[key]))
            .find(|lane| !lane.is_empty())
            .or(engine)
            .unwrap_or_default();
        let feed = Feed {
            q,
            name: name.to_owned(),
            lane,
        };
        let told = if ep.is_empty() {
            Err("endpoint_unavailable".to_owned())
        } else {
            let lane = (ep.as_str(), model.as_str());
            stream_reply(app, cfg, body, &read_only(headers), lane, &feed).await
        };
        let text = match told {
            Ok(text) => text,
            Err(code) => {
                let shown = text_of(&model, &cfg["model"]);
                feed.put(
                    StreamTag::End,
                    json!({"kind": "error", "model": shown, "error": code}),
                )
                .await;
                crate::info!("fanout stream {name} failed ({code})");
                String::new()
            }
        };
        (name.to_owned(), text)
    })
}

/// A participant's events; each one says which lane it runs on.
#[derive(Clone)]
struct Feed {
    q: Arc<dyn StreamSink>,
    name: String,
    lane: String,
}

impl Feed {
    fn event(&self, tag: StreamTag, mut data: Value) -> StreamEvent {
        data["lane"] = self.lane.as_str().into();
        StreamEvent {
            tag,
            agent: self.name.clone(),
            data,
        }
    }

    async fn put(&self, tag: StreamTag, data: Value) {
        self.q.put(self.event(tag, data)).await;
    }
}

/// Err holds the public code of the failure.
async fn stream_reply(
    app: &Arc<App>,
    cfg: &Value,
    body: &Value,
    headers: &[(String, String)],
    (ep, served): (&str, &str),
    feed: &Feed,
) -> Result<String, String> {
    let transport = |_| "transport_error".to_owned();
    let timeout = call_timeout(app, cfg);
    let payload = outgoing_body(app, body, ep, true).map_err(transport)?;
    let mut payload = visible_thinking_payload(Value::Object(payload), Some(cfg), None);
    if !served.is_empty() {
        payload["model"] = served.into();
    }
    let mut model = text_of(&py::str_or_empty(&payload["model"]), &cfg["model"]);
    feed.put(StreamTag::Start, json!({"kind": "start", "model": model}))
        .await;
    let to = feed.clone();
    let on_delta: EventSink = Arc::new(move |piece| {
        let feed = to.clone();
        Box::pin(async move { feed.put(StreamTag::Fragment, piece).await })
    });

    let tools = list(&body["tools"]);
    let mut answer = None;
    if app.part::<Knobs>().tool_loop && !tools.is_empty() {
        let session = conv_key();
        let end: LoopEnd = v1_secondary_tool_loop(
            app,
            ToolLoop {
                endpoint: ep,
                model: &model,
                headers,
                messages: list(&payload["messages"]),
                tools,
                timeout,
                push: &|text| {
                    if !text.is_empty() {
                        let event = feed.event(StreamTag::Progress, json!({"text": text}));
                        feed.q.put_nowait(event);
                    }
                },
                allow_write: false,
                tool_choice: None,
                session_id: Some(session.as_str()).filter(|session| !session.is_empty()),
                max_tokens: payload
                    .get("max_tokens")
                    .filter(|limit| !limit.is_null())
                    .cloned(),
                action_steps: 0,
                on_delta: Some(on_delta.clone()),
                chat_template_kwargs: payload.get("chat_template_kwargs").cloned(),
                keep_thinking: body["_keep_thinking"] == true,
            },
        )
        .await
        .map_err(transport)?;
        if end.backend_failed {
            return Err("tool_stream_failed".to_owned());
        }
        payload["messages"] = end.messages.into();
        answer = end
            .answer
            .map(Value::Object)
            .filter(|answer| py::truthy(&answer["content"]));
    }
    let message = match answer {
        Some(answer) => answer,
        None => {
            apply_priority_body(&mut payload);
            let mut reply = collect_chat_stream(
                app,
                &format!("{ep}/chat/completions"),
                &payload,
                outgoing_headers(app, headers, ep),
                timeout,
                on_delta,
                &["stop", "tool_calls"],
            )
            .await
            .map_err(|why| why.to_string())?;
            model = py::str_or_empty(&reply["model"]);
            reply["choices"][0]["message"].take()
        }
    };
    let text = strip_think_tags(&py::str_or_empty(&message["content"]));
    if py::truthy(&message["tool_calls"])
        || text.trim().is_empty()
        || unfinished_tool_text(app, &text, &[])
    {
        return Err("unfinished_completion".to_owned());
    }
    let done = json!({"kind": "done", "model": model, "finish_reason": "stop"});
    feed.put(StreamTag::End, done).await;
    Ok(text)
}

// ---- round-robin decoding ----------------------------------------------------------------------

/// `_BACKEND_KEY`
struct BackendKey(String);

impl Part for BackendKey {
    fn build(app: &App) -> Self {
        BackendKey(load_backend_key(app))
    }
}

/// A generation taken off its slot; dropping it frees its place among the suspended ones.
struct Suspended {
    scheduler: Arc<PreemptScheduler>,
    id: String,
}

impl Drop for Suspended {
    fn drop(&mut self) {
        self.scheduler.discharge(&self.id);
    }
}

/// A completion made slice by slice, so that a more urgent call can go in between.
struct Decoding<'a> {
    job: &'a Job,
    knobs: Arc<Knobs>,
    slot: kv::Slot<'a>,
    conv: String,
    est_mb: i64,
    total: i64,
}

impl<'a> Decoding<'a> {
    async fn new(job: &'a Job, est_mb: i64) -> Result<Decoding<'a>, String> {
        let knobs = job.app.part::<Knobs>();
        let wanted = &job.body["max_tokens"];
        let total = if py::truthy(wanted) {
            py::int(wanted).ok_or("max_tokens is not a number")?
        } else {
            knobs.rr_slice_tokens
        };
        let conv = Some(conv_key())
            .filter(|conv| !conv.is_empty())
            .unwrap_or_else(|| job.name.clone());
        Ok(Decoding {
            slot: kv::Slot::of(&job.app, &job.ep, job.model.clone(), &conv).await,
            job,
            knobs,
            conv,
            est_mb,
            total,
        })
    }

    /// The whole answer. When a slice fails, one request for the full length is tried and then added to it.
    async fn run(&self) -> String {
        let gate = self.job.app.part::<PriorityGate>();
        let mut turn = Some(gate.acquire(self.job.priority, None).await);
        let mut text = String::new();
        if let Err(why) = self.slices(&gate, &mut turn, &mut text).await {
            crate::warning!("RR preemptible decode failed; single-completion fallback ({why})");
            let _limits = self.limits().await;
            if let Ok((rest, _)) = self.slice("", self.total).await {
                text.push_str(&rest);
            }
        }
        text
    }

    /// `turn` holds the permit of the priority gate, except while this waits for the next one.
    async fn slices(
        &self,
        gate: &Arc<PriorityGate>,
        turn: &mut Option<Permit>,
        text: &mut String,
    ) -> Result<(), String> {
        let priority = self.job.priority;
        let scheduler = self.job.app.part::<PreemptScheduler>();
        let mut quantum = Quantum::new(self.knobs.rr_quantum_s);
        let mut produced = 0;
        while produced < self.total {
            let limits = self.limits().await;
            let want = self.knobs.rr_slice_tokens.min(self.total - produced);
            let (piece, finished) = self.slice(text, want).await?;
            text.push_str(&piece);
            produced += want;
            if finished || piece.is_empty() {
                break;
            }
            let urgent = gate.head_priority().is_some_and(|head| head > priority);
            let action = decide(false, quantum.expired(), urgent, scheduler.can_admit());
            if action != Action::Preempt {
                continue;
            }
            let Some(place) = scheduler.acquire_slot() else {
                continue;
            };
            // Parallel nodes share a conversation, so its name alone would not tell two of them apart.
            let id = format!("{}#{}", self.conv, py::uuid_hex());
            scheduler.suspend(&id, place);
            let suspended = Suspended {
                scheduler: scheduler.clone(),
                id,
            };
            self.slot.act("save", &self.conv).await;
            // Nothing may wait at the gate while it holds an endpoint.
            drop(limits);
            turn.take();
            *turn = Some(gate.acquire(priority, None).await);
            drop(suspended);
            let _limits = self.limits().await;
            self.slot.act("restore", &self.conv).await;
            quantum = Quantum::new(self.knobs.rr_quantum_s);
        }
        Ok(())
    }

    /// The model's count, the lane and the endpoint, given back in that order.
    async fn limits(
        &self,
    ) -> (
        Option<ActiveModel>,
        OwnedSemaphorePermit,
        OwnedSemaphorePermit,
    ) {
        let Job {
            app,
            ep,
            model,
            lane,
            ..
        } = self.job;
        let endpoint = endpoint_sem(app, ep).acquire().await;
        let lane = lane_sem(app, lane).acquire().await;
        let active = match self.est_mb {
            0 => None,
            est_mb => Some(model_active(app, ep, model, est_mb).await),
        };
        (active, lane, endpoint)
    }

    /// The next `max_tokens` tokens after `so_far`, and whether the model ended there by itself.
    async fn slice(&self, so_far: &str, max_tokens: i64) -> Result<(String, bool), String> {
        let app = &self.job.app;
        let mut messages = list(&self.job.body["messages"]).to_vec();
        if !so_far.is_empty() {
            messages.push(json!({"role": "assistant", "content": so_far}));
        }
        let payload = json!({
            "model": self.job.model, "messages": messages, "max_tokens": max_tokens, "stream": false,
            "cache_prompt": true, "id_slot": self.slot.id,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let mut headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
        for (name, value) in &self.job.headers {
            set_header(&mut headers, name, value);
        }
        let ep = self.job.ep.trim_end_matches('/');
        if app.part::<Config>().auth_hostports.contains(hostport(ep)) {
            let key = &app.part::<BackendKey>().0;
            if !key.is_empty() {
                set_header(&mut headers, "Authorization", format!("Bearer {key}"));
            }
        }
        let request = http::Request::new("POST", format!("{ep}/chat/completions"))
            .headers(headers)
            .body(py::dumps(&payload))
            .timeout(self.knobs.rr_slice_timeout_s);
        let response = httpclient::post(app, request)
            .await
            .map_err(|why| why.to_string())?;
        if !response.ok() {
            return Err(format!("http {}", response.status));
        }
        let reply = response.json().await.map_err(|why| why.to_string())?;
        let choice = first_choice(&reply)?;
        let finish = py::str_or_empty(&choice["finish_reason"]);
        Ok((
            py::str_or_empty(&choice["message"]["content"]),
            !matches!(finish.as_str(), "length" | ""),
        ))
    }
}
