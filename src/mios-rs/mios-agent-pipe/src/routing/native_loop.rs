// AI-hint: Answers a turn with one agent: the main model with the full tool surface, or a plain report of what the local read tools say.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop_step.rs, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs
mod council;
mod finish;
mod lookup;
mod prompt;
mod stream;
mod tools;

use super::{
    agentreg::AgentRegistry,
    mesh_answer,
    native_loop_step::{
        antifab_enable, antifab_ground_min, antifab_min_entities, guard_entity_grounding, pattern,
    },
    routing::RoutingDomains,
    secondary_loop::{v1_secondary_tool_loop, LoopEnd, ToolLoop},
    skills::write_skill_md_fire,
    sse::{
        sse_response, target_thinking_config, visible_thinking_payload, EventParts, EventSink,
        ParticipantStream,
    },
    toolcatalogue::{
        action_match, compact_tool_cap, is_refusal, pending_approval_note, ranked_verbs,
        refusal_correction, tool_name, unavailable_text,
    },
    toolexec::{unfinished_tool_text, OrchCtx},
    turn::strip_think_tags,
    verbcatalog::{identity_answer, VerbCatalog},
    web_research::{
        filter_relevant_sources, sources_annotations, sources_markdown, sources_metadata,
        src_collected, src_record_from_text,
    },
};
use crate::{
    access::authn::apply_outbound_auth,
    app::{App, Part},
    context::{
        grounding::{current_date_str, env_grounding_dynamic, env_grounding_static},
        tokenize::usage_estimate,
    },
    ctx,
    dispatch::{dispatch_mios_verb, RecencyCtx},
    error, http, info,
    kernel::{
        config::{dispatch_num, env_str, hostport, is_agent_alias, Config},
        httpclient,
    },
    lifecycle::verity::{
        polish_response, recover_final_answer, respond_news_evidence, PolishOptions,
    },
    memory::knowledge::store_knowledge,
    py,
    routing::{
        endpoints::endpoint_supports_parallel_tools,
        lanes_resolver::{
            inference_headers, is_compact_lane, is_cpu_node_endpoint, pick_inference_backend,
        },
        toolsurface::tool_pref_block,
    },
    server::enrich::{polish_post, read_tool_enrich, routed_domain},
    server::settings::Settings,
    warning,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{future::BoxFuture, StreamExt};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::watch;

/// The `[dispatch]` limits of lanes that think along; the mesh council keeps the same ones.
pub struct CouncilLimits {
    pub review_timeout_s: f64,
    pub review_max_tokens: i64,
    /// How long the others may still take once the answer is there.
    pub settle_s: f64,
    pub thinking_max_tokens: i64,
    /// A lane that said a word this recently is still thinking: no window, settle time or deadline cuts it off.
    pub quiet_s: f64,
    /// The longest any lane may keep talking, from the question on.
    pub talk_max_s: f64,
}

impl Part for CouncilLimits {
    fn build(app: &App) -> Self {
        CouncilLimits {
            review_timeout_s: dispatch_num(
                app,
                "MIOS_COUNCIL_REVIEW_TIMEOUT_S",
                "council_review_timeout_s",
                15.0,
            ),
            review_max_tokens: dispatch_num(
                app,
                "MIOS_COUNCIL_REVIEW_MAX_TOKENS",
                "council_review_max_tokens",
                96,
            ),
            settle_s: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_SETTLE_S",
                "council_settle_s",
                1.0,
            ),
            thinking_max_tokens: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_THINKING_MAX_TOKENS",
                "council_thinking_max_tokens",
                0,
            ),
            quiet_s: dispatch_num(app, "MIOS_DISPATCH_COUNCIL_QUIET_S", "council_quiet_s", 0.0),
            talk_max_s: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_TALK_MAX_S",
                "council_talk_max_s",
                0.0,
            ),
        }
    }
}

/// The arguments of both responders. The caller's connection is not among them: dropping the future or the
/// response body stops the work.
#[derive(Clone)]
pub struct NativeTurn {
    pub refined: Option<Value>,
    pub streaming: bool,
    pub chat_id: String,
    pub model: String,
    pub session_id: Option<String>,
    pub last_user_text: String,
    pub persona_system: String,
    /// Keep the question and answer as knowledge; true by default.
    pub persist_response: bool,
    /// The conversation as a JSON array. This and the fields below are not read by `respond_local_state`.
    pub messages: Value,
    pub tool_choice: Option<Value>,
    pub force_delegate: Option<String>,
    pub target_agents: Vec<String>,
    /// None: true when `force_delegate` or `target_agents` names someone.
    pub explicit_route: Option<bool>,
    /// The request's own `max_tokens`, `model` and `chat_template_kwargs`.
    pub max_tokens: Option<Value>,
    pub requested_model: Option<String>,
    pub chat_template_kwargs: Option<Value>,
}

impl Default for NativeTurn {
    fn default() -> Self {
        NativeTurn {
            refined: None,
            streaming: false,
            chat_id: String::new(),
            model: String::new(),
            session_id: None,
            last_user_text: String::new(),
            persona_system: String::new(),
            persist_response: true,
            messages: Value::Array(Vec::new()),
            tool_choice: None,
            force_delegate: None,
            target_agents: Vec::new(),
            explicit_route: None,
            max_tokens: None,
            requested_model: None,
            chat_template_kwargs: None,
        }
    }
}

/// The refined plan of a turn, or nothing.
struct Plan(Option<Value>);

impl Plan {
    fn get(&self, key: &str) -> &Value {
        self.0.as_ref().map_or(&Value::Null, |plan| &plan[key])
    }
    fn on(&self, key: &str) -> bool {
        py::truthy(self.get(key))
    }
    fn is_chat(&self) -> bool {
        self.get("intent") == "chat"
    }
    /// The plan names a state report that the turn has read already, so a processor need not think about tools.
    fn fast_state(&self) -> bool {
        self.on("_cpu_fast")
            && ["system_status", "service_status", "list_windows"]
                .iter()
                .any(|verb| self.get("hint_tools")[0] == *verb)
    }
}

/// The lane that answers.
struct Lane {
    /// Its base URL, up to `/v1`.
    endpoint: String,
    model: String,
    headers: Vec<(String, String)>,
    timeout_s: f64,
    /// A processor, or a card too small for the full set of tools.
    compact: bool,
    cpu: bool,
    /// Another lane may answer when this one fails: neither the caller nor the configuration chose it.
    replaceable: bool,
}

impl Lane {
    fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.endpoint)
    }
}

/// Where a streamed turn shows what it does.
#[derive(Clone)]
struct Live {
    /// Waits until the reader has taken it.
    send: EventSink,
    /// Never waits.
    progress: Arc<dyn Fn(Value) + Send + Sync>,
}

/// One model's part in a stream. It says nothing after its "done" or "error".
struct Voice {
    app: Arc<App>,
    send: EventSink,
    stream: Mutex<(ParticipantStream, bool)>,
}

impl Voice {
    fn new(app: &Arc<App>, send: EventSink, stream: ParticipantStream) -> Voice {
        Voice {
            app: app.clone(),
            send,
            stream: Mutex::new((stream, false)),
        }
    }

    /// The part of the lane that answers.
    fn of(
        app: &Arc<App>,
        send: EventSink,
        turn: &NativeTurn,
        key: &str,
        lane: &Lane,
        stage: &str,
    ) -> Voice {
        let kind = if lane.cpu { "cpu" } else { "backend" };
        let (turn, model, at) = (&turn.chat_id, &lane.model, &lane.endpoint);
        let stream = ParticipantStream::new(app, turn, key, model, kind, stage, at);
        Voice::new(app, send, stream)
    }

    fn event(&self, kind: &str, parts: EventParts) -> Option<Value> {
        let mut held = self.stream.lock().unwrap_or_else(PoisonError::into_inner);
        let (stream, ended) = &mut *held;
        if *ended {
            return None;
        }
        *ended = matches!(kind, "done" | "error");
        Some(stream.event(&self.app, kind, parts))
    }

    /// The event for a `{"kind", "text", "model", ...}` value of a model's stream.
    fn event_of(&self, value: &Value) -> Option<Value> {
        let text = |key: &str| value[key].as_str();
        let parts = EventParts {
            text: text("text"),
            model: text("model"),
            finish_reason: text("finish_reason"),
            error: text("error"),
            endpoint: text("endpoint"),
        };
        let mut event = self.event(text("kind").unwrap_or_default(), parts)?;
        if let Some(round) = value.get("round") {
            event["round"] = round.clone();
        }
        if py::truthy(&value["buffered"]) {
            event["buffered"] = true.into();
        }
        Some(event)
    }

    async fn show(&self, event: Option<Value>) {
        if let Some(event) = event {
            (self.send)(json!({"participant": event})).await;
        }
    }

    async fn say(&self, kind: &str, parts: EventParts<'_>) {
        self.show(self.event(kind, parts)).await;
    }

    async fn relay(&self, value: &Value) {
        self.show(self.event_of(value)).await;
    }
}

fn relay_to(voice: Arc<Voice>) -> EventSink {
    Arc::new(move |value| {
        let voice = voice.clone();
        Box::pin(async move { voice.relay(&value).await })
    })
}

fn failed(error: &str) -> EventParts<'_> {
    EventParts {
        error: Some(error),
        ..Default::default()
    }
}

fn seconds(limit: f64) -> Duration {
    // Python waits for ever where the number is too large; a year is long enough.
    Duration::try_from_secs_f64(limit.clamp(0.0, 31_536_000.0)).unwrap_or_default()
}

/// An endpoint without its `/v1`.
fn bare(endpoint: &str) -> &str {
    let endpoint = endpoint.trim_end_matches('/');
    endpoint.strip_suffix("/v1").unwrap_or(endpoint)
}

fn json_headers() -> Vec<(String, String)> {
    vec![("Content-Type".to_owned(), "application/json".to_owned())]
}

async fn model_post(
    app: &Arc<App>,
    url: &str,
    payload: &Value,
    headers: &[(String, String)],
    timeout_s: f64,
) -> Result<http::Response, http::Error> {
    let headers = headers
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    let request = http::post(url, payload)
        .headers(headers.cloned())
        .timeout(timeout_s);
    httpclient::post(app, request).await
}

fn unavailable(status: StatusCode, code: &str, message: &str) -> Response {
    let error = json!({"error": {"message": message, "type": "server_error", "code": code}});
    (status, Json(error)).into_response()
}

fn completion(app: &Arc<App>, turn: &NativeTurn, answer: &str) -> Value {
    json!({
        "id": turn.chat_id, "object": "chat.completion", "created": py::now() as i64,
        "model": turn.model,
        "choices": [{"index": 0,
                     "message": {"role": "assistant", "content": answer},
                     "finish_reason": "stop"}],
        "usage": usage_estimate(app, &turn.last_user_text, answer),
    })
}

// ---- answers without a model -----------------------------------------------------------------

/// What "remember that ..." asks to keep.
fn fact_to_remember(question: &str) -> Option<String> {
    static ASKED: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"(?i)^\s*(?:please\s+)?(?:remember|note|keep in mind|don'?t forget)(?:\s+that)?\s+(.+)",
        )
    });
    static THEN: LazyLock<Regex> = LazyLock::new(|| pattern(r",?\s*\b(?:then|and then)\b"));
    let asked = ASKED.captures(question)?.get(1)?.as_str();
    if py::len(asked.trim()) <= 2 {
        return None;
    }
    let fact = THEN.split(asked).next().unwrap_or_default();
    Some(fact.trim().trim_end_matches('.').to_owned())
}

fn asks_who_we_are(question: &str) -> bool {
    static WHO: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r"(?i)^\s*(?:hey|hi|hello|yo|ok|okay|so)?[,\s]*",
            r"(?:can you\s+|could you\s+|please\s+)?",
            r"(?:who\s+(?:are|r)\s+(?:you|u)|what\s+(?:are|r)\s+(?:you|u)|",
            r"what\s+can\s+(?:you|u)\s+do|what\s+do\s+(?:you|u)\s+do|",
            r"introduce\s+yourself|tell\s+me\s+about\s+yourself|",
            r"what\s+are\s+your\s+(?:capabilities|abilities|features|functions)|",
            r"what(?:'s| is)\s+your\s+(?:purpose|function|job|role))\b",
        ))
    });
    py::len(question) <= 80 && WHO.is_match(question)
}

/// Whether the fact was stored. A task of its own: a client that leaves must not keep what ran out of the record.
async fn remember(app: &Arc<App>, fact: &str, session: Option<String>) -> bool {
    let (app, args) = (app.clone(), json!({ "fact": fact }));
    let work = async move { dispatch_mios_verb(&app, "remember", &args, session.as_deref()).await };
    let kept = ctx::spawn(work).await;
    kept.is_ok_and(|done| done.is_ok_and(|result| py::truthy(&result["success"])))
}

/// The answer to "remember ..." and "who are you", which need no model.
async fn ready_answer(app: &Arc<App>, turn: &NativeTurn) -> Option<String> {
    let question = turn.last_user_text.as_str();
    if let Some(fact) = fact_to_remember(question) {
        if app.part::<VerbCatalog>().verbs.get("remember").is_some() {
            let kept = remember(app, &fact, turn.session_id.clone()).await;
            info!("native-loop: deterministic remember (ok={kept})");
            return Some(if kept {
                format!("Got it -- I'll remember that {fact}.")
            } else {
                format!(
                    "I tried to save \"{}\" to memory but it didn't confirm.",
                    py::head(&fact, 80)
                )
            });
        }
    }
    if !app.part::<Settings>().native_loop_capability_grounding || !asks_who_we_are(question) {
        return None;
    }
    Some(identity_answer(app)).filter(|answer| !answer.is_empty())
}

// ---- the turn --------------------------------------------------------------------------------

/// The lane for this turn, or the reply when the agent it must go to is not there.
async fn pick_lane(app: &Arc<App>, turn: &NativeTurn) -> Result<Result<Lane, Response>, String> {
    const ENDPOINT: &str = "MIOS_AGENT_PIPE_BACKEND";
    const MODEL: &str = "MIOS_AGENT_PIPE_BACKEND_MODEL";
    let config = app.part::<Config>();
    let set = app.part::<Settings>();
    let timeout_s = set.native_loop_timeout_s as f64;
    let asked = turn
        .requested_model
        .as_deref()
        .filter(|model| !model.is_empty() && !is_agent_alias(app, model));
    let pinned = [ENDPOINT, MODEL]
        .iter()
        .any(|key| !env_str(app, key, "").trim().is_empty());
    let (endpoint, model) = if let Some(agent) = forced(turn) {
        let cfg = app.part::<AgentRegistry>().get(agent);
        let Some(cfg) = cfg.filter(|cfg| py::truthy(&cfg["endpoint"]) && cfg["enabled"] != false)
        else {
            return Ok(Err(unavailable(
                StatusCode::SERVICE_UNAVAILABLE,
                "agent_unavailable",
                "The requested agent is unavailable",
            )));
        };
        let endpoint = py::str(&cfg["endpoint"]);
        let endpoint = endpoint.trim_end_matches('/');
        let endpoint = endpoint
            .strip_suffix("/chat/completions")
            .unwrap_or(endpoint);
        let own = Some(py::str_or_empty(&cfg["model"])).filter(|model| !model.is_empty());
        let model = asked.map(str::to_owned).or(own);
        (
            endpoint.to_owned(),
            model.unwrap_or_else(|| config.backend_model.clone()),
        )
    } else {
        pick_inference_backend(
            app,
            &config.backend,
            asked.unwrap_or(&config.backend_model),
            &[ENDPOINT],
            &[MODEL],
            asked.is_some(),
        )
        .await?
    };
    let mut headers = json_headers();
    if !set.backend_key.is_empty() && hostport(&endpoint) == config.backend_hostport {
        let key = format!("Bearer {}", set.backend_key);
        headers.push(("Authorization".to_owned(), key));
    }
    apply_outbound_auth(app, &mut headers, &endpoint);
    let compact = is_compact_lane(app, &endpoint);
    Ok(Ok(Lane {
        compact,
        cpu: is_cpu_node_endpoint(app, &endpoint),
        timeout_s: if compact {
            timeout_s.max(180.0)
        } else {
            timeout_s
        },
        replaceable: asked.is_none() && !pinned,
        endpoint,
        model,
        headers,
    }))
}

/// The agent the turn must go to.
fn forced(turn: &NativeTurn) -> Option<&str> {
    turn.force_delegate
        .as_deref()
        .filter(|name| !name.is_empty())
}

/// The verbs the plan prefers, with those of the turn's local routing domain.
fn hints(app: &Arc<App>, plan: &Plan, domain: Option<&str>) -> Vec<String> {
    let listed = |value: &Value| -> Vec<String> {
        let rows = value.as_array().into_iter().flatten();
        rows.map(|row| py::str(row).trim().to_owned())
            .filter(|row| !row.is_empty())
            .collect()
    };
    let mut planned = plan.get("hint_tools").clone();
    if let Some(rows) = planned.as_array_mut() {
        rows.retain(Value::is_string);
    }
    let planned = listed(&planned);
    let Some(domain) = domain.filter(|domain| !domain.is_empty() && *domain != "web") else {
        return planned;
    };
    let of_domain = listed(&app.part::<RoutingDomains>().domains[domain]["verbs"]);
    let order = if plan.on("_cpu_fast") {
        [planned, of_domain]
    } else {
        [of_domain, planned]
    };
    let mut merged: Vec<String> = Vec::new();
    for verb in order.into_iter().flatten() {
        if !merged.contains(&verb) {
            merged.push(verb);
        }
    }
    merged
}

/// What the model said in the tool loop.
struct Said {
    messages: Vec<Value>,
    text: String,
    finish_reason: Option<String>,
    failed: bool,
}

impl From<LoopEnd> for Said {
    fn from(end: LoopEnd) -> Said {
        Said {
            text: end
                .answer
                .and_then(|answer| answer.get("content").map(py::str_or_empty))
                .unwrap_or_default(),
            messages: end.messages,
            finish_reason: end.finish_reason,
            failed: end.backend_failed,
        }
    }
}

/// The answer without the model's thinking; a text that is nothing but thinking is the answer itself.
fn without_thinking(text: &str) -> String {
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?is)<think>.*?</think>"));
    static MARK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)</?think>"));
    let answer = WHOLE.replace_all(text, "");
    let answer = answer.trim();
    if answer.is_empty() {
        return MARK.replace_all(text, "").trim().to_owned();
    }
    answer.to_owned()
}

/// One turn. With `live` it shows its progress and the words of the answer, and the reply holds the whole answer.
async fn run(app: &Arc<App>, turn: &NativeTurn, live: Option<&Live>) -> Result<Response, String> {
    static TABLE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)^\s*\|.*\|.*\|"));
    let set = app.part::<Settings>();
    let question = turn.last_user_text.as_str();
    let mut plan = Plan(turn.refined.clone());
    let lane = match pick_lane(app, turn).await? {
        Ok(lane) => lane,
        Err(reply) => return Ok(reply),
    };
    let named = forced(turn).is_some() || !turn.target_agents.is_empty();
    if plan.on("news")
        && plan.is_chat()
        && !turn.explicit_route.unwrap_or(named)
        && turn
            .tool_choice
            .as_ref()
            .is_none_or(|choice| choice.is_null() || choice == "auto")
        && !["tool", "tasks", "local_state", "browser_action"]
            .iter()
            .any(|key| plan.on(key))
    {
        if let Some(refined) = plan.0.as_mut() {
            let range = ctx::get::<RecencyCtx>().map(|window| window.time_range);
            let emit = live.map(|live| live.progress.clone());
            return Ok(respond_news_evidence(
                app,
                refined,
                false,
                &turn.chat_id,
                &turn.model,
                question,
                range.as_deref(),
                emit.as_deref()
                    .map(|emit| emit as &(dyn Fn(Value) + Send + Sync)),
            )
            .await);
        }
    }

    let catalog = app.part::<VerbCatalog>();
    let verbs = &catalog.verbs;
    let domain = routed_domain();
    let domain = domain.as_deref();
    // A request to do something keeps its tools on every lane, and is never answered without them.
    let mut actions: Vec<String> = plan
        .get("_tool_categories")
        .as_array()
        .into_iter()
        .flatten()
        .map(py::str)
        .collect();
    if actions.is_empty() {
        actions = action_match(app, question, &turn.messages);
    }
    let hints = hints(app, &plan, domain);
    let system = prompt::system(app, &turn.persona_system, &plan, &lane, &actions, &hints).await?;
    info!(
        "native-loop start: intent={} news={} web={} hint_tools={:?}",
        py::str(plan.get("intent")),
        plan.on("news"),
        plan.on("web"),
        &hints[..hints.len().min(6)]
    );

    let talk: Vec<Value> = turn
        .messages
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message.is_object() && message["role"] != "system")
        .cloned()
        .collect();
    let light_recall = lane.compact
        && (plan.is_chat()
            || domain.is_some_and(|domain| {
                ["files", "system", "apps_windows", "code_shell", "web"].contains(&domain)
            })
            || plan.on("web")
            || plan.on("news"));
    let recalled = lookup::recall(app, question, light_recall, talk.len() <= 1).await;
    let preference = if set.stable_prefix && set.stable_prefix_hint && !light_recall {
        tool_pref_block(app, question).await
    } else {
        String::new()
    };
    let dated = set.native_loop_date_anchor && (!lane.compact || plan.on("web") || plan.on("news"));
    let mut before = if dated {
        prompt::date_note(&current_date_str())
    } else {
        String::new()
    };
    before.push_str(&prompt::advice(&plan, question));
    let mut messages = vec![prompt::note(system)];
    messages.extend(prompt::with_notes(talk, &before, &recalled, &preference));

    let allow_write = !plan.is_chat() || forced(turn).is_some();
    let tools = tools::offered(app, question, &actions, lane.compact, allow_write).await;
    if set.native_loop_recency_defaults && plan.on("news") {
        ctx::set(RecencyCtx {
            time_range: set.native_loop_recency_range.clone(),
            fanout: set.native_loop_recency_fanout,
        });
    }
    let progress = live.map(|live| live.progress.clone());
    let push = move |label: &str| {
        if let Some(progress) = &progress {
            progress(json!({"label": label, "emoji": "·"}));
        }
    };
    let mut found = lookup::Found::default();
    lookup::local_state(
        app,
        turn,
        &mut plan,
        &lane,
        &push,
        &mut messages,
        &mut found,
    )
    .await;
    lookup::web(
        app,
        turn,
        &mut plan,
        &lane,
        &push,
        &mut messages,
        &mut found,
    )
    .await;
    if allow_write {
        lookup::compute(app, turn, &plan, &push, &mut messages).await;
    }
    if domain == Some("files") {
        lookup::files(app, turn, &plan, &lane, &push, &mut messages, &mut found).await;
    }

    // What a small lane can say from the evidence alone, it says without tools and in few words.
    let plain =
        lane.compact && actions.is_empty() && !plan.on("browser_action") && forced(turn).is_none();
    let from_web = plain
        && found.pages
        && domain == Some("web")
        && !plan.on("local_state")
        && !plan.on("tasks");
    let from_state = lane.compact
        && actions.is_empty()
        && (!found.local.is_empty() && plan.fast_state() || found.files);
    let small_talk = plain
        && plan.is_chat()
        && !["local_state", "web", "news"]
            .iter()
            .any(|key| plan.on(key));
    let loop_tools = if from_web || from_state || small_talk {
        Vec::new()
    } else if lane.compact {
        let cap = if actions.is_empty() {
            3
        } else {
            compact_tool_cap(app).max(3)
        };
        let ranked = ranked_verbs(app, &actions, verbs);
        tools::short_list(&tools, verbs, &ranked, &hints, question, cap)
    } else {
        tools.clone()
    };
    let asked_limit = turn.max_tokens.as_ref().filter(|limit| !limit.is_null());
    let mut loop_limit = asked_limit.cloned();
    if lane.cpu && asked_limit.is_none() && (from_web || from_state || small_talk) {
        loop_limit = Some(if from_state { 300 } else { 240 }.into());
    }
    if from_web {
        messages.push(prompt::note(prompt::SHORT_WEB));
    } else if from_state {
        messages.push(prompt::note(prompt::SHORT_STATE));
    } else if small_talk && lane.cpu {
        messages.push(prompt::note(prompt::SHORT_CHAT));
    }

    let caller_template = turn.chat_template_kwargs.as_ref();
    let template = visible_thinking_payload(
        json!({}),
        Some(&target_thinking_config(app, &lane.endpoint, &lane.model)),
        caller_template,
    )["chat_template_kwargs"]
        .take();
    let primary = live.map(|live| {
        let key = forced(turn).unwrap_or("primary");
        let voice = Voice::of(app, live.send.clone(), turn, key, &lane, "primary");
        Arc::new(voice)
    });
    if let Some(primary) = &primary {
        primary.say("start", EventParts::default()).await;
    }
    let on_delta = primary.clone().map(relay_to);
    ctx::set(OrchCtx {
        refined: plan.0.clone(),
        chat_id: turn.chat_id.clone(),
        model: turn.model.clone(),
        session_id: turn.session_id.clone(),
        last_user_text: turn.last_user_text.clone(),
        persona_system: turn.persona_system.clone(),
    });
    let ask = |messages: Vec<Value>, tool_choice: Option<Value>| {
        let (on_delta, template, max_tokens) =
            (on_delta.clone(), template.clone(), loop_limit.clone());
        let (lane, push, loop_tools, actions) = (&lane, &push, &loop_tools, &actions);
        async move {
            v1_secondary_tool_loop(
                app,
                ToolLoop {
                    endpoint: &lane.endpoint,
                    model: &lane.model,
                    headers: &lane.headers,
                    messages: &messages,
                    tools: loop_tools,
                    timeout: lane.timeout_s.into(),
                    push,
                    allow_write,
                    tool_choice,
                    session_id: None,
                    max_tokens,
                    action_steps: actions.len(),
                    chat_template_kwargs: on_delta.is_some().then_some(template),
                    on_delta,
                    keep_thinking: false,
                },
            )
            .await
            .map(Said::from)
        }
    };

    let explicit = forced(turn).is_some()
        || turn
            .explicit_route
            .unwrap_or(!turn.target_agents.is_empty());
    let (main, main_ended) = watch::channel(None);
    let reviews = ctx::spawn_owned(council::reviews(
        app.clone(),
        council::Question {
            names: match forced(turn) {
                Some(_) => Vec::new(),
                None => turn.target_agents.clone(),
            },
            text: turn.last_user_text.clone(),
            main_endpoint: lane.endpoint.clone(),
            max_tokens: asked_limit.and_then(py::int),
            messages: turn.messages.clone(),
            turn_id: turn.chat_id.clone(),
            caller_template: turn.chat_template_kwargs.clone(),
            on_event: live.map(|live| live.send.clone()),
        },
        main_ended,
    ));
    let mut spoken = false;
    let mut said = match live {
        Some(live) if loop_tools.is_empty() && !explicit => {
            // Without tools there is one round, and its words are the answer.
            let payload = json!({
                "messages": messages, "max_tokens": loop_limit, "chat_template_kwargs": template,
            });
            let text = finish::speak(app, turn, &lane, payload, live).await;
            spoken = !text.is_empty();
            Said {
                messages: messages.clone(),
                finish_reason: Some("stop".to_owned()),
                failed: text.is_empty(),
                text,
            }
        }
        _ => ask(messages.clone(), turn.tool_choice.clone()).await?,
    };
    let ended = if said.failed {
        council::Main::Failed
    } else {
        council::Main::Answered
    };
    let _ = main.send(Some(ended));
    let mut notes = reviews.await.unwrap_or_default();
    if said.failed {
        // The next lane starts without them.
        notes.clear();
    }
    // Nobody asked for a council: the answer stays, and only what it lacks is added below.
    let others: Vec<String> = if explicit {
        Vec::new()
    } else {
        notes.drain(..).map(|(_, text)| text).collect()
    };

    if !actions.is_empty()
        && !loop_tools.is_empty()
        && is_refusal(app, &said.text)
        && !said
            .messages
            .iter()
            .any(|message| py::truthy(&message["tool_calls"]))
    {
        warning!(
            "native-loop: refusal-type answer to a {} request -> one forced tool retry",
            actions.join("+")
        );
        let names: Vec<String> = loop_tools.iter().map(tool_name).collect();
        let mut again = messages.clone();
        again.push(json!({"role": "assistant", "content": said.text}));
        again.push(prompt::note(refusal_correction(&names)));
        said = ask(again, Some("required".into())).await?;
    }
    if let Some(primary) = &primary {
        let (kind, error) = if said.failed {
            ("error", Some("inference_unavailable"))
        } else {
            ("done", None)
        };
        let parts = EventParts {
            finish_reason: said.finish_reason.as_deref(),
            error,
            ..Default::default()
        };
        primary.say(kind, parts).await;
    }

    let Said {
        messages: mut talk,
        text: mut raw,
        failed,
        ..
    } = said;
    let loop_failed = failed || raw.trim().is_empty();
    let mut draft = String::new();
    if !notes.is_empty() && !failed {
        // Synthesis sees both the draft and the notes; advice cannot authorize actions or replace evidence.
        if !raw.trim().is_empty() {
            talk.push(json!({"role": "assistant", "content": raw}));
            draft = std::mem::take(&mut raw);
        }
        talk.push(json!({
            "role": "user",
            "content": format!("{}{}", prompt::FINAL, py::dumps_utf8(&json!(notes))),
        }));
        raw.clear();
    }
    let mut replaceable = lane.replaceable;
    let (mut started, mut streamed, mut settled) = (spoken, spoken, false);
    if raw.trim().is_empty() && !failed {
        let mut payload = json!({
            "model": lane.model, "messages": talk, "stream": false,
            "parallel_tool_calls": endpoint_supports_parallel_tools(app, &lane.endpoint),
            "chat_template_kwargs": {"enable_thinking": false},
        });
        if live.is_some() {
            payload["chat_template_kwargs"] = template.clone();
        }
        if let Some(limit) = asked_limit {
            payload["max_tokens"] = limit.clone();
        } else if lane.compact {
            payload["max_tokens"] = 240.into();
        }
        let retry = !draft.is_empty() || replaceable;
        let shown;
        (raw, shown) = finish::write(app, turn, &lane, payload, &tools, live, retry).await;
        started |= shown;
        streamed = started && !raw.trim().is_empty();
    }
    if unfinished_tool_text(app, &raw, &tools) {
        replaceable = false;
        raw = recover_final_answer(
            app,
            &lane.endpoint,
            &lane.model,
            &lane.headers,
            &json!(talk),
            &raw,
            asked_limit.and_then(py::int),
        )
        .await;
        settled = true;
    } else if raw.trim().is_empty() && !started {
        // A failed synthesis must not lose the answer there already was.
        raw = draft;
    }
    if replaceable && raw.trim().is_empty() && !started && forced(turn).is_none() {
        raw = finish::other_lane(app, &lane, &talk, asked_limit).await;
    }

    let fired: Vec<String> = talk
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .map(|call| py::str_or_empty(&call["function"]["name"]))
        .filter(|name| !name.is_empty())
        .collect();
    raw = without_thinking(&raw);
    if !actions.is_empty() && fired.is_empty() && loop_failed {
        // No tool ran, so text from a lane without tools could claim that the action happened.
        let honest = unavailable_text(app, "lane_unavailable");
        if !honest.is_empty() {
            warning!(
                "native-loop: {} request, tool lane failed and no tool ran -> honest unavailable answer",
                actions.join("+")
            );
            raw = honest;
            settled = true;
        }
    }
    let whole = |text: &str| !unfinished_tool_text(app, text, &tools);
    let mut answer = raw.clone();
    let good_enough = lane.compact && py::len(raw.trim()) >= 16 && whole(&raw);
    if !streamed && !settled && !good_enough {
        let on_delta = live.map(|live| {
            let turn = &turn.chat_id;
            let stream =
                ParticipantStream::new(app, turn, "combined-polish", "", "polish", "synthesis", "");
            relay_to(Arc::new(Voice::new(app, live.send.clone(), stream)))
        });
        let options = PolishOptions {
            session_id: turn.session_id.as_deref(),
            original_user_text: question,
            persona_system: &turn.persona_system,
            agent_tools: Some(&fired),
            max_tokens: asked_limit.and_then(py::int),
            chat_template_kwargs: caller_template.filter(|_| on_delta.is_some()),
            on_delta,
        };
        match polish_response(app, &raw, plan.0.as_mut(), options).await {
            Ok(Some(polished)) if !polished.is_empty() => answer = polished,
            Ok(_) => {}
            Err(why) => warning!("native-loop: polish skipped: {why}"),
        }
    }
    if !whole(&answer) {
        answer = if whole(&raw) { raw } else { String::new() };
    }
    if domain == Some("web") && TABLE.is_match(&answer) {
        warning!("native-loop: web answer with a table no source backs -> honest note");
        answer = prompt::NO_STORY.to_owned();
    }
    for message in &talk {
        let name = message["name"].as_str().unwrap_or_default();
        if message["role"] == "tool" && set.web_enrich_verbs.contains(&name) {
            found.web.push('\n');
            found.web.push_str(&py::str_or_empty(&message["content"]));
        }
    }
    let on_web = plan.on("web") || plan.on("news") || domain == Some("web");
    if on_web && antifab_enable(app) {
        answer = guard_entity_grounding(
            &answer,
            &found.web,
            antifab_min_entities(app),
            antifab_ground_min(app),
            prompt::UNVERIFIED,
        );
    }
    let show = live.filter(|_| streamed);
    if !others.is_empty() && !answer.trim().is_empty() {
        let evidence = format!("{}{}", found.local, found.web);
        let others = json!(others);
        let more = mesh_answer::addition(app, &turn.messages, &answer, &others, &evidence).await;
        if !more.is_empty() {
            let more = format!("\n\n{more}");
            answer.push_str(&more);
            if let Some(live) = show {
                (live.send)(json!({"content": more, "answer": true})).await;
            }
        }
    }
    src_record_from_text(app, &answer);
    let mut sources = src_collected(app);
    if sources.is_empty() {
        sources = found.sources;
    }
    let sources = filter_relevant_sources(app, sources, &answer, question);
    if !answer.trim().is_empty() && !answer.contains("**Sources:**") {
        let list = sources_markdown(&sources);
        if !list.is_empty() {
            answer.truncate(answer.trim_end().len());
            answer.push_str(&list);
            if let Some(live) = show {
                (live.progress)(json!({"content": list, "answer": true}));
            }
            info!("native-loop: appended {} real source(s)", sources.len());
        }
    }
    let approval = pending_approval_note();
    if !approval.is_empty() && !answer.contains("mios_proposed_action") {
        answer = format!("{}\n\n{approval}", answer.trim_end())
            .trim()
            .to_owned();
        if let Some(live) = show {
            (live.progress)(json!({"content": format!("\n\n{approval}"), "answer": true}));
        }
    }
    if answer.trim().is_empty() {
        return Ok(unavailable(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference_unavailable",
            "The configured inference backends returned no output",
        ));
    }
    if turn.persist_response
        && !answer.contains("could not be verified against the fetched sources")
    {
        store_knowledge(app, question, &answer, turn.session_id.as_deref(), &[]);
    }
    info!(
        "native-loop: {} tool-calls fired {:?}, {}B answer",
        fired.len(),
        &fired[..fired.len().min(8)],
        py::len(&answer)
    );
    let mut reply = completion(app, turn, &answer);
    reply["choices"][0]["message"]["annotations"] = sources_annotations(&sources, &answer);
    reply["mios_sources"] = sources_metadata(&sources);
    Ok(Json(reply).into_response())
}

/// The tool loop, then polish: a chat completion, an event stream when `streaming`, or a 503 error body.
/// A plain completion carries its sources in `mios_sources`.
pub fn respond_native_loop_direct(app: &Arc<App>, turn: NativeTurn) -> BoxFuture<'_, Response> {
    Box::pin(async move {
        if let Some(answer) = ready_answer(app, &turn).await {
            if turn.streaming {
                return sse_response(Box::pin(stream::whole_answer(app, turn, answer).map(Ok)));
            }
            return Json(completion(app, &turn, &answer)).into_response();
        }
        if turn.streaming {
            return sse_response(Box::pin(stream::turn(app, turn).map(Ok)));
        }
        run(app, &turn, None).await.unwrap_or_else(|why| {
            error!("native-loop failed: {why}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        })
    })
}

// ---- this machine's state --------------------------------------------------------------------

/// The report on the local tools' output, or None when the tools or the model say nothing.
async fn local_answer(
    app: &Arc<App>,
    turn: &NativeTurn,
    emit: &(dyn Fn(Value) + Send + Sync),
) -> Option<String> {
    emit(json!({"emoji": "📂", "label": "checking this machine"}));
    let mut refined = turn.refined.clone();
    let session = turn.session_id.as_deref();
    let state = read_tool_enrich(app, refined.as_mut(), session).await;
    if state.trim().is_empty() {
        return None;
    }
    emit(json!({"reasoning": py::head(&state, 6000)}));
    emit(json!({"emoji": "✍️", "label": "writing the answer"}));
    let question = turn.last_user_text.as_str();
    let answer = match format_local_state(app, question, &state, &turn.persona_system).await {
        Ok(answer) => answer,
        Err(why) => {
            warning!("local-state format failed: {why}");
            return None;
        }
    };
    if answer.is_empty() {
        return None;
    }
    if turn.persist_response {
        store_knowledge(app, question, &answer, session, &[]);
        write_skill_md_fire(app, question, &answer, &[], session);
    }
    Some(answer)
}

/// One pass of the polish model that lists what the tools said, and nothing else.
async fn format_local_state(
    app: &Arc<App>,
    question: &str,
    state: &str,
    persona: &str,
) -> Result<String, String> {
    let config = app.part::<Config>();
    let mut system = format!(
        "{}\n{}",
        app.part::<Settings>().local_state_system,
        env_grounding_static(app)?
    );
    if !persona.trim().is_empty() {
        system.push_str(&format!("\n{persona}"));
    }
    system.push_str(&format!("\n{}", env_grounding_dynamic(app).await));
    let user = format!(
        "User question (reply in this language):\n{question}\n\n\
         LIVE TOOL OUTPUT (authoritative ground truth for THIS machine):\n{}",
        py::head(state, 30000)
    );
    let (endpoint, model) = pick_inference_backend(
        app,
        &config.polish_endpoint,
        &config.polish_model,
        &["MIOS_POLISH_ENDPOINT"],
        &["MIOS_POLISH_MODEL"],
        false,
    )
    .await?;
    let messages =
        json!([{"role": "system", "content": system}, {"role": "user", "content": user}]);
    let limit = config.polish_max_tokens.max(1200);
    let (url, payload) = polish_post(bare(&endpoint), &model, &messages, limit, 0.0);
    let headers = inference_headers(app, &endpoint);
    let started = std::time::Instant::now();
    let reply = model_post(
        app,
        &url,
        &payload,
        &headers,
        config.polish_timeout_s as f64,
    )
    .await
    .map_err(|why| why.to_string())?;
    let status = reply.status;
    if status != 200 {
        let text = reply.text().await.unwrap_or_default();
        return Err(format!("backend {status}: {}", py::head(&text, 200)));
    }
    let body = reply.json().await.map_err(|why| why.to_string())?;
    info!(
        "local-state format: {:.1}s",
        started.elapsed().as_secs_f64()
    );
    // Anything but text is no report: the caller goes on with the tool loop.
    let said = body["choices"][0]["message"]["content"].as_str();
    Ok(strip_think_tags(said.unwrap_or_default().trim()))
}

/// Run the local read tools and report what they say. None, only when not streaming: they said nothing or the
/// report could not be written. A stream goes on with the tool loop instead.
pub fn respond_local_state(app: &Arc<App>, turn: NativeTurn) -> BoxFuture<'_, Option<Response>> {
    Box::pin(async move {
        if turn.streaming {
            return Some(sse_response(Box::pin(
                stream::local_state(app, turn).map(Ok),
            )));
        }
        let answer = local_answer(app, &turn, &|_| {}).await?;
        Some(Json(completion(app, &turn, &answer)).into_response())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fact_is_kept_without_the_rest_of_the_request() {
        for (question, fact) in [
            (
                "remember that my cat is called Tom, then say hi",
                "my cat is called Tom",
            ),
            (
                "Please note the door is locked and then stop.",
                "the door is locked",
            ),
            ("don't forget tea...", "tea"),
        ] {
            assert_eq!(
                fact_to_remember(question).as_deref(),
                Some(fact),
                "{question}"
            );
        }
        assert_eq!(fact_to_remember("remember x"), None);
        assert_eq!(fact_to_remember("I remember Tom"), None);
    }

    #[test]
    fn a_question_about_the_agent_is_known() {
        for question in [
            "hey, who r u",
            "what can you do for me",
            "WHAT IS YOUR PURPOSE",
        ] {
            assert!(asks_who_we_are(question), "{question}");
        }
        for question in ["who are your parents", "who are youtube stars"] {
            assert!(!asks_who_we_are(question), "{question}");
        }
    }

    #[test]
    fn thinking_leaves_the_answer() {
        assert_eq!(without_thinking("<think>hm</think> Yes. "), "Yes.");
        assert_eq!(without_thinking("<think>only this</THINK>"), "only this");
    }

    #[tokio::test]
    async fn a_fact_is_on_record_even_when_the_client_leaves() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = tokio::net::UnixListener::bind(&socket).unwrap();
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let sql = move |sql: String| async move {
            let _ = tell.send(sql);
            axum::Json(json!([{"result": []}]))
        };
        let database = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", database.local_addr().unwrap());
        let routes = axum::Router::new().route("/sql", axum::routing::post(sql));
        tokio::spawn(async move { axum::serve(database, routes).await });
        let env = [
            ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
            ("MIOS_DB_URL", url.as_str()),
            ("MIOS_PGVECTOR_ENABLE", "false"),
        ];
        let toml = r#"
            [ai]
            hitl_arbiter_fail = "open"
            hitl_arbiter_url = "http://127.0.0.1:1"
            [verbs]
            _defaults.section = "Test"
            remember = {cmd = "keep {fact!}", permission = "read"}
        "#;
        let app = crate::routing::dispatch_cmd::tests::app_with_every_field(toml, &env);

        let mut asked = Box::pin(remember(&app, "tea", None));
        let mut stream = tokio::select! {
            kept = &mut asked => panic!("the broker was not asked: {kept}"),
            taken = broker.accept() => BufReader::new(taken.unwrap().0),
        };
        drop(asked);
        stream.read_line(&mut String::new()).await.unwrap();
        let reply = json!({"stdout": "kept", "stderr": "", "exit_code": 0}).to_string();
        stream.write_all(reply.as_bytes()).await.unwrap();
        drop(stream);
        let recorded = async { while !told.recv().await.unwrap().contains("remember -> allow") {} };
        let limit = std::time::Duration::from_secs(5);
        tokio::time::timeout(limit, recorded).await.unwrap();
    }
}
