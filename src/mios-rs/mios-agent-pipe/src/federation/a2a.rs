// AI-hint: The agent-to-agent server: signed agent card, skill directory, shared contexts, task store with push notifications, and the passport and peer routes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, src/mios-rs/mios-agent-pipe/src/federation/a2a_rpc.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_msg.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs, src/mios-rs/mios-agent-pipe/src/federation/agentcard.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_crl.rs
use crate::{
    access::{authn::check_inbound_principal, policy::match_user_cfg},
    app::{App, Part},
    context::grounding::get_client_env,
    ctx,
    dispatch::on_behalf,
    federation::{
        a2a_client::{send_to_peer, A2aPeers},
        a2a_crl::{crl_persist_revoke, load_crl, revoke_ids_from_body},
        a2a_msg::{
            a2a_make_task, a2a_now, a2a_reply_format, a2a_reply_part, a2a_request_frame,
            a2a_rpc_err, a2a_rpc_ok, a2a_text_from_message, uuid4, A2A_REASON_INVALID_ARGUMENT,
            ROLE_AGENT, TS_COMPLETED, TS_FAILED, TS_WORKING,
        },
        a2a_rpc::jsonrpc_dispatch,
        agentcard::{self, AgentCardInput},
        agentcard_sign::agent_card_signature,
        passport::{build_agent_identity_profile, build_agent_passport},
        payload_negotiation::{
            self, build_reasoning_profile, frame_max_tokens, FORMAT_TEXT, REASONING_EFFORTS,
        },
    },
    http,
    identity::{principal, reputation::PeerReputation},
    kernel::{
        config::{env_str, hostport, toml_section, Config},
        httpclient,
    },
    lifecycle::{capreg::build_capability_manifest, manifest::build_ai_manifest},
    py,
    redact::redact,
    routing::{
        agentreg::AgentRegistry, gateway_queue::McpClientPool, interop::to_a2a_skill,
        verbcatalog::VerbCatalog,
    },
    server::{enrich::cap_skills, registries::reload_membership, settings::Settings},
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use ed25519_dalek::pkcs8::{spki::der::pem::LineEnding, EncodePublicKey};
use futures_util::{future::BoxFuture, StreamExt};
use mios_runtime::shared::mios_public_web;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::Mutex;

/// What to do with an incoming message whose signed principal is missing or wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrincipalMode {
    Off,
    /// Let it through and log it.
    Verify,
    /// Refuse it (`_A2A_PRINCIPAL_REQUIRE`).
    Enforce,
}

pub struct A2a {
    pub protocol_version: String,
    /// Whether this node sends, accepts and declares semantic frames.
    pub payload_semantic_frame: bool,
    pub principal_mode: PrincipalMode,
    pub stream_enabled: bool,
    pub tasks_max: usize,
    /// Task id to task, least recently used first.
    pub tasks: Mutex<Map<String, Value>>,
    /// Task id to its push settings by their id, in the order they were set. The tokens in them are secret.
    pub push_configs: Mutex<HashMap<String, Map<String, Value>>>,
}

/// One `[a2a]` value, which MIOS_A2A_<KEY> overrides; null when neither is set.
fn a2a_cfg(app: &App, key: &str) -> Value {
    let env = env_str(app, &format!("MIOS_A2A_{}", key.to_uppercase()), "");
    if env.trim().is_empty() {
        toml_section(app, "a2a")[key].clone()
    } else {
        Value::String(env)
    }
}

impl Part for A2a {
    fn build(app: &App) -> Self {
        let mut version = env_str(app, "MIOS_A2A_PROTOCOL_VERSION", "");
        if version.is_empty() {
            version = py::str_or_empty(&toml_section(app, "a2a")["protocol_version"]);
        }
        if version.is_empty() {
            version = "1.0".to_owned();
        }
        let configured = match &toml_section(app, "agent_passport")["principal_mode"] {
            Value::Null => "off".to_owned(),
            mode => py::str(mode),
        };
        let mode = env_str(app, "MIOS_A2A_PRINCIPAL_MODE", &configured);
        let max = Value::String(env_str(app, "MIOS_A2A_TASKS_MAX", "512"));
        A2a {
            protocol_version: version.trim().to_owned(),
            payload_semantic_frame: payload_negotiation::as_bool(
                &a2a_cfg(app, "payload_semantic_frame"),
                true,
            ),
            principal_mode: match mode.trim().to_lowercase().as_str() {
                "require" | "enforce" | "1" | "true" | "yes" => PrincipalMode::Enforce,
                "verify" => PrincipalMode::Verify,
                _ => PrincipalMode::Off,
            },
            stream_enabled: env_str(app, "MIOS_A2A_STREAM", "1") != "0",
            tasks_max: py::int(&max)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(512),
            tasks: Mutex::default(),
            push_configs: Mutex::default(),
        }
    }
}

/// How this node says it reasons, from `[a2a].reasoning_*`.
fn reasoning_profile(app: &App) -> Value {
    let or = |key: &str, default: Value| match a2a_cfg(app, key) {
        Value::Null => default,
        value => value,
    };
    build_reasoning_profile(&json!({
        "effort": a2a_cfg(app, "reasoning_effort"),
        "style": a2a_cfg(app, "reasoning_style"),
        "max_output_tokens": a2a_cfg(app, "reasoning_max_output_tokens"),
        "context_window": a2a_cfg(app, "reasoning_context_window"),
        "model_tier": or("reasoning_model_tier", "adaptive".into()),
        "cost_hint": or("reasoning_cost_hint", 1.0.into()),
        "capabilities": a2a_cfg(app, "reasoning_capabilities"),
    }))
}

fn base_url(app: &App) -> String {
    format!("http://localhost:{}", app.part::<Config>().port)
}

/// The signed agent card this node serves; unsigned when it has no key.
pub fn build_agent_card(app: &Arc<App>) -> Value {
    let state = app.part::<A2a>();
    let settings = app.part::<Settings>();
    let schemes = toml_section(app, "a2a.security")["schemes"].take();
    let schemes = if schemes.is_object() {
        schemes
    } else {
        json!({"bearer": {"httpAuthSecurityScheme": {
            "scheme": "bearer",
            "description": "MiOS shared API key or a per-caller key (Authorization: Bearer <token>).",
        }}})
    };
    let verbs = &app.part::<VerbCatalog>().verbs;
    let mut card = agentcard::build_agent_card(
        app,
        &AgentCardInput {
            base: &base_url(app),
            protocol_version: &state.protocol_version,
            name: &env_str(app, "MIOS_A2A_AGENT_NAME", "MiOS AI"),
            description: settings.app_description,
            version: settings.app_version,
            provider_url: &env_str(
                app,
                "MIOS_URLS_REPO",
                "https://github.com/mios-developer/MiOS.git",
            ),
            registry: &Value::Object((*app.part::<AgentRegistry>().all()).clone()),
            verb_catalog_size: verbs.as_object().map_or(0, Map::len),
            security_schemes: &schemes,
            require_auth: settings.api_require_auth,
            reasoning_profile: Some(&reasoning_profile(app)),
            semantic_frame: state.payload_semantic_frame,
            identity_profile: &build_agent_identity_profile(app),
        },
    );
    if let Some(signature) = agent_card_signature(app, &card) {
        card["signatures"] = json!([signature]);
    }
    card
}

/// Log what `PrincipalMode::Enforce` would have refused.
pub fn a2a_principal_audit(outcome: &str, reason: &str, claims: &Value) {
    let record = json!({
        "event": "a2a.principal.verify",
        "mode": "verify",
        "outcome": outcome,
        "reason": reason,
        "agent": claims["agent"],
        "principal": claims["principal"],
    });
    crate::warning!(
        "a2a-principal-audit {}",
        py::json(&record).dumps(true, true)
    );
}

/// The signed `mios_principal` metadata for a message to a peer; None when passports are off.
/// The person it speaks for comes from the current request's variables; `seen` is how earlier messages to the peer went.
pub fn a2a_principal_metadata(
    app: &Arc<App>,
    text: &str,
    peer_id: &str,
    context_id: Option<&str>,
    seen: Option<&Value>,
) -> Option<Value> {
    if !app.part::<Settings>().passport_enable {
        return None;
    }
    let env = get_client_env();
    let person = ["user_name", "user_email"]
        .iter()
        .map(|key| &env[*key])
        .find(|name| py::truthy(name))
        .map_or_else(String::new, py::str);
    Some(principal::build_metadata(
        app,
        person.trim(),
        peer_id,
        context_id,
        text,
        seen,
    ))
}

/// (verdict, reason, claims) for an incoming message; no verdict when it carries no principal.
/// A revoked principal, agent or signing key is refused. The key id is the one on file for the
/// agent: the signature does not cover the one in the envelope.
pub fn a2a_verify_principal(app: &Arc<App>, in_msg: &Value) -> (Option<bool>, String, Value) {
    let text = a2a_text_from_message(in_msg, app.part::<A2a>().payload_semantic_frame);
    let (verdict, reason, claims) = principal::verify(app, in_msg.get("metadata"), &text);
    if verdict == Some(true) {
        if ctx::get() == Some(ChangedBlock(true)) {
            let why = "verify_error:a value cannot be read exactly";
            return (Some(false), why.into(), claims);
        }
        let revoked = load_crl(app);
        let agent = py::str_or_empty(&claims["agent"]);
        let kid = principal::agent_kid(app, &agent);
        let hit = [py::str_or_empty(&claims["principal"]), agent, kid]
            .into_iter()
            .find(|id| !id.is_empty() && revoked.is_revoked(id));
        if let Some(id) = hit {
            return (Some(false), format!("revoked principal: {id}"), claims);
        }
    }
    (verdict, reason, claims)
}

/// The signed-principal check of an incoming message, as `PrincipalMode` wants it; the error is the
/// message of a JSON-RPC `-32600` refusal.
pub fn a2a_admit_principal(app: &Arc<App>, in_msg: &Value) -> Result<(), String> {
    let (verdict, reason, claims) = a2a_verify_principal(app, in_msg);
    let outcome = match verdict {
        Some(true) => {
            let named = |key: &str, none: &str| match py::str_or_empty(&claims[key]) {
                name if name.is_empty() => none.to_owned(),
                name => name,
            };
            crate::info!(
                "a2a inbound: principal verified (agent={} on behalf of {})",
                named("agent", "?"),
                named("principal", "-")
            );
            return Ok(());
        }
        Some(false) => {
            crate::warning!("a2a inbound: principal verify FAILED ({reason})");
            "verify_failed"
        }
        None => "absent",
    };
    match app.part::<A2a>().principal_mode {
        PrincipalMode::Off => Ok(()),
        PrincipalMode::Verify => {
            a2a_principal_audit(outcome, &reason, &claims);
            Ok(())
        }
        PrincipalMode::Enforce => Err(format!("signed principal required: {reason}")),
    }
}

/// Store a task, or refresh it, and drop the oldest beyond the limit.
pub fn a2a_task_record<'a>(app: &'a Arc<App>, task: &'a Value) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let id = py::str_or_empty(&task["id"]);
        if id.is_empty() {
            return;
        }
        let state = app.part::<A2a>();
        let mut tasks = state.tasks.lock().await;
        tasks.shift_remove(&id);
        tasks.insert(id, task.clone());
        while tasks.len() > state.tasks_max {
            let Some(oldest) = tasks.keys().next().cloned() else {
                break;
            };
            tasks.shift_remove(&oldest);
        }
    })
}

fn redacted(value: &Value) -> Value {
    match value {
        Value::String(text) => redact(text).0.into(),
        Value::Array(items) => items.iter().map(redacted).collect(),
        Value::Object(members) => members
            .iter()
            .map(|(key, value)| (key.clone(), redacted(value)))
            .collect(),
        other => other.clone(),
    }
}

/// Post the redacted task to every address registered for it; failures are only logged.
pub fn a2a_fire_push_notifications<'a>(app: &'a Arc<App>, task: &'a Value) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let id = py::str_or_empty(&task["id"]);
        let state = app.part::<A2a>();
        let configs: Vec<Value> = match state.push_configs.lock().await.get(&id) {
            Some(of_task) => of_task.values().cloned().collect(),
            None => return,
        };
        let task = redacted(task);
        for config in configs {
            let url = py::str_or_empty(&config["url"]);
            let url = url.trim();
            if url.is_empty() {
                continue;
            }
            // The rest of the address, which an error quotes, can hold a secret.
            let host = hostport(url).split(['?', '#']).next().unwrap_or_default();
            let host = host.rsplit('@').next().unwrap_or_default();
            // This machine's own services ask nobody there to sign in, so no other machine may make it post to them.
            let own = http::judged(app, url, mios_public_web::on_this_machine).await;
            if own != Ok(false) {
                let why = own.err().unwrap_or("it is this machine's own".into());
                crate::warning!("a2a push notification to {host} refused: {why}");
                continue;
            }
            let mut request = http::post(url, &task).timeout(10.0);
            let token = py::str_or_empty(&config["token"]);
            if !token.trim().is_empty() {
                request = request.header("Authorization", format!("Bearer {}", token.trim()));
            }
            if let Err(why) = request.send().await {
                let why = match why {
                    http::Error::ConnectTimeout(_) | http::Error::ReadTimeout(_) => "timed out",
                    http::Error::Connect(_) => "cannot connect",
                    http::Error::Other(_) => "the request failed",
                };
                crate::warning!("a2a push notification to {host} failed: {why}");
            }
        }
    })
}

fn push(task: &mut Value, list: &str, item: Value) {
    if task[list].is_null() {
        task[list] = json!([]);
    }
    if let Some(items) = task[list].as_array_mut() {
        items.push(item);
    }
}

/// The answer to a chat request, or what the peer reads about the failure.
async fn ask_backend(app: &Arc<App>, body: &Value) -> Result<String, String> {
    let port = app.part::<Config>().port;
    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let request = on_behalf(http::post(url, body)).timeout(http::Timeout {
        connect: Some(5.0),
        read: Some(600.0),
    });
    let failed = |why: String| {
        crate::warning!("a2a message/send failed: {why}");
        format!("a2a dispatch error: {why}")
    };
    let response = httpclient::post(app, request)
        .await
        .map_err(|why| failed(why.to_string()))?;
    if response.status != 200 {
        return Err(format!("chat backend {}", response.status));
    }
    let data = response
        .json()
        .await
        .map_err(|why| failed(why.to_string()))?;
    let choice = match &data["choices"] {
        choices if py::truthy(choices) => choices.get(0).filter(|choice| choice.is_object()),
        _ if data.is_object() => Some(&Value::Null),
        _ => None,
    };
    choice
        .map(|choice| &choice["message"])
        .filter(|message| message.is_object() || !py::truthy(message))
        .map(|message| py::str_or_empty(&message["content"]))
        .ok_or_else(|| failed("the reply is not a chat completion".into()))
}

/// The chat session of a task. Messages that a verified agent signed for the same person in the same context share one;
/// any other message gets its own, so that nobody can enter the session of someone else.
fn session_of(app: &Arc<App>, task: &Value, in_msg: &Value) -> String {
    let (verdict, _, claims) = a2a_verify_principal(app, in_msg);
    let context = py::str_or_empty(&task["contextId"]);
    let context = py::strip(&context);
    if context.is_empty() || verdict != Some(true) {
        return format!("a2a:unverified:{}", py::str(&task["id"]));
    }
    let [agent, person] = ["agent", "principal"].map(|name| py::str_or_empty(&claims[name]));
    let owner = principal::text_digest(&format!("{agent}\0{person}"));
    let context = principal::text_digest(context);
    format!("a2a:{}:{}", &owner[..24], &context[..32])
}

/// Run a recorded task through this server's own chat endpoint; returns it completed or failed.
/// `reply_format` is one of the `payload_negotiation` formats.
pub fn a2a_dispatch_send<'a>(
    app: &'a Arc<App>,
    task: Value,
    reply_format: &'a str,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let mut task = task;
        let in_msg = task["history"][0].clone();
        let frames = app.part::<A2a>().payload_semantic_frame;
        task["status"] = json!({"state": TS_WORKING, "timestamp": a2a_now()});
        a2a_task_record(app, &task).await;
        a2a_fire_push_notifications(app, &task).await;

        let mut body = json!({
            "model": env_str(app, "MIOS_A2A_DEFAULT_MODEL", "MiOS AI"),
            "messages": [{"role": "user", "content": a2a_text_from_message(&in_msg, frames)}],
            "stream": false,
            "metadata": {"chat_id": session_of(app, &task, &in_msg)},
        });
        let ceiling = reasoning_profile(app)["maxOutputTokens"]
            .as_i64()
            .unwrap_or(0);
        let frame = a2a_request_frame(&in_msg, frames);
        let budget = frame_max_tokens(frame, ceiling);
        if budget > 0 {
            body["max_tokens"] = budget.into();
        }
        let effort = frame.and_then(|frame| frame["o"]["effort"].as_str());
        if let Some(effort) = effort.filter(|effort| REASONING_EFFORTS.contains(effort)) {
            body["reasoning_effort"] = effort.into();
        }
        let part = |text: &str, ok: bool| a2a_reply_part(text, reply_format, ok);
        let message = |task: &Value, part: &Value| {
            json!({
                "role": ROLE_AGENT,
                "messageId": uuid4(),
                "contextId": py::str_or_empty(&task["contextId"]),
                "taskId": py::str_or_empty(&task["id"]),
                "parts": [part],
            })
        };
        match ask_backend(app, &body).await {
            Ok(answer) => {
                let part = part(&answer, true);
                let reply = message(&task, &part);
                push(&mut task, "history", reply);
                let artifact = json!({"artifactId": uuid4(), "name": "response", "parts": [part]});
                push(&mut task, "artifacts", artifact);
                task["status"] = json!({"state": TS_COMPLETED, "timestamp": a2a_now()});
            }
            Err(why) => {
                let message = message(&task, &part(&why, false));
                task["status"] =
                    json!({"state": TS_FAILED, "timestamp": a2a_now(), "message": message});
            }
        }
        a2a_task_record(app, &task).await;
        a2a_fire_push_notifications(app, &task).await;
        task
    })
}

/// `a2a_router`: `/a2a*`, `/v1/a2a/*`, `/v1/contexts/{context_id}`, `/v1/admin/keys/revoke`, the
/// `/.well-known/` card, passport and manifest, `/passport/*`, `/v1/agent-card` and `/v1/agntcy/manifest`.
pub fn router() -> axum::Router<Arc<App>> {
    Router::new()
        .route("/a2a", post(jsonrpc))
        .route("/a2a/jsonrpc", post(jsonrpc))
        .route("/a2a/skills", get(skill_directory))
        .route("/a2a/contexts/{context_id}", get(context))
        .route("/a2a/peers/reload", post(peers_reload))
        .route("/v1/contexts/{context_id}", get(context))
        .route("/v1/admin/keys/revoke", post(key_revoke))
        .route("/v1/a2a/peers", get(peers))
        .route("/v1/a2a/skills", get(peer_skills))
        .route("/v1/a2a/dispatch", post(peer_dispatch))
        .route("/v1/agent-card", get(card))
        .route("/v1/agntcy/manifest", get(agntcy_manifest))
        .route("/.well-known/agent-card.json", get(card))
        .route("/.well-known/agent.json", get(card))
        .route("/.well-known/agent-passport.json", get(passport))
        .route("/.well-known/agntcy-manifest.json", get(agntcy_manifest))
        .route("/passport/verify", post(passport_check))
        .route("/passport/public-key", get(passport_public_key))
}

fn error(status: StatusCode, error: impl Into<Value>) -> Response {
    (status, Json(json!({"error": error.into()}))).into_response()
}

fn unauthorized() -> Response {
    let why = json!({"message": "unauthorized", "type": "invalid_request_error"});
    error(StatusCode::UNAUTHORIZED, why)
}

fn json_response(text: String) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], text).into_response()
}

/// `json.loads` of bytes.
pub(super) fn parse_json(bytes: &[u8]) -> Option<Value> {
    py::loads_bytes(bytes).ok()
}

/// Work that goes on when the caller hangs up, so that a task does not stay in the working state. It ends with the
/// caller's permission.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T, StatusCode> {
    let done = ctx::spawn_held(work).await.ok().flatten();
    done.ok_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Whether the request carries a credential, whatever `[security].api_require_auth` says.
fn admitted(app: &Arc<App>, headers: &HeaderMap) -> bool {
    caller(app, headers).is_some()
}

/// Who the bearer key belongs to.
fn caller(app: &Arc<App>, headers: &HeaderMap) -> Option<Value> {
    let sent: String = headers
        .get(header::AUTHORIZATION)
        .map(|value| {
            value
                .as_bytes()
                .iter()
                .map(|byte| char::from(*byte))
                .collect()
        })
        .unwrap_or_default();
    let token = sent.strip_prefix("Bearer ").unwrap_or(&sent).trim();
    check_inbound_principal(app, token)
}

async fn jsonrpc(State(app): State<Arc<App>>, body: Body) -> Response {
    let refused = |code: i64, why: &str| {
        let reply = a2a_rpc_err(&Value::Null, code, why, None, &[]);
        (StatusCode::BAD_REQUEST, Json(reply)).into_response()
    };
    let raw = axum::body::to_bytes(body, usize::MAX).await.ok();
    let Some((call, raw)) = raw.and_then(|raw| Some((parse_json(&raw)?, raw))) else {
        return refused(-32700, "parse error");
    };
    if !call.is_object() && !call.is_array() {
        return refused(-32600, "invalid request");
    }
    let mut changed = changed_blocks(&call, &raw);
    if app.part::<A2a>().stream_enabled && call["method"] == "message/stream" {
        return stream(&app, call, changed.pop().unwrap_or_default());
    }
    let reply = to_the_end(async move {
        let mut replies = Vec::new();
        for (call, changed) in calls_in(&call).iter().zip(changed) {
            if call.is_object() {
                ctx::set(changed);
                replies.push(jsonrpc_dispatch(&app, call).await);
            }
        }
        match call {
            Value::Array(_) => Value::Array(replies),
            _ => replies.pop().unwrap_or_default(),
        }
    });
    reply.await.map(Json).into_response()
}

/// Whether reading this call's message changed what its delegation block signs: a `Value` turns NaN into null, a whole
/// number beyond 64 bits into a float and a lone surrogate into U+FFFD, so an altered block could match its signature.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct ChangedBlock(bool);

/// The calls of a batch, or the one call.
fn calls_in(body: &Value) -> &[Value] {
    match body {
        Value::Array(calls) => calls,
        call => std::slice::from_ref(call),
    }
}

fn changed_blocks(body: &Value, raw: &[u8]) -> Vec<ChangedBlock> {
    fn message(call: &Value) -> &Value {
        &call["params"]["message"]
    }
    let block = |call: &Value| !message(call)["metadata"][principal::METADATA_KEY].is_null();
    let calls = calls_in(body);
    // Reading twice is only worth it for a block.
    let kept = calls.iter().any(block).then(|| py::Kept::whole(raw).ok());
    let changed = |(at, call): (usize, &Value)| {
        let same = kept.iter().flatten().any(|kept| {
            let (held, read) = (message(&calls_in(&kept.value)[at]), message(call));
            kept.exact(&held["parts"], &read["parts"])
                && kept.exact(
                    &held["metadata"][principal::METADATA_KEY],
                    &read["metadata"][principal::METADATA_KEY],
                )
        });
        ChangedBlock(block(call) && !same)
    };
    calls.iter().enumerate().map(changed).collect()
}

/// `message/stream`: the working task, then the finished one, as server-sent events.
fn stream(app: &Arc<App>, call: Value, changed: ChangedBlock) -> Response {
    let app = app.clone();
    let events = ctx::stream(move |out| async move {
        ctx::set(changed);
        let event = |reply: Value| format!("data: {}\n\n", py::dumps(&reply));
        let (id, params) = (&call["id"], &call["params"]);
        let in_msg = &params["message"];
        let frames = app.part::<A2a>().payload_semantic_frame;
        if a2a_text_from_message(in_msg, frames).is_empty() {
            let why = "params.message has no text Parts";
            let reason = Some(A2A_REASON_INVALID_ARGUMENT);
            out.send(event(a2a_rpc_err(id, -32602, why, reason, &[])))
                .await;
            return;
        }
        if let Err(why) = a2a_admit_principal(&app, in_msg) {
            out.send(event(a2a_rpc_err(id, -32600, &why, None, &[])))
                .await;
            return;
        }
        let task = a2a_make_task(in_msg);
        a2a_task_record(&app, &task).await;
        let mut working = task.clone();
        working["status"] = json!({"state": TS_WORKING, "timestamp": a2a_now()});
        out.send(event(a2a_rpc_ok(id, json!({"task": working}))))
            .await;
        let done = a2a_dispatch_send(&app, task, a2a_reply_format(params, frames)).await;
        out.send(event(a2a_rpc_ok(id, json!({"task": done})))).await;
    });
    let body = Body::from_stream(events.map(Ok::<_, Infallible>));
    let kind = [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")];
    (kind, body).into_response()
}

async fn skill_directory(State(app): State<Arc<App>>) -> Json<Value> {
    let (_, user) = match_user_cfg(&app);
    let ceiling = match py::str_or_empty(&user.unwrap_or_default()["max_permission"]) {
        level if level.is_empty() => "interactive".to_owned(),
        level => level,
    };
    let catalog = app.part::<VerbCatalog>();
    let recipes = toml_section(&app, "recipes");
    let skills = cap_skills(&app);
    let manifest = match build_capability_manifest(&catalog.verbs, &recipes, &ceiling, &skills) {
        Ok(manifest) => manifest,
        Err(why) => {
            return Json(json!({"object": "mios.a2a.skill_directory", "error": why, "skills": []}))
        }
    };
    let mut listed: Vec<Value> = manifest
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let name = py::str(&entry["name"]);
            let kind = py::str(&entry["kind"]);
            let specs = match kind.as_str() {
                "verb" => &catalog.verbs,
                "recipe" => &recipes,
                _ => &*skills,
            };
            to_a2a_skill(&name, &specs[name.as_str()], &kind)
        })
        .collect();
    let tools = app.part::<McpClientPool>().get_tools();
    listed.extend(
        tools
            .iter()
            .map(|tool| to_a2a_skill(&py::str(&tool["name"]), tool, "mcp")),
    );
    Json(json!({
        "object": "mios.a2a.skill_directory",
        "ceiling": ceiling,
        "count": listed.len(),
        "skills": listed,
    }))
}

/// The messages stay empty: server.py hands this route a note store that nothing fills.
async fn context(State(app): State<Arc<App>>, Path(context_id): Path<String>) -> Json<Value> {
    Json(json!({
        "contextId": context_id,
        "protocolVersion": app.part::<A2a>().protocol_version,
        "messages": [],
    }))
}

async fn peers_reload(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !admitted(&app, &headers) {
        return unauthorized();
    }
    let mut reply = json!({"object": "mios.membership.reload"});
    match to_the_end(async move { reload_membership(&app, "api").await }).await {
        Ok(Value::Object(outcome)) => {
            for (key, value) in outcome {
                reply[key] = value;
            }
            Json(reply).into_response()
        }
        Ok(_) => Json(reply).into_response(),
        Err(status) => status.into_response(),
    }
}

async fn key_revoke(State(app): State<Arc<App>>, headers: HeaderMap, body: Body) -> Response {
    let Some(who) = caller(&app, &headers) else {
        return unauthorized();
    };
    // A narrow key must not lock others out.
    if who["scope"] != "full" {
        let why = "revoking needs a key of scope full";
        let why = json!({"message": why, "type": "invalid_request_error"});
        return error(StatusCode::FORBIDDEN, why);
    }
    let bytes = axum::body::to_bytes(body, usize::MAX).await;
    let body = bytes
        .map_err(|e| e.to_string())
        .and_then(|bytes| py::loads_ids(&py::json_text(&bytes)?));
    let Ok(body) = body else {
        return error(StatusCode::BAD_REQUEST, "invalid json");
    };
    let ids = revoke_ids_from_body(&body);
    if ids.is_empty() {
        let why = "missing key identifier (token|id|fingerprint|kid|principal)";
        return error(StatusCode::BAD_REQUEST, why);
    }
    match crl_persist_revoke(&app, &ids) {
        Ok(added) => Json(json!({
            "object": "mios.crl.revoke",
            "revoked": ids,
            "added": added,
            "crl_size": load_crl(&app).len(),
        }))
        .into_response(),
        Err(why) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("CRL store not writable: {why}"),
        ),
    }
}

async fn card(State(app): State<Arc<App>>) -> Json<Value> {
    Json(build_agent_card(&app))
}

async fn passport(State(app): State<Arc<App>>) -> Json<Value> {
    Json(build_agent_passport(&app))
}

async fn agntcy_manifest(State(app): State<Arc<App>>) -> Result<Json<Value>, StatusCode> {
    let failed = |why: &str| {
        crate::error!("the agent manifest cannot be built: {why}");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let mcp_port = app.part::<Config>().mcp_server_port;
    build_ai_manifest(
        &app,
        &build_agent_card(&app),
        &app.part::<VerbCatalog>().verbs,
        app.part::<AgentRegistry>().all().len(),
        &toml_section(&app, "agntcy"),
        &base_url(&app),
        mcp_port.ok_or_else(|| failed("[ports].mcp is not set"))?,
        &app.part::<A2a>().protocol_version,
    )
    .map(Json)
    .map_err(|why| failed(&why))
}

async fn peers(State(app): State<Arc<App>>) -> Response {
    let table = app.part::<A2aPeers>();
    let table = table.lock();
    let peers: Vec<Value> = table
        .peers
        .iter()
        .map(|(id, peer)| {
            let (format, shown) = (&peer["payload_format"], table.shown(id));
            json!({
                "id": peer["id"],
                "url": peer["url"],
                "label": peer["label"],
                "status": peer["status"],
                "protocolVersion": shown["protocolVersion"],
                "agent_name": shown["agent_name"],
                "skills_count": peer["skills"].as_array().map_or(0, Vec::len),
                "card_signature": peer["card_signature"],
                "payload_format": if py::truthy(format) { format.clone() } else { FORMAT_TEXT.into() },
                "payload_fallback": peer["payload_fallback"],
                "reasoning_profile": peer["reasoning_profile"],
                "error": peer["error"],
            })
        })
        .collect();
    json_response(table.json(&json!({
        "object": "mios.a2a.peers",
        "peers": peers,
        "reputation": app.part::<PeerReputation>().snapshot(),
    })))
}

async fn peer_skills(State(app): State<Arc<App>>) -> Response {
    let table = app.part::<A2aPeers>();
    let table = table.lock();
    let skills: Vec<Value> = table
        .skills
        .iter()
        .map(|(id, peers)| {
            let entries: Vec<Value> = peers
                .iter()
                .map(|peer| {
                    let declared = table.peers.get(peer).map(|peer| &peer["skills"]);
                    let at = declared.and_then(Value::as_array).and_then(|skills| {
                        skills.iter().position(|skill| skill["id"] == id.as_str())
                    });
                    let skill = at.map_or(&Value::Null, |at| &table.shown(peer)["skills"][at]);
                    let tags = &skill["tags"];
                    json!({
                        "peer_id": peer,
                        "name": skill["name"],
                        "description": skill["description"],
                        "tags": if py::truthy(tags) { tags.clone() } else { json!([]) },
                    })
                })
                .collect();
            json!({"id": id, "peers": entries})
        })
        .collect();
    json_response(table.json(&json!({"object": "mios.a2a.skills", "skills": skills})))
}

/// The ready peers that declare this skill.
fn ready_peers(app: &App, skill: &str) -> Vec<String> {
    let table = app.part::<A2aPeers>();
    let table = table.lock();
    let declared = table.skills.iter().find(|(id, _)| id == skill);
    declared
        .into_iter()
        .flat_map(|(_, peers)| peers)
        .filter(|peer| {
            let peer = table.peers.get(peer.as_str());
            peer.is_some_and(|peer| peer["status"] == "ready")
        })
        .cloned()
        .collect()
}

/// The effort asked for, else one that fits the length of the text.
fn effort_for(asked: &str, text: &str) -> &'static str {
    let asked = py::strip(asked).to_lowercase();
    let known = REASONING_EFFORTS.into_iter().find(|known| *known == asked);
    known.unwrap_or_else(|| {
        let words = text.split(py::is_space).filter(|word| !word.is_empty());
        match words.count() {
            ..=64 => "low",
            65..320 => "medium",
            _ => "high",
        }
    })
}

/// What a peer's signed card must say before it may get the message; empty parts ask nothing.
struct TrustPolicy {
    scopes: Vec<String>,
    trust_domain: String,
    classification: String,
    region: String,
}

impl TrustPolicy {
    fn allows(&self, peer: &Value) -> bool {
        let identity = &peer["identity_profile"];
        let data = &identity["data_handling"];
        let has = |list: &Value, name: &str| {
            let mut listed = list.as_array().into_iter().flatten();
            listed.any(|have| have == name)
        };
        self.scopes
            .iter()
            .all(|scope| has(&identity["capability_scopes"], scope))
            && (self.trust_domain.is_empty() || identity["trust_domain"] == *self.trust_domain)
            && (self.classification.is_empty() || data["classification"] == *self.classification)
            && (self.region.is_empty() || has(&data["regions"], &self.region.to_lowercase()))
    }
}

/// The best of these peers that the policy allows. What this node saw of their work comes first; what their signed
/// cards say of effort, tier and cost only settles ties.
fn best_peer(app: &App, ids: &[String], effort: &str, policy: &TrustPolicy) -> Option<String> {
    let level = |effort: &Value| REASONING_EFFORTS.iter().position(|known| effort == known);
    let wanted = level(&effort.into());
    let tier = match effort {
        "high" => "heavy",
        "medium" => "standard",
        _ => "light",
    };
    let reputation = app.part::<PeerReputation>();
    let seen = reputation.snapshot();
    let table = app.part::<A2aPeers>();
    let table = table.lock();
    let ranked = ids.iter().filter_map(|id| {
        let peer = table.peers.get(id).unwrap_or(&Value::Null);
        let profile = &peer["reasoning_profile"];
        let count = |key: &str| seen[id][key].as_i64().unwrap_or(0);
        let fits = [&json!(tier), &json!("adaptive")].contains(&&profile["modelTier"]);
        let seen = (-reputation.score(id), -(count("ok") + count("bad")));
        let misfit = (level(&profile["effort"]) < wanted, !fits);
        let cost = profile["costHint"].as_f64().unwrap_or(f64::INFINITY);
        policy.allows(peer).then_some((seen, misfit, cost, id))
    });
    let best = ranked.min_by(|a, b| {
        let seen = a.0 .0.total_cmp(&b.0 .0).then(a.0 .1.cmp(&b.0 .1));
        seen.then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2))
    });
    best.map(|(.., id)| id.clone())
}

/// `{peer_id?, skill?, text|message, contextId?, reasoning_effort?, required_scopes?, trust_domain?,
/// data_classification?, data_region?}`: without a peer, the best ready one with that skill.
async fn peer_dispatch(State(app): State<Arc<App>>, body: Body) -> Response {
    let raw = axum::body::to_bytes(body, usize::MAX).await.ok();
    let Some(kept) = raw.and_then(|raw| py::Kept::whole(&raw).ok()) else {
        return error(StatusCode::BAD_REQUEST, "invalid json");
    };
    let body = &kept.value;
    // A lone surrogate has no text here, and the peer must not get another text than was sent.
    let altered = AtomicBool::new(false);
    let text_of = |value: &Value| {
        if !py::truthy(value) {
            return String::new();
        }
        let text = kept.str(value);
        if !kept.has_str(value) || kept.odd_key && text.contains('\u{fffd}') {
            altered.store(true, Ordering::Relaxed);
        }
        text
    };
    let param = |names: &[&str]| {
        let found = names.iter().map(|name| text_of(&body[*name]));
        let text = found.into_iter().find(|text| !text.is_empty());
        py::strip(&text.unwrap_or_default()).to_owned()
    };
    let mut text = param(&["text"]);
    if !py::truthy(&body["text"]) {
        let parts = body["message"]["parts"].as_array().into_iter().flatten();
        text = parts.map(|part| text_of(&part["text"])).collect();
        text = py::strip(&text).to_owned();
    }
    if text.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing 'text' or 'message'");
    }
    let (mut peer, skill) = (param(&["peer_id"]), param(&["skill"]));
    let context = Some(param(&["contextId", "context_id"])).filter(|id| !id.is_empty());
    let scopes = body["required_scopes"].as_array().into_iter().flatten();
    // A number that a `Value` cannot hold stands there as a text, which it is not.
    let scopes = scopes
        .filter(|scope| scope.is_string() && (kept.exact(scope, scope) || !kept.has_str(scope)));
    let scopes = scopes.map(|scope| py::strip(&kept.str(scope)).to_owned());
    let policy = TrustPolicy {
        scopes: scopes.filter(|scope| !scope.is_empty()).collect(),
        trust_domain: param(&["trust_domain"]),
        classification: param(&["data_classification"]),
        region: param(&["data_region"]),
    };
    let asked = Some(&body["reasoning_effort"]).filter(|asked| py::truthy(asked));
    let effort = effort_for(
        &asked.map_or_else(String::new, |asked| kept.str(asked)),
        &text,
    );
    if altered.into_inner() {
        return error(StatusCode::BAD_REQUEST, "half a surrogate pair is no text");
    }
    if peer.is_empty() && !skill.is_empty() {
        let ready = ready_peers(&app, &skill);
        peer = best_peer(&app, &ready, effort, &policy).unwrap_or_default();
    }
    if peer.is_empty() {
        let why = "no peer matched (provide peer_id or skill)";
        return error(StatusCode::NOT_FOUND, why);
    }
    let selected = app.part::<A2aPeers>().lock().peers.get(&peer).cloned();
    if !policy.allows(&selected.unwrap_or_default()) {
        let why = "peer identity does not satisfy the requested trust policy";
        return error(StatusCode::FORBIDDEN, why);
    }
    let reply = to_the_end(async move {
        send_to_peer(&app, &peer, &text, context.as_deref(), Some(effort)).await
    });
    match reply.await {
        Ok((value, Some(kept))) => json_response(kept.json(&value.to_string())),
        Ok((value, None)) => Json(value).into_response(),
        Err(status) => status.into_response(),
    }
}

async fn passport_check(State(app): State<Arc<App>>, body: Body) -> Response {
    let raw = axum::body::to_bytes(body, usize::MAX).await.ok();
    let Some(kept) = raw.and_then(|raw| py::Kept::whole(&raw).ok()) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let body = &kept.value;
    let sent = &body["envelope"];
    if !sent.is_object() {
        return error(StatusCode::BAD_REQUEST, "envelope object required");
    }
    // The signature covers the `str` of these. Where that cannot be had exactly, another text would be checked.
    let mut envelope = Map::new();
    let mut exact = !kept.odd_key;
    for name in ["agent", "ts", "nonce", "op_hash", "sig", "kid", "alg"] {
        if let Some(value) = sent.get(name) {
            exact &= kept.has_str(value);
            envelope.insert(name.into(), kept.named(value));
        }
    }
    exact &= kept.has_json(&sent["kid"]);
    let (table, fields) = (&body["table"], &body["fields"]);
    let bound = py::truthy(table) && fields.is_object();
    exact &= !bound || kept.has_str(table);
    let expected =
        bound.then(|| principal::op_hash_of(&kept.str(table), fields, |text| kept.dumped(&text)));
    let verdict =
        principal::passport_verify_hash(&app, &Value::Object(envelope), expected.as_deref());
    let (ok, reason) = match verdict {
        (true, _) if !exact => (false, "verify_error:a value cannot be read exactly".into()),
        verdict => verdict,
    };
    let reply = json!({
        "ok": ok,
        "reason": reason,
        "agent": sent["agent"],
        "kid": sent["kid"],
        "alg": sent["alg"],
    });
    json_response(kept.json(&reply.to_string()))
}

async fn passport_public_key(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let settings = app.part::<Settings>();
    let asked = query.get("agent").filter(|agent| !agent.is_empty());
    let agent = py::strip(asked.unwrap_or(&settings.passport_agent_name));
    let Some(key) = principal::passport_load_public(&app, agent) else {
        return error(StatusCode::NOT_FOUND, format!("no public key for {agent}"));
    };
    match key.to_public_key_pem(LineEnding::LF) {
        Ok(pem) => Json(json!({
            "agent": agent,
            "alg": settings.passport_algo,
            "public_key_pem": pem,
        }))
        .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dispatch::Without,
        federation::{
            agentcard_sign::verify_sent_card,
            payload_negotiation::{frame_configuration, frame_part},
        },
        identity::principal::tests::{keyed_app, PUBLIC},
    };
    use axum::{extract::Request, http::Request as Call};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use tower::ServiceExt;

    /// Status, content type and body for a request such as `GET /path token`.
    async fn call(app: &Arc<App>, line: &str, body: impl Into<Body>) -> (u16, String, String) {
        let words: Vec<_> = line.split(' ').collect();
        let mut request = Call::builder().method(words[0]).uri(words[1]);
        if let Some(token) = words.get(2) {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let request = request.body(body.into());
        let service = router().with_state(app.clone());
        let reply = service.oneshot(request.unwrap()).await.unwrap();
        let kind = reply.headers().get(header::CONTENT_TYPE);
        let kind = kind.map_or("", |kind| kind.to_str().unwrap()).to_owned();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX).await;
        let text = String::from_utf8(bytes.unwrap().to_vec()).unwrap();
        (status, kind, text)
    }

    /// The replies to these parameters as `message/send` and as `message/stream`.
    async fn ask(app: &Arc<App>, params: &Value) -> (Value, Vec<Value>) {
        let mut rpc = json!({"id": 4, "method": "message/send", "params": params});
        let sent = jsonrpc_dispatch(app, &rpc).await;
        rpc["method"] = "message/stream".into();
        let (status, kind, text) = call(app, "POST /a2a", rpc.to_string()).await;
        assert_eq!((status, &*kind), (200, "text/event-stream; charset=utf-8"));
        let event = |event: &str| serde_json::from_str(event.strip_prefix("data: ").unwrap());
        let events = text
            .split_terminator("\n\n")
            .map(|text| event(text).unwrap());
        (sent, events.collect())
    }

    /// A loopback server that keeps (path, authorization and limits, body) of what it gets and gives one answer.
    type Seen = Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;
    async fn server(status: u16, answer: Value) -> (String, Seen) {
        let seen = Seen::default();
        let kept = seen.clone();
        let answers = Router::new().fallback(move |request: Request| async move {
            let (parts, body) = request.into_parts();
            let auth = parts.headers.get(header::AUTHORIZATION);
            let mut auth = auth.map_or("", |auth| auth.to_str().unwrap()).to_owned();
            if let Some(without) = parts.headers.get("mios-without") {
                auth += &format!(" without {}", without.to_str().unwrap());
            }
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let (path, body) = (parts.uri.path().to_owned(), parse_json(&body).unwrap());
            kept.lock().unwrap().push((path, auth, body));
            (StatusCode::from_u16(status).unwrap(), Json(answer))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        tokio::spawn(async move { axum::serve(listener, answers).await });
        (port, seen)
    }

    /// The reply to a message whose signer is not accepted.
    fn refusal(why: &str) -> Value {
        let error = json!({"code": -32600, "message": format!("signed principal required: {why}")});
        json!({"jsonrpc": "2.0", "id": 4, "error": error})
    }

    fn chat() -> Value {
        json!({"choices": [{"message": {"content": "the answer"}}]})
    }

    /// An App with its own passport key and revocation list, in a directory that must outlive it.
    fn node(toml: &str, more: &[(&str, &str)]) -> (Arc<App>, tempfile::TempDir) {
        let (dir, _) = keyed_app();
        let crl = dir.path().join("crl.json").display().to_string();
        let mut env = vec![
            ("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap()),
            ("MIOS_CRL_PATH", &crl),
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "admin"),
        ];
        env.extend(more);
        (App::for_test(toml, &env), dir)
    }

    /// `p1` is ready and `p2` failed; both declare the skill `sk1`.
    fn with_peers(app: &App, url: Value) {
        let table = app.part::<A2aPeers>();
        let mut table = table.lock();
        let skills = json!([{"id": "sk1", "name": "S1", "description": "d", "tags": ["t"]}]);
        let ready = json!({"id": "p1", "url": url, "status": "ready", "skills": skills});
        table.peers.insert("p1".into(), ready);
        let failed = json!({"id": "p2", "status": "error"});
        table.peers.insert("p2".into(), failed);
        let both = vec!["p2".into(), "p1".into()];
        table.skills.push(("sk1".into(), both));
    }

    #[tokio::test]
    async fn requests_are_answered_as_by_the_python() {
        let toml = "[a2a]\nreasoning_effort = 'high'\nreasoning_context_window = 8\n[agent_passport]\nprincipal_mode = 'verify'";
        let env = [
            ("MIOS_A2A_REASONING_EFFORT", "low"),
            ("MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS", "900"),
            ("MIOS_A2A_REASONING_STYLE", "bogus"),
        ];
        let app = App::for_test(toml, &env);
        let want = json!({"effort": "low", "style": "balanced", "maxOutputTokens": 900, "contextWindow": 8,
            "modelTier": "adaptive", "costHint": 1.0});
        assert_eq!(reasoning_profile(&app), want, "environment, then file");
        let mode = app.part::<A2a>().principal_mode;
        assert_eq!(mode, PrincipalMode::Verify, "of the file");
        for (modes, want) in [
            (&["off", "", "bogus"][..], PrincipalMode::Off),
            (&["Verify"], PrincipalMode::Verify),
            (&["enforce", "require", "true"], PrincipalMode::Enforce),
        ] {
            for mode in modes {
                let app = App::for_test(toml, &[("MIOS_A2A_PRINCIPAL_MODE", mode)]);
                assert_eq!(app.part::<A2a>().principal_mode, want, "{mode:?}");
            }
        }

        let app = App::for_test("", &[("MIOS_A2A_TASKS_MAX", "2")]);
        for id in ["a", "b", "a", "c", ""] {
            a2a_task_record(&app, &json!({"id": id})).await;
        }
        a2a_task_record(&app, &json!({"no": "id"})).await;
        let state = app.part::<A2a>();
        let held = state.tasks.lock().await;
        assert!(held.keys().eq(["a", "c"]), "the oldest goes: {held:?}");

        let text = r#"{"é":"😀"}"#;
        for marked in [text.to_owned(), format!("\u{feff}{text}")] {
            let two = || marked.encode_utf16();
            let four = || marked.chars().map(u32::from);
            for sent in [
                two().flat_map(u16::to_le_bytes).collect::<Vec<u8>>(),
                two().flat_map(u16::to_be_bytes).collect(),
                four().flat_map(u32::to_le_bytes).collect(),
                four().flat_map(u32::to_be_bytes).collect(),
                marked.clone().into_bytes(),
            ] {
                assert_eq!(parse_json(&sent), Some(json!({"é": "😀"})), "{sent:x?}");
            }
        }
        for damaged in [
            &b"\xff\xfe{\0}"[..],
            b"\xff\xfe\x00\xd8",
            b"\0\0\0{\0\x11\0\0",
        ] {
            assert_eq!(parse_json(damaged), None, "{damaged:x?}");
        }

        // Request, setting, body, status, whole reply.
        let silent = r#"{"id":"é","method":"message/stream","params":{"message":{"parts":[]}}}"#;
        let shared = r#"{"contextId":"a b","protocolVersion":"1.0","messages":[]}"#;
        let key =
            json!({"agent": "agent-pipe", "alg": "ed25519", "public_key_pem": PUBLIC}).to_string();
        let denied = r#"{"error":{"message":"unauthorized","type":"invalid_request_error"}}"#;
        let rows = json!([
            ["POST /a2a", {}, "{", 400, r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#],
            ["POST /a2a", {}, "3", 400, r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}"#],
            ["POST /a2a", {}, r#"{"id":2,"method":"no/such"}"#, 200,
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"unknown method: no/such"}}"#],
            ["POST /a2a/jsonrpc", {}, r#"[1,{"id":3,"method":"x"}]"#, 200,
                r#"[{"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"unknown method: x"}}]"#],
            ["POST /a2a", {}, silent, 200, concat!(r#"data: {"jsonrpc": "2.0", "id": "\u00e9", "error": {"code": -32602, "message": "params.message has no text Parts", "#,
                r#""data": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "INVALID_ARGUMENT", "domain": "a2a-protocol.org"}]}}"#, "\n\n")],
            ["POST /a2a", {"MIOS_A2A_STREAM": "0"}, silent, 200, concat!(r#"{"jsonrpc":"2.0","id":"é","error":{"code":-32004,"message":"message/stream not supported (no resubscribe token bus)","#,
                r#""data":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"UNSUPPORTED_OPERATION","domain":"a2a-protocol.org"}]}}"#)],
            ["POST /v1/a2a/dispatch", {}, "x", 400, r#"{"error":"invalid json"}"#],
            ["POST /v1/a2a/dispatch", {}, r#"{"peer_id":"p1"}"#, 400, r#"{"error":"missing 'text' or 'message'"}"#],
            ["POST /v1/a2a/dispatch", {}, r#"{"message":{"parts":[{},{"text":"\u001c"}]}}"#, 400, r#"{"error":"missing 'text' or 'message'"}"#],
            ["POST /v1/a2a/dispatch", {}, r#"{"message":{"parts":[{"text":"x"}]}}"#, 404, r#"{"error":"no peer matched (provide peer_id or skill)"}"#],
            ["POST /v1/a2a/dispatch", {}, r#"{"skill":"nope","text":"hi"}"#, 404, r#"{"error":"no peer matched (provide peer_id or skill)"}"#],
            ["GET /v1/a2a/skills", {}, "", 200, concat!(r#"{"object":"mios.a2a.skills","skills":[{"id":"sk1","peers":[{"peer_id":"p2","name":null,"description":null,"tags":[]},"#,
                r#"{"peer_id":"p1","name":"S1","description":"d","tags":["t"]}]}]}"#)],
            ["GET /v1/a2a/peers", {}, "", 200, concat!(r#"{"object":"mios.a2a.peers","peers":["#,
                r#"{"id":"p1","url":null,"label":null,"status":"ready","protocolVersion":null,"agent_name":null,"skills_count":1,"card_signature":null,"payload_format":"text","payload_fallback":null,"reasoning_profile":null,"error":null},"#,
                r#"{"id":"p2","url":null,"label":null,"status":"error","protocolVersion":null,"agent_name":null,"skills_count":0,"card_signature":null,"payload_format":"text","payload_fallback":null,"reasoning_profile":null,"error":null}],"reputation":{}}"#)],
            ["POST /a2a/peers/reload", {}, "", 401, denied],
            ["GET /a2a/contexts/a%20b", {}, "", 200, shared],
            ["GET /v1/contexts/a%20b", {}, "", 200, shared],
            ["POST /passport/verify", {}, "x", 400, r#"{"error":"invalid JSON body"}"#],
            ["POST /passport/verify", {}, "{}", 400, r#"{"error":"envelope object required"}"#],
            ["GET /passport/public-key", {}, "", 200, key],
            ["GET /passport/public-key?agent=%1Cagent-pipe+", {}, "", 200, key],
            ["GET /passport/public-key?agent=nobody", {}, "", 404, r#"{"error":"no public key for nobody"}"#],
            ["POST /v1/admin/keys/revoke wrong", {}, r#"{"principal":"ann"}"#, 401, denied],
            ["POST /v1/admin/keys/revoke admin", {}, "{}", 400, r#"{"error":"missing key identifier (token|id|fingerprint|kid|principal)"}"#],
            ["POST /v1/admin/keys/revoke admin", {}, r#"{"principal":"ann","note":NaN}"#, 200, // Python's reader takes it
                r#"{"object":"mios.crl.revoke","revoked":["ann"],"added":1,"crl_size":1}"#],
        ]);
        for row in rows.as_array().unwrap() {
            let [line, body, want] = [0, 2, 4].map(|at| row[at].as_str().unwrap());
            let setting = row[1].as_object().unwrap().iter();
            let setting: Vec<_> = setting
                .map(|(key, value)| (&**key, value.as_str().unwrap()))
                .collect();
            let (app, dir) = node("", &setting);
            with_peers(&app, json!(null));
            let (status, kind, reply) = call(&app, line, body.to_owned()).await;
            assert_eq!(
                json!([status, reply]),
                json!([row[3], want]),
                "{line} {body}"
            );
            let kinds = ["application/json", "text/event-stream; charset=utf-8"];
            assert_eq!(
                kind,
                kinds[usize::from(want.starts_with("data: "))],
                "{line}"
            );
            let revoked = dir.path().join("crl.json").exists();
            assert_eq!(revoked, want.contains("mios.crl.revoke"), "{line} {body}");
        }

        let (port, seen) = server(200, json!({"result": {"id": "t-1"}})).await;
        let (app, _dir) = node("", &[]);
        with_peers(&app, json!(format!("http://127.0.0.1:{port}")));
        let body = r#"{"skill":"sk1","text":"hi","contextId":"c"}"#;
        let (status, _, reply) = call(&app, "POST /v1/a2a/dispatch", body).await;
        assert_eq!((status, &*reply), (200, r#"{"id":"t-1"}"#), "by skill");
        let got = seen.lock().unwrap().remove(0);
        let message = &got.2["params"]["message"];
        assert_eq!(
            json!([got.0, message["parts"][0]["text"], message["contextId"]]),
            json!(["/a2a", "hi", "c"])
        );
        choices().await;
        // What a caller may not do goes along to the peer, and to the chat route that answers a message.
        let (chats, asked) = server(200, chat()).await;
        for (without, want) in [(None, ""), (Some("desktop"), " without desktop")] {
            let (app, _dir) = node("", &[("MIOS_PORTS_AGENT_PIPE", &chats)]);
            with_peers(&app, json!(format!("http://127.0.0.1:{port}")));
            let params = json!({"message": {"parts": [{"text": "hi"}]}});
            ctx::scope(async {
                without.map(|without| ctx::set(Without(without.into())));
                call(&app, "POST /v1/a2a/dispatch", body).await;
                ask(&app, &params).await;
            })
            .await;
            let limits = |seen: &Seen| {
                let seen = std::mem::take(&mut *seen.lock().unwrap());
                seen.into_iter().map(|(_, limits, _)| limits)
            };
            assert_eq!(limits(&seen).collect::<Vec<_>>(), [want], "{without:?}");
            assert_eq!(limits(&asked).collect::<Vec<_>>(), [want; 2], "{without:?}");
        }

        let env = [
            ("MIOS_PORTS_AGENT_PIPE", "8700"),
            ("MIOS_PORTS_MCP", "8765"),
            ("MIOS_API_REQUIRE_AUTH", "1"),
        ];
        let (app, _dir) = node("[recipes.disk]\ndescription = 'df'", &env);
        let read = |path: &'static str| {
            let app = app.clone();
            async move {
                let (status, _, text) = call(&app, path, "").await;
                assert_eq!(status, 200, "{path}: {text}");
                serde_json::from_str::<Value>(&text).unwrap()
            }
        };
        let card = build_agent_card(&app);
        assert_eq!(read("GET /.well-known/agent.json").await, card);
        let public = principal::passport_load_public(&app, "agent-pipe").unwrap();
        let mut flipped = card.clone();
        let signature = card["signatures"][0]["signature"].as_str().unwrap();
        let mut signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        signature[0] ^= 0xff;
        flipped["signatures"][0]["signature"] = URL_SAFE_NO_PAD.encode(signature).into();
        let unsigned = build_agent_card(&App::for_test("", &[("MIOS_PASSPORT_ENABLE", "No")]));
        for (card, verdict, reason) in [
            (&card, Some(true), "ok"),
            (&flipped, Some(false), "invalid_signature"),
            (&unsigned, None, "unsigned"),
        ] {
            let sent = py::Kept::whole(card.to_string().as_bytes()).unwrap();
            let checked = verify_sent_card(&sent, Some(&public));
            assert_eq!(checked, (verdict, reason.to_owned()), "{reason}");
        }
        assert_eq!(unsigned.get("signatures"), None);
        let manifest = read("GET /v1/agntcy/manifest").await;
        let skills = read("GET /a2a/skills").await;
        let listed = skills["skills"].as_array().unwrap();
        let protocols = manifest["protocols"].as_array().unwrap().iter();
        let protocols: Vec<_> = protocols.map(|protocol| &protocol["name"]).collect();
        let recipe = listed
            .iter()
            .any(|skill| skill["id"] == "mios_recipe__disk");
        let members: Vec<_> = card["signatures"][0].as_object().unwrap().keys().collect();
        let settings = app.part::<Settings>();
        let got = json!({"name": card["name"], "version": card["version"], "description": card["description"], "security": card["security"],
            "url": card["supportedInterfaces"][0]["url"], "scheme": card["securitySchemes"]["bearer"]["httpAuthSecurityScheme"]["scheme"],
            "signature": members, "protocols": protocols, "object": skills["object"], "ceiling": skills["ceiling"], "count": skills["count"], "recipe": recipe});
        let want = json!({"name": "MiOS AI", "version": settings.app_version, "description": settings.app_description, "security": [{"bearer": []}],
            "url": "http://localhost:8700/a2a", "scheme": "bearer", "signature": ["protected", "signature"], "protocols": ["A2A", "MCP", "OpenAI"],
            "object": "mios.a2a.skill_directory", "ceiling": "interactive", "count": listed.len(), "recipe": true});
        assert_eq!(got, want);

        // How a message runs: parameters, the backend's answer, the end state, the reply, what the backend was asked.
        let text = |text: &str| json!({"message": {"role": "user", "contextId": "c", "parts": [{"kind": "text", "text": text}]}});
        let order =
            json!({"v": 1, "k": "req", "g": "go", "c": ["be brief"], "o": {"max_tokens": 5000}});
        let framed = |part: Value| json!({"message": {"contextId": "c", "parts": [part]}, "configuration": frame_configuration()});
        let secret = framed(json!({"text": "password=hunter2"}));
        let said = |status: &str, text: &str| {
            frame_part(&json!({"v": 1, "k": "res", "s": status, "r": text}))
        };
        let unread = "a2a dispatch error: the reply is not a chat completion";
        let rows = json!([
            [text("hello"), 200, chat(), TS_COMPLETED, {"text": "the answer", "mediaType": "text/plain"}, "hello", null],
            [framed(frame_part(&order)), 200, chat(), TS_COMPLETED, said("ok", "the answer"), "go\nConstraints:\n- be brief", 300],
            [secret, 503, {}, TS_FAILED, said("err", "chat backend 503"), "password=hunter2", null],
            [secret, 200, [], TS_FAILED, said("err", unread), "password=hunter2", null],
            [secret, 200, {"choices": [{"message": "text"}]}, TS_FAILED, said("err", unread), "password=hunter2", null],
        ]);
        for row in rows.as_array().unwrap() {
            let (params, state) = (&row[0], &row[3]);
            let (port, asked) = server(row[1].as_u64().unwrap() as u16, row[2].clone()).await;
            let (hook, told) = server(200, json!({})).await;
            let env = [
                ("MIOS_PORTS_AGENT_PIPE", &*port),
                ("MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS", "300"),
            ];
            // The exception stands for another machine; under its other name the same address is this one's own.
            let toml = "[security]\nweb_fetch_private_hosts = ['127.0.0.1']";
            let (app, _dir) = node(toml, &env);
            let (sent, events) = ask(&app, params).await;
            let task = a2a_make_task(&params["message"]);
            let hooks = json!({"dead": {"url": "http://127.0.0.1:1/x"},
                "own": {"url": format!("http://localhost:{hook}/own")},
                "hook": {"url": format!("http://127.0.0.1:{hook}/hook"), "token": " tok "}});
            let id = task["id"].as_str().unwrap().to_owned();
            let hooks = hooks.as_object().cloned().unwrap();
            let held = app.part::<A2a>();
            held.push_configs.lock().await.insert(id, hooks);
            let hooked = a2a_dispatch_send(&app, task, a2a_reply_format(params, true)).await;
            let states: Vec<_> = events
                .iter()
                .map(|event| &event["result"]["task"]["status"]["state"])
                .collect();
            assert_eq!(states, [&json!(TS_WORKING), state], "{row}");
            let streamed = &events[1]["result"]["task"];
            for task in [&sent["result"]["task"], streamed, &hooked] {
                let members: Vec<_> = task.as_object().unwrap().keys().collect();
                let whole = ["id", "contextId", "status", "history", "artifacts"];
                assert_eq!(members, whole, "{row}");
                let id = task["id"].as_str().unwrap();
                let done = [&json!([row[4]]), &task["history"][1]];
                let failed = [&Value::Null, &task["status"]["message"]];
                let [artifact, message] = if *state == TS_FAILED { failed } else { done };
                let got = json!({"state": task["status"]["state"], "artifact": task["artifacts"][0]["parts"], "parts": message["parts"],
                    "role": message["role"], "task": message["taskId"], "context": message["contextId"]});
                let want = json!({"state": state, "artifact": artifact, "parts": [row[4]], "role": ROLE_AGENT, "task": id, "context": "c"});
                assert_eq!(got, want, "{row}");
                assert_eq!(app.part::<A2a>().tasks.lock().await[id], *task, "{row}");
            }
            // Nobody signed for the context it names, so each message has its own session.
            let ids = [&sent["result"]["task"], streamed, &hooked].map(|task| &task["id"]);
            let sessions = ids.map(|id| format!("a2a:unverified:{}", id.as_str().unwrap()));
            let mut body = json!({"model": "MiOS AI", "messages": [{"role": "user", "content": row[5]}],
                "stream": false, "metadata": {"chat_id": null}});
            if row[6].is_u64() {
                body["max_tokens"] = row[6].clone();
            }
            let asked: Vec<_> = asked
                .lock()
                .unwrap()
                .iter()
                .map(|(path, _, body)| format!("{path} {body}"))
                .collect();
            let want = sessions.map(|session| {
                body["metadata"]["chat_id"] = session.into();
                format!("/v1/chat/completions {body}")
            });
            assert_eq!(asked, want, "{row}");
            let told = std::mem::take(&mut *told.lock().unwrap());
            let message = redacted(&hooked["history"][0]);
            for ((path, auth, task), state) in told.iter().zip([&json!(TS_WORKING), state]) {
                let got = json!([path, auth, task["status"]["state"], task["history"][0]]);
                let want = json!(["/hook", "Bearer tok", state, message]);
                assert_eq!(got, want, "{row}");
            }
            assert_eq!(told.len(), 2, "{row}");
            assert!(!format!("{told:?}").contains("hunter2"), "{told:?}");
        }
    }

    /// Who gets a message that names a skill: what was seen of the peers so far, the order, and the status with the
    /// peer and the effort in its frame, all as the Python chooses.
    async fn choices() {
        let (port, seen) = server(200, json!({"result": {"id": "t"}})).await;
        let profile = |effort: &str, tier: &str, cost: f64| json!({"effort": effort, "modelTier": tier, "costHint": cost});
        let identity = |domain: &str, scopes: &[&str], regions: &[&str]| {
            json!({"trust_domain": domain, "capability_scopes": scopes,
                "data_handling": {"classification": "local-only", "regions": regions}})
        };
        let peers = [
            ("plain", "ready", json!(null), json!(null)),
            (
                "light",
                "ready",
                profile("low", "light", 2.0),
                identity("home", &["chat"], &["eu"]),
            ),
            (
                "cheap",
                "ready",
                profile("low", "adaptive", 1.0),
                identity("other", &[], &[]),
            ),
            (
                "heavy",
                "ready",
                profile("high", "heavy", 9.0),
                identity("home", &["chat", "tools.invoke"], &["eu", "us"]),
            ),
            ("down", "error", profile("low", "light", 0.1), json!(null)),
        ];
        let table = r#"
            | "text":"hi" => 200 cheap low
            | "text":"hi","reasoning_effort":"high" => 200 heavy high
            | "text":"hi","reasoning_effort":"medium" => 200 heavy medium
            | "text":"hi","reasoning_effort":" MINIMAL " => 200 cheap minimal
            | "text":"hi","reasoning_effort":"max" => 200 cheap low
            | "text":"hi","reasoning_effort":["low"] => 200 cheap low
            | "text":"W64" => 200 cheap low
            | "text":"W65" => 200 heavy medium
            | "text":"W319" => 200 heavy medium
            | "text":"W320" => 200 heavy high
            light 1+ | "text":"hi" => 200 light low
            plain 3+ | "text":"hi" => 200 plain low
            cheap 1- | "text":"hi" => 200 light low
            plain 1- 1+ | "text":"hi" => 200 plain low
            plain 1- 1+; light 2- 2+ | "text":"hi" => 200 light low
            heavy 1+; light 1+ | "text":"hi" => 200 light low
            cheap 1-; light 1-; heavy 1-; plain 1- | "text":"hi" => 200 cheap low
            | "text":"hi","required_scopes":["chat"] => 200 light low
            | "text":"hi","required_scopes":[" chat","tools.invoke"] => 200 heavy low
            | "text":"hi","required_scopes":["CHAT"] => 404
            | "text":"hi","required_scopes":[5," ",1e400,100000000000000000000] => 200 cheap low
            | "text":"hi","required_scopes":"chat" => 200 cheap low
            | "text":"hi","required_scopes":["\ud800"] => 404
            | "text":"hi","trust_domain":" home " => 200 light low
            | "text":"hi","trust_domain":"Home" => 404
            | "text":"hi","data_region":"EU" => 200 light low
            | "text":"hi","data_region":"US" => 200 heavy low
            | "text":"hi","data_classification":"local-only" => 200 cheap low
            | "text":"hi","data_classification":"secret" => 404
            | "text":"hi","trust_domain":"home","reasoning_effort":"high" => 200 heavy high
            | "text":"hi","peer_id":"plain" => 200 plain low
            | "text":"hi","peer_id":"plain","trust_domain":"home" => 403
            | "text":"hi","peer_id":"heavy","trust_domain":"home","required_scopes":["chat"] => 200 heavy low
            | "text":"hi","peer_id":"light","data_region":"us" => 403
            | "text":"hi","peer_id":"zz","trust_domain":"home" => 403
            | "text":"hi","peer_id":"down","trust_domain":"home" => 403
            plain 3+ | "text":"hi","trust_domain":"home" => 200 light low"#;
        for line in table.trim().lines() {
            let (given, want) = line.trim().split_once(" => ").unwrap();
            let (history, order) = given
                .trim_start_matches('|')
                .split_once(" | ")
                .unwrap_or(("", given.trim_start_matches("| ")));
            let (app, _dir) = node("", &[("MIOS_PASSPORT_ENABLE", "false")]);
            {
                let table = app.part::<A2aPeers>();
                let mut table = table.lock();
                for (id, status, profile, identity) in &peers {
                    let peer = json!({"id": id, "status": status, "url": format!("http://127.0.0.1:{port}/{id}"),
                        "payload_format": "semantic-frame", "reasoning_profile": profile, "identity_profile": identity});
                    table.peers.insert(id.to_string(), peer);
                }
                let ids = peers.iter().map(|(id, ..)| id.to_string());
                table.skills.push(("s".into(), ids.collect()));
            }
            for peer in history.split("; ").filter(|peer| !peer.is_empty()) {
                let mut words = peer.split(' ');
                let id = words.next().unwrap();
                for runs in words {
                    let (times, outcome) = runs.split_at(runs.len() - 1);
                    for _ in 0..times.parse().unwrap() {
                        app.part::<PeerReputation>().record(id, outcome == "+");
                    }
                }
            }
            // `W64` stands for 64 words.
            let mut body = format!(r#"{{{order},"skill":"s"}}"#);
            for words in [64, 65, 319, 320] {
                body = body.replace(&format!("W{words}"), &vec!["w"; words].join(" \\u001f"));
            }
            let (status, _, _) = call(&app, "POST /v1/a2a/dispatch", body).await;
            let got = std::mem::take(&mut *seen.lock().unwrap());
            let got = got.iter().map(|(path, _, body)| {
                let peer = path.split('/').nth(1).unwrap();
                let effort = &body["params"]["message"]["parts"][0]["data"]["o"]["effort"];
                format!(" {peer} {}", effort.as_str().unwrap())
            });
            assert_eq!(
                format!("{status}{}", got.collect::<String>()),
                want,
                "{line}"
            );
        }
    }

    /// Runs itself again in a second process, whose standard output shows what is logged.
    #[tokio::test]
    async fn only_what_was_signed_and_not_revoked_is_accepted() {
        let mark = "MIOS_TEST_A2A_MODES";
        if std::env::var_os(mark).is_some() {
            return modes().await;
        }
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "federation::a2a::tests::only_what_was_signed_and_not_revoked_is_accepted",
            ])
            .env(mark, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
        let audits = said
            .lines()
            .filter_map(|line| line.split_once(" WARNING a2a-principal-audit "));
        let audits: Vec<_> = audits.map(|(_, record)| record).collect();
        let absent = r#"{"agent": null, "event": "a2a.principal.verify", "mode": "verify", "outcome": "absent", "principal": null, "reason": "absent"}"#;
        let failed = r#"{"agent": "rogue", "event": "a2a.principal.verify", "mode": "verify", "outcome": "verify_failed", "principal": "p", "reason": "text_digest_mismatch"}"#;
        // Only the verify mode audits: a message sent and streamed.
        assert_eq!(audits, [absent, absent, failed, failed]);
        let refused = said
            .lines()
            .filter(|line| line.contains("a2a push notification to localhost:"));
        let refused: Vec<_> = refused.collect();
        assert!(
            refused.len() == 1 && refused[0].ends_with(" refused: it is this machine's own"),
            "{refused:?}"
        );
        assert!(!said.contains("hunter2"), "{said}");

        let (app, dir) = node("", &[]);
        // Signed, sent, accepted.
        let rows = json!([
            [1.8446744073709552e19, "1.8446744073709552e19", true],
            [1.8446744073709552e19, "18446744073709551615", false],
            [1.8446744073709552e19, "18446744073709551616", false],
            [u64::MAX, "18446744073709551615", true],
            [-9.223372036854776e18, "-9223372036854775809", false],
            [-0.0, "-0.0", true],
            [-0.0, "-0", false],
            [0, "-0", true],
            [[u64::MAX, -0.0], "[18446744073709551615, -0]", false],
            [[u64::MAX, 0], "[18446744073709551615, -0]", true],
            ["\"-0", r#""\"-0""#, true],
            [[-0.0, 1], "[-0.0, 1]", true],
            [null, "NaN", false],
            [null, "-Infinity", false],
            [null, "1e400", false],
            ["\u{fffd}", r#""\ud800""#, false],
            ["\u{fffd}", r#""\ufffd""#, true],
            ["NaN \u{1f600}", r#""NaN \ud83d\ude00""#, true],
        ]);
        for row in rows.as_array().unwrap() {
            let (signed, sent) = (&row[0], row[1].as_str().unwrap());
            let envelope = principal::passport_sign(&app, "t", &json!({"a": signed})).unwrap();
            let body = format!(r#"{{"envelope":{envelope},"table":"t","fields":{{"a":{sent}}}}}"#);
            let (status, _, reply) = call(&app, "POST /passport/verify", body).await;
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!((status, &reply["ok"]), (200, &row[2]), "{row}");
        }

        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&std::array::from_fn(|at| at as u8));
        // As the Python hashes the fields.
        let whole = "sha256:88ec3ffb935aaee8775df787aceb520b29aaae986af80edcefe7b3c978bda10b";
        let odd = "sha256:3ef19eb5dba2e249928c81f4705d42d567b24cdc3ad10e225488dcb9b72d14f4";
        let face = "sha256:c30786ae1c2b06455b76142e5c497525a155e4c1a64357a00ace1a6f03e8f104";
        // The signed hash and time, the fields with one character for each byte, the reason.
        let rows = json!([
            {"hash": whole, "ts": "\"1\"", "fields": r#"{"a":18446744073709551616}"#, "reason": "ok"},
            {"hash": whole, "ts": "18446744073709551616", "fields": r#"{"a":18446744073709551616}"#, "reason": "ok"},
            {"hash": whole, "ts": "[18446744073709551616]", "fields": r#"{"a":18446744073709551616}"#, "reason": "ok"},
            {"hash": whole, "ts": "\"1\"", "fields": r#"{"a":18446744073709551617}"#, "reason": "op_hash_mismatch"},
            {"hash": whole, "ts": "\"1\"", "fields": r#"{"a":18446744073709551616.0}"#, "reason": "op_hash_mismatch"},
            {"hash": whole, "ts": "\"1\"", "fields": r#"{"a":"18446744073709551616"}"#, "reason": "op_hash_mismatch"},
            {"hash": whole, "ts": r#""\ud800""#, "fields": r#"{"a":18446744073709551616}"#, "reason": "verify_error:a value cannot be read exactly"},
            {"hash": odd, "ts": "\"1\"", "fields": r#"{"z":[NaN,-Infinity,1e400,"x\ud800\u00e9\n"],"a":{"n":-123456789012345678901234567890}}"#, "reason": "ok"},
            {"hash": face, "ts": "\"1\"", "fields": "{\"a\":\"\u{ed}\u{a0}\u{bd}\u{ed}\u{b8}\u{80}\"}", "reason": "ok"},
            {"hash": face, "ts": "\"1\"", "fields": "{\"a\":\"\u{f0}\u{9f}\u{98}\u{80}\"}", "reason": "ok"},
            {"hash": face, "ts": "\"1\"", "fields": "{\"a\":\"\u{ed}\u{a0}\u{bd}\"}", "reason": "op_hash_mismatch"},
        ]);
        for row in rows.as_array().unwrap() {
            let [hash, ts, fields, reason] =
                ["hash", "ts", "fields", "reason"].map(|key| row[key].as_str().unwrap());
            let ts_read = ts.trim_matches('"').replace("\\ud800", "\u{fffd}");
            let signed = format!("agent-pipe\n{ts_read}\nn\n{hash}");
            let sig = key.sign(signed.as_bytes()).to_bytes();
            let sig = base64::engine::general_purpose::STANDARD.encode(sig);
            let body = format!(
                r#"{{"envelope":{{"agent":"agent-pipe","ts":{ts},"nonce":"n","op_hash":"{hash}","sig":"{sig}","kid":18446744073709551616,"x":NaN}},"table":"t","fields":{fields}}}"#
            );
            let body: Vec<u8> = body
                .chars()
                .map(|byte| u8::try_from(byte).unwrap())
                .collect();
            let (_, _, reply) = call(&app, "POST /passport/verify", body).await;
            let ok = reason == "ok";
            let want = format!(
                r#"{{"ok":{ok},"reason":"{reason}","agent":"agent-pipe","kid":18446744073709551616,"alg":null}}"#
            );
            assert_eq!(reply, want, "{row}");
        }
        // Also below the depth that serde_json reads by itself.
        let deep = format!("{}18446744073709551615{}", "[".repeat(200), "]".repeat(200));
        let kept = py::Kept::whole(deep.as_bytes()).unwrap();
        assert_eq!(
            kept.dumped(&py::json(&kept.value).compact(true, true)),
            deep
        );

        // A signed block that reading changes; a batch checks each message for itself.
        let (port, seen) = server(200, chat()).await;
        let env = [
            ("MIOS_PORTS_AGENT_PIPE", &*port),
            ("MIOS_A2A_PRINCIPAL_MODE", "enforce"),
        ];
        let (strict, _dir) = node("", &env);
        let text = "hi \u{fffd}";
        let mut block = a2a_principal_metadata(&strict, text, "peer", None, None).unwrap();
        block["claims"]["n"] = json!([null, 1e30, "\u{fffd}"]);
        block["passport"] =
            principal::passport_sign(&strict, "a2a_delegation", &block["claims"]).unwrap();
        let message = json!({"parts": [{"text": text}], "metadata": {"mios_principal": block}});
        let mut rpc = json!({"id": 1, "method": "SendMessage", "params": {"message": message}});
        // What nothing signs may hold anything.
        let sent = rpc
            .to_string()
            .replacen('{', "{\"\\ud800\":1,\"x\":\"\\ud800\",", 1);
        let why = "signed principal required: verify_error:a value cannot be read exactly";
        for (part, other) in [
            ("[null,", "[NaN,"),
            ("1e+30", "1000000000000000000000000000000"),
            (",\"\u{fffd}\"", ",\"\\ud800\""),
            ("hi \u{fffd}", "hi \\ud800"),
        ] {
            assert!(sent.contains(part), "{part} in {sent}");
            let body = format!("[{},7,{sent}]", sent.replace(part, other));
            let (_, _, reply) = call(&strict, "POST /a2a", body).await;
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply[0]["error"]["message"], why, "{other}");
            assert_eq!(
                reply[1]["result"]["task"]["status"]["state"], TS_COMPLETED,
                "{other}"
            );
        }
        rpc["method"] = "message/stream".into();
        let altered = rpc.to_string().replace("[null,", "[NaN,");
        let (_, _, events) = call(&strict, "POST /a2a", altered).await;
        assert!(events.contains(why), "{events}");
        assert_eq!(seen.lock().unwrap().len(), 4, "an altered one ran");

        // A good signature serves until its agent is revoked.
        let signed = a2a_principal_metadata(&strict, "hi", "peer", None, None).unwrap();
        for (text, revoked, refused) in [
            ("hi", "", None),
            ("do more", "", Some("text_digest_mismatch")),
            ("hi", "agent-pipe", Some("revoked principal: agent-pipe")),
        ] {
            crl_persist_revoke(&strict, &[revoked.to_owned()]).unwrap();
            let message =
                json!({"parts": [{"text": text}], "metadata": {"mios_principal": signed}});
            let (reply, events) = ask(&strict, &json!({"message": message})).await;
            let Some(why) = refused else {
                let done = &events[1]["result"]["task"]["status"]["state"];
                assert_eq!(done, TS_COMPLETED, "{text}");
                continue;
            };
            assert_eq!(reply, refusal(why), "{why}");
            assert_eq!(events, [reply], "{why}");
        }
        assert_eq!(seen.lock().unwrap().len(), 6, "a refused message ran");

        // Messages of one agent for one person in one context share a session; nobody else gets into it.
        let by = |person: &str, context: Option<&str>| {
            let block = principal::build_metadata(&app, person, "p", context, "hi", None);
            json!({"parts": [{"text": "hi"}], "contextId": context, "metadata": {"mios_principal": block}})
        };
        let mut unsigned = by("ann", Some("c"));
        unsigned["metadata"]["mios_principal"]["passport"].take();
        let mut moved = by("ann", Some("c"));
        moved["contextId"] = " \u{e9} ".into();
        for (message, want) in [
            (
                by("ann", Some("c")),
                "a2a:914725844f0ede75fba9455f:2e7d2c03a9507ae265ecf5b5356885a5",
            ),
            (
                by("", Some("c")),
                "a2a:5463364126ae095affa31a21:2e7d2c03a9507ae265ecf5b5356885a5",
            ),
            (
                moved,
                "a2a:914725844f0ede75fba9455f:4a99557e4033c3539de2eb65472017ca",
            ),
            (unsigned, "a2a:unverified:ID"),
            (
                json!({"parts": [{"text": "hi"}], "contextId": "c"}),
                "a2a:unverified:ID",
            ),
        ] {
            let task = a2a_make_task(&message);
            let want = want.replace("ID", task["id"].as_str().unwrap());
            assert_eq!(session_of(&app, &task, &message), want, "{message}");
        }

        // A revoked id stops the key it names, however it is written, and no other.
        let keys = dir.path().join("keys.json");
        let held = r#"{"narrow": {"scope": "read"}, "bare-name": "ann", "wide": {"scope": "full"}, "text": {"id": "123456789012345678901234567890"}, "bare": {"id": 18446744073709551616}, "k1": {"id": "k1"}, "secret": {"id": "s"}}"#;
        std::fs::write(&keys, held).unwrap();
        let (caller, crl) = node("", &[("MIOS_CALLER_KEYS_PATH", keys.to_str().unwrap())]);
        let by_token = "sha256:2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b";
        let rows = json!([
            {"key": "text", "body": r#"{"id": 123456789012345678901234567890}"#, "id": "123456789012345678901234567890"},
            {"key": "bare", "body": r#"{"kid": "18446744073709551616"}"#, "id": "18446744073709551616"},
            {"key": "k1", "body": r#"{"id": "\u001fk1"}"#, "id": "k1"},
            {"key": "secret", "body": r#"{"token": "secret"}"#, "id": by_token},
        ]);
        for row in rows.as_array().unwrap() {
            let [key, body, id] = ["key", "body", "id"].map(|name| row[name].as_str().unwrap());
            assert!(check_inbound_principal(&caller, key).is_some(), "{key}");
            let (status, _, reply) =
                call(&caller, "POST /v1/admin/keys/revoke admin", body.to_owned()).await;
            assert!(
                status == 200 && reply.contains(&format!(r#""revoked":["{id}"]"#)),
                "{reply}"
            );
            assert_eq!(check_inbound_principal(&caller, key), None, "{key}");
        }
        // Only a key with every right may lock others out.
        for (key, body, status) in [
            ("narrow", r#"{"id": "wide"}"#, 403),
            ("bare-name", r#"{"id": "wide"}"#, 403),
            ("narrow", "{", 403),
            ("wide", r#"{"id": "other"}"#, 200),
        ] {
            let path = format!("POST /v1/admin/keys/revoke {key}");
            let (got, _, reply) = call(&caller, &path, body.to_owned()).await;
            assert_eq!(got, status, "{key}: {reply}");
            let why = r#"{"error":{"message":"revoking needs a key of scope full","type":"invalid_request_error"}}"#;
            assert_eq!(status == 403, reply == why, "{key}: {reply}");
        }
        assert_eq!(load_crl(&caller).len(), 5, "a refused one was added");
        // The same list written by hand with bare numbers.
        let list = crl.path().join("crl.json");
        std::fs::write(&list, r#"{"revoked": [123456789012345678901234567890]}"#).unwrap();
        let list = std::fs::File::options().write(true).open(&list).unwrap();
        list.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(check_inbound_principal(&caller, "text"), None);
        assert!(check_inbound_principal(&caller, "bare").is_some());

        // Revocation follows the key that signed: the id on file for the agent, whatever the envelope says.
        let own = dir.path().join("agent-pipe");
        let [sender, five] = ["peer", "5"].map(|name| {
            let theirs = dir.path().join(name);
            std::fs::create_dir(&theirs).unwrap();
            for file in ["private.key", "public.key"] {
                std::fs::copy(own.join(file), theirs.join(file)).unwrap();
            }
            let keys = dir.path().to_str().unwrap();
            App::for_test(
                "",
                &[
                    ("MIOS_PASSPORT_KEY_DIR", keys),
                    ("MIOS_PASSPORT_AGENT_NAME", name),
                ],
            )
        });
        let off = App::for_test("", &[("MIOS_PASSPORT_ENABLE", "No")]);
        assert_eq!(
            a2a_principal_metadata(&off, "hi", "p", None, None),
            None,
            "passports are off"
        );
        let from_us = ctx::scope(async {
            ctx::set(crate::context::grounding::ClientEnv(
                json!({"user_name": " ann "}),
            ));
            a2a_principal_metadata(&app, "hi", "p", Some("c"), None).unwrap()
        })
        .await;
        assert_eq!(from_us["claims"]["principal"], "ann");
        let from_peer = principal::build_metadata(&sender, "bob", "p", None, "hi", None);
        let kid = |block: &Value, kid: &str| {
            let mut block = block.clone();
            block["passport"]["kid"] = json!(kid);
            block
        };
        let false_kid = kid(&from_peer, "agent-pipe-v3");
        let framed = kid(&from_us, "peer-v1");
        // Properly signed, but naming another agent, none, or a number, which compares as text.
        let claiming = |signer, agent: Value| {
            let mut claims = from_peer["claims"].clone();
            claims["agent"] = agent;
            let passport = principal::passport_sign(signer, "a2a_delegation", &claims);
            json!({"claims": claims, "passport": passport})
        };
        let other = claiming(&sender, json!("agent-pipe"));
        let nobody = claiming(&sender, json!(null));
        let number = claiming(&five, json!(5));
        // Revoked just before, the peer's key id on file from then on, the block, why it is refused.
        let rows = json!([
            ["", "", from_peer, "ok"],
            ["", "", from_us, "ok"],
            ["", "", false_kid, "ok"],
            ["", "", other, "agent_mismatch"],
            ["", "", nobody, "agent_mismatch"],
            ["", "", number, "ok"],
            ["peer-v1", "", from_peer, "revoked principal: peer-v1"],
            ["", "", false_kid, "revoked principal: peer-v1"],
            ["", "peer-v2\n", from_peer, "ok"],
            ["peer-v2", "", from_peer, "revoked principal: peer-v2"],
            ["peer", "", from_peer, "revoked principal: peer"],
            ["", "", other, "agent_mismatch"],
            ["", "", framed, "ok"],
            ["ann", "", from_us, "revoked principal: ann"],
        ]);
        for row in rows.as_array().unwrap() {
            let [revoked, on_file, why] = [0, 1, 3].map(|at| row[at].as_str().unwrap());
            crl_persist_revoke(&app, &[revoked.to_owned()]).unwrap();
            if !on_file.is_empty() {
                std::fs::write(dir.path().join("peer/kid"), on_file).unwrap();
            }
            let message =
                json!({"parts": [{"text": "hi"}], "metadata": {"mios_principal": row[2]}});
            let (verdict, reason, _) = a2a_verify_principal(&app, &message);
            assert_eq!((verdict, &*reason), (Some(why == "ok"), why), "{row}");
        }
    }

    /// Whether a message without a good principal runs, for each mode.
    async fn modes() {
        let (port, seen) = server(200, chat()).await;
        let forged = json!({"mios_principal": {"claims": {"agent": "rogue", "principal": "p", "text_sha256": "00"}}});
        for (mode, metadata, refused) in [
            ("off", &Value::Null, None),
            ("verify", &Value::Null, None),
            ("verify", &forged, None),
            ("enforce", &Value::Null, Some("absent")),
            ("enforce", &forged, Some("text_digest_mismatch")),
        ] {
            let (app, _dir) = node(
                "",
                &[
                    ("MIOS_PORTS_AGENT_PIPE", &*port),
                    ("MIOS_A2A_PRINCIPAL_MODE", mode),
                ],
            );
            let params = json!({"message": {"parts": [{"text": "hi"}], "metadata": metadata}});
            let (reply, events) = ask(&app, &params).await;
            let Some(why) = refused else {
                assert_eq!(
                    reply["result"]["task"]["status"]["state"], TS_COMPLETED,
                    "{mode}"
                );
                assert_eq!(events.len(), 2, "{mode}");
                assert_eq!(
                    events[1]["result"]["task"]["status"]["state"], TS_COMPLETED,
                    "{mode}"
                );
                continue;
            };
            assert_eq!(reply, refusal(why), "{mode}");
            assert_eq!(events, [reply], "{mode}");
            assert!(
                app.part::<A2a>().tasks.lock().await.is_empty(),
                "{mode} {why}"
            );
        }
        assert_eq!(seen.lock().unwrap().len(), 6, "a refused message ran");

        let own = format!("http://pat:hunter2@localhost:{port}/x?k=hunter2");
        let hooks = json!({"own": { "url": own }});
        let (app, _dir) = node("", &[]);
        let held = app.part::<A2a>();
        let hooks = hooks.as_object().cloned().unwrap();
        held.push_configs.lock().await.insert("t".into(), hooks);
        a2a_fire_push_notifications(&app, &json!({"id": "t"})).await;
        assert_eq!(seen.lock().unwrap().len(), 6, "posted to its own service");
    }
}
