// AI-hint: Serves chat completions and responses: checks a turn's budget, plans it, and answers it as conversation, one verb, several tasks or an agent run.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::{stream::BoxStream, StreamExt};
use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{
    access::{authn::check_inbound_principal, hitlflow::maybe_run_pending_approval},
    app::App,
    context::{
        grounding::{client_env, current_year, get_client_env, ClientEnv},
        scratchpad::{scratchpad_key, scratchpad_rehydrate},
    },
    ctx::{self, TextStream},
    db,
    dbwrite::{db_create, Create},
    dispatch::dispatch_mios_verb,
    kernel::config::{toml_section, Config},
    memory::{knowledge::TurnVolatile, memory::Letta, pg},
    observability::trace::{new_trace_id, SpanId, TraceId},
    py,
    routing::{
        agent_call::{Autonomous, AutonomousSource},
        chat_history::{get_gateway_session, save_gateway_session},
        embedgate::chat_turn,
        fanout::tools_council_complete,
        fanout_guards::{tc_question_facts, SharedFacts},
        oscontrol::{respond_os_control, OsTurn},
        owui::{is_owui_task_prompt, strip_owui_scaffold},
        refine::refine_intent,
        router,
        routing::deterministic_action_route,
        sse::{self, Chunk, EventParts, EventSink, ParticipantStream},
        toolcatalogue::{conversation_key, ensure_action_route, tool_name},
        turn::extract_last_user_text,
        verbcatalog::VerbCatalog,
        vision::{has_client_tools, messages_have_image, vision_complete},
        web_research::{src_turn_init, src_turn_key, web_research_enrich, Sources, SrcTurn},
    },
    scheduler::{
        preempt::{turn_boundary, TurnScheduler},
        sched::sched_priority,
        vram::vram_checkpoint,
    },
    server::{
        enrich::{
            routed_domain, seed_hop_from_headers, RoutedDomain, HOP_HEADER, SRC_TURN_HEADER,
            VIA_HEADER,
        },
        registries::{conv_key, ConvKey, VerbSets},
        settings::Settings,
    },
    transport::mcp_gateway::dispatch_agent_command,
};

mod budget;
mod handlers;
mod location;
mod model;
mod plain;
mod plan;
mod responses;
mod window;

use location::{ask_for_location, missing_location, prompt_response, Missing};

/// `_record_active`: model and tool calls of this turn are stored in the `session` table. Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordActive(pub bool);

/// `_replay_active`: model and tool calls of this turn are answered from the recorded queues. Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReplayActive(pub bool);

/// `_in_exec_tool_calls`: the tool loop records and replays the verbs it dispatches, so the dispatcher must not.
/// Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InExecToolCalls(pub bool);

/// Recorded `session` rows (`kind`, `meta`), oldest first. Clones share one queue, so a row taken in one task is
/// gone for all of them.
#[derive(Clone, Default)]
pub struct ReplayQueue(Arc<Mutex<VecDeque<Value>>>);

impl ReplayQueue {
    pub fn new(rows: Vec<Value>) -> Self {
        ReplayQueue(Arc::new(Mutex::new(rows.into())))
    }

    /// `q.pop(0)`, or None when nothing recorded is left.
    pub fn pop(&self) -> Option<Value> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

/// `_replay_llm_queue`: `meta.completion` of each row is a model's reply.
#[derive(Clone, Default)]
pub struct ReplayLlmQueue(pub ReplayQueue);

/// `_replay_tool_queue`: `meta.output` and `meta.success` of each row are a verb's result.
#[derive(Clone, Default)]
pub struct ReplayToolQueue(pub ReplayQueue);

/// What the kernel handlers read of the `**ctx` that `chat_completions_logic` passes through the dispatcher.
/// Python's `request` is not here: `dag_exec` watches the client itself.
#[derive(Clone, Debug)]
struct Turn {
    /// The refined plan; an empty object when there is none.
    refined: Value,
    /// The request body.
    body: Value,
    messages: Vec<Value>,
    last_user_text: String,
    streaming: bool,
    chat_id: String,
    model: String,
    session_id: String,
    persona_system: String,
    force_council: bool,
    /// `mios_flags.force_delegate` as the client sent it, None when falsy; only a string names an agent.
    force_delegate: Option<Value>,
    force_tool: bool,
    /// The routing decision for a message that follows up on an earlier launch.
    launch_followup: Option<Value>,
    /// The request came from another agent-pipe's turn (it carries the source-turn header).
    incoming_turn: bool,
    /// False when the client asked for `store: false`.
    store_response: bool,
}

// ---- replies -------------------------------------------------------------------------------------

fn new_chat_id() -> String {
    format!("chatcmpl-{}", py::head(&py::uuid_hex(), 24))
}

/// An error in the OpenAI form.
fn error_response(status: u16, message: &str, kind: &str, code: &str) -> Response {
    let error = json!({"error": {"message": message, "type": kind, "code": code}});
    plain::json_reply(status, error)
}

/// The refusal of a Responses request's `input`.
fn input_error(message: &str) -> Response {
    let error = json!({"error": {
        "message": message, "type": "invalid_request_error", "param": "input"}});
    plain::json_reply(400, error)
}

/// The whole answer as a chat completion.
pub(super) fn completion(chat_id: &str, model: &str, text: &str) -> Response {
    let body = json!({
        "id": chat_id, "object": "chat.completion", "created": py::now() as i64, "model": model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"}],
    });
    plain::json_reply(200, body)
}

fn role_chunk(chat_id: &str, model: &str) -> String {
    let chunk = Chunk {
        content: Some(""),
        role: Some("assistant"),
        ..Chunk::default()
    };
    sse::sse_chunk(chunk, chat_id, model)
}

fn stop_chunk(chat_id: &str, model: &str) -> String {
    let chunk = Chunk {
        content: Some(""),
        finish_reason: Some("stop"),
        ..Chunk::default()
    };
    sse::sse_chunk(chunk, chat_id, model)
}

/// A stream whose pieces need not end between characters, as `sse::sse_response` asks.
fn event_response(body: Body) -> Response {
    let kind = [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")];
    (kind, body).into_response()
}

fn event_stream(texts: TextStream) -> Response {
    sse::sse_response(texts.map(Ok).boxed())
}

fn is_stream(response: &Response) -> bool {
    let kind = response.headers().get(header::CONTENT_TYPE);
    kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"))
}

async fn body_json(response: Response) -> Result<Value, String> {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// A header with something in it, read as Latin-1.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.as_bytes();
    let text: String = value.iter().map(|byte| char::from(*byte)).collect();
    Some(text).filter(|text| !text.is_empty())
}

/// Which schedule or rule started the turn; None when a person did.
fn unattended_source(body: &Value) -> Option<String> {
    let meta = &body["metadata"];
    py::truthy(&meta["mios_autonomous"]).then(|| {
        ["mios_source", "rule_id", "schedule_id", "cron_id"]
            .iter()
            .map(|key| &meta[*key])
            .find(|value| py::truthy(value))
            .map_or_else(|| "autonomous".to_owned(), py::str)
    })
}

fn append_system(body: &mut Value, text: String) {
    if let Some(messages) = body["messages"].as_array_mut() {
        messages.push(json!({"role": "system", "content": text}));
    }
}

// ---- the turn ------------------------------------------------------------------------------------

/// A turn on its way to the handlers.
struct Pending {
    turn: Turn,
    /// The schedule or rule that started it.
    source: Option<String>,
    /// Its model and tool calls come from a recording.
    replay: bool,
    /// The answer joins the stored gateway session.
    save: bool,
}

/// What becomes of a turn once it is planned.
#[derive(PartialEq)]
enum Next {
    AskLocation,
    Answer,
}

impl Pending {
    /// Nobody and nothing but the text decides where this turn goes, so a missing location may end it.
    fn may_ask_location(&self) -> bool {
        let turn = &self.turn;
        !(turn.incoming_turn
            || turn.force_council
            || turn.force_delegate.is_some()
            || turn.launch_followup.is_some())
    }

    /// Take the plan over, correct it, and wait for the turn's place in the queue.
    async fn settle(&mut self, app: &Arc<App>, refined: Option<Value>) -> Next {
        let turn = &mut self.turn;
        let mut refined = refined.filter(Value::is_object);
        if !turn.incoming_turn {
            // A desktop, app, file or terminal request never goes to a chat without tools.
            let verbs = &app.part::<VerbCatalog>().verbs;
            let messages = &turn.body["messages"];
            refined = ensure_action_route(app, refined, &turn.last_user_text, messages, verbs);
        }
        let mut missing = Missing::No;
        if self.may_ask_location() && !self.replay {
            let text = &self.turn.last_user_text;
            missing = missing_location(app, text, refined.as_ref(), &get_client_env());
        }
        match missing {
            Missing::No => {}
            Missing::Pure => return Next::AskLocation,
            Missing::Mixed => {
                refined.get_or_insert_with(|| json!({}))["_missing_location"] = true.into();
            }
        }
        let live = |plan: &Value| {
            ["local_state", "news", "web", "needs_location"]
                .iter()
                .any(|key| py::truthy(&plan[*key]))
        };
        let volatile = missing == Missing::Mixed || refined.as_ref().is_some_and(live);
        ctx::set(TurnVolatile(volatile));

        let mut priority = sched_priority(app, refined.as_ref());
        if self.source.is_some() {
            priority = priority.min(app.part::<Settings>().autonomous_priority);
        }
        let turn = &mut self.turn;
        turn_boundary(app, &turn.chat_id, priority).await;
        let scheduler = app.part::<TurnScheduler>();
        if scheduler.queue_enable {
            scheduler.queue.enqueue(&turn.chat_id, priority);
            scheduler.queue.dispatch();
        }
        turn.refined = refined.unwrap_or_else(|| json!({}));
        Next::Answer
    }

    fn admit(&self, app: &Arc<App>) -> Result<budget::Admitted, String> {
        let turn = &self.turn;
        let conversation = scratchpad_key(&turn.body, &turn.chat_id);
        budget::admit(app, &conversation, self.source.as_deref(), &turn.chat_id).map_err(|why| {
            crate::warning!("budget: turn {} refused: {why}", turn.chat_id);
            format!(
                "I'm pausing here: this conversation has reached its aggregate compute budget for \
                 now ({why}). Please try again shortly, or rephrase as a single focused request."
            )
        })
    }

    /// Plan and answer the turn, and send the whole answer back at once.
    async fn reply(mut self, app: &Arc<App>) -> Result<Response, String> {
        let mut refined = None;
        if !self.turn.incoming_turn {
            vram_checkpoint(app).await;
            refined = plan::plan(app, &self.turn.last_user_text, &self.turn.messages).await?;
        }
        let next = self.settle(app, refined).await;
        let (chat_id, model) = (self.turn.chat_id.clone(), self.turn.model.clone());
        if next == Next::AskLocation {
            let reply = ask_for_location(app, &self.turn.last_user_text).await;
            return Ok(completion(&chat_id, &model, &reply));
        }
        let _held = match self.admit(app) {
            Ok(held) => held,
            Err(halt) => return Ok(completion(&chat_id, &model, &halt)),
        };
        let mode = router::route(app, Some(&self.turn.refined)).mode;
        crate::info!("routing mode={}", mode.as_str());
        let saved = self.save.then(|| {
            let turn = &self.turn;
            (turn.session_id.clone(), turn.messages.clone())
        });
        let response = handlers::run_mode(app, mode, self.turn).await?;
        let Some((session, mut messages)) = saved.filter(|_| !is_stream(&response)) else {
            return Ok(response);
        };
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|e| e.to_string())?;
        let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
        // A reply that only calls tools has a null content, which is kept as well.
        match answer["choices"][0]["message"].get("content") {
            None => crate::warning!("session {session} not saved: the reply has no answer"),
            Some(content) => {
                messages.push(json!({"role": "assistant", "content": content}));
                save_gateway_session(app, &session, &messages).await;
            }
        }
        Ok(Response::from_parts(parts, body.into()))
    }

    /// The same as a stream that shows the plan as it is made.
    fn stream(self, app: &Arc<App>) -> Response {
        let saved = self.save.then(|| {
            let turn = &self.turn;
            (turn.session_id.clone(), turn.messages.clone())
        });
        let texts = {
            let app = app.clone();
            ctx::try_stream(move |out| async move { self.produce(&app, &out).await })
        };
        sse::sse_response(match saved {
            Some((session, messages)) => keep_answer(app, texts, session, messages),
            None => texts,
        })
    }

    async fn produce(mut self, app: &Arc<App>, out: &ctx::Yield) -> Result<(), String> {
        let (chat_id, model) = (self.turn.chat_id.clone(), self.turn.model.clone());
        let status = |emoji: &str, label: &str, detail: Option<&str>| {
            sse::sse_status(app, &chat_id, &model, emoji, label, false, detail)
        };
        let mut refined = None;
        if !self.turn.incoming_turn {
            let phase = sse::sse_status_phase(app, &chat_id, &model, "refine", false, None);
            out.send(phase).await;
            let label = "Refining intent & decomposing plan...";
            out.send(status("🧠", label, None)).await;
            vram_checkpoint(app).await;
            refined = if plan::rules_plan(app, &self.turn.last_user_text).await {
                Some(plan::plan_by_rules(app, &self.turn.last_user_text))
            } else {
                refine_aloud(app, &self.turn, out).await?
            };
        }
        if self.settle(app, refined).await == Next::AskLocation {
            let reply = ask_for_location(app, &self.turn.last_user_text).await;
            out.send(role_chunk(&chat_id, &model)).await;
            location::say(app, out, reply, &chat_id, &model).await;
            return Ok(());
        }
        if py::truthy(&self.turn.refined) {
            let (label, detail) = describe(&self.turn.refined);
            out.send(status("📋", &label, None)).await;
            out.send(status("📋", "Refinement summary", Some(&detail)))
                .await;
        }
        let _held = match self.admit(app) {
            Ok(held) => held,
            Err(halt) => {
                location::say(app, out, halt, &chat_id, &model).await;
                return Ok(());
            }
        };
        let mode = router::route(app, Some(&self.turn.refined)).mode;
        crate::info!("routing mode={} (stream)", mode.as_str());
        let answered = match handlers::run_mode(app, mode, self.turn).await {
            Ok(response) => pass_on(response, out, &chat_id, &model).await,
            Err(why) => Err(why),
        };
        if let Err(why) = answered {
            crate::warning!("streaming dispatch failed: {why}");
            let error = json!({"error": {"type": "server_error", "code": "dispatch_failed",
                "message": "Agent dispatch failed"}});
            out.send(format!("data: {}\n\n", py::dumps(&error))).await;
            out.send(sse::sse_done()).await;
        }
        Ok(())
    }
}

/// The plan of the refine model, whose stream is shown while it thinks.
async fn refine_aloud(
    app: &Arc<App>,
    turn: &Turn,
    out: &ctx::Yield,
) -> Result<Option<Value>, String> {
    let (send, mut events) = mpsc::channel::<Value>(1);
    let on_event: EventSink = Arc::new(move |event| {
        let send = send.clone();
        Box::pin(async move {
            let _ = send.send(event).await;
        })
    });
    let mut task = {
        let (app, text) = (app.clone(), turn.last_user_text.clone());
        let (history, template) = (
            turn.messages.clone(),
            turn.body.get("chat_template_kwargs").cloned(),
        );
        // Cancelled with this turn, because it is dropped with it.
        ctx::spawn_owned(async move {
            refine_intent(&app, &text, &history, Some(on_event), template.as_ref()).await
        })
    };
    let mut attempts: BTreeMap<i64, ParticipantStream> = BTreeMap::new();
    let mut closed = BTreeSet::new();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut plan = None;
    loop {
        let event = tokio::select! {
            biased;
            event = events.recv() => event,
            done = &mut task, if plan.is_none() => {
                plan = Some(done);
                // No more can come once the task and its sender are gone.
                events.close();
                continue;
            }
        };
        let Some(event) = event else { break };
        let attempt = py::int(&event["attempt"]).unwrap_or(0);
        let participant = attempts.entry(attempt).or_insert_with(|| {
            ParticipantStream::new(
                app,
                &turn.chat_id,
                &format!("intent:{attempt}"),
                &text(&event["model"]),
                "refine",
                "refine",
                &text(&event["endpoint"]),
            )
        });
        let kind = text(&event["kind"]);
        let parts = EventParts {
            text: event["text"].as_str(),
            model: event["model"].as_str(),
            finish_reason: event["finish_reason"].as_str(),
            error: event["error"].as_str(),
            endpoint: None,
        };
        let mut shown = participant.event(app, &kind, parts);
        if py::truthy(&event["buffered"]) {
            shown["buffered"] = true.into();
        }
        if ["done", "error"].contains(&kind.as_str()) {
            closed.insert(attempt);
        }
        out.send(sse::sse_participant(&shown, &turn.chat_id, &turn.model))
            .await;
    }
    let plan = match plan {
        Some(done) => done,
        None => task.await,
    };
    let plan = plan.unwrap_or_else(|why| {
        crate::error!("the refine task failed: {why}");
        Ok(None)
    })?;
    for (attempt, participant) in &mut attempts {
        if !closed.contains(attempt) {
            let parts = EventParts {
                error: Some("refine_unavailable"),
                ..EventParts::default()
            };
            let event = participant.event(app, "error", parts);
            out.send(sse::sse_participant(&event, &turn.chat_id, &turn.model))
                .await;
        }
    }
    Ok(plan)
}

/// A plan in one line, and in full.
fn describe(refined: &Value) -> (String, String) {
    let intent = py::str(&refined["intent"]);
    let mut label = format!("Refined intent: {intent}");
    let mut detail = format!("💭 [refine] classified intent as '{intent}'\n");
    if py::truthy(&refined["refined_text"]) {
        let text = py::str(&refined["refined_text"]);
        label.push_str(&format!(" | Plan: {text}"));
        detail.push_str(&format!("🎯 refined query: '{text}'\n"));
    }
    if py::truthy(&refined["intended_outcome"]) {
        let outcome = py::str(&refined["intended_outcome"]);
        detail.push_str(&format!("🏁 intended outcome: '{outcome}'\n"));
    }
    if let Some(tasks) = refined["tasks"].as_array().filter(|t| !t.is_empty()) {
        label.push_str(&format!(" ({} tasks planned)", tasks.len()));
        detail.push_str("📋 planned tasks:\n");
        for task in tasks {
            let is = |key: &str| py::str(&task[key]);
            detail.push_str(&format!(
                "  - {}: {} (web={}, local={})\n",
                is("title"),
                is("refined_text"),
                is("web"),
                is("local_state")
            ));
        }
    }
    (label, detail)
}

/// Send a handler's answer on. A piece of a stream may end inside a character.
async fn pass_on(
    response: Response,
    out: &ctx::Yield,
    chat_id: &str,
    model: &str,
) -> Result<(), String> {
    if !is_stream(&response) {
        let body = body_json(response).await?;
        if body["error"].is_object() {
            let error = json!({"error": body["error"]});
            out.send(format!("data: {}\n\n", py::dumps(&error))).await;
        } else {
            let message = body["choices"][0]["message"].as_object();
            let content = message.and_then(|message| message.get("content"));
            let chunk = Chunk {
                content: content.ok_or("the answer has no content")?.as_str(),
                ..Chunk::default()
            };
            out.send(sse::sse_chunk(chunk, chat_id, model)).await;
            out.send(stop_chunk(chat_id, model)).await;
        }
        out.send(sse::sse_done()).await;
        return Ok(());
    }
    let mut pieces = response.into_body().into_data_stream();
    let mut held: Vec<u8> = Vec::new();
    while let Some(piece) = pieces.next().await {
        held.extend_from_slice(&piece.map_err(|e| e.to_string())?);
        let whole = match std::str::from_utf8(&held) {
            Ok(_) => held.len(),
            Err(why) if why.error_len().is_none() => why.valid_up_to(),
            Err(_) => held.len(),
        };
        let rest = held.split_off(whole);
        let text = String::from_utf8_lossy(&std::mem::replace(&mut held, rest)).into_owned();
        if !text.is_empty() {
            out.send(text).await;
        }
    }
    if !held.is_empty() {
        out.send(String::from_utf8_lossy(&held)).await;
    }
    Ok(())
}

/// The same stream; when it is complete, its answer is added to the stored session.
fn keep_answer(
    app: &Arc<App>,
    mut texts: BoxStream<'static, Result<String, String>>,
    session: String,
    mut messages: Vec<Value>,
) -> BoxStream<'static, Result<String, String>> {
    let app = app.clone();
    ctx::try_stream(move |out| async move {
        let mut answer: Option<String> = None;
        while let Some(piece) = texts.next().await {
            let piece = piece?;
            for data in piece.lines().filter_map(|line| line.strip_prefix("data: ")) {
                if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                    let choice = &chunk["choices"][0];
                    let delta = &choice["delta"]["content"];
                    let whole = &choice["message"]["content"];
                    let whole = whole.as_str().filter(|text| !text.is_empty());
                    if let Some(text) = delta.as_str().or(whole) {
                        answer.get_or_insert_default().push_str(text);
                    }
                }
            }
            out.send(piece).await;
        }
        if let Some(answer) = answer {
            messages.push(json!({"role": "assistant", "content": answer}));
            save_gateway_session(&app, &session, &messages).await;
        }
        Ok(())
    })
}

/// Put `ReplayActive` and the recorded calls of `session` in place.
async fn load_replay(app: &Arc<App>, session: &str) {
    let sql = "SELECT kind, meta FROM session \
               WHERE owui_chat_id = %s AND (kind = 'llm_io' OR kind = 'tool_io') \
               ORDER BY chain_seq ASC";
    let rows = pg::execute(app, sql, &json!([session])).await;
    let rows = rows.unwrap_or_default();
    let of = |kind: &str| -> Vec<Value> {
        let rows = rows.iter().filter(|row| row["kind"] == kind);
        rows.cloned().collect()
    };
    let (models, tools) = (of("llm_io"), of("tool_io"));
    crate::info!(
        "replay: {} model replies and {} tool results of session {session}",
        models.len(),
        tools.len()
    );
    ctx::set(ReplayLlmQueue(ReplayQueue::new(models)));
    ctx::set(ReplayToolQueue(ReplayQueue::new(tools)));
    ctx::set(ReplayActive(true));
}

/// The system prompts MiOS itself writes, which some clients send back.
fn is_own_prompt(message: &Value) -> bool {
    const MARKS: [&str; 3] = [
        "# MiOS Grounding / Knowledge Base",
        "Operate under `/MiOS.md`.",
        "You are the MiOS local agent.",
    ];
    let content = py::str_or_empty(&message["content"]);
    (message["role"] == "system" || message["role"] == "developer")
        && MARKS.iter().any(|mark| content.contains(mark))
}

/// `chat_completions_logic` for a checked body.
async fn chat_completion(
    app: &Arc<App>,
    headers: &HeaderMap,
    mut body: Value,
) -> Result<Response, String> {
    let config = app.part::<Config>();
    let header = |name: &str| header_text(headers, name);
    let mut messages = body["messages"].as_array().cloned().unwrap_or_default();

    // A request that wants no tools gets a plain answer: no plan, and no pending approval is used up.
    let last_raw = messages.iter().rev().find(|m| m["role"] == "user");
    let last_raw = last_raw.and_then(|m| m["content"].as_str()).unwrap_or("");
    let utility = !last_raw.is_empty() && !has_client_tools(&body) && is_owui_task_prompt(last_raw);
    let tool_free = py::str_or_empty(&body["tool_choice"]).trim().to_lowercase() == "none";
    ctx::set(RecordActive(false));
    ctx::set(ReplayActive(false));
    let stranger = || {
        let caller = header("authorization").unwrap_or_default();
        let key = caller.strip_prefix("Bearer ").unwrap_or(&caller).trim();
        !config.ingress_key.is_empty()
            && key != config.ingress_key
            && check_inbound_principal(app, key).is_none()
    };
    let unauthorized = || {
        let error = json!({"error": {
            "message": "unauthorized", "type": "invalid_request_error"}});
        plain::json_reply(401, error)
    };
    if tool_free || utility {
        // `read_chat_request` has already checked the caller of a tool-free request.
        if !tool_free && stranger() {
            return Ok(unauthorized());
        }
        if utility && body.get("chat_template_kwargs").is_none() {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        return Ok(plain::complete(app, &body).await);
    }

    let streaming = py::truthy(&body["stream"]);
    // An agent command is not planned, replayed or tried again. One further up in the history does not count.
    let command = py::strip(last_raw);
    if command.split(py::is_space).next() == Some("/agent")
        && messages.last().is_some_and(|m| m["role"] == "user")
    {
        if stranger() {
            return Ok(unauthorized());
        }
        let result = py::dumps(&dispatch_agent_command(app, command).await);
        let model = Some(&body["model"]).filter(|model| py::truthy(model));
        let model = model.map_or_else(|| config.backend_model.clone(), py::str);
        return Ok(prompt_response(
            app,
            result,
            streaming,
            &new_chat_id(),
            &model,
        ));
    }

    let store = body["store"] != false;
    let meta = body["metadata"].clone();
    let session = [&meta["chat_id"], &meta["session_id"]];
    let session = session.into_iter().find(|id| py::truthy(id)).map(py::str);
    let keeps_session = store
        && (header("x-mios-session-replay").is_some()
            || py::truthy(&meta["session_replay"])
            || py::truthy(&toml_section(app, "gateway")["session_replay"]));
    if let Some(session) = session.filter(|_| keeps_session) {
        let mut history = get_gateway_session(app, &session).await;
        if !history.is_empty() && history.len() < messages.len() {
            history.extend(messages.drain(history.len()..));
            messages = history;
        }
    }
    messages.retain(|message| !is_own_prompt(message));
    let mut text = extract_last_user_text(&messages);
    let question = strip_owui_scaffold(&text);
    if question != text {
        let last = messages.iter_mut().rev();
        let mut last = last.filter(|m| m["role"] == "user" && m["content"].is_string());
        if let Some(message) = last.next() {
            message["content"] = question.as_str().into();
        }
        text = question;
    }
    body["messages"] = messages.clone().into();
    let model = Some(&body["model"]).filter(|model| py::truthy(model));
    let model = model.map_or_else(|| config.backend_model.clone(), py::str);
    let chat_id = new_chat_id();
    // Clients that send no chat id still get one key for the conversation, so that an approval is still there at "yes".
    let fallback = conversation_key(&body, headers).unwrap_or_else(|| chat_id.clone());
    let conversation = scratchpad_key(&body, &fallback);
    ctx::set(ConvKey(conversation.clone()));
    scratchpad_rehydrate(app, &conversation).await;

    ctx::set(ReplayLlmQueue::default());
    ctx::set(ReplayToolQueue::default());
    let observing = toml_section(app, "observability");
    let replay = py::truthy(&observing["replay_mode"]) || header("x-mios-replay").is_some();
    if replay {
        let recorded = header("x-mios-replay-session").unwrap_or_else(|| conversation.clone());
        load_replay(app, &recorded).await;
    } else if store && py::truthy(&observing["record_mode"]) {
        ctx::set(RecordActive(true));
        crate::info!("recording session {conversation}");
    }

    if store {
        let tools = body.get("tools").cloned();
        let key = match conversation.as_str() {
            "" => "default",
            key => key,
        };
        if let Some(letta) = &app.part::<Letta>().0 {
            window::trim_external(app, letta, &messages, tools.as_ref(), key).await;
        } else {
            if let Err(why) = window::trim(app, &mut messages, tools.as_ref(), key).await {
                crate::warning!("the conversation was not shortened: {why}");
            }
            body["messages"] = messages.clone().into();
        }
    }
    let approved =
        maybe_run_pending_approval(app, &text, Some(&conversation), &chat_id, &model, streaming);
    if let Some(response) = approved.await {
        return Ok(response);
    }

    ctx::set(Sources::default());
    let trace = header("x-mios-trace").map(|id| id.trim().to_owned());
    let trace = trace.filter(|id| !id.is_empty());
    ctx::set(TraceId(trace.unwrap_or_else(new_trace_id)));
    ctx::set(SpanId::default());
    let (hop, via) = (header(HOP_HEADER), header(VIA_HEADER));
    seed_hop_from_headers(app, hop.as_deref(), via.as_deref());
    let incoming = header(SRC_TURN_HEADER);
    let incoming_turn = incoming.is_some();
    match incoming {
        Some(turn) => {
            ctx::set(SrcTurn(turn));
        }
        None => {
            ctx::set(SrcTurn(src_turn_key()));
            src_turn_init(app);
        }
    }
    ctx::set(ClientEnv(client_env(app, &body, Some(headers)).await));
    ctx::set(RoutedDomain(None));
    let source = unattended_source(&body);
    ctx::set(Autonomous(source.is_some()));
    ctx::set(AutonomousSource(source.clone()));

    let flags = &body["mios_flags"];
    let persona: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "system" || m["role"] == "developer")
        .map(|m| py::str_or_empty(&m["content"]).trim().to_owned())
        .filter(|content| !content.is_empty())
        .collect();
    let mut pending = Pending {
        turn: Turn {
            refined: json!({}),
            last_user_text: text,
            streaming,
            chat_id,
            model,
            session_id: String::new(),
            persona_system: py::head(&persona.join("\n\n"), 2000).to_owned(),
            force_council: py::truthy(&flags["force_council"]),
            force_delegate: Some(flags["force_delegate"].clone()).filter(py::truthy),
            force_tool: py::truthy(&flags["force_tool"]),
            launch_followup: None,
            incoming_turn,
            store_response: store,
            messages,
            body,
        },
        source,
        replay,
        save: false,
    };
    if let Some(response) = answer_at_once(app, &mut pending).await {
        return Ok(response);
    }
    let turn = &mut pending.turn;
    let client_tools = config.client_tools_passthrough && has_client_tools(&turn.body);
    let facts = if client_tools {
        tc_question_facts(
            app,
            &turn.body["messages"],
            Some(&conv_key()),
            &turn.last_user_text,
            Some(&get_client_env()),
        )
    } else {
        SharedFacts::default()
    };
    let known = lock(&facts).domain.clone();
    let domain = match known {
        Some(domain) => domain,
        None => {
            let domain = crate::routing::classify::route_domain(app, &turn.last_user_text).await;
            lock(&facts).domain = Some(domain.clone());
            domain
        }
    };
    ctx::set(RoutedDomain(domain));
    if client_tools {
        return Ok(client_tools_turn(app, pending, &facts).await);
    }

    turn.session_id = open_session(app, &turn.model).await;
    pending.save = keeps_session && !pending.turn.session_id.is_empty();
    if streaming {
        return Ok(pending.stream(app));
    }
    pending.reply(app).await
}

fn lock(
    facts: &SharedFacts,
) -> std::sync::MutexGuard<'_, crate::routing::fanout_guards::QuestionFacts> {
    facts.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The answers that need no route: an image, one exact desktop action, and the question for a missing location.
async fn answer_at_once(app: &Arc<App>, pending: &mut Pending) -> Option<Response> {
    let may_ask = pending.may_ask_location() && !pending.replay && pending.source.is_none();
    let turn = &mut pending.turn;
    let (chat_id, model) = (&turn.chat_id, &turn.model);
    if app.part::<Settings>().vision_enable && messages_have_image(&turn.body["messages"]) {
        return Some(vision_complete(app, &turn.body, turn.streaming, chat_id, model).await);
    }
    if !may_ask {
        return None;
    }
    let verbs = app.part::<VerbSets>();
    let fast = |plan: &Value| {
        let tool = plan["tool"].as_str();
        tool.is_some_and(|tool| verbs.fastpath.contains(tool))
    };
    // The dispatcher still applies permissions, quotas and the desktop policy to an exact action.
    let mut action = deterministic_action_route(app, &turn.last_user_text);
    if action.is_none() {
        if let Some(followup) = handlers::launch_followup(app, &turn.last_user_text) {
            if followup["intent"] == "dispatch" && fast(&followup) {
                action = Some(followup);
            } else if followup["followup_kind"] == "status" || followup["followup_kind"] == "retry"
            {
                turn.launch_followup = Some(followup);
            }
        }
    }
    if let Some(action) = action.filter(fast) {
        let args = Some(action["args"].clone()).filter(py::truthy);
        let args = args.unwrap_or_else(|| json!({}));
        let tool = action["tool"].as_str().unwrap_or_default();
        let os = OsTurn {
            streaming: turn.streaming,
            chat_id,
            model,
            session_id: None,
            last_user_text: &turn.last_user_text,
            persona_system: &turn.persona_system,
        };
        return Some(respond_os_control(app, tool, &args, Some(&action), os).await);
    }
    let missing = missing_location(app, &turn.last_user_text, None, &get_client_env());
    if turn.launch_followup.is_some() || missing != Missing::Pure {
        return None;
    }
    let reply = ask_for_location(app, &turn.last_user_text).await;
    Some(prompt_response(app, reply, turn.streaming, chat_id, model))
}

/// Open the turn's row. Its id comes from the older store; "" when that keeps none, as while PostgreSQL is primary.
async fn open_session(app: &Arc<App>, model: &str) -> String {
    let options = Create {
        now_fields: &["started_at"],
        extra: "RETURN id",
        passport_sign: false,
        ..Create::default()
    };
    let row = json!({"platform": "mios-agent-pipe", "model": model});
    let answer = db::post(app, &db_create(app, "session", &row, options)).await;
    let last = answer
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.last());
    last.map(|last| py::str_or_empty(&last["result"][0]["id"]))
        .unwrap_or_default()
}

/// A turn whose client brought its own tools: what the server finds out goes in as system messages.
async fn client_tools_turn(app: &Arc<App>, mut pending: Pending, facts: &SharedFacts) -> Response {
    let may_ask = pending.may_ask_location();
    let turn = &mut pending.turn;
    let text = turn.last_user_text.as_str();
    if may_ask {
        match missing_location(app, text, None, &get_client_env()) {
            Missing::No => {}
            Missing::Pure => {
                let reply = ask_for_location(app, text).await;
                return prompt_response(app, reply, turn.streaming, &turn.chat_id, &turn.model);
            }
            Missing::Mixed => append_system(
                &mut turn.body,
                "LOCATION UNAVAILABLE THIS TURN: User location is not set. \
                 Do NOT guess a city from timezone and do NOT call web_search or \
                 fetch_page for weather or local-location facts. State plainly in \
                 the weather/location section that location is unset."
                    .into(),
            ),
        }
    }
    if let Some(followup) = &turn.launch_followup {
        let advice = "Verify open windows via list_windows/cu_window_list or report this factual \
            status accurately; do NOT answer from unrelated memory.";
        append_system(&mut turn.body, handlers::launch_context(followup, advice));
    }
    let tools = turn.body["tools"].as_array().into_iter().flatten();
    let names: HashSet<String> = tools.map(tool_name).collect();
    let domain = routed_domain();
    // With a web search of its own the client's loop looks things up, where the person sees it.
    if !turn.incoming_turn
        && !text.is_empty()
        && domain.as_deref() == Some("web")
        && !names.contains("web_search")
    {
        let known = lock(facts).web.clone();
        let found = match known {
            Some(found) => found,
            None => {
                let found = research(app, text).await;
                lock(facts).web = Some(found.clone());
                found
            }
        };
        if !found.trim().is_empty() {
            append_system(&mut turn.body, found);
            crate::info!("client tools: web findings added");
        }
    }
    if domain.as_deref() == Some("files")
        && !names.contains("everything_search")
        && !names.contains("fs_search")
    {
        if let Some(found) = find_named_file(app, text).await {
            append_system(&mut turn.body, found);
            crate::info!("client tools: file search results added");
        }
    }
    let count = turn.body["tools"].as_array().map_or(0, Vec::len);
    crate::info!("client tools: {count} tool(s) passed on");
    tools_council_complete(app, &turn.body, turn.streaming, &turn.chat_id, &turn.model).await
}

/// Web findings for a question; "" when it is conversation after all.
async fn research(app: &Arc<App>, text: &str) -> String {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:19|20)[0-9]{2}\b").unwrap_or_else(|e| unreachable!("{e}"))
    });
    let mut refined = match plan::plan(app, text, &[]).await {
        Ok(plan) => plan.filter(py::truthy),
        Err(why) => {
            crate::warning!("client tools: web search skipped: {why}");
            return String::new();
        }
    };
    let mut query = text.to_owned();
    if let Some(plan) = &mut refined {
        if plan["intent"] == "chat" {
            return String::new();
        }
        let better = py::str_or_empty(&plan["refined_text"]).trim().to_owned();
        if !better.is_empty() {
            query = better;
        }
        let recent = py::truthy(&plan["news"]) || py::truthy(&plan["needs_recency"]);
        if recent && !YEAR.is_match(&query) {
            query = format!("{query} {}", current_year()).trim().to_owned();
            plan["refined_text"] = query.as_str().into();
        }
    }
    web_research_enrich(app, &query, refined.as_mut(), None, false).await
}

/// Where the file a question names is on this machine, for the model; None when it names none or none is found.
async fn find_named_file(app: &Arc<App>, text: &str) -> Option<String> {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"['"]([^'"]+\.[A-Za-z0-9]{1,8})['"]"#).unwrap_or_else(|e| unreachable!("{e}"))
    });
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b([\w.+-]+\.[A-Za-z0-9]{1,8})\b").unwrap_or_else(|e| unreachable!("{e}"))
    });
    let name = QUOTED.captures(text).or_else(|| BARE.captures(text))?;
    let name = name[1].trim();
    let catalog = app.part::<VerbCatalog>();
    let mut hits = Vec::new();
    for verb in ["everything_search", "fs_search"] {
        if name.is_empty() || catalog.verbs.get(verb).is_none() {
            continue;
        }
        let Ok(result) = dispatch_mios_verb(app, verb, &json!({"query": name}), None).await else {
            continue;
        };
        let said = [&result["output"], &result["result"], &result];
        let said = said.into_iter().find(|said| py::truthy(said));
        let said = said.map(py::str).unwrap_or_default();
        let said = said.trim();
        if !["", "{}", "null", "[]", "\"\""].contains(&said) {
            hits.push(format!("{verb} -> {}", py::head(said, 1500)));
        }
    }
    (!hits.is_empty()).then(|| {
        format!(
            "LIVE local file-search results for '{name}' on THIS machine (real paths). To answer, \
             read_file the ACTUAL path below; do NOT invent a path or answer from memory:\n{}",
            hits.join("\n")
        )
    })
}

// ---- routes --------------------------------------------------------------------------------------

/// What the client sees of a failure that has no answer of its own.
fn failed(why: &str) -> Response {
    crate::error!("chat request failed: {why}");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

async fn chat_completions(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = match sse::read_chat_request(&app, &headers, &bytes).await {
        Ok(body) => body,
        Err(refusal) => return refusal,
    };
    if !py::truthy(&body["stream"]) {
        let _turn = chat_turn(&app);
        return match chat_completion(&app, &headers, body).await {
            Ok(response) => sse::disconnect_aware_response(&app, response),
            Err(why) => failed(&why),
        };
    }
    let interval = py::float(&toml_section(&app, "agent_pipe")["stream_keepalive_s"]);
    let model = Some(&body["model"]).filter(|model| py::truthy(model));
    let model = model.map_or_else(|| app.part::<Config>().backend_model.clone(), py::str);
    let include_usage = py::truthy(&body["stream_options"]["include_usage"]);
    let started = interval.ok_or_else(String::new).and_then(|interval| {
        let owned = app.clone();
        let respond = Box::pin(async move { chat_completion(&owned, &headers, body).await });
        let turn = chat_turn(&app);
        sse::deferred_chat_response(&app, respond, interval, &model, include_usage, turn)
    });
    started.unwrap_or_else(|_| {
        error_response(
            503,
            "agent_pipe.stream_keepalive_s must be finite and positive",
            "server_error",
            "invalid_stream_config",
        )
    })
}

async fn create_response(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    match responses::respond(&app, &headers, &bytes).await {
        Ok(response) => sse::disconnect_aware_response(&app, response),
        Err(why) => failed(&why),
    }
}

/// `chat_router`: POST /v1/chat/completions and /v1/responses.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/responses", post(create_response))
        // Images arrive inside the JSON; Python set no limit either.
        .layer(DefaultBodyLimit::disable())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        federation::a2a_crl::crl_persist_revoke,
        identity::principal::text_digest,
        memory::pg::testing::Database,
        routing::{
            dispatch_cmd::{
                build_dispatch_cmd, sandbox_profile, sandbox_wrap_cmd, tests::app_with_every_field,
            },
            toolcatalogue as catalogue,
            toolsurface::worker_tools_surface_async,
        },
        transport::mcp_gateway::{mcp_client_shutdown, mcp_client_startup, put_test_tool},
    };
    use axum::{extract::Path, http::Request, routing::any, Router};
    use std::{
        os::unix::fs::PermissionsExt,
        path::Path as File,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, UnixListener},
    };
    use tower::ServiceExt;

    type Log<T> = Arc<Mutex<Vec<T>>>;

    /// These tables of the shipped configuration.
    pub(crate) fn shipped(names: &[&str]) -> toml::Table {
        let root = File::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let mut table: toml::Table = text.parse().unwrap();
        table.retain(|name, _| names.contains(&name));
        table
    }

    /// Write a command that runs.
    pub(crate) async fn script(at: &File, text: &str) {
        std::fs::write(at, text).unwrap();
        std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A child another test starts meanwhile may hold the file open for writing for a moment.
        for _ in 0..100 {
            if std::process::Command::new(at).output().is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// One part of a reply.
    #[derive(Clone)]
    pub(crate) enum Piece {
        Text(String),
        /// Is silent for so long.
        Wait(Duration),
        /// Says nothing more and keeps the connection open.
        Hang,
        /// Cuts the connection.
        Cut,
    }
    use Piece::*;

    /// What the models of a `Host` say.
    #[derive(Clone, Default)]
    pub(crate) struct Says {
        /// The routed domain, Null for conversation.
        pub domain: Value,
        /// The refined plan.
        pub plan: Value,
        pub external: bool,
        pub quick: &'static str,
        /// The messages of the lane for turns with the client's tools, the last one for ever.
        pub client: Vec<Value>,
        /// The answering lane serves this model alone.
        pub serves: Option<&'static str>,
        /// The answering lane's whole reply, word for word.
        pub raw: Option<(u16, Vec<Piece>)>,
    }

    /// Every model, the broker and the database that a whole turn needs, on loopback, and what they were asked. A
    /// model's lane is the first part of its path.
    #[derive(Clone)]
    pub(crate) struct Host {
        at: String,
        says: Arc<Mutex<Says>>,
        asked: Log<(String, HeaderMap, Value)>,
        pub(crate) ran: Log<String>,
        pub(crate) stored: Log<String>,
        /// Replies whose connection has ended.
        closed: Arc<AtomicUsize>,
        folder: Arc<tempfile::TempDir>,
    }

    struct Closed(Arc<AtomicUsize>);
    impl Drop for Closed {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(crate) fn body_of(pieces: Vec<Piece>, closed: &Arc<AtomicUsize>) -> Body {
        let state = (VecDeque::from(pieces), Closed(closed.clone()));
        Body::from_stream(futures_util::stream::unfold(
            state,
            |mut state| async move {
                let mut next = state.0.pop_front()?;
                if let Wait(time) = next {
                    tokio::time::sleep(time).await;
                    next = state.0.pop_front()?;
                }
                let sent = match next {
                    Text(text) => Ok(text),
                    Wait(_) => Ok(String::new()),
                    Hang => std::future::pending().await,
                    Cut => {
                        // What was said before is on its way by then.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Err(std::io::Error::other("private upstream detail"))
                    }
                };
                Some((sent, state))
            },
        ))
    }

    /// What a request to a lane is for.
    fn purpose(lane: &str, body: &Value) -> &'static str {
        let schema = body["response_format"]["json_schema"]["name"].as_str();
        let tools = body["tools"].as_array().is_some_and(|t| !t.is_empty());
        let splits =
            |system: &str| system.contains("agents are available and the dispatcher SPREADS");
        match (lane, schema) {
            ("judge", Some("route")) => "domain",
            ("judge", Some("kgap")) => "kgap",
            ("judge", None) if body["messages"][0]["content"].as_str().is_some_and(splits) => {
                "swarm"
            }
            ("refine", None) if body["max_tokens"] == 10 => "memq",
            ("refine", None) if body["max_tokens"] == 200 => "place",
            ("refine", None) if body["max_tokens"] == 1024 => "quick",
            ("refine", _) => "refine",
            ("main", _) if tools => "native",
            ("main", _) => "plain",
            ("client", _) => "client",
            ("vision", _) => "vision",
            ("worker", _) => "worker",
            ("down", _) => "down",
            ("polish", _) => "polish",
            _ => "another",
        }
    }

    async fn model(
        State(host): State<Host>,
        Path(lane): Path<String>,
        headers: HeaderMap,
        body: String,
    ) -> Response {
        let body: Value = serde_json::from_str(&body).unwrap();
        let kind = purpose(&lane, &body);
        let model = body["model"].as_str().unwrap_or_default().to_owned();
        let streaming = body["stream"] == true;
        host.asked
            .lock()
            .unwrap()
            .push((kind.to_owned(), headers, body));
        let mut says = host.says.lock().unwrap();
        if kind == "plain" && says.serves.is_some_and(|served| served != model) {
            return plain::json_reply(404, not_served());
        }
        if let Some((status, pieces)) = says
            .raw
            .clone()
            .filter(|_| ["plain", "native"].contains(&kind))
        {
            let status = StatusCode::from_u16(status).unwrap();
            return (status, body_of(pieces, &host.closed)).into_response();
        }
        let content = match kind {
            "domain" => json!({"domain": says.domain}).to_string(),
            "refine" => says.plan.to_string(),
            "kgap" => json!({"needs_external": says.external}).to_string(),
            "memq" => "YES".into(),
            "swarm" => json!({"subtasks": [{"task": "first perspective"},
                {"task": "second perspective"}]})
            .to_string(),
            "quick" => says.quick.into(),
            "place" => "Which city or area should I use?".into(),
            "plain" => "generated-without-tools".into(),
            kind => format!("said by {kind}"),
        };
        let message = match says.client.len() {
            _ if kind != "client" => None,
            0 | 1 => says.client.first().cloned(),
            _ => Some(says.client.remove(0)),
        };
        let message = message.unwrap_or_else(|| json!({"role": "assistant", "content": content}));
        if !streaming {
            let choice = json!({"index": 0, "message": message, "finish_reason": "stop"});
            let reply = json!({"id": "reply", "object": "chat.completion", "model": model,
                "choices": [choice], "timings": {"prompt_per_token_ms": 864.685}});
            return plain::json_reply(200, reply);
        }
        let delta = json!({"model": model, "choices": [
            {"index": 0, "delta": message, "finish_reason": "stop"}]});
        format!("data: {delta}\n\ndata: [DONE]\n\n").into_response()
    }

    fn not_served() -> Value {
        json!({"error": {"message": "model is not served", "type": "invalid_request_error"}})
    }

    const TOML: &str = r#"
        [ports]
        agent_pipe = 8640
        llm_light = 1
        llm_heavy = 1
        hermes = 1
        [ai]
        agent_model = "public"
        hitl_arbiter_fail = "open"
        hitl_arbiter_url = "http://127.0.0.1:1"
        [planner]
        short_prompt_chars = 0
        short_prompt_words = 0
        [agent_pipe]
        stream_keepalive_s = 5
        [search]
        anchor_stopwords = ["the", "my", "and"]
        [routing]
        router_enable = true
        launch_followup_phrases = ["nothing happened", "didn't open"]
        launch_retry_phrases = ["try again"]
        compound_connectives = ["and", "then", "with", "in", "on", "to"]
        location_sensitive_phrases = ["weather", "forecast", "near me"]
        [routing.domains]
        web.verbs = ["web_search"]
        applications.verbs = ["open_app", "app_search"]
        local_state.verbs = ["system_status"]
        [verbs]
        open_app = {section = "Window / app launch", permission = "write", cmd = "launch {name!}"}
        app_search = {section = "Window / app launch", permission = "read", cmd = "apps {query!}"}
        web_search = {section = "Web", permission = "read", cmd = "search {query!}"}
        system_status = {section = "System", permission = "read", cmd = "status"}
    "#;

    impl Host {
        pub(crate) async fn start(says: Says) -> Host {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let host = Host {
                at: format!("http://{}", listener.local_addr().unwrap()),
                says: Arc::new(Mutex::new(says)),
                asked: Log::default(),
                ran: Log::default(),
                stored: Log::default(),
                closed: Arc::default(),
                folder: Arc::new(tempfile::tempdir().unwrap()),
            };
            let rows = host.stored.clone();
            let sql = move |body: String| async move {
                rows.lock().unwrap().push(body);
                r#"[{"result": []}]"#
            };
            // The search command: it keeps what it was asked and prints the file beside it, if any.
            host.finds("");
            script(
                &host.folder.path().join("mios-web-search"),
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.asked\"\ncat \"$0.found\"\n",
            )
            .await;
            let models = json!({"data": [{"id": "small", "meta": {"n_ctx": 65536}},
                {"id": "default", "meta": {"n_ctx": 65536}}]});
            let routes = Router::new()
                .route("/{lane}/v1/chat/completions", post(model))
                // One server at the lane's own address, as a node's processor lane has it.
                .route(
                    "/v1/chat/completions",
                    post(|host, headers, body| model(host, Path("main".to_owned()), headers, body)),
                )
                .route(
                    "/{lane}/v1/models",
                    any(|Path(lane): Path<String>| async move {
                        let status = if lane == "down" { 503 } else { 200 };
                        plain::json_reply(status, models)
                    }),
                )
                .route("/sql", any(sql))
                .with_state(host.clone());
            tokio::spawn(async move { axum::serve(listener, routes).await });
            let broker = UnixListener::bind(host.folder.path().join("broker")).unwrap();
            let ran = host.ran.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = broker.accept().await {
                    let (mut stream, mut line) = (BufReader::new(stream), String::new());
                    stream.read_line(&mut line).await.unwrap();
                    let command = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                    ran.lock().unwrap().push(command.to_owned());
                    let receipt = json!({"stdout": "actual fixture receipt", "exit_code": 0});
                    let _ = stream.write_all(receipt.to_string().as_bytes()).await;
                }
            });
            host
        }

        /// What the search command prints from now on.
        fn finds(&self, results: &str) {
            std::fs::write(self.folder.path().join("mios-web-search.found"), results).unwrap();
        }

        /// How often it was asked.
        fn searches(&self) -> usize {
            let asked = std::fs::read_to_string(self.folder.path().join("mios-web-search.asked"));
            asked.map_or(0, |asked| asked.lines().count())
        }

        /// An App with this host's models; the tables of `toml` add to the fixture's.
        pub(crate) fn app(&self, toml: &str, more: &[(&str, &str)]) -> Arc<App> {
            let env = self.env();
            let env = env.iter().map(|(name, value)| (*name, value.as_str()));
            let env: Vec<_> = env.chain(more.iter().copied()).collect();
            App::for_test(&self.toml(toml), &env)
        }

        fn toml(&self, more: &str) -> String {
            let mut tables: toml::Table = TOML.parse().unwrap();
            for (name, more) in more.parse::<toml::Table>().unwrap() {
                match (tables.get_mut(&name), more) {
                    (Some(toml::Value::Table(table)), toml::Value::Table(more)) => {
                        table.extend(more);
                    }
                    (_, more) => {
                        tables.insert(name, more);
                    }
                }
            }
            tables.to_string().replace("HOST", &self.at)
        }

        fn env(&self) -> [(&'static str, String); 23] {
            let lane = |name: &str| format!("{}/{name}/v1", self.at);
            let file = |name: &str| self.folder.path().join(name).display().to_string();
            [
                ("MIOS_AGENT_PIPE_BACKEND", lane("main")),
                ("MIOS_AGENT_PIPE_BACKEND_MODEL", "default".into()),
                ("MIOS_REFINE_ENDPOINT", lane("refine")),
                ("MIOS_REFINE_MODEL", "small".into()),
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", lane("judge")),
                ("MIOS_AGENT_PIPE_ROUTER_MODEL", "small".into()),
                ("MIOS_AGENT_PIPE_TOOL_BACKEND", lane("client")),
                ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "small".into()),
                (
                    "MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY",
                    "http://127.0.0.1:1/v1".into(),
                ),
                (
                    "MIOS_AGENT_PIPE_VISION_ENDPOINT",
                    format!("{}/vision", self.at),
                ),
                ("MIOS_AGENT_PIPE_VISION_MODEL", "small".into()),
                ("MIOS_POLISH_ENDPOINT", format!("{}/polish", self.at)),
                (
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.folder.path().display()),
                ),
                ("MIOS_LAUNCHER_SOCK", file("broker")),
                ("MIOS_DB_URL", self.at.clone()),
                ("MIOS_PGVECTOR_ENABLE", "false".into()),
                ("MIOS_GPU_STATE_FILE", "/nonexistent".into()),
                // Embeddings: nobody answers.
                ("MIOS_PORTS_LLM_LIGHT", "1".into()),
                ("MIOS_SKILLS_EPISODIC_DIR", file("skills")),
                ("MIOS_CALLER_KEYS_PATH", file("keys.json")),
                ("MIOS_CRL_PATH", file("crl.json")),
                ("MIOS_OS_CONTROL_LAUNCH_VERIFY_S", "0".into()),
                ("MIOS_OS_CONTROL_ENUM_RETRY", "1".into()),
            ]
        }

        pub(crate) fn says(&self, says: Says) {
            *self.says.lock().unwrap() = says;
        }

        /// What was asked of the models since the last look.
        fn asked(&self) -> Vec<(String, HeaderMap, Value)> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }

        pub(crate) fn kinds(&self) -> Vec<String> {
            self.asked().into_iter().map(|(kind, ..)| kind).collect()
        }
    }

    /// The status and text of a request to a route.
    async fn send(app: &Arc<App>, path: &str, key: &str, body: &str) -> (u16, String) {
        let mut request = Request::post(path);
        if !key.is_empty() {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let routes = router().with_state(app.clone());
        let work = ctx::scope(async { read(routes.oneshot(request).await.unwrap()).await });
        let limit = Duration::from_secs(60);
        tokio::time::timeout(limit, work).await.expect(body)
    }

    async fn read(reply: Response) -> (u16, String) {
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX).await;
        (status, String::from_utf8(bytes.unwrap().to_vec()).unwrap())
    }

    /// The data of a stream, which must be complete.
    pub(crate) fn events(text: &str) -> Vec<Value> {
        let data = text.lines().filter_map(|line| line.strip_prefix("data: "));
        let data = data.filter(|data| *data != "[DONE]");
        data.map(|data| serde_json::from_str(data).unwrap())
            .collect()
    }

    /// The answer in a completion or in a complete stream, or the text itself.
    fn answer(text: &str) -> String {
        if let Ok(whole) = serde_json::from_str::<Value>(text) {
            let content = whole["choices"][0]["message"]["content"].as_str();
            return content.map_or_else(|| text.to_owned(), str::to_owned);
        }
        if !text.contains("data: ") {
            return text.to_owned();
        }
        assert_eq!(text.matches("data: [DONE]\n\n").count(), 1, "{text}");
        let events = events(text);
        let said = events
            .iter()
            .filter_map(|e| e["choices"][0]["delta"]["content"].as_str());
        said.collect()
    }

    fn with(body: &Value, more: Value) -> Value {
        let mut body = body.clone();
        let more = more.as_object().unwrap().clone();
        body.as_object_mut().unwrap().extend(more);
        body
    }

    fn ask(text: &str, more: Value) -> Value {
        let body = json!({"model": "m", "messages": [{"role": "user", "content": text}]});
        with(&body, more)
    }

    // ---- turns -----------------------------------------------------------------------------------

    /// One turn on an App of its own, whole and as a stream.
    struct Turned {
        /// Which models were asked, in order.
        kinds: String,
        /// The last request a model got.
        last: Value,
        ran: Vec<String>,
        answer: String,
    }

    async fn take(host: &Host, app: &Arc<App>, body: &Value) -> Turned {
        host.kinds();
        host.ran.lock().unwrap().clear();
        let (_, text) = send(app, "/v1/chat/completions", "", &body.to_string()).await;
        let mut asked = host.asked();
        let kinds: Vec<_> = asked.iter().map(|(kind, ..)| kind.as_str()).collect();
        Turned {
            kinds: kinds.join(" "),
            last: asked.pop().map(|(.., body)| body).unwrap_or_default(),
            ran: host.ran.lock().unwrap().clone(),
            answer: answer(&text),
        }
    }

    const ORIGINAL: &str = "Write a brief response with the requested capitalization only. Do not \
        use tools or change any files.";
    const CITY: &str = "Which city or area should I use?";
    const NATIVE: &str = "said by native";

    fn tool(name: &str) -> Value {
        json!({"type": "function", "function": {"name": name, "description": name,
            "parameters": {"type": "object", "properties": {}}}})
    }

    async fn turns() {
        let host = Host::start(Says::default()).await;
        let reply = |reply: &str| json!({"intent": "chat", "reply": reply});
        let agent = json!({"intent": "agent"});
        let normal = reply("normal path");
        let tools = json!({"tools": [tool("test_tool")]});
        let flag = |name: &str| json!({"tools": [tool("test_tool")], "mios_flags": {name: true}});
        let history = json!([
            {"role": "developer", "content": "Preserve the caller's requested response format."},
            {"role": "user", "content": ORIGINAL},
        ]);
        let write = |more: Value| {
            let body = json!({"model": "m", "messages": history, "max_tokens": 17,
                "stop": ["END"], "store": false});
            with(&body, more)
        };
        let pure = json!({"intent": "chat", "refined_text": "Shortened", "reply": "Inferred answer",
            "domain_type": "external", "web": false, "news": false, "local_state": false});
        let plainly = json!({"messages": history, "tool_choice": "none", "max_tokens": 17,
            "stop": ["END"], "tools": null});
        let nothing = json!({});
        let place = json!({"intent": "agent", "web": true, "needs_location": true});
        let image = json!([{"role": "user", "content": [{"type": "image_url",
            "image_url": {"url": "data:image/png;base64,ZmFrZQ=="}}]}]);
        let greeted = "Hey MiOS, could you please tell me what the current weather conditions and \
            forecast are right now?";
        let mixed = "hello how are you today? what do you know about my PC hardware, location, \
            time, weather, news, etc?";
        let web = json!("web");
        // The turn, the domain and plan the models say, the models asked, the answer, and what the last request holds.
        for (label, body, domain, plan, kinds, said, fields, words) in [
            (
                "a picture before the client's tools",
                with(&tools, json!({"model": "m", "messages": image})),
                &Value::Null, &normal, "vision", "said by vision", &nothing, "",
            ),
            (
                "the client's tools", ask("use my tools", tools.clone()),
                &Value::Null, &normal, "domain client", "said by client", &nothing, "use my tools",
            ),
            (
                "tools by choice", ask("use my tools", with(&tools, json!({"tool_choice": "auto"}))),
                &Value::Null, &normal, "domain client", "said by client", &nothing, "",
            ),
            (
                "tools refused", ask("open OBS", with(&tools, json!({"tool_choice": "none"}))),
                &Value::Null, &normal, "plain", "generated-without-tools", &json!({"tools": null}), "",
            ),
            (
                "tools refused aloud", ask("open OBS", with(&tools, json!({"tool_choice": " None "}))),
                &Value::Null, &normal, "plain", "generated-without-tools", &json!({"tools": null}), "",
            ),
            (
                "small talk", ask("hey", json!({})),
                &Value::Null, &reply("hi there"), "domain refine", "hi there", &nothing, "",
            ),
            (
                "a long talk",
                ask("A conversation that is too long to be answered without a plan by a model first.", json!({})),
                &Value::Null, &reply("Model-produced conversational reply."), "domain refine",
                "Model-produced conversational reply.", &nothing, "",
            ),
            // A desktop action that is not exactly one launch is planned like any other question.
            (
                "two actions", ask("open OBS and delete files", json!({})),
                &Value::Null, &normal, "domain refine", "normal path", &nothing, "",
            ),
            (
                "another action", ask("delete OBS", json!({})),
                &Value::Null, &normal, "domain refine", "normal path", &nothing, "",
            ),
            (
                "a question of how", ask("how do I open OBS?", json!({})),
                &Value::Null, &normal, "domain refine", "normal path", &nothing, "",
            ),
            (
                "an explanation", ask("please explain how to configure OBS", json!({})),
                &Value::Null, &normal, "domain refine", "normal path", &nothing, "",
            ),
            (
                "a launch for the council", ask("open OBS", flag("force_council")),
                &Value::Null, &normal, "domain client", "said by client", &nothing, "",
            ),
            (
                "a launch for an agent", ask("open OBS", flag("force_delegate")),
                &Value::Null, &normal, "domain client", "said by client", &nothing, "",
            ),
            // The plan may shorten a request, but the model that answers gets it as it was written.
            (
                "a task", write(json!({})), &Value::Null,
                &json!({"intent": "agent", "refined_text": "Shortened", "domain_type": "internal"}),
                "domain refine native", NATIVE, &nothing, ORIGINAL,
            ),
            (
                "conversation", write(json!({})), &Value::Null, &pure, "domain refine",
                "Inferred answer", &nothing, "",
            ),
            (
                "conversation without a reply", write(json!({})), &Value::Null,
                &with(&pure, json!({"reply": ""})), "domain refine plain",
                "generated-without-tools", &plainly, "",
            ),
            (
                "conversation that claims a tool", write(json!({})), &Value::Null,
                &with(&pure, json!({"reply": "{\"tool\":\"coderun\",\"success\":true}"})),
                "domain refine plain", "generated-without-tools", &plainly, "",
            ),
            (
                "the state of the machine", write(json!({})), &json!("local_state"),
                &with(&pure, json!({"local_state": true, "domain": "local_state", "domain_type": "internal"})),
                "domain refine kgap polish", "said by polish", &nothing, ORIGINAL,
            ),
            (
                "the web", write(json!({})), &web, &with(&pure, json!({"web": true})),
                "domain refine another native", NATIVE, &nothing, ORIGINAL,
            ),
            (
                "an application", write(json!({})), &json!("applications"), &pure,
                "domain refine native", NATIVE, &nothing, ORIGINAL,
            ),
            (
                "a calculation", write(json!({})), &Value::Null,
                &with(&pure, json!({"hint_tools": ["coderun"], "_needs_compute": true})),
                "domain refine native", NATIVE, &nothing, ORIGINAL,
            ),
            (
                "a tool that must run", write(json!({"mios_flags": {"force_tool": true}})),
                &Value::Null, &pure, "domain refine native", NATIVE, &nothing, ORIGINAL,
            ),
            // The weather needs a place, and nothing is planned or searched before it is known.
            (
                "the weather", ask("what's the weather", json!({})),
                &web, &place, "place", CITY, &nothing, "",
            ),
            (
                "the weather, kindly", ask(greeted, json!({})),
                &web, &place, "place", CITY, &nothing, "",
            ),
            (
                "the weather with tools", ask("what's the weather", json!({"tools": [tool("web_search")]})),
                &web, &place, "place", CITY, &nothing, "",
            ),
            (
                "the weather among others with tools",
                ask("check my PC specs, weather, and news", json!({"tools": [tool("web_search")]})),
                &web, &place, "domain client client client", "said by client", &nothing,
                "LOCATION UNAVAILABLE THIS TURN",
            ),
            (
                "the weather among others", ask(mixed, json!({})), &Value::Null,
                &json!({"intent": "agent", "local_state": true, "web": true, "news": true}),
                "domain refine another native", NATIVE, &nothing,
                "LOCATION UNAVAILABLE THIS TURN",
            ),
            (
                "how forecasts work", ask("how do weather models work?", json!({})),
                &Value::Null, &json!({"intent": "chat", "needs_location": false}),
                "domain refine plain", "generated-without-tools", &nothing, "",
            ),
            (
                "a phenomenon", ask("explain local weather phenomena like tornadoes", json!({})),
                &Value::Null, &json!({"intent": "chat", "needs_location": false}),
                "domain refine plain", "generated-without-tools", &nothing, "",
            ),
            (
                "a program", ask("write a python script to fetch local weather", json!({})),
                &Value::Null, &json!({"intent": "chat", "needs_location": false}),
                "domain refine plain", "generated-without-tools", &nothing, "",
            ),
            (
                "prose is no agent's name", ask("I am comparing primary and worker-online.", json!({})),
                &Value::Null, &agent, "domain refine native", NATIVE, &nothing, "",
            ),
            (
                "an agent's role in a question", ask("What is a mobile role?", json!({})),
                &Value::Null, &agent, "domain refine native", NATIVE, &nothing, "",
            ),
            (
                "a paragraph", ask("Explain this paragraph.", json!({})),
                &Value::Null, &agent, "domain refine native", NATIVE, &nothing, "",
            ),
            (
                "a concise answer", ask("Please give a concise answer.", json!({})),
                &Value::Null, &agent, "domain refine native", NATIVE, &nothing, "",
            ),
            (
                "an agent by name",
                ask("Process this task.", json!({"mios_flags": {"force_delegate": "worker-online"}})),
                &Value::Null, &agent, "domain refine worker", "said by worker", &nothing, "",
            ),
        ] {
            for stream in [false, true] {
                host.says(Says {
                    domain: domain.clone(),
                    plan: plan.clone(),
                    ..Says::default()
                });
                let app = host.app(AGENTS, &[]);
                let got = take(&host, &app, &with(&body, json!({"stream": stream}))).await;
                let label = format!("{label}, stream {stream}");
                assert_eq!((&*got.kinds, &*got.answer), (kinds, said), "{label}");
                let last = got.last.to_string();
                assert!(last.contains(words), "{label}: {last}");
                for (key, value) in fields.as_object().unwrap() {
                    assert_eq!(&got.last[key], value, "{label}: {key}");
                }
                let launched = got.ran.iter().any(|command| command.starts_with("launch"));
                assert!(!launched, "{label}: {:?}", got.ran);
            }
        }
    }
    /// An agent that answers, one without an address and one that is switched off.
    const AGENTS: &str = r#"
        [agents.worker-online]
        endpoint = "HOST/worker/v1"
        role = "research"
        [agents.offline]
        endpoint = ""
        enabled = false
    "#;

    /// A turn that no gate has seen yet.
    fn turn_of(text: &str, more: Value) -> Turn {
        let body = ask(text, more);
        Turn {
            refined: json!({}),
            messages: body["messages"].as_array().unwrap().clone(),
            body,
            last_user_text: text.into(),
            streaming: false,
            chat_id: "chat".into(),
            model: "m".into(),
            session_id: String::new(),
            persona_system: String::new(),
            force_council: false,
            force_delegate: None,
            force_tool: false,
            launch_followup: None,
            incoming_turn: false,
            store_response: true,
        }
    }

    /// A request with several sides is split among the agents that answer now.
    async fn planned_swarm() {
        let host = Host::start(Says::default()).await;
        let agent = |name: &str, lane: &str| {
            format!(
                "[agents.{name}]\nendpoint = 'HOST/{lane}/v1'\nmodel = '{name}'\nrole = 'research'\n\
                 health_gate = true\n"
            )
        };
        let agents = [
            ("live-a", "worker"),
            ("live-b", "worker"),
            ("down-c", "down"),
        ];
        let toml = agents.map(|(name, lane)| agent(name, lane)).concat();
        let app = host.app(&toml, &[]);
        let turn = Turn {
            refined: json!({"intent": "multi_task"}),
            ..turn_of("compare the two independent perspectives", json!({}))
        };
        let work = async {
            let reply = handlers::run_mode(&app, router::Mode::MultiTask, turn).await;
            read(reply.unwrap()).await
        };
        let (status, text) = ctx::scope(work).await;
        assert_eq!(status, 200, "{text}");
        let asked = host.asked();
        let kinds: Vec<_> = asked.iter().map(|(kind, ..)| kind.as_str()).collect();
        assert_eq!(kinds[0], "swarm", "{kinds:?}");
        assert!(!kinds.contains(&"down"), "{kinds:?}");
        for side in ["first perspective", "second perspective"] {
            let to = asked.iter().filter(|(kind, _, body)| {
                kind == "worker" && body["messages"].to_string().contains(side)
            });
            let to: Vec<_> = to.map(|(.., body)| body["model"].as_str()).collect();
            assert!(!to.is_empty(), "{side}: {kinds:?}");
        }
        let workers = asked.iter().filter(|(kind, ..)| kind == "worker");
        let workers = workers.filter_map(|(.., body)| body["model"].as_str());
        assert_eq!(
            BTreeSet::from_iter(workers),
            BTreeSet::from(["live-a", "live-b"])
        );
    }

    /// The requests of a turn that uses the client's tools: the models asked before the client's lane, and what that
    /// lane was sent last.
    async fn round(host: &Host, app: &Arc<App>, body: &Value) -> (String, Value) {
        let got = take(host, app, body).await;
        let kinds = got.kinds.split(' ').filter(|kind| *kind != "client");
        (kinds.collect::<Vec<_>>().join(" "), got.last)
    }

    /// A client that runs its own tools sends the question again after every call.
    async fn tool_rounds() {
        let host = Host::start(Says {
            domain: json!("web"),
            plan: json!({"intent": "agent", "web": true}),
            ..Says::default()
        })
        .await;
        let app = host.app("", &[("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "1")]);
        let page = json!({"results": [{"title": "Kernel release news",
            "url": "http://127.0.0.1:1/kernel", "content": "Kernel 7.1 is the newest release."}]});
        host.finds(&page.to_string());
        let question = json!({"role": "user", "content": "which release of the kernel is newest?"});
        let called = |name: &str, said: &str| {
            [
                json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1",
                    "type": "function", "function": {"name": name, "arguments": "{}"}}]}),
                json!({"role": "tool", "tool_call_id": "c1", "name": name, "content": said}),
            ]
        };
        let [asks, tells] = called("read_page", "page");
        let [looks, empty] = called("list_attached_knowledge", "[]");
        let next = json!([question, asks, tells]);
        let first = json!([question]);
        let body = |messages: &Value, chat: &str, user: &str| {
            json!({"messages": messages, "tools": [tool("read_page")], "user": user,
                "metadata": {"chat_id": chat}})
        };
        let evidence = |sent: &Value| {
            let system = sent["messages"].as_array().unwrap().iter();
            let found = system.filter_map(|message| message["content"].as_str());
            let found = found.filter_map(|text| Some(&text[text.find("LIVE WEB RESEARCH")?..]));
            found.map(str::to_owned).collect::<Vec<_>>()
        };
        let mut known = Vec::new();
        for (label, messages, chat, user, asked, searches) in [
            ("a new question", &first, "chat-1", "", "domain refine", 1),
            ("the next round", &next, "chat-1", "", "", 0),
            (
                "the same question again",
                &json!([question, {"role": "assistant", "content": "6.1"}, question]),
                "chat-1",
                "",
                "domain refine",
                1,
            ),
            ("and again", &first, "chat-1", "", "domain refine", 1),
            (
                "a look at the attached files",
                &json!([question, looks, empty]),
                "chat-1",
                "",
                "",
                0,
            ),
            (
                "another person",
                &next,
                "chat-1",
                "somebody else",
                "domain refine",
                1,
            ),
            (
                "another chat",
                &next,
                "chat-2",
                "somebody else",
                "domain refine",
                1,
            ),
        ] {
            let before = host.searches();
            let (kinds, sent) = round(&host, &app, &body(messages, chat, user)).await;
            assert_eq!(kinds, asked, "{label}");
            assert_eq!(host.searches() - before, searches, "{label}");
            let found = evidence(&sent);
            assert!(
                found.len() == 1 && found[0].contains("Kernel 7.1 is the newest release."),
                "{label}: {sent}"
            );
            if known.is_empty() {
                known = found;
            } else {
                assert_eq!(found, known, "{label}");
            }
        }
        // A search without a finding is one too, and a conversation needs none.
        for (label, domain, found, asked, searches) in [
            (
                "nothing found",
                json!("web"),
                "{\"results\": []}",
                "domain refine",
                1,
            ),
            ("a failed search", json!("web"), "", "domain refine", 1),
            ("no search needed", Value::Null, "", "domain", 0),
        ] {
            host.finds(found);
            host.says(Says {
                domain,
                plan: json!({"intent": "agent", "web": true}),
                ..Says::default()
            });
            for (messages, asked, searches) in [(&first, asked, searches), (&next, "", 0)] {
                let before = host.searches();
                let (kinds, sent) = round(&host, &app, &body(messages, label, "")).await;
                assert_eq!(kinds, asked, "{label}");
                assert_eq!(host.searches() - before, searches, "{label}");
                assert_eq!(evidence(&sent), [""; 0], "{label}");
            }
        }
    }

    /// A question about the last launch goes to an agent and never to the memory.
    async fn launch_followups() {
        let host = Host::start(Says::default()).await;
        let followup = json!({"followup_kind": "status", "last_attempt": {"verb": "open_app",
            "target_name": "fixture-app", "args": {"name": "fixture-app"},
            "status": "dispatched_unconfirmed", "exit_code": 69, "window_match": null}});
        for (label, plan, client, kinds) in [
            (
                "a chat plan",
                json!({"intent": "chat", "reply": "memory guess"}),
                false,
                "refine native",
            ),
            (
                "an agent plan",
                json!({"intent": "agent"}),
                false,
                "refine native",
            ),
            (
                "the client's tools",
                json!({"intent": "agent"}),
                true,
                "client",
            ),
        ] {
            host.says(Says {
                plan,
                ..Says::default()
            });
            let app = host.app("", &[]);
            let turn = Turn {
                launch_followup: Some(followup.clone()),
                ..turn_of("nothing happened", json!({"tools": [tool("test_tool")]}))
            };
            let pending = Pending {
                turn,
                source: None,
                replay: false,
                save: false,
            };
            let reply = async {
                if client {
                    client_tools_turn(&app, pending, &SharedFacts::default()).await
                } else {
                    pending.reply(&app).await.unwrap()
                }
            };
            ctx::scope(reply).await;
            let mut asked = host.asked();
            let got: Vec<_> = asked.iter().map(|(kind, ..)| kind.as_str()).collect();
            assert_eq!(got.join(" "), kinds, "{label}");
            let last = asked.pop().unwrap().2["messages"].to_string();
            // The agent's own loop drops system messages, as it does in the Python, and this note with them.
            let note = "PRIOR LAUNCH CONTEXT: verb='open_app', target='fixture-app', \
                status='dispatched_unconfirmed', exit_code=69, window_match=None.";
            assert_eq!(last.contains(note), client, "{label}: {last}");
        }
    }

    /// Knowledge is kept of a turn, and a skill of a plain answer, unless the client says otherwise.
    async fn stored_turns() {
        let host = Host::start(Says::default()).await;
        let chat = json!({"intent": "chat", "reply": "hello"});
        let agent = json!({"intent": "agent"});
        for (label, store, plan, kept) in [
            ("no word", json!({}), &chat, [true; 2]),
            ("stored", json!({"store": true}), &chat, [true; 2]),
            ("not stored", json!({"store": false}), &chat, [false; 2]),
            (
                "an agent's turn",
                json!({"store": true}),
                &agent,
                [true, false],
            ),
            (
                "an agent's turn, not stored",
                json!({"store": false}),
                &agent,
                [false; 2],
            ),
        ] {
            host.stored.lock().unwrap().clear();
            let skills = host.folder.path().join("skills");
            let _ = std::fs::remove_dir_all(&skills);
            host.says(Says {
                plan: plan.clone(),
                ..Says::default()
            });
            take(
                &host,
                &host.app("", &[]),
                &ask("explain the project", store),
            )
            .await;
            let written = || {
                let rows = host.stored.lock().unwrap();
                let knowledge = rows.iter().any(|sql| sql.contains("CREATE knowledge "));
                let skill = std::fs::read_dir(&skills).is_ok_and(|files| files.count() == 1);
                [knowledge, skill]
            };
            // The writes go on after the answer; one that must not come gets the same time.
            for _ in 0..if kept[0] { 400 } else { 40 } {
                if kept[0] && written() == kept {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(written(), kept, "{label}");
        }
    }

    /// Wait until so many replies have lost their reader.
    async fn left(host: &Host, label: &str) {
        for _ in 0..400 {
            if host.closed.load(Ordering::SeqCst) == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{label}: the model still answers");
    }

    /// Agents a client names, launches, and clients that leave.
    async fn named_agents_and_lost_clients() {
        let host = Host::start(Says {
            plan: json!({"intent": "agent"}),
            ..Says::default()
        })
        .await;
        for (label, name, status, code) in [
            ("no name", json!(true), 400, "invalid_agent"),
            ("switched off", json!("offline"), 503, "agent_unavailable"),
        ] {
            let app = host.app(AGENTS, &[]);
            let body = ask(
                "Process this task.",
                json!({"mios_flags": {"force_delegate": name}}),
            );
            let path = "/v1/chat/completions";
            let (got, whole) = send(&app, path, "", &body.to_string()).await;
            let whole: Value = serde_json::from_str(&whole).unwrap();
            assert_eq!(
                (got, &whole["error"]["code"]),
                (status, &json!(code)),
                "{label}"
            );
            let body = with(&body, json!({"stream": true}));
            let (got, text) = send(&app, path, "", &body.to_string()).await;
            let events = events(&text);
            let errors: Vec<_> = events.iter().filter_map(|e| e.get("error")).collect();
            assert_eq!((got, errors), (200, vec![&whole["error"]]), "{label}");
            assert_eq!(text.matches("data: [DONE]").count(), 1, "{label}");
            assert!(!host.kinds().contains(&"native".to_owned()), "{label}");
        }
        // One launch goes to the desktop at once. In a test that module answers itself, and its stand-in for the
        // tools has none, so the launch fails there; no model was asked.
        for (label, more, key) in [
            ("a launch", json!({}), ""),
            ("with tools", json!({"tools": [tool("test_tool")]}), ""),
            (
                "signed in",
                json!({"tools": [tool("test_tool")]}),
                "fixture-key",
            ),
        ] {
            let app = host.app("", &[("MIOS_AGENT_PIPE_INGRESS_KEY", key)]);
            let body = ask("open OBS", more);
            let path = "/v1/chat/completions";
            if !key.is_empty() {
                let (status, text) = send(&app, path, "", &body.to_string()).await;
                assert_eq!(
                    (status, text.contains("unauthorized")),
                    (401, true),
                    "{label}"
                );
            }
            let (status, text) = send(&app, path, key, &body.to_string()).await;
            assert_eq!((status, &*text), (500, "Internal Server Error"), "{label}");
            let body = with(&body, json!({"stream": true}));
            let (_, text) = send(&app, path, key, &body.to_string()).await;
            let failed = "I couldn't complete or verify the OS-control action.";
            assert!(text.contains(failed), "{label}: {text}");
            assert_eq!(host.kinds(), [""; 0], "{label}");
        }
        // A client that leaves stops the model, and its unattended turn makes room for the next.
        let first =
            "data: {\"choices\": [{\"index\": 0, \"delta\": {\"content\": \"first\"}}]}\n\n";
        for (label, more, kind) in [
            ("an agent's turn", json!({}), "native"),
            ("a plain turn", json!({"tool_choice": "none"}), "plain"),
        ] {
            host.closed.store(0, Ordering::SeqCst);
            host.says(Says {
                plan: json!({"intent": "agent"}),
                raw: Some((200, vec![Text(first.into()), Hang])),
                ..Says::default()
            });
            let app = host.app("[budget]\nautonomous_max_inflight = 1", &[]);
            let unattended = json!({"stream": true, "metadata": {"mios_autonomous": true}});
            let body = with(&ask("Process this task.", unattended), more);
            let request = Request::post("/v1/chat/completions")
                .body(Body::from(body.to_string()))
                .unwrap();
            let running = ctx::scope(async {
                let routes = router().with_state(app.clone());
                routes.oneshot(request).await.unwrap()
            })
            .await;
            let mut parts = running.into_body().into_data_stream();
            let wait = async {
                while !host.asked.lock().unwrap().iter().any(|(k, ..)| k == kind) {
                    let next = tokio::time::timeout(Duration::from_millis(20), parts.next());
                    if let Ok(part) = next.await {
                        part.expect("the stream ended").unwrap();
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(20), wait)
                .await
                .expect(label);
            let room = || budget::admit(&app, "another", Some("another"), "another").map(drop);
            assert!(room().unwrap_err().contains("concurrency"), "{label}");
            assert_eq!(host.closed.load(Ordering::SeqCst), 0, "{label}");
            drop(parts);
            left(&host, label).await;
            let mut free = room();
            for _ in 0..400 {
                if free.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
                free = room();
            }
            free.expect(label);
            host.kinds();
        }
    }

    #[tokio::test]
    async fn a_turn_goes_to_the_model_it_needs() {
        let plan = json!({"intent": "multi_task", "refined_text": "do both", "tasks": [
            {"title": "a", "refined_text": "do a", "web": true}]});
        let (label, detail) = describe(&plan);
        assert_eq!(
            label,
            "Refined intent: multi_task | Plan: do both (1 tasks planned)"
        );
        assert!(
            detail.ends_with("  - a: do a (web=True, local=None)\n"),
            "{detail}"
        );
        for (role, own) in [("system", true), ("user", false)] {
            let prompt = json!({"role": role, "content": "x You are the MiOS local agent."});
            assert_eq!(is_own_prompt(&prompt), own, "{role}");
        }
        let pieces = [&b"data: h\xc3"[..], &b"\xa9\n\n"[..], &b"end\xc3"[..]];
        let pieces = pieces.map(|piece| Ok::<_, std::io::Error>(Bytes::from_static(piece)));
        let response = (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(futures_util::stream::iter(pieces)),
        )
            .into_response();
        let sent = ctx::stream(|out| async move {
            pass_on(response, &out, "id", "m").await.unwrap();
        });
        let sent: Vec<String> = sent.collect().await;
        assert_eq!(sent, ["data: h", "é\n\n", "end", "\u{fffd}"]);

        tokio::join!(
            turns(),
            planned_swarm(),
            tool_rounds(),
            launch_followups(),
            stored_turns(),
            named_agents_and_lost_clients()
        );
    }

    // ---- requests without tools ------------------------------------------------------------------

    /// What reaches the model of a request without tools, and what comes back.
    async fn plain_requests() {
        const CHAT: &str = "/v1/chat/completions";
        let host = Host::start(Says::default()).await;
        let body = json!({"model": "selected", "messages": [{"role": "user", "content": "Reply with OK"}],
            "tool_choice": "none", "tools": [{"type": "function"}], "max_tokens": 8, "stop": ["END"],
            "temperature": 0, "store": false, "mios_flags": {"force_tool": true}});
        let reply = |model: &str| {
            json!({"id": "chatcmpl-fixture", "object": "chat.completion", "model": model,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"},
                    "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}})
        };
        let with_timings = with(
            &reply("selected"),
            json!({"timings": {"prompt_per_token_ms": 864.685}}),
        );
        let whole = |value: &Value| Some((200, vec![Text(value.to_string())]));
        let refused = json!({"error": {"message": "selected model unavailable",
            "type": "invalid_request_error"}});
        let words = "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"}}]}\n\ndata: [DONE]\n\n";
        let pieces = vec![Text(words[..19].into()), Text(words[19..].into())];
        let done = "data: [DONE]\n\n";
        let cut =
            "data: {\"error\": {\"message\": \"The inference backend stream failed\", \"type\": \
            \"server_error\", \"code\": \"inference_unavailable\"}}\n\ndata: [DONE]\n\n";
        let stream = json!({"stream": true});
        let named = |model: &str| json!({"model": model});
        // The request, the model that is served, its reply, and the status, text and model that were seen.
        for (label, more, serves, raw, status, text, model) in [
            (
                "a reply",
                json!({}),
                None,
                whole(&with_timings),
                200,
                reply("selected").to_string(),
                "selected",
            ),
            (
                "the public name",
                named("public"),
                Some("default"),
                whole(&reply("default")),
                200,
                reply("default").to_string(),
                "default",
            ),
            (
                "the public name as a stream",
                with(&stream, named("public")),
                Some("default"),
                Some((200, vec![Text(done.into())])),
                200,
                done.into(),
                "default",
            ),
            (
                "a model that is not served",
                named("unserved-explicit-model"),
                Some("default"),
                None,
                404,
                not_served().to_string(),
                "unserved-explicit-model",
            ),
            (
                "a refusal",
                json!({}),
                None,
                Some((404, vec![Text(refused.to_string())])),
                404,
                refused.to_string(),
                "selected",
            ),
            (
                "a refused stream",
                stream.clone(),
                None,
                Some((404, vec![Text(refused.to_string())])),
                404,
                refused.to_string(),
                "selected",
            ),
            (
                "a stream",
                stream.clone(),
                None,
                Some((200, pieces)),
                200,
                words.into(),
                "selected",
            ),
            (
                "a cut stream",
                stream.clone(),
                None,
                Some((200, vec![Cut])),
                200,
                cut.into(),
                "selected",
            ),
        ] {
            host.closed.store(0, Ordering::SeqCst);
            host.says(Says {
                serves,
                raw,
                ..Says::default()
            });
            let app = host.app("", &[]);
            let asked = with(&body, more.clone());
            let reply = ctx::scope(async {
                let sent = chat_completion(&app, &HeaderMap::new(), asked).await;
                read(sent.unwrap()).await
            });
            assert_eq!(reply.await, (status, text), "{label}");
            let asked = host.asked();
            assert_eq!(asked.len(), 1, "{label}");
            let (kind, headers, sent) = &asked[0];
            assert_eq!(
                (&**kind, headers.get("authorization")),
                ("plain", None),
                "{label}"
            );
            let streams = more["stream"] == true;
            let want = json!({"model": model, "messages": body["messages"], "max_tokens": 8,
                "stop": ["END"], "temperature": 0, "store": false, "tool_choice": "none",
                "stream": streams});
            assert_eq!(sent, &want, "{label}");
            if serves.is_none() {
                left(&host, label).await;
            }
        }
        // Without a public name in the configuration none is made up.
        host.says(Says {
            serves: Some("default"),
            ..Says::default()
        });
        let app = host.app("[ai]\nagent_model = ''", &[]);
        let asked = with(&body, named("public")).to_string();
        assert_eq!(send(&app, CHAT, "", &asked).await.0, 404, "no public name");
        assert_eq!(host.asked().pop().unwrap().2["model"], "public");

        // Who may ask, for the answer without tools and for the client's tools, and whose key goes on.
        host.says(Says::default());
        let keys = json!({"fixture-enrolled": {"principal": "fixture", "scope": "read"},
            "fixture-revoked": {"principal": "fixture-other", "scope": "read"}});
        std::fs::write(host.folder.path().join("keys.json"), keys.to_string()).unwrap();
        let env = [
            ("MIOS_AGENT_PIPE_INGRESS_KEY", "fixture-key"),
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "backend-fixture"),
        ];
        let app = host.app("", &env);
        let revoked = [format!("sha256:{}", text_digest("fixture-revoked"))];
        crl_persist_revoke(&app, &revoked).unwrap();
        let hello = ask("hello", json!({"tool_choice": "none"}));
        let tools = ask("hello", json!({"tools": [tool("test_tool")]}));
        for (label, body, key, status) in [
            ("no key", &hello, "", 401),
            ("no key for tools", &tools, "", 401),
            ("the key", &hello, "fixture-key", 200),
            ("the key for tools", &tools, "fixture-key", 200),
            ("an enrolled key", &hello, "fixture-enrolled", 200),
            ("a revoked key", &hello, "fixture-revoked", 401),
            ("an unknown key", &hello, "fixture-unknown", 401),
        ] {
            for stream in [false, true] {
                let label = format!("{label}, stream {stream}");
                let body = with(body, json!({"stream": stream})).to_string();
                let (got, text) = send(&app, CHAT, key, &body).await;
                assert_eq!(got, status, "{label}: {text}");
                let asked = host.asked();
                if status == 401 {
                    let error: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(error["error"]["message"], "unauthorized", "{label}");
                    assert!(asked.is_empty(), "{label}");
                    continue;
                }
                for (kind, headers, _) in asked {
                    let sent = headers
                        .get("authorization")
                        .map(|key| key.to_str().unwrap());
                    let own = sent == Some("Bearer backend-fixture");
                    let none = sent.is_none() && !["plain", "client"].contains(&&*kind);
                    assert!(own || none, "{label}, {kind}: {sent:?}");
                }
            }
        }

        // No model, and no room.
        let dead = [("MIOS_AGENT_PIPE_BACKEND", "http://127.0.0.1:1/v1")];
        let full = [
            ("MIOS_BUDGET_CONV_TOKEN_CEIL", "100"),
            ("MIOS_BUDGET_PER_TURN_ESTIMATE", "100"),
        ];
        for (label, env, before, status, code) in [
            ("a dead model", &dead[..], 0, 502, "inference_unavailable"),
            ("no budget left", &full[..], 1, 429, "budget_exhausted"),
        ] {
            let app = host.app("", env);
            let body = with(&hello, json!({"metadata": {"chat_id": "conv"}})).to_string();
            for _ in 0..before {
                assert_eq!(send(&app, CHAT, "", &body).await.0, 200, "{label}");
            }
            host.kinds();
            let (got, text) = send(&app, CHAT, "", &body).await;
            let error: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                (got, &error["error"]["code"]),
                (status, &json!(code)),
                "{label}"
            );
            assert_eq!(host.kinds(), [""; 0], "{label}");
        }

        // A processor's lane gets a limit, no thinking and a short history that keeps the facts.
        let port = host.at.rsplit(':').next().unwrap();
        let lane = format!("http://localhost:{port}/v1");
        let env = [
            ("MIOS_PORTS_CPU_NODE", port),
            ("MIOS_AGENT_PIPE_BACKEND", lane.as_str()),
        ];
        let app = host.app("", &env);
        let mut talk = Vec::new();
        for n in 0..12 {
            talk.push(json!({"role": "user", "content": format!("Turn {n}: note item {n}.")}));
            talk.push(json!({"role": "assistant", "content": format!("Acknowledged item {n}.")}));
        }
        talk.push(
            json!({"role": "user", "content": "What was the last item number acknowledged?"}),
        );
        let one = json!([{"role": "user", "content": "codename?"}]);
        for (label, messages, sent) in [("one", one, 1), ("many", talk.into(), 9)] {
            let body = json!({"model": "public", "messages": messages, "tool_choice": "none"});
            let (status, text) = send(&app, CHAT, "", &body.to_string()).await;
            assert_eq!(status, 200, "{label}: {text}");
            assert!(!text.contains("timings"), "{label}: {text}");
            let body = host.asked().pop().unwrap().2;
            assert_eq!(body["max_tokens"], 180, "{label}");
            let thinks = json!({"enable_thinking": false});
            assert_eq!(body["chat_template_kwargs"], thinks, "{label}");
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), sent, "{label}");
            if sent > 1 {
                let first = messages[0]["content"].as_str().unwrap();
                assert!(first.contains("Earlier conversation turns:"), "{first}");
                assert!(first.contains("Turn 0: note item 0."), "{first}");
                assert!(body["messages"]
                    .to_string()
                    .contains("Acknowledged item 11."));
            }
        }

        // What is refused before any model is asked.
        let app = host.app("", &[]);
        for (raw, why) in [
            // A body that was cut off is read as far as it goes.
            ("{", "you must provide a 'messages' array"),
            ("[]", "body must be a JSON object"),
            ("null", "body must be a JSON object"),
            ("{\"model\": \"m\"}", "you must provide a 'messages' array"),
            ("{\"stream\": true}", "you must provide a 'messages' array"),
            (
                "{\"messages\": {}, \"stream\": true}",
                "you must provide a 'messages' array",
            ),
            (
                "{\"messages\": [{\"role\": \"user\", \"content\": \"q\"}], \"stream_options\": [\"include_usage\"]}",
                "stream_options must be a JSON object",
            ),
            (
                "{\"messages\": [{\"role\": \"user\", \"content\": \"q\"}], \"stream_options\": \"usage\"}",
                "stream_options must be a JSON object",
            ),
            (
                "{\"messages\": [{\"role\": \"user\", \"content\": \"q\"}], \"stream_options\": true}",
                "stream_options must be a JSON object",
            ),
        ] {
            let (status, text) = send(&app, CHAT, "", raw).await;
            let error: Value = serde_json::from_str(&text).unwrap();
            assert_eq!((status, &error["error"]["message"]), (400, &json!(why)), "{raw}");
        }
        for interval in ["0", "-1", "inf", "nan", "'invalid'"] {
            let app = host.app(
                &format!("[agent_pipe]\nstream_keepalive_s = {interval}"),
                &[],
            );
            let body = ask("hello", json!({"stream": true})).to_string();
            let (status, text) = send(&app, CHAT, "", &body).await;
            let error: Value = serde_json::from_str(&text).unwrap();
            let code = &error["error"]["code"];
            assert_eq!(
                (status, code),
                (503, &json!("invalid_stream_config")),
                "{interval}"
            );
        }
        assert_eq!(host.kinds(), [""; 0]);

        // A Responses request goes the same way, through this server's own chat route.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = format!(
            "[ports]\nagent_pipe = {}",
            listener.local_addr().unwrap().port()
        );
        let app = host.app(&own, &[]);
        let served = app.clone();
        let layer =
            axum::middleware::from_fn(|request: Request<Body>, next: axum::middleware::Next| {
                ctx::scope(next.run(request))
            });
        let routes = router().layer(layer).with_state(served);
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let asked = json!({"model": "selected", "input": "Reply with OK", "tool_choice": "none",
            "max_output_tokens": 8, "stop": ["END"], "store": false});
        for (label, name, serves, raw, model, status) in [
            ("a response", "selected", None, None, "selected", 200),
            (
                "the public name in a response",
                "public",
                Some("default"),
                None,
                "default",
                200,
            ),
            (
                "a refused response",
                "selected",
                None,
                Some((404, vec![Text(refused.to_string())])),
                "selected",
                404,
            ),
        ] {
            host.says(Says {
                serves,
                raw,
                ..Says::default()
            });
            for stream in [false, true] {
                let label = format!("{label}, stream {stream}");
                let more = json!({"model": name, "stream": stream});
                let body = with(&asked, more).to_string();
                let (got, text) = send(&app, "/v1/responses", "", &body).await;
                let sent = host.asked();
                assert_eq!(sent.len(), 1, "{label}: {text}");
                let (kind, _, sent) = &sent[0];
                assert_eq!(kind, "plain", "{label}");
                for (key, value) in [
                    ("model", json!(model)),
                    ("max_tokens", json!(8)),
                    ("stop", json!(["END"])),
                    ("store", json!(false)),
                ] {
                    assert_eq!(sent[key], value, "{label}: {key}");
                }
                if status != 200 {
                    if stream {
                        assert_eq!(
                            events(&text).pop().unwrap()["type"],
                            "response.failed",
                            "{label}"
                        );
                    } else {
                        assert_eq!((got, text), (status, refused.to_string()), "{label}");
                    }
                    continue;
                }
                let response = if stream {
                    let last = events(&text).pop().unwrap();
                    assert_eq!(last["type"], "response.completed", "{label}");
                    last["response"].clone()
                } else {
                    serde_json::from_str(&text).unwrap()
                };
                assert_eq!(got, 200, "{label}");
                assert_eq!(response["model"], name, "{label}");
                assert_eq!(
                    response["output_text"], "generated-without-tools",
                    "{label}"
                );
            }
        }
    }

    /// A node's own agent tool server: it answers with what it was asked, refuses an agent it does not know, and can die.
    const AGENT_SERVER: &str = r#"
import json, os, sys
for line in sys.stdin:
    asked = json.loads(line)
    method, params = asked.get("method"), asked.get("params") or {}
    reply = {"error": {"code": -32601, "message": "unknown method"}}
    if method == "initialize":
        reply = {"result": {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "agents", "version": "1"}}}
    elif method == "tools/list":
        reply = {"result": {"tools": [{"name": sys.argv[1], "inputSchema": {"type": "object",
            "properties": {"command": {"type": "string"}}, "required": ["command"]}}]}}
    elif method == "tools/call":
        command = params["arguments"]["command"]
        if command.endswith("die"):
            os._exit(1)
        refused = command not in ("/agent", "/agent list")
        reply = {"result": {"content": [{"type": "text", "text": command}], "isError": refused}}
    if "id" in asked:
        print(json.dumps({"jsonrpc": "2.0", "id": asked["id"], **reply}), flush=True)
"#;

    #[tokio::test]
    async fn an_agent_command_goes_to_the_nodes_own_server_and_to_no_model() {
        const CHAT: &str = "/v1/chat/completions";
        const TOOL: &str = "mios_agent_command";
        let host = Host::start(Says::default()).await;
        let keys = json!({"fixture-enrolled": {"principal": "fixture", "scope": "read"}});
        std::fs::write(host.folder.path().join("keys.json"), keys.to_string()).unwrap();
        let home = host.folder.path().to_str().unwrap();
        let locked = [
            ("HOME", home),
            ("MIOS_AGENT_PIPE_INGRESS_KEY", "fixture-key"),
        ];
        let table = |enabled: bool, server: &str, tool: &str| {
            format!(
                "[mcp.agents]\nenabled = {enabled}\ncommand_server = '{server}'\n[mcp.servers.near]\n\
                 transport = 'stdio'\ncommand = 'python3'\nargs = ['-c', '''{AGENT_SERVER}''', '{tool}']"
            )
        };
        let app = host.app(&table(true, "near", TOOL), &locked[..1]);
        mcp_client_startup(&app).await;
        let said = |text: &str, refused: bool| json!({"content": [{"type": "text", "text": text}], "isError": refused, "resultType": "complete"});
        let user = |content: Value| json!({"role": "user", "content": content});
        let one = |text: &str| json!([user(text.into())]);
        let list = said("/agent list", false);
        let lost = json!({"error": "MCP call outcome unknown; reconcile before retrying", "code": -32001,
            "tool": "mcp.near.mios_agent_command", "outcome": "unknown_effect"});
        let (asks, hello) = (user("/agent list".into()), user("hello".into()));
        let done = json!({"role": "assistant", "content": "done"});
        // What the server answered, or None for a turn that a model answers.
        for (label, messages, wanted) in [
            ("listed", one("/agent list"), Some(list.clone())),
            (
                "spaces around it",
                one(" \n/agent list\u{1f} "),
                Some(list.clone()),
            ),
            (
                "nothing behind it",
                one("/agent"),
                Some(said("/agent", false)),
            ),
            (
                "an accent",
                one("/agent\tstatus café"),
                Some(said("/agent\tstatus café", true)),
            ),
            (
                "an unknown agent",
                one("/agent status x"),
                Some(said("/agent status x", true)),
            ),
            (
                "a misspelled verb",
                one("/agent lst"),
                Some(said("/agent lst", true)),
            ),
            ("a misspelled command", one("/agents list"), None),
            ("capitals", one("/Agent list"), None),
            ("within a sentence", one("please /agent list"), None),
            (
                "in parts",
                json!([user(json!([{"type": "text", "text": "/agent list"}]))]),
                None,
            ),
            (
                "later in a conversation",
                json!([hello, done, asks]),
                Some(list.clone()),
            ),
            ("already answered", json!([asks, done]), None),
            ("before another question", json!([asks, hello]), None),
            ("the server dies", one("/agent die"), Some(lost)),
        ] {
            for stream in [false, true] {
                let label = format!("{label}, stream {stream}");
                let body = json!({"model": "m", "messages": messages, "stream": stream});
                let (status, text) = send(&app, CHAT, "", &body.to_string()).await;
                assert_eq!(status, 200, "{label}: {text}");
                let (got, asked) = (answer(&text), host.kinds());
                let Some(wanted) = &wanted else {
                    assert!(!asked.is_empty(), "{label}: {got}");
                    assert!(!got.contains("isError"), "{label}: {got}");
                    continue;
                };
                assert_eq!(got, py::dumps(wanted), "{label}");
                assert_eq!(asked, [""; 0], "{label}");
            }
        }
        mcp_client_shutdown(&app).await;

        // Who may ask, and where the command never goes.
        let unset = json!({"error": "node-local agent command source is not configured"});
        let missing = json!({"error": "node-local agent command tool is unavailable"});
        let here = table(true, "near", TOOL);
        for (label, table, key, choice, status, wanted) in [
            ("the key", &here, "fixture-key", "auto", 200, Some(&list)),
            (
                "an enrolled key",
                &here,
                "fixture-enrolled",
                "auto",
                200,
                Some(&list),
            ),
            ("no key", &here, "", "auto", 401, None),
            ("a wrong key", &here, "fixture-unknown", "auto", 401, None),
            ("no tools wanted", &here, "fixture-key", "none", 200, None),
            (
                "another tool",
                &table(true, "near", "x"),
                "fixture-key",
                "auto",
                200,
                Some(&missing),
            ),
            (
                "another server",
                &table(true, "far", TOOL),
                "fixture-key",
                "auto",
                200,
                Some(&missing),
            ),
            (
                "no server",
                &table(true, "", TOOL),
                "fixture-key",
                "auto",
                200,
                Some(&unset),
            ),
            (
                "switched off",
                &table(false, "near", TOOL),
                "fixture-key",
                "auto",
                200,
                Some(&unset),
            ),
        ] {
            let app = host.app(table, &locked);
            mcp_client_startup(&app).await;
            let body = ask("/agent list", json!({"tool_choice": choice})).to_string();
            let (got, text) = send(&app, CHAT, key, &body).await;
            assert_eq!(got, status, "{label}: {text}");
            let plain = status == 200 && wanted.is_none();
            assert_eq!(host.kinds(), vec!["plain"; usize::from(plain)], "{label}");
            if let Some(wanted) = wanted {
                assert_eq!(answer(&text), py::dumps(wanted), "{label}");
            } else if !plain {
                let error = json!({"error": {"message": "unauthorized",
                    "type": "invalid_request_error"}});
                assert_eq!(text, error.to_string(), "{label}");
            }
            mcp_client_shutdown(&app).await;
        }

        let app = host.app("[mcp]\nagents = 'near'", &locked[..1]);
        let body = ask("/agent list", json!({})).to_string();
        let (_, text) = send(&app, CHAT, "", &body).await;
        let failed =
            json!({"error": "node-local agent command failed; inspect the private service status"});
        assert_eq!(
            answer(&text),
            py::dumps(&failed),
            "settings that are no table"
        );

        // A server reached over the network is not this node's own.
        let table = "[mcp.agents]\nenabled = true\ncommand_server = 'near'";
        let app = host.app(table, &locked[..1]);
        let remote = json!({"server_id": "near", "transport": "http"});
        put_test_tool(&app, "mcp.near.mios_agent_command", remote);
        let body = ask("/agent list", json!({})).to_string();
        let (_, text) = send(&app, CHAT, "", &body).await;
        assert_eq!(answer(&text), py::dumps(&missing), "a remote server");
    }

    // ---- the shipped tools -----------------------------------------------------------------------

    /// The shipped tables of the tools, and their capability text.
    fn shipped_tools() -> toml::Table {
        let mut table = shipped(&["ai", "routing", "computer_use", "verbs", "security"]);
        let root = File::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = root.join("usr/share/mios/ai/tool-grounding.md");
        table["ai"]["tool_catalogue"]["grounding_file"] = text.to_str().unwrap().into();
        table
    }

    fn names(tools: &[Value]) -> Vec<String> {
        tools.iter().map(tool_name).collect()
    }

    fn lacks(have: &[String], want: &[&str]) -> Vec<String> {
        let want = want.iter().filter(|want| !have.iter().any(|h| h == *want));
        want.map(|want| want.to_string()).collect()
    }

    const NONE: [&str; 0] = [];

    async fn shipped_catalogue() {
        let table = shipped_tools();
        let verbs = py::from_toml(&table["verbs"]);
        let app = App::for_test(&table.to_string(), &[]);
        let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();

        let categories = py::from_toml(&table["ai"]["tool_catalogue"]["categories"]);
        for class in ["desktop", "apps", "files", "web", "terminal"] {
            assert!(
                categories.as_array().unwrap().contains(&json!(class)),
                "{class}"
            );
            let offered = catalogue::catalogue_verbs(&app, Some(&words(&[class])), None);
            assert!(!offered.is_empty(), "{class}");
        }
        let offered = catalogue::catalogue_verbs(&app, None, None);
        let gone = offered.iter().filter(|verb| verbs.get(*verb).is_none());
        assert_eq!(
            gone.collect::<Vec<_>>(),
            NONE,
            "verbs that are not declared"
        );
        let model_names = names(&catalogue::catalogue_tools(
            &app,
            &verbs,
            None,
            &HashSet::new(),
            &HashSet::new(),
        ));
        let known = [
            "launch_windows_app",
            "windows_desktop_type_text",
            "windows_desktop_press_key",
            "windows_desktop_screenshot",
            "windows_desktop_click",
            "list_windows",
            "create_file",
            "file_edit",
            "read_file",
            "web_search",
            "fetch_page",
            "open_url",
            "run_in_shell",
            "linux_desktop_type_text",
        ];
        assert_eq!(lacks(&model_names, &known), NONE, "model names");

        // The phone: what it shows or logs is not trusted, and what acts on it waits for the person.
        let android = verbs.as_object().unwrap().iter();
        let android: Vec<_> = android
            .filter(|(verb, row)| verb.starts_with("android_") && row["permission"] == "read")
            .map(|(verb, _)| verb.as_str())
            .collect();
        let reads = [
            "android_devices",
            "android_screenshot",
            "android_ui",
            "android_logs",
        ];
        assert_eq!(BTreeSet::from_iter(android), BTreeSet::from(reads));
        let settings = app.part::<Settings>();
        for verb in &reads[1..] {
            assert!(settings.taint_verbs.contains(*verb), "{verb}");
        }
        for (verb, waits) in [
            ("android_tap", true),
            ("android_swipe", true),
            ("android_type", true),
            ("android_key", true),
            ("android_shell", true),
            ("android_ui", false),
            ("pc_screenshot", false),
        ] {
            let args = json!({"path": "/tmp/s.png"});
            assert_eq!(
                catalogue::approval_required(&app, verb, &args),
                waits,
                "{verb}"
            );
        }
        // Its commands reach the adb server, so they are not confined, and no argument becomes another word.
        let nasty = "it's; $(id) --serial X";
        let enforced = [("MIOS_SANDBOX_ENFORCE", "true")];
        let app_enforced = app_with_every_field(&table.to_string(), &enforced);
        let command = async |app: &Arc<App>, verb: &str, args: &Value| {
            let line = build_dispatch_cmd(app, verb, &mut args.clone());
            let profile = sandbox_profile(app, verb);
            sandbox_wrap_cmd(app, verb, line.unwrap().unwrap(), &profile, None).await
        };
        let split = |line: &str| {
            let script = format!("set -- {line}\nprintf '%s\\n' \"$@\"");
            let run = std::process::Command::new("sh")
                .args(["-c", &script])
                .output();
            let text = String::from_utf8(run.unwrap().stdout).unwrap();
            text.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        for (verb, args, want) in [
            ("android_ui", json!({}), vec!["ui"]),
            (
                "android_ui",
                json!({"serial": nasty}),
                vec!["ui", "--serial", nasty],
            ),
            (
                "android_connect",
                json!({"endpoint": null}),
                vec!["connect", "--"],
            ),
            (
                "android_type",
                json!({"text": nasty}),
                vec!["type", "--", nasty],
            ),
            (
                "android_tap",
                json!({"x": 5, "y": 0, "text": ""}),
                vec!["tap", "--", "5", "0"],
            ),
            (
                "android_shell",
                json!({"command": nasty}),
                vec!["shell", "--", "sh", "-c", nasty],
            ),
        ] {
            let line = command(&app_enforced, verb, &args).await;
            let want = [vec!["/usr/libexec/mios/miosd", "android"], want].concat();
            assert_eq!(split(&line), want, "{verb} {args}");
        }
        let mut strict = table.clone();
        let ui = strict["verbs"]["android_ui"].as_table_mut().unwrap();
        ui.insert("sandbox_profile".into(), "strict".into());
        let strict = app_with_every_field(&strict.to_string(), &enforced);
        let line = command(&strict, "android_ui", &json!({})).await;
        let confined = split(&line);
        assert!(confined[0].contains("mios-sandbox-exec"), "{line}");
        assert!(!confined.contains(&"--net".to_owned()), "{line}");

        let grounding = catalogue::grounding_text(&app, Some(&verbs));
        let can = [
            "DO control this computer",
            "Never answer that you cannot open apps",
            "mios_unavailable",
            "replying \"yes\"",
        ];
        for text in can
            .into_iter()
            .chain(model_names.iter().map(String::as_str))
        {
            assert!(grounding.contains(text), "{text}: {grounding}");
        }
        let short = catalogue::compact_grounding(&app, &verbs, &words(&["desktop", "apps"]));
        assert!(short.len() < grounding.len(), "{short}");
        for name in ["windows_desktop_type_text", "launch_windows_app"] {
            assert!(short.contains(name), "{name}: {short}");
        }

        // An action goes to a lane with tools, whatever the plan says; everything else keeps its plan.
        let direct = "just get the latest and open notepad directly and type directly into it";
        let canned = json!({"intent": "chat", "reply": "canned", "hint_tools": []});
        let route = |plan: Option<&Value>, text: &str| {
            catalogue::ensure_action_route(&app, plan.cloned(), text, &Value::Null, &verbs)
        };
        for (text, plan, need) in [
            (
                "open notepad and type hello",
                Some(&canned),
                &["open_app", "pc_type"][..],
            ),
            (
                "create a file on my desktop with the latest Toronto news",
                Some(&canned),
                &["text_create", "web_search"],
            ),
            ("take a screenshot", Some(&canned), &["pc_screenshot"]),
            (
                direct,
                Some(&canned),
                &["open_app", "pc_type", "web_search"],
            ),
            (
                "open notepad and type hello",
                None,
                &["open_app", "pc_type"],
            ),
        ] {
            let plan = route(plan, text).unwrap();
            assert_eq!(
                (&plan["intent"], plan.get("reply")),
                (&json!("agent"), None),
                "{text}"
            );
            let hints: Vec<String> = serde_json::from_value(plan["hint_tools"].clone()).unwrap();
            assert_eq!(lacks(&hints, need), NONE, "{text}");
        }
        let chat = json!({"intent": "chat", "reply": "hi"});
        for text in [
            "hello! how are you today MiOS? :)",
            "what type of model are you?",
            "search the web for rust news",
        ] {
            assert_eq!(route(Some(&chat), text), Some(chat.clone()), "{text}");
        }
        let launch = json!({"intent": "dispatch", "tool": "open_app", "args": {"name": "notepad"}});
        assert_eq!(
            route(Some(&launch), "open notepad").unwrap()["intent"],
            "dispatch"
        );

        let refusals = [
            "I'm sorry, but I don't have the ability to open or write directly to files on your \
             desktop (or any other user-specific filesystem).",
            "I can't open or write directly to files on your desktop, but I can use the tools that \
             MiOS provides to fetch the latest information and then let you copy it into a text file.",
            "I'm not able to open Notepad on your desktop or paste any map data directly onto your \
             desktop, because I don't have a way to interact with the Windows UI or file system.",
        ];
        for (text, refuses) in refusals.map(|text| (text, true)).into_iter().chain([
            ("Opened Notepad and typed hello.", false),
            ("Here are the latest Toronto headlines:", false),
            (
                "Typing needs your OK: reply yes to run windows_desktop_type_text.",
                false,
            ),
        ]) {
            assert_eq!(catalogue::is_refusal(&app, text), refuses, "{text}");
        }
        let insists = "yes you do with MiOS and MCP use computer use browser use etc-etc";
        let review =
            "Review the conversation above and update the skills library with anything new \
            that is worth keeping for later turns and sessions";
        let talk = json!([{"role": "user", "content": direct},
            {"role": "assistant", "content": refusals[0]}, {"role": "user", "content": insists}]);
        let follows = catalogue::action_match(&app, insists, &talk);
        assert!(follows.contains(&"desktop".to_owned()), "{follows:?}");
        assert_eq!(catalogue::action_match(&app, review, &talk), NONE);

        // The worker's tools hold every shipped one, and no other that is hidden.
        let surface = names(&worker_tools_surface_async(&app, 0, "").await);
        let need = [
            "launch_windows_app",
            "windows_desktop_type_text",
            "create_file",
            "windows_desktop_press_key",
            "list_windows",
        ];
        assert_eq!(lacks(&surface, &need), NONE, "worker tools");
        for (verb, row) in verbs.as_object().unwrap() {
            if row["hidden"] == true && !offered.contains(verb) {
                let name = row["model_name"].as_str().unwrap_or(verb);
                assert!(!surface.iter().any(|tool| tool == name), "{name}");
            }
        }
        let matched = catalogue::action_match(&app, "open notepad and type hello", &Value::Null);
        let ranked = catalogue::ranked_verbs(&app, &matched, &verbs);
        let room = catalogue::compact_tool_cap(&app).max(3).min(ranked.len());
        assert_eq!(lacks(&ranked[..room], &["pc_type", "open_app"]), NONE);
        let own = vec![tool("web_search"), tool("apps")];
        let merged = names(&catalogue::merge_catalogue_tools(
            &app, own, &matched, &verbs,
        ));
        assert_eq!(merged[..2], ["web_search", "apps"]);
        assert!(
            merged.contains(&"windows_desktop_type_text".to_owned()),
            "{merged:?}"
        );

        let reason = catalogue::approval_reason("pc_type", "windows_desktop_type_text");
        for text in ["windows_desktop_type_text", "NOT executed"] {
            assert!(reason.contains(text), "{reason}");
        }
        let blocked = json!({"success": false,
            "stdout": "{\"ok\": false, \"reason\": \"input_injection_blocked\"}",
            "stderr": "mios-pc-control: executor verdict is unconfirmed"});
        let blocked = &catalogue::annotate_unavailable(&app, blocked)["mios_unavailable"];
        assert!(
            blocked["reason"].as_str().unwrap().contains("locked"),
            "{blocked}"
        );
        assert!(
            blocked["alternatives"].to_string().contains("create_file"),
            "{blocked}"
        );
        let key = |text: &str| {
            let body = json!({"messages": [{"role": "user", "content": text}]});
            conversation_key(&body, &HeaderMap::new())
        };
        assert_ne!(key("open notepad and type hello"), key("take a screenshot"));
    }

    /// The tools of two clients, as they send them: a terminal agent's and a web page's.
    const TERMINAL: &str = "browser_back browser_cdp browser_click browser_console browser_dialog \
        browser_get_images browser_navigate browser_press browser_scroll browser_snapshot browser_type \
        browser_vision clarify cronjob delegate_task execute_code memory patch process read_file \
        search_files session_search skill_manage skill_view skills_list terminal todo vision_analyze \
        web_extract web_search write_file";
    const WEB_PAGE: &str = "everything_search web_search fs_search launch_app mios_find mios_apps \
        system_status service_status service_restart process_list container_status container_restart \
        open_app focus_window move_window close_window list_windows screen_layout open_url \
        search_memories run_command list_files read_file write_file cu_window_list cu_screenshot";

    /// Every client gets the shipped tools beside its own, and a refusal is not taken for an answer.
    async fn shipped_tools_for_clients() {
        let host = Host::start(Says::default()).await;
        let app = host.app(&shipped_tools().to_string(), &[]);
        let say = |text: &str| json!({"role": "assistant", "content": text});
        let refusal =
            "I'm sorry, but I don't have the ability to open or write directly to files on \
            your desktop (or any other user-specific filesystem).";
        let call = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1",
            "type": "function", "function": {"name": "terminal",
                "arguments": "{\"command\": \"true\"}"}}]});
        let open = "open notepad and type hello";
        for (label, client, text, says, need, never, requests) in [
            (
                "a terminal agent",
                TERMINAL,
                open,
                vec![say("done")],
                "launch_windows_app windows_desktop_type_text windows_desktop_press_key \
                 windows_desktop_screenshot windows_desktop_click list_windows create_file file_edit \
                 open_url run_in_shell read_file web_search",
                "",
                1,
            ),
            // The page's own open_app stands for the verb that launches.
            (
                "a web page",
                WEB_PAGE,
                "take a screenshot",
                vec![say("done")],
                "windows_desktop_type_text windows_desktop_press_key windows_desktop_screenshot \
                 windows_desktop_click create_file file_edit run_in_shell open_app",
                "launch_windows_app",
                1,
            ),
            (
                "a refusal",
                TERMINAL,
                open,
                vec![say(refusal), call],
                "launch_windows_app",
                "",
                2,
            ),
            (
                "conversation",
                TERMINAL,
                "hello how are you?",
                vec![say("I don't have a way to feel, but I'm well!")],
                "read_file",
                "",
                1,
            ),
        ] {
            let last = says.last().unwrap().clone();
            host.says(Says {
                client: says,
                ..Says::default()
            });
            let body = json!({
                "messages": [{"role": "system", "content": "client persona"},
                    {"role": "user", "content": text}],
                "tools": client.split_whitespace().map(tool).collect::<Vec<_>>(),
            });
            let (_, reply) = send(&app, "/v1/chat/completions", "", &body.to_string()).await;
            let reply: Value = serde_json::from_str(&reply).unwrap();
            let message = &reply["choices"][0]["message"];
            for key in ["content", "tool_calls"] {
                assert_eq!(message[key], last[key], "{label}: {reply}");
            }
            let mut asked = host.asked();
            asked.retain(|(kind, ..)| kind == "client");
            assert_eq!(asked.len(), requests, "{label}");
            let first = &asked[0].2;
            let have = names(first["tools"].as_array().unwrap());
            let need: Vec<_> = need.split_whitespace().collect();
            assert_eq!(lacks(&have, &need), NONE, "{label}");
            assert_eq!(BTreeSet::from_iter(&have).len(), have.len(), "{label}: {have:?}");
            assert!(!have.iter().any(|name| name == never), "{label}: {have:?}");
            let system = first["messages"][0]["content"].as_str().unwrap();
            for text in ["MiOS AI CAPABILITIES", "client persona"] {
                assert!(system.contains(text), "{label}: {system}");
            }
            if requests == 2 {
                let second = &asked[1].2;
                assert_eq!(second["tool_choice"], "required", "{label}");
                assert!(second["messages"].to_string().contains("CORRECTION"), "{label}");
            }
        }
    }

    #[tokio::test]
    async fn a_request_is_relayed_as_it_is_and_the_shipped_tools_work_as_declared() {
        tokio::join!(
            plain_requests(),
            shipped_catalogue(),
            shipped_tools_for_clients()
        );
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_turn_leaves_its_session_row() {
        let database = Database::with_schema("turn_session").await;
        let app = database.app("", &[]);
        // The table keeps neither platform nor model, so the row is its place in the audit chain.
        crate::observability::audit::seed_session_from_db(&app).await;
        assert_eq!(open_session(&app, "m").await, "");
        let row = "SELECT count(*) FROM session WHERE id <> '' AND chain_hash <> ''";
        database.until(row, 1).await;

        // The stored history replaces what the client sends of it, unless the turn is not to be stored.
        let host = Host::start(Says {
            plan: json!({"intent": "chat", "reply": ""}),
            ..Says::default()
        })
        .await;
        let stored = [("MIOS_PGVECTOR_ENABLE", ""), ("MIOS_DB_URL", "")];
        let env = host.env();
        let env = env.iter().map(|(name, value)| (*name, value.as_str()));
        let env: Vec<_> = env
            .filter(|(name, _)| stored.iter().all(|(own, _)| own != name))
            .collect();
        let app = database.app(&host.toml(""), &env);
        let said = |role: &str, text: &str| json!({"role": role, "content": text});
        let history = [
            said("user", "stored question"),
            said("assistant", "stored answer"),
        ];
        save_gateway_session(&app, "synthetic", &history).await;
        for (label, store, replays) in [
            ("no word", json!({}), true),
            ("stored", json!({"store": true}), true),
            ("not stored", json!({"store": false}), false),
        ] {
            let body = json!({"model": "m", "messages": [said("user", "sent question"),
                    said("assistant", "sent answer"), said("user", "hello")],
                "metadata": {"session_id": "synthetic", "session_replay": true}});
            let got = take(&host, &app, &with(&body, store)).await;
            let sent = got.last["messages"].to_string();
            assert_eq!(sent.contains("stored question"), replays, "{label}: {sent}");
            assert_eq!(sent.contains("sent question"), !replays, "{label}: {sent}");
        }
    }
}
