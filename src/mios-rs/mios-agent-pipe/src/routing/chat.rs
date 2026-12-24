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
/// Python's `request` is not here: when the client leaves, the handler is dropped.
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
fn completion(chat_id: &str, model: &str, text: &str) -> Response {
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
    if tool_free || utility {
        // `read_chat_request` has already checked the caller of a tool-free request.
        if !tool_free && !config.ingress_key.is_empty() {
            let caller = header("authorization").unwrap_or_default();
            let key = caller.strip_prefix("Bearer ").unwrap_or(&caller).trim();
            if key != config.ingress_key && check_inbound_principal(app, key).is_none() {
                let error = json!({"error": {
                    "message": "unauthorized", "type": "invalid_request_error"}});
                return Ok(plain::json_reply(401, error));
            }
        }
        if utility && body.get("chat_template_kwargs").is_none() {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        return Ok(plain::complete(app, &body).await);
    }

    let streaming = py::truthy(&body["stream"]);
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

<<<<<<< HEAD
/// Open the turn's row. Its id comes from the older store; "" when that keeps none, as while PostgreSQL is primary.
=======
/// Record the turn as a session row. Only the older store names its row; "" with PostgreSQL.
>>>>>>> f92eff795e1842acbacd57bf7c21b27403feefa2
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
mod tests {
    use super::*;
    use crate::memory::pg::testing::Database;

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_turn_leaves_its_session_row() {
        let database = Database::with_schema("turn_session").await;
        let app = database.app("", &[]);
        assert_eq!(open_session(&app, "m").await, "");
        // The table keeps neither platform nor model.
        let row = "SELECT count(*) FROM session WHERE id <> '' AND chain_hash <> ''";
        database.until(row, 1).await;
    }

    #[test]
    fn a_plan_is_described_and_clients_echoes_are_recognised() {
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
        let prompt =
            |role: &str| json!({"role": role, "content": "x You are the MiOS local agent."});
        assert!(is_own_prompt(&prompt("system")) && !is_own_prompt(&prompt("user")));
    }

    #[tokio::test]
    async fn a_character_split_between_pieces_arrives_whole() {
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
    }
}
