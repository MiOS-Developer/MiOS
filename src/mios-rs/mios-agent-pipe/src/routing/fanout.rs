// AI-hint: The mesh council: chooses the lanes that think along with an answer, streams their thoughts, and wraps client-tool turns with them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/fanout.py, src/mios-rs/mios-agent-pipe/src/routing/fanout_guards.rs, src/mios-rs/mios-agent-pipe/src/routing/mesh_answer.rs
use super::{
    agentreg::AgentRegistry,
    chat_history::{cap_tool_outputs, TOOL_OUTPUT_MAX_CHARS},
    fanout_guards::*,
    lanes_resolver::{pick_tool_backend, pick_tool_backend_alternative},
    mesh_answer::{with_mesh, Frames, MeshOptions},
    native_loop::CouncilLimits,
    participant_display::label,
    sse::{
        bounded_response_body, collect_chat_stream, drain_stream_task, sse_chunk, sse_done,
        sse_participant, sse_response, target_thinking_config, visible_thinking_payload,
        ChatStreamError, Chunk, Drained, EventParts, EventSink, ParticipantStream,
    },
    turn::live_agent_names,
    vision::{
        client_tools_complete, client_tools_inject_identity, client_tools_loop, client_tools_sse,
        client_tools_wrap, ClientToolsError,
    },
    vision_context::{
        parse_ctx_overflow_error, probe_backend_ctx, prune_request_to_context_budget,
        record_backend_ctx,
    },
};
use crate::{
    app::App,
    ctx::{self, Yield},
    http,
    kernel::config::dispatch_num,
    py, reputation,
    scheduler::sched::lane_sem_key,
    server::{enrich, registries, settings::Settings},
    streaming::{call_agent_stream, StreamEvent, StreamSink, StreamTag},
};
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{
    future::{poll_fn, ready, BoxFuture},
    stream, StreamExt,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::Poll,
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinError,
    time::Instant,
};

/// (endpoint, model)
pub type Lane = (String, String);

/// Where the council's thoughts go.
#[derive(Clone)]
pub enum Emit {
    /// Structured participant events (Python's `emit_event`). The council waits for the sink.
    Events(EventSink),
    /// Readable text with one heading per lane (Python's `emit`).
    Text(Arc<dyn Fn(String) + Send + Sync>),
}

/// The keyword arguments of `tools_council`.
pub struct CouncilTurn {
    pub emit: Emit,
    /// Empty makes a new id.
    pub turn_id: String,
    /// The request's `chat_template_kwargs`.
    pub caller_template: Option<Value>,
    pub followup: bool,
    /// Turns true when the answer is complete.
    pub answered: Option<watch::Receiver<bool>>,
    /// The lane that writes the answer, which must not also think along.
    pub writer: Option<Lane>,
}

// ---- who thinks along --------------------------------------------------------------------------

/// Explicit fan-out opt-out, for agents that ignore the prompt, such as a telemetry digest.
fn opted_out(cfg: &Value) -> bool {
    matches!(
        py::str(&cfg["fanout"]).to_lowercase().as_str(),
        "false" | "no" | "0"
    )
}

/// Every live agent but the primary, those on other lanes first, for a turn that asked for the council; none when
/// the dispatch depth is used up. (`_pick_fanout_agents(..., force_council=True)`)
pub fn pick_fanout_agents(
    app: &Arc<App>,
    primary_name: &str,
    live_agents: &HashSet<String>,
) -> Vec<(String, Value)> {
    if enrich::depth_exhausted(app) {
        crate::info!(
            "fanout: dispatch depth {} is used up -> single-agent (degrade-closed)",
            enrich::dispatch_depth()
        );
        return Vec::new();
    }
    let registry = app.part::<AgentRegistry>().all();
    let primary = registry.get(primary_name).cloned().unwrap_or(json!({}));
    let primary_lane = lane_sem_key(app, &primary);
    let mut agents: Vec<(String, Value)> = registry
        .iter()
        .filter(|(name, cfg)| {
            *name != primary_name
                && live_agents.contains(*name)
                && !opted_out(cfg)
                && !py::truthy(&cfg["research_only"])
        })
        .map(|(name, cfg)| (name.clone(), cfg.clone()))
        .collect();
    agents.sort_by_cached_key(|(name, cfg)| (lane_sem_key(app, cfg) == primary_lane, name.clone()));
    agents
}

/// The address of a lane as two spellings of it compare: 127.0.0.1 and localhost are one lane, and the answer's
/// lane must never also be asked to think along.
fn ep_key(endpoint: &str) -> String {
    let base = endpoint.trim().trim_end_matches('/');
    base.strip_suffix("/v1")
        .unwrap_or(base)
        .to_lowercase()
        .replace("://127.0.0.1", "://localhost")
}

/// `kind` also names transports, so only the kinds that cannot write text exclude a lane.
fn text_capable(cfg: &Value) -> bool {
    let kind = [&cfg["model_kind"], &cfg["kind"]]
        .into_iter()
        .find(|kind| py::truthy(kind))
        .map_or_else(String::new, py::str);
    !matches!(
        kind.trim().to_lowercase().as_str(),
        "embedding"
            | "embeddings"
            | "embed"
            | "asr"
            | "stt"
            | "tts"
            | "speech"
            | "audio"
            | "rerank"
            | "reranker"
    )
}

/// The endpoint and model a lane is called with.
pub fn tc_binding(app: &Arc<App>, cfg: &Value) -> Lane {
    registries::agent_binding(app, cfg, None)
}

/// The live text models, one for each endpoint and model, within `[dispatch].council_max` (0: all). `writer` is left
/// out, with every other model of its endpoint when `whole_endpoint` is set. The lanes' own limits still decide what
/// runs at the same time.
fn council_members(
    app: &Arc<App>,
    live: &HashSet<String>,
    writer: &Lane,
    whole_endpoint: bool,
) -> Vec<(String, Value)> {
    let registry = app.part::<AgentRegistry>().all();
    let mut names: Vec<&String> = registry.keys().filter(|n| n.starts_with("node:")).collect();
    names.sort();
    let writer = (ep_key(&writer.0), writer.1.clone());
    let mut seen = HashSet::new();
    let mut members = Vec::new();
    for name in names {
        let cfg = &registry[name];
        if !cfg.is_object()
            || !live.contains(name)
            || opted_out(cfg)
            || cfg["enabled"] == false
            || !text_capable(cfg)
            || py::str_or_empty(&cfg["model"]).trim().is_empty()
        {
            continue;
        }
        let (endpoint, model) = tc_binding(app, cfg);
        let key = (ep_key(&endpoint), model.clone());
        if key.0.is_empty() || key == writer || (whole_endpoint && key.0 == writer.0) {
            continue;
        }
        if seen.insert(key) {
            let mut cfg = cfg.clone();
            cfg["endpoint"] = endpoint.into();
            cfg["model"] = model.into();
            members.push((name.clone(), cfg));
        }
    }
    if let Ok(most @ 1..) = usize::try_from(app.part::<Settings>().council_max_default) {
        members.truncate(most);
    }
    members
}

/// The machine behind an address, None when no agent names one.
fn machine(app: &Arc<App>, address: &str) -> Option<Value> {
    if !enrich::is_remote_endpoint(address) {
        return Some("localhost".into());
    }
    let key = ep_key(address);
    app.part::<AgentRegistry>()
        .all()
        .values()
        .find(|cfg| py::truthy(&cfg["blade"]) && ep_key(&py::str_or_empty(&cfg["endpoint"])) == key)
        .map(|cfg| cfg["blade"].clone())
}

/// (name, configuration) of every live lane except `writer`, or except the tool backend when there is none.
pub fn council_lanes<'a>(
    app: &'a Arc<App>,
    writer: Option<&'a Lane>,
) -> BoxFuture<'a, Vec<(String, Value)>> {
    Box::pin(async move {
        if !app.part::<Settings>().council_default {
            return Vec::new();
        }
        let live = live_agent_names(app).await;
        // A lane with one slot that also thinks along keeps the answer waiting behind its own thinking.
        let (answering, whole_endpoint) = match writer {
            Some(lane) => (lane.clone(), true),
            None => match pick_tool_backend(app).await {
                Ok(lane) => (lane, false),
                Err(why) => {
                    crate::warning!("tools-council: membership unavailable: {why}");
                    return Vec::new();
                }
            },
        };
        let mut members = council_members(app, &live, &answering, whole_endpoint);
        if !app.part::<Settings>().council_beside_answer {
            // The processor that writes the answer, or feeds the card that does, has no time for a second thought.
            let answering = machine(app, &answering.0);
            members.retain(|(_, cfg)| {
                !(cfg["lane"] == "cpu" || cfg["lane"] == "igpu")
                    || machine(app, &py::str_or_empty(&cfg["endpoint"])) != answering
            });
        }
        members
    })
}

// ---- the council -------------------------------------------------------------------------------

/// A configured number of seconds; a negative one counts as 0.
fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.clamp(0.0, 1e9)).unwrap_or_default()
}

/// Holds one fragment: a lane goes on when the council took the last one.
struct Fragments(mpsc::Sender<StreamEvent>);

impl StreamSink for Fragments {
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // Fails only when the council is gone, which cancels this lane.
            let _ = self.0.send(event).await;
        })
    }
    fn put_nowait(&self, event: StreamEvent) {
        let _ = self.0.try_send(event);
    }
}

/// One lane that thinks along.
struct Member {
    name: String,
    who: ParticipantStream,
    /// Its heading, for `Emit::Text` only.
    label: String,
    started: bool,
    headed: bool,
    closed: bool,
    heard: Option<Instant>,
    call: ctx::Owned<(String, String)>,
    result: Option<Result<(String, String), JoinError>>,
}

/// The settings and the times of one run.
struct Window {
    timeout_s: f64,
    settle: Duration,
    quiet: Duration,
    deadline: Instant,
    talk_end: Instant,
}

impl Window {
    /// Starts now.
    fn new(limits: &CouncilLimits) -> Window {
        let now = Instant::now();
        let timeout_s = limits.review_timeout_s.max(0.5);
        Window {
            timeout_s,
            settle: seconds(limits.settle_s),
            quiet: seconds(limits.quiet_s),
            deadline: now + seconds(timeout_s),
            talk_end: now + seconds(timeout_s.max(limits.talk_max_s)),
        }
    }
}

async fn deliver(
    app: &Arc<App>,
    emit: &Emit,
    member: &mut Member,
    kind: &str,
    parts: EventParts<'_>,
    buffered: bool,
) {
    if member.closed {
        return;
    }
    if let Emit::Events(sink) = emit {
        let mut event = member.who.event(app, kind, parts);
        if buffered {
            event["buffered"] = true.into();
        }
        sink(event).await;
    }
    member.closed = matches!(kind, "done" | "error");
}

/// Pass on one item of a lane's stream. Progress is status, never a model's words, and is left out.
async fn consume(app: &Arc<App>, emit: &Emit, members: &mut [Member], event: StreamEvent) {
    let Some(member) = members.iter_mut().find(|m| m.name == event.agent) else {
        return;
    };
    if event.tag == StreamTag::Progress {
        return;
    }
    let data = &event.data;
    let model = data["model"].as_str();
    let channel = data["kind"].as_str().unwrap_or_default();
    if !member.started {
        member.started = true;
        let parts = EventParts {
            model,
            ..Default::default()
        };
        deliver(app, emit, member, "start", parts, false).await;
    }
    match event.tag {
        StreamTag::Fragment if matches!(channel, "content" | "reasoning") => {
            let Some(text) = data["text"].as_str().filter(|text| !text.is_empty()) else {
                return;
            };
            member.heard = Some(Instant::now());
            let parts = EventParts {
                text: Some(text),
                model,
                ..Default::default()
            };
            deliver(app, emit, member, channel, parts, data["buffered"] == true).await;
            if let Emit::Text(emit) = emit {
                let mut text = tc_sanitize_identity(text);
                if !member.headed {
                    member.headed = true;
                    text = format!("\n\n**{}**\n{text}", member.label);
                }
                emit(text);
            }
        }
        StreamTag::End => {
            let failed = channel == "error";
            let parts = EventParts {
                error: data["error"].as_str().filter(|_| failed),
                finish_reason: data["finish_reason"].as_str(),
                model,
                ..Default::default()
            };
            deliver(
                app,
                emit,
                member,
                if failed { "error" } else { "done" },
                parts,
                false,
            )
            .await;
        }
        _ => {}
    }
}

/// Wait until at least one more call has ended, and keep its result.
async fn next_result(members: &mut [Member]) {
    poll_fn(|cx| {
        let mut state = Poll::Pending;
        for member in members.iter_mut().filter(|m| m.result.is_none()) {
            if let Poll::Ready(result) = Pin::new(&mut member.call).poll(cx) {
                member.result = Some(result);
                state = Poll::Ready(());
            }
        }
        state
    })
    .await;
}

/// Cancel these calls, the last one first: one that still waits for its lane must not get it from one that is stopped.
async fn stop(members: &mut [Member], which: impl Fn(&Member) -> bool) {
    for member in members.iter_mut().rev() {
        if member.result.is_none() && which(member) {
            member.call.cancel();
            member.result = Some((&mut member.call).await);
        }
    }
}

fn all_ended(members: &[Member]) -> bool {
    members.iter().all(|m| m.result.is_some())
}

/// Wait until the answer is complete; for ever when nobody will say so.
async fn answer_done(answered: &mut Option<watch::Receiver<bool>>) {
    if let Some(answered) = answered {
        let gone = answered.wait_for(|done| *done).await.is_err();
        if !gone {
            return;
        }
    }
    std::future::pending().await
}

/// Run the council within its time budget. Everything it finds goes to `turn.emit`; dropping the future stops every lane.
pub fn tools_council<'a>(
    app: &'a Arc<App>,
    messages: &'a Value,
    turn: CouncilTurn,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !matches!(turn.emit, Emit::Events(_)) {
            return council(app, messages, turn, None).await;
        }
        // One budget from here on, finding the members included. The council closes every member itself; this outer
        // limit only ends it when a stopped sink keeps it from finishing.
        let window = Window::new(&app.part::<CouncilLimits>());
        let end = window.talk_end + window.settle;
        let _ = tokio::time::timeout_at(end, council(app, messages, turn, Some(window))).await;
    })
}

async fn council(app: &Arc<App>, messages: &Value, mut turn: CouncilTurn, window: Option<Window>) {
    if !app.part::<Settings>().council_default {
        return;
    }
    let history = if turn.followup {
        tc_followup_history(messages)
    } else {
        tc_history(messages)
    };
    if history.last().is_none_or(|last| last["role"] != "user") {
        return;
    }
    let lanes = council_lanes(app, turn.writer.as_ref()).await;
    if lanes.is_empty() {
        return;
    }
    let mut system = tc_system_prompt(turn.followup);
    if let Some(advice) = turn
        .followup
        .then(|| tc_failed_calls_advisory(messages))
        .flatten()
    {
        system = format!("{system} {advice}");
    }
    let mut prompt = vec![json!({"role": "system", "content": system})];
    prompt.extend(history);
    if turn.turn_id.is_empty() {
        turn.turn_id = py::uuid_hex();
    }
    let as_text = matches!(turn.emit, Emit::Text(_));
    let Some(people) = participants(app, &turn.turn_id, &lanes, as_text).await else {
        return;
    };
    if let Emit::Text(emit) = &turn.emit {
        let labels: Vec<&str> = people.iter().map(|(_, label)| label.as_str()).collect();
        emit(format!(
            "Mesh council: {} node(s) in parallel -- {}\n",
            labels.len(),
            labels.join(", ")
        ));
    }

    let (send, mut fragments) = mpsc::channel(1);
    // Kept to the end, so that the queue stays open when every lane has ended.
    let sink: Arc<dyn StreamSink> = Arc::new(Fragments(send));
    // Every lane may look things up; only the lane that writes the answer may change anything.
    let read_tools = if app.part::<Settings>().council_tools {
        enrich::council_read_tools(app)
    } else {
        Vec::new()
    };
    let limits = app.part::<CouncilLimits>();
    let members = lanes
        .into_iter()
        .zip(people)
        .map(|((name, cfg), (who, label))| {
            let payload = council_payload(&cfg, &prompt, &read_tools, &limits, &turn);
            let (app, sink, lane) = (app.clone(), sink.clone(), name.clone());
            let call = ctx::spawn_in_order(async move {
                let headers = [("Content-Type".to_owned(), "application/json".to_owned())];
                call_agent_stream(&app, &lane, &cfg, &payload, &headers, sink, false, None).await
            });
            Member {
                name,
                who,
                label,
                started: false,
                headed: false,
                closed: false,
                heard: None,
                call,
                result: None,
            }
        })
        .collect();
    let mut members = ctx::LastFirst(members);

    let mut window = window.unwrap_or_else(|| Window::new(&limits));
    let emit = &turn.emit;
    while !all_ended(&members) {
        let now = Instant::now();
        if turn.answered.as_ref().is_some_and(|done| *done.borrow()) {
            // The answer is complete: the others may finish a thought, nobody waits for more.
            window.deadline = window.deadline.min(now + window.settle);
            turn.answered = None;
        }
        let mut wake = window.deadline;
        if now >= window.deadline {
            // A lane that is still talking is never cut off mid-thought; a silent one closes now.
            let quiet_at = |m: &Member| {
                let at = m.heard.filter(|_| !m.closed)? + window.quiet;
                (at > now).then_some(at)
            };
            let Some(next) = members.iter().filter_map(quiet_at).min() else {
                break;
            };
            if now >= window.talk_end {
                break;
            }
            stop(&mut members, |m| quiet_at(m).is_none()).await;
            wake = next.min(window.talk_end);
        }
        let event = tokio::select! {
            biased;
            event = fragments.recv() => event,
            () = next_result(&mut members) => None,
            () = answer_done(&mut turn.answered) => None,
            () = tokio::time::sleep_until(wake) => None,
        };
        if let Some(event) = event {
            consume(app, emit, &mut members, event).await;
        }
    }
    stop(&mut members, |_| true).await;
    while let Ok(event) = fragments.try_recv() {
        consume(app, emit, &mut members, event).await;
    }
    for member in members.iter_mut() {
        let (kind, error) = match &member.result {
            Some(Ok((_, text))) if !text.trim().is_empty() => ("done", None),
            Some(Err(why)) if why.is_cancelled() => ("error", Some("council_timeout")),
            _ => ("error", Some("council_failed")),
        };
        let parts = EventParts {
            finish_reason: (kind == "done").then_some("stop"),
            error,
            ..Default::default()
        };
        deliver(app, emit, member, kind, parts, false).await;
    }
    let completed: Vec<(&str, String)> = members
        .iter()
        .filter_map(|member| match &member.result {
            Some(Ok((_, text))) if !text.trim().is_empty() => {
                Some((member.name.as_str(), tc_sanitize_identity(text.trim())))
            }
            _ => None,
        })
        .collect();
    if !completed.is_empty() {
        reputation::record(app, &turn.turn_id, &completed).await;
    }
    if let Emit::Text(emit) = emit {
        let silent: Vec<&str> = members
            .iter()
            .filter(|m| !m.started)
            .map(|m| m.label.as_str())
            .collect();
        if !silent.is_empty() {
            emit(format!(
                "\n\n_No reply within {}s: {}_",
                window.timeout_s,
                silent.join(", ")
            ));
        }
    }
}

/// Each lane's identity in the stream, with its heading when `headings` is set.
async fn participants(
    app: &Arc<App>,
    turn_id: &str,
    lanes: &[(String, Value)],
    headings: bool,
) -> Option<Vec<(ParticipantStream, String)>> {
    let (app, turn_id, lanes) = (app.clone(), turn_id.to_owned(), lanes.to_vec());
    // The first look at the machines runs a command.
    tokio::task::spawn_blocking(move || {
        lanes
            .iter()
            .map(|(name, cfg)| {
                let lane = [&cfg["sub_lane"], &cfg["lane"]]
                    .into_iter()
                    .find(|lane| py::truthy(lane))
                    .map_or_else(|| "backend".to_owned(), py::str);
                let model = py::str(&cfg["model"]);
                let endpoint = py::str(&cfg["endpoint"]);
                let who = ParticipantStream::new(
                    &app, &turn_id, name, &model, &lane, "council", &endpoint,
                );
                let heading = match serde_json::to_value(&who) {
                    Ok(who) if headings => label(&app, &who),
                    _ => String::new(),
                };
                (who, heading)
            })
            .collect()
    })
    .await
    .ok()
}

fn council_payload(
    cfg: &Value,
    prompt: &[Value],
    read_tools: &[Value],
    limits: &CouncilLimits,
    turn: &CouncilTurn,
) -> Value {
    let template = match &cfg["chat_template_kwargs"] {
        template if template.is_object() => template.clone(),
        _ => json!({}),
    };
    let most = limits.review_max_tokens.max(1);
    let mut payload = json!({
        "model": cfg["model"],
        "messages": prompt,
        "max_tokens": most,
        "stream": true,
        "tool_choice": "none",
        "store": false,
        "chat_template_kwargs": template,
    });
    if !read_tools.is_empty() {
        payload["tools"] = read_tools.into();
        payload["tool_choice"] = "auto".into();
        payload["_keep_thinking"] = true.into();
    }
    if matches!(turn.emit, Emit::Events(_)) {
        payload = visible_thinking_payload(payload, Some(cfg), turn.caller_template.as_ref());
    }
    if payload["chat_template_kwargs"]["enable_thinking"] != false {
        // Thinking counts against max_tokens: without room of its own it stops mid-thought.
        payload["max_tokens"] = (most + limits.thinking_max_tokens.max(0)).into();
    }
    payload
}

// ---- turns with client tools -------------------------------------------------------------------

/// `body["tool_choice"]` is "none".
fn tools_refused(body: &Value) -> bool {
    py::str_or_empty(&body["tool_choice"])
        .trim()
        .eq_ignore_ascii_case("none")
}

/// Whether this turn starts with a council: a new question whose tools are plain functions.
fn council_applies(app: &App, body: &Value) -> bool {
    app.part::<Settings>().council_default
        && !tools_refused(body)
        && !rows(&body["tools"])
            .iter()
            .any(|tool| tool["type"] == "namespace" || tool["type"] == "custom")
        && tc_is_first_leg(&body["messages"])
}

/// `ctx::stream` for a producer that can fail; the failure is the stream's last item.
fn fallible<F, W>(produce: F) -> Frames
where
    F: FnOnce(Yield) -> W + Send + 'static,
    W: Future<Output = Result<(), String>> + Send + 'static,
{
    let failure = Arc::new(Mutex::new(None));
    let slot = failure.clone();
    let texts = ctx::stream(move |out| async move {
        if let Err(why) = produce(out).await {
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        }
    });
    let last = stream::once(async move {
        let mut held = failure.lock().unwrap_or_else(PoisonError::into_inner);
        held.take()
    });
    Box::pin(
        texts
            .map(Ok)
            .chain(last.filter_map(|why| ready(why.map(Err)))),
    )
}

/// Why one attempt at the tool backend has no answer.
enum Attempt {
    /// It said no word in time: a processor still reading a long tool prompt, or a model that never loads.
    Silent,
    /// The request is larger than the backend's context: (request tokens, context size).
    Overflow(i64, i64),
    Failed,
}

/// The tool backend's own stream, under the model name the caller asked for.
struct Reply<'a> {
    app: &'a Arc<App>,
    chat_id: &'a str,
    model: &'a str,
    out: &'a Yield,
    first_word: Duration,
}

impl Reply<'_> {
    async fn event(&self, event: &Value) {
        let frame = sse_participant(event, self.chat_id, self.model);
        self.out.send(frame).await;
    }

    async fn chunk(&self, chunk: Chunk<'_>) {
        let frame = sse_chunk(chunk, self.chat_id, self.model);
        self.out.send(frame).await;
    }

    /// `retryable`: another attempt may still give the answer.
    async fn fail(&self, who: &mut ParticipantStream, code: &str, retryable: bool) {
        let parts = EventParts {
            error: Some(code),
            ..Default::default()
        };
        let mut event = who.event(self.app, "error", parts);
        if retryable {
            event["retryable"] = true.into();
        }
        self.event(&event).await;
    }

    fn request(&self, body: &Value, (endpoint, served): &Lane) -> Value {
        let mut req = body.clone();
        if let Some(messages) = req.get_mut("messages").and_then(Value::as_array_mut) {
            let kept = cap_tool_outputs(std::mem::take(messages), TOOL_OUTPUT_MAX_CHARS);
            *messages = kept;
        }
        req["model"] = served.as_str().into();
        req["stream"] = true.into();
        if req.get("parallel_tool_calls").is_none() {
            req["parallel_tool_calls"] = false.into();
        }
        let policy = target_thinking_config(self.app, endpoint, served);
        let mut req = visible_thinking_payload(req, Some(&policy), None);
        if let Some(fields) = req.as_object_mut() {
            for private in ["mios_flags", "_allow_write", "num_ctx"] {
                fields.shift_remove(private);
            }
        }
        req["messages"] = client_tools_inject_identity(self.app, &rows(&req["messages"]).into());
        req
    }

    /// One attempt: pass every word on and return the complete result.
    async fn attempt(
        &self,
        who: &mut ParticipantStream,
        endpoint: &str,
        req: &Value,
        overflow_retried: bool,
    ) -> Result<Value, Attempt> {
        let (send, queue) = mpsc::channel(1);
        let on_delta: EventSink = Arc::new(move |value| {
            let send = send.clone();
            Box::pin(async move {
                let _ = send.send(value).await;
            })
        });
        let call = {
            let (app, req) = (self.app.clone(), req.clone());
            let url = format!("{endpoint}/chat/completions");
            ctx::spawn_owned(async move {
                let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
                let forever = http::Timeout {
                    connect: None,
                    read: None,
                };
                let finishes = ["stop", "tool_calls"];
                collect_chat_stream(&app, &url, &req, headers, forever, on_delta, &finishes).await
            })
        };
        let asked = Instant::now();
        let mut spoke = false;
        let mut pieces = drain_stream_task(call, queue);
        while let Some(piece) = pieces.next().await {
            match piece {
                Drained::Idle if !spoke && asked.elapsed() > self.first_word => {
                    return Err(Attempt::Silent);
                }
                Drained::Idle => self.out.send(": keepalive\n\n").await,
                Drained::Item(value) => {
                    spoke = true;
                    let kind = value["kind"].as_str().unwrap_or_default();
                    let parts = EventParts {
                        text: value["text"].as_str(),
                        model: value["model"].as_str(),
                        ..Default::default()
                    };
                    let mut event = who.event(self.app, kind, parts);
                    if py::truthy(&value["buffered"]) {
                        event["buffered"] = true.into();
                    }
                    if kind == "content" {
                        self.chunk(Chunk {
                            content: parts.text,
                            participant: Some(&event),
                            ..Default::default()
                        })
                        .await;
                    } else {
                        self.event(&event).await;
                    }
                }
                Drained::Done(Ok(Ok(result))) => return Ok(result),
                Drained::Done(Ok(Err(ChatStreamError::Status(refused))))
                    if refused.status == 400 && !overflow_retried =>
                {
                    let raw = bounded_response_body(*refused).await;
                    let raw = raw.map_err(|_| Attempt::Failed)?;
                    let sizes = parse_ctx_overflow_error(&String::from_utf8_lossy(&raw));
                    return Err(
                        sizes.map_or(Attempt::Failed, |(req, ctx)| Attempt::Overflow(req, ctx))
                    );
                }
                Drained::Done(_) => break,
            }
        }
        Err(Attempt::Failed)
    }

    /// Answer `body`, first from `lane`.
    async fn run(&self, body: &Value, mut lane: Lane) -> Result<(), String> {
        let app = self.app;
        let mut tried = vec![lane.clone()];
        let mut policy_body = tc_budget_failed_tools(app, body);
        let mut req = self.request(&policy_body, &lane);
        let mut max_ctx = probe_backend_ctx(app, &lane.0).await;
        match prune_request_to_context_budget(app, req.clone(), max_ctx, 0) {
            Ok(pruned) => req = pruned,
            Err(why) => crate::warning!("tools-council stream prune failed: {why}"),
        }
        let (mut overflow_retried, mut final_retry) = (false, false);
        // One context repair, one tool-free final attempt, one lane that gave way.
        for attempt in 0..4 {
            let mut who = self.participant(attempt, &lane).await?;
            let start = who.event(app, "start", EventParts::default());
            self.event(&start).await;
            let result = match self
                .attempt(&mut who, &lane.0, &req, overflow_retried)
                .await
            {
                Ok(result) => result,
                Err(Attempt::Silent) => {
                    self.fail(&mut who, "no_first_word", true).await;
                    let Some(next) = pick_tool_backend_alternative(app, &tried).await else {
                        return Err("upstream_incomplete".into());
                    };
                    crate::warning!(
                        "tool backend {} said no word in {} s: {} goes on",
                        lane.0,
                        self.first_word.as_secs_f64(),
                        next.0
                    );
                    lane = next;
                    tried.push(lane.clone());
                    req["model"] = lane.1.as_str().into();
                    max_ctx = probe_backend_ctx(app, &lane.0).await;
                    req = prune_request_to_context_budget(app, req, max_ctx, 0)?;
                    continue;
                }
                Err(Attempt::Overflow(tokens, size)) => {
                    self.fail(&mut who, "context_overflow", true).await;
                    record_backend_ctx(app, &lane.0, size);
                    let extra = (tokens - size + 1536).max(1024);
                    req = prune_request_to_context_budget(app, req, size, extra)?;
                    overflow_retried = true;
                    continue;
                }
                Err(Attempt::Failed) => {
                    self.fail(&mut who, "upstream_incomplete", false).await;
                    return Err("upstream_incomplete".into());
                }
            };
            let choice = &result["choices"][0];
            let message = &choice["message"];
            let mut calls = rows(&message["tool_calls"]).to_vec();
            if calls.is_empty() && py::str_or_empty(&message["content"]).trim().is_empty() {
                self.fail(&mut who, "empty_final", false).await;
                return Err("empty_final".into());
            }
            let asked = tc_extract_user_texts(&body["messages"]);
            for call in &mut calls {
                let (name, arguments) = (&call["function"]["name"], &call["function"]["arguments"]);
                let arguments = tc_rewrite_tool_args(&py::str(name), &py::str(arguments), &asked);
                call["function"]["arguments"] = arguments.into();
            }
            let (kept, blocked) = tc_filter_calls(&calls, &policy_body);
            let finish = if blocked && kept.is_empty() {
                self.fail(&mut who, "repeated_tool_blocked", true).await;
                if !final_retry {
                    final_retry = true;
                    policy_body = tc_final_request(&policy_body);
                    let last = tc_final_request(&req);
                    req = prune_request_to_context_budget(app, last, max_ctx, 0)?;
                    continue;
                }
                self.chunk(Chunk {
                    content: Some(GUARD_NOTICE),
                    ..Default::default()
                })
                .await;
                "stop"
            } else {
                // The client runs its tools: it only ever sees a complete call that the policy allows.
                for (index, call) in kept.iter().enumerate() {
                    let mut call = call.clone();
                    call["index"] = index.into();
                    let event = json!({"id": self.chat_id, "model": self.model,
                        "object": "chat.completion.chunk", "choices": [{"index": 0,
                            "delta": {"tool_calls": [call]}, "finish_reason": null}]});
                    self.out.send(frame(&event)).await;
                }
                let finish = if kept.is_empty() {
                    choice["finish_reason"].as_str().unwrap_or("stop")
                } else {
                    "tool_calls"
                };
                let parts = EventParts {
                    finish_reason: Some(finish),
                    ..Default::default()
                };
                let done = who.event(app, "done", parts);
                self.event(&done).await;
                finish
            };
            self.chunk(Chunk {
                content: Some(""),
                finish_reason: Some(finish),
                ..Default::default()
            })
            .await;
            self.out.send(sse_done()).await;
            return Ok(());
        }
        Err("bounded_context_retries_exhausted".into())
    }

    async fn participant(&self, attempt: u32, lane: &Lane) -> Result<ParticipantStream, String> {
        let (app, chat_id, (endpoint, served)) =
            (self.app.clone(), self.chat_id.to_owned(), lane.clone());
        // The first look at the machines runs a command.
        tokio::task::spawn_blocking(move || {
            let key = format!("tool-model:{attempt}");
            ParticipantStream::new(
                &app,
                &chat_id,
                &key,
                &served,
                "tool-backend",
                "final",
                &endpoint,
            )
        })
        .await
        .map_err(|why| why.to_string())
    }
}

fn frame(payload: &Value) -> String {
    format!("data: {}\n\n", py::dumps(payload))
}

const GUARD_NOTICE: &str =
    "The model could not finish this request without repeating an unavailable \
                            tool call. The repeated call was blocked before execution.";

fn guard_notice() -> Value {
    json!({"role": "assistant", "content": GUARD_NOTICE})
}

/// The tool model's whole message, with one tool-free attempt when it only repeats failed calls.
async fn guarded_complete(
    app: &Arc<App>,
    body: &Value,
    names: &HashSet<String>,
    chat_id: &str,
) -> Result<Value, ClientToolsError> {
    let mut policy_body = tc_budget_failed_tools(app, body);
    for _ in 0..2 {
        let (mut message, _usage) = client_tools_loop(app, &policy_body, names, chat_id).await?;
        let (kept, blocked) = tc_filter_calls(rows(&message["tool_calls"]), &policy_body);
        if blocked && kept.is_empty() {
            policy_body = tc_final_request(&policy_body);
            continue;
        }
        if blocked {
            message["tool_calls"] = kept.into();
        }
        if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
            for (i, call) in calls.iter_mut().enumerate() {
                if !py::truthy(&call["id"]) {
                    call["id"] = format!("call_{chat_id}_{i}").into();
                }
            }
        }
        return Ok(message);
    }
    Ok(guard_notice())
}

/// A chat completion with client tools, with the council thinking along. Chat calls this one, not vision's
/// `client_tools_complete`, which it wraps.
pub fn tools_council_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let tools = rows(&body["tools"]);
        let first_leg = council_applies(app, body);
        let streamed_followup = !first_leg
            && streaming
            && app.part::<Settings>().council_default
            && !tools.is_empty()
            && !tools_refused(body);
        let failed_followup = !tc_failed_records(&body["messages"]).is_empty();
        if !first_leg && !streamed_followup && !failed_followup {
            return client_tools_complete(app, body, streaming, chat_id, model).await;
        }
        let names: HashSet<String> = tools
            .iter()
            .filter_map(|tool| Some(tool_name(tool).as_str()?.to_owned()))
            .collect();
        let advised = tc_advise(body);
        if !streaming {
            return whole_answer(app, body, advised, names, chat_id, model, !first_leg).await;
        }
        let turn = StreamedTurn {
            // A client with this many tools runs them itself and gets the backend's words as they come.
            live: tools.len() >= 16 || streamed_followup,
            messages: body["messages"].clone(),
            body: advised,
            names,
            chat_id: chat_id.to_owned(),
            model: model.to_owned(),
            followup: !first_leg,
        };
        let app = app.clone();
        let frames = ctx::stream(move |out| async move { turn.run(&app, &out).await });
        sse_response(Box::pin(frames.map(Ok)))
    })
}

async fn whole_answer(
    app: &Arc<App>,
    body: &Value,
    advised: Value,
    names: HashSet<String>,
    chat_id: &str,
    model: &str,
    followup: bool,
) -> Response {
    let trace = Arc::new(Mutex::new(String::new()));
    let (answered, watch_answer) = watch::channel(false);
    let others = {
        let (app, messages, trace) = (app.clone(), body["messages"].clone(), trace.clone());
        ctx::spawn_owned(async move {
            let turn = CouncilTurn {
                emit: Emit::Text(Arc::new(move |text| {
                    let mut trace = trace.lock().unwrap_or_else(PoisonError::into_inner);
                    trace.push_str(&text);
                })),
                turn_id: String::new(),
                caller_template: None,
                followup,
                answered: Some(watch_answer),
                writer: None,
            };
            tools_council(&app, &messages, turn).await;
        })
    };
    let mut message = match guarded_complete(app, &advised, &names, chat_id).await {
        Ok(message) => message,
        Err(why) => {
            crate::warning!("tools-council (json) failed ({why}) -> stock client-tools");
            let answer = if tc_failed_records(&body["messages"]).is_empty() {
                client_tools_complete(app, &advised, false, chat_id, model).await
            } else {
                Json(client_tools_wrap(&guard_notice(), chat_id, model, None)).into_response()
            };
            // The lanes think on until the answer is there.
            drop(others);
            return answer;
        }
    };
    let _ = answered.send(true);
    if rows(&message["tool_calls"]).is_empty() {
        let _ = others.await;
    } else {
        drop(others);
    }
    let thoughts = std::mem::take(&mut *trace.lock().unwrap_or_else(PoisonError::into_inner));
    if !thoughts.is_empty() {
        message["reasoning_content"] = thoughts.into();
    }
    Json(client_tools_wrap(&message, chat_id, model, None)).into_response()
}

struct StreamedTurn {
    live: bool,
    /// The messages as the client sent them; `body` may also name the calls that failed.
    messages: Value,
    body: Value,
    names: HashSet<String>,
    chat_id: String,
    model: String,
    followup: bool,
}

impl StreamedTurn {
    async fn run(self, app: &Arc<App>, out: &Yield) {
        let opening = json!({"id": self.chat_id, "object": "chat.completion.chunk",
            "created": py::now() as i64, "model": self.model, "choices": [
                {"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]});
        out.send(frame(&opening)).await;
        let options = MeshOptions {
            template: Some(self.body["chat_template_kwargs"].clone()).filter(|t| !t.is_null()),
            followup: self.followup,
            ..Default::default()
        };
        let (messages, chat_id, model) = (
            self.messages.clone(),
            self.chat_id.clone(),
            self.model.clone(),
        );
        let mut frames = with_mesh(app, self.answer(app), messages, chat_id, model, options);
        while let Some(next) = frames.next().await {
            let Ok(next) = next else {
                // The request may have called a tool, so it is never sent again.
                let error = json!({"error": {"type": "upstream_error", "code": "incomplete_stream",
                    "message": "The model stream ended before this turn completed."}});
                out.send(frame(&error)).await;
                out.send(sse_done()).await;
                return;
            };
            out.send(next).await;
        }
    }

    fn answer(self, app: &Arc<App>) -> Frames {
        let app = app.clone();
        fallible(move |out| async move {
            let (chat_id, model) = (self.chat_id, self.model);
            if self.live {
                let lane = pick_tool_backend(&app).await?;
                let reply = Reply {
                    app: &app,
                    chat_id: &chat_id,
                    model: &model,
                    out: &out,
                    first_word: first_word(&app),
                };
                return reply.run(&self.body, lane).await;
            }
            let answer = guarded_complete(&app, &self.body, &self.names, &chat_id).await;
            let message = answer.unwrap_or_else(|why| {
                crate::warning!("tools-council tool loop failed: {why}");
                json!({"role": "assistant", "content":
                    "The tool model could not complete this turn; please ask again."})
            });
            let mut chunks = client_tools_sse(message, chat_id, model, None);
            while let Some(chunk) = chunks.next().await {
                out.send(chunk).await;
            }
            Ok(())
        })
    }
}

/// A tool backend that says no word this long after the question gives way to the next lane.
fn first_word(app: &App) -> Duration {
    seconds(dispatch_num(
        app,
        "MIOS_DISPATCH_ANSWER_FIRST_WORD_S",
        "answer_first_word_s",
        90.0,
    ))
}

#[cfg(test)]
mod tests;
