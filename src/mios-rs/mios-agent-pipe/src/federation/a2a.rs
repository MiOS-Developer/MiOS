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
        passport::build_agent_passport,
        payload_negotiation::{self, build_reasoning_profile, frame_max_tokens, FORMAT_TEXT},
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
use serde_json::{json, Map, Value};
use std::{collections::HashMap, convert::Infallible, future::Future, sync::Arc};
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
    build_reasoning_profile(&json!({
        "effort": a2a_cfg(app, "reasoning_effort"),
        "style": a2a_cfg(app, "reasoning_style"),
        "max_output_tokens": a2a_cfg(app, "reasoning_max_output_tokens"),
        "context_window": a2a_cfg(app, "reasoning_context_window"),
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
/// The person it speaks for comes from the current request's variables.
pub fn a2a_principal_metadata(
    app: &Arc<App>,
    text: &str,
    peer_id: &str,
    context_id: Option<&str>,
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
            let mut request = http::post(url, &task).timeout(10.0);
            let token = py::str_or_empty(&config["token"]);
            if !token.trim().is_empty() {
                request = request.header("Authorization", format!("Bearer {}", token.trim()));
            }
            if let Err(why) = request.send().await {
                // The rest of the address, which the error quotes, can hold a secret.
                let host = hostport(url).split(['?', '#']).next().unwrap_or_default();
                let host = host.rsplit('@').next().unwrap_or_default();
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

        let chat = Some(&task["contextId"]).filter(|id| py::truthy(id));
        let mut body = json!({
            "model": env_str(app, "MIOS_A2A_DEFAULT_MODEL", "MiOS AI"),
            "messages": [{"role": "user", "content": a2a_text_from_message(&in_msg, frames)}],
            "stream": false,
            "metadata": {"chat_id": chat.unwrap_or(&task["id"])},
        });
        let ceiling = reasoning_profile(app)["maxOutputTokens"]
            .as_i64()
            .unwrap_or(0);
        let budget = frame_max_tokens(a2a_request_frame(&in_msg, frames), ceiling);
        if budget > 0 {
            body["max_tokens"] = budget.into();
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
    check_inbound_principal(app, token).is_some()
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
    if !admitted(&app, &headers) {
        return unauthorized();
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

async fn peers(State(app): State<Arc<App>>) -> Json<Value> {
    let peers: Vec<Value> = app
        .part::<A2aPeers>()
        .lock()
        .peers
        .values()
        .map(|peer| {
            let format = &peer["payload_format"];
            json!({
                "id": peer["id"],
                "url": peer["url"],
                "label": peer["label"],
                "status": peer["status"],
                "protocolVersion": peer["protocolVersion"],
                "agent_name": peer["agent_name"],
                "skills_count": peer["skills"].as_array().map_or(0, Vec::len),
                "payload_format": if py::truthy(format) { format.clone() } else { FORMAT_TEXT.into() },
                "payload_fallback": peer["payload_fallback"],
                "reasoning_profile": peer["reasoning_profile"],
                "error": peer["error"],
            })
        })
        .collect();
    Json(json!({
        "object": "mios.a2a.peers",
        "peers": peers,
        "reputation": app.part::<PeerReputation>().snapshot(),
    }))
}

async fn peer_skills(State(app): State<Arc<App>>) -> Json<Value> {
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
                    let skill = declared
                        .and_then(Value::as_array)
                        .and_then(|skills| skills.iter().find(|skill| skill["id"] == id.as_str()))
                        .unwrap_or(&Value::Null);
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
    Json(json!({"object": "mios.a2a.skills", "skills": skills}))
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

/// `{peer_id?, skill?, text|message, contextId?}`: without a peer, the most reliable ready one with that skill.
async fn peer_dispatch(State(app): State<Arc<App>>, body: Body) -> Response {
    let raw = axum::body::to_bytes(body, usize::MAX).await.ok();
    let Some(kept) = raw.and_then(|raw| py::Kept::numbers(&raw).ok()) else {
        return error(StatusCode::BAD_REQUEST, "invalid json");
    };
    let body = &kept.value;
    let text_of = |value: &Value| {
        let text = py::truthy(value).then(|| kept.str(value));
        text.unwrap_or_default()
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
    if peer.is_empty() && !skill.is_empty() {
        let ranked = app
            .part::<PeerReputation>()
            .rank(&ready_peers(&app, &skill));
        peer = ranked.into_iter().next().unwrap_or_default();
    }
    if peer.is_empty() {
        let why = "no peer matched (provide peer_id or skill)";
        return error(StatusCode::NOT_FOUND, why);
    }
    let context = Some(param(&["contextId", "context_id"])).filter(|id| !id.is_empty());
    let reply =
        to_the_end(async move { send_to_peer(&app, &peer, &text, context.as_deref()).await });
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
    use crate::dispatch::Without;
    use crate::federation::payload_negotiation::{
        frame_configuration, frame_part, FORMAT_SEMANTIC_FRAME,
    };
    use axum::{extract::Request, http::Request as Call};
    use tower::ServiceExt;

    /// Status, content type and body of one request.
    async fn call(
        app: &Arc<App>,
        call: axum::http::request::Builder,
        body: &str,
    ) -> (u16, String, String) {
        let call = call.body(Body::from(body.to_owned())).unwrap();
        let reply = router()
            .with_state(app.clone())
            .oneshot(call)
            .await
            .unwrap();
        let kind = reply.headers().get(header::CONTENT_TYPE);
        let kind = kind.map_or("", |kind| kind.to_str().unwrap()).to_owned();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, kind, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn post(app: &Arc<App>, path: &str, body: &str) -> (u16, String) {
        let (status, _, text) = call(app, Call::post(path), body).await;
        (status, text)
    }

    async fn get(app: &Arc<App>, path: &str) -> (u16, String) {
        let (status, _, text) = call(app, Call::get(path), "").await;
        (status, text)
    }

    /// A loopback server that keeps (path, authorization, body) of what it gets and gives one answer.
    type Seen = Arc<std::sync::Mutex<Vec<(String, String, Value)>>>;
    async fn server(status: u16, answer: Value) -> (u16, Seen) {
        let seen = Seen::default();
        let kept = seen.clone();
        let answers = Router::new().fallback(move |request: Request| async move {
            let (parts, body) = request.into_parts();
            let auth = parts.headers.get(header::AUTHORIZATION);
            let auth = auth.map_or("", |auth| auth.to_str().unwrap()).to_owned();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let body = parse_json(&body).unwrap();
            kept.lock()
                .unwrap()
                .push((parts.uri.path().to_owned(), auth, body));
            (StatusCode::from_u16(status).unwrap(), Json(answer))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, answers).await });
        (port, seen)
    }

    fn chat_reply() -> Value {
        json!({"choices": [{"message": {"content": "the answer"}}]})
    }

    fn on_port(port: u16, more: &[(&str, &str)]) -> Arc<App> {
        let port = port.to_string();
        let mut env = vec![("MIOS_PORTS_AGENT_PIPE", port.as_str())];
        env.extend(more);
        App::for_test("", &env)
    }

    fn send(message: Value, configuration: Value) -> Value {
        json!({"id": 4, "method": "message/send",
            "params": {"message": message, "configuration": configuration}})
    }

    #[test]
    fn settings_come_from_the_environment_then_the_configuration() {
        let toml = "[a2a]\nreasoning_effort = 'high'\nreasoning_context_window = 8\n[agent_passport]\nprincipal_mode = 'verify'";
        let app = App::for_test(
            toml,
            &[
                ("MIOS_A2A_REASONING_EFFORT", "low"),
                ("MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS", "900"),
                ("MIOS_A2A_REASONING_STYLE", "bogus"),
            ],
        );
        assert_eq!(
            reasoning_profile(&app),
            json!({"effort": "low", "style": "balanced", "maxOutputTokens": 900, "contextWindow": 8})
        );
        assert_eq!(app.part::<A2a>().principal_mode, PrincipalMode::Verify);
        let off = App::for_test(toml, &[("MIOS_PASSPORT_ENABLE", "No")]);
        assert_eq!(a2a_principal_metadata(&off, "text", "peer", None), None);
        for (mode, want) in [
            ("off", PrincipalMode::Off),
            ("Verify", PrincipalMode::Verify),
            ("enforce", PrincipalMode::Enforce),
            ("require", PrincipalMode::Enforce),
            ("true", PrincipalMode::Enforce),
            ("", PrincipalMode::Off),
            ("bogus", PrincipalMode::Off),
        ] {
            let app = App::for_test(toml, &[("MIOS_A2A_PRINCIPAL_MODE", mode)]);
            assert_eq!(app.part::<A2a>().principal_mode, want, "{mode}");
        }
    }

    #[tokio::test]
    async fn the_task_store_drops_the_least_recently_stored() {
        let app = App::for_test("", &[("MIOS_A2A_TASKS_MAX", "2")]);
        for id in ["a", "b", "a", "c"] {
            a2a_task_record(&app, &json!({"id": id})).await;
        }
        a2a_task_record(&app, &json!({"no": "id"})).await;
        let state = app.part::<A2a>();
        assert_eq!(
            state.tasks.lock().await.keys().collect::<Vec<_>>(),
            ["a", "c"]
        );
    }

    #[tokio::test]
    async fn routes_answer_as_the_python_does() {
        let app = App::for_test("", &[]);
        for (path, body, status, reply) in [
            (
                "/a2a",
                "{",
                400,
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#,
            ),
            (
                "/a2a",
                "3",
                400,
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}"#,
            ),
            (
                "/a2a/jsonrpc",
                r#"[1,{"id":3,"method":"x"}]"#,
                200,
                r#"[{"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"unknown method: x"}}]"#,
            ),
            ("/v1/a2a/dispatch", "x", 400, r#"{"error":"invalid json"}"#),
            (
                "/v1/a2a/dispatch",
                r#"{"message":{"parts":[{},{"text":"\u001c"}]}}"#,
                400,
                r#"{"error":"missing 'text' or 'message'"}"#,
            ),
            (
                "/v1/a2a/dispatch",
                r#"{"message":{"parts":[{"text":"x"}]}}"#,
                404,
                r#"{"error":"no peer matched (provide peer_id or skill)"}"#,
            ),
            (
                "/passport/verify",
                "x",
                400,
                r#"{"error":"invalid JSON body"}"#,
            ),
            (
                "/passport/verify",
                "{}",
                400,
                r#"{"error":"envelope object required"}"#,
            ),
        ] {
            assert_eq!(post(&app, path, body).await, (status, reply.to_owned()));
        }
        let shared = r#"{"contextId":"a b","protocolVersion":"1.0","messages":[]}"#;
        for path in ["/a2a/contexts/a%20b", "/v1/contexts/a%20b"] {
            assert_eq!(get(&app, path).await, (200, shared.to_owned()));
        }
    }

    #[tokio::test]
    async fn a_signature_covers_the_values_as_they_were_sent() {
        let (_dir, app) = principal::tests::keyed_app();
        for (signed, sent, ok) in [
            (json!(1.8446744073709552e19), "1.8446744073709552e19", true),
            (json!(1.8446744073709552e19), "18446744073709551615", false),
            (json!(1.8446744073709552e19), "18446744073709551616", false),
            (json!(u64::MAX), "18446744073709551615", true),
            (json!(-9.223372036854776e18), "-9223372036854775809", false),
            (json!(-0.0), "-0.0", true),
            (json!(-0.0), "-0", false),
            (json!(0), "-0", true),
            (json!([u64::MAX, -0.0]), "[18446744073709551615, -0]", false),
            (json!([u64::MAX, 0]), "[18446744073709551615, -0]", true),
            (json!("\"-0"), r#""\"-0""#, true),
            (json!([-0.0, 1]), "[-0.0, 1]", true),
            (json!(null), "NaN", false),
            (json!(null), "-Infinity", false),
            (json!(null), "1e400", false),
            (json!("\u{fffd}"), r#""\ud800""#, false),
            (json!("\u{fffd}"), r#""\ufffd""#, true),
            (json!("NaN \u{1f600}"), r#""NaN \ud83d\ude00""#, true),
        ] {
            let envelope = principal::passport_sign(&app, "t", &json!({"a": signed})).unwrap();
            let body = format!(r#"{{"envelope":{envelope},"table":"t","fields":{{"a":{sent}}}}}"#);
            let (status, reply) = post(&app, "/passport/verify", &body).await;
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!((status, &reply["ok"]), (200, &json!(ok)), "{signed} {sent}");
        }
    }

    #[tokio::test]
    async fn a_signature_over_what_a_value_cannot_hold_is_checked() {
        use ed25519_dalek::{Signer, SigningKey};
        let (_dir, app) = principal::tests::keyed_app();
        let key = SigningKey::from_bytes(&std::array::from_fn(|at| at as u8));
        // As the Python hashes the fields.
        let (large, odd, face) = (
            "sha256:88ec3ffb935aaee8775df787aceb520b29aaae986af80edcefe7b3c978bda10b",
            "sha256:3ef19eb5dba2e249928c81f4705d42d567b24cdc3ad10e225488dcb9b72d14f4",
            "sha256:c30786ae1c2b06455b76142e5c497525a155e4c1a64357a00ace1a6f03e8f104",
        );
        let deep = |number: &str| format!("{}{number}{}", "[".repeat(200), "]".repeat(200));
        let odd_fields = br#"{"z":[NaN,-Infinity,1e400,"x\ud800\u00e9\n"],"a":{"n":-123456789012345678901234567890}}"#;
        for (hash, ts, fields, reason) in [
            (large, "\"1\"", &br#"{"a":18446744073709551616}"#[..], "ok"),
            (
                large,
                "18446744073709551616",
                br#"{"a":18446744073709551616}"#,
                "ok",
            ),
            (
                large,
                "[18446744073709551616]",
                br#"{"a":18446744073709551616}"#,
                "ok",
            ),
            (
                large,
                "\"1\"",
                br#"{"a":18446744073709551617}"#,
                "op_hash_mismatch",
            ),
            (
                large,
                "\"1\"",
                br#"{"a":18446744073709551616.0}"#,
                "op_hash_mismatch",
            ),
            (
                large,
                "\"1\"",
                br#"{"a":"18446744073709551616"}"#,
                "op_hash_mismatch",
            ),
            (odd, "\"1\"", odd_fields, "ok"),
            (face, "\"1\"", b"{\"a\":\"\xed\xa0\xbd\xed\xb8\x80\"}", "ok"),
            (face, "\"1\"", b"{\"a\":\"\xf0\x9f\x98\x80\"}", "ok"),
            (
                face,
                "\"1\"",
                b"{\"a\":\"\xed\xa0\xbd\"}",
                "op_hash_mismatch",
            ),
        ] {
            let text = ts.trim_matches('"');
            let text = if ts.starts_with('[') {
                "[18446744073709551616]"
            } else {
                text
            };
            let sig = key.sign(format!("agent-pipe\n{text}\nn\n{hash}").as_bytes());
            let sig =
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sig.to_bytes());
            let mut body = format!(r#"{{"envelope":{{"agent":"agent-pipe","ts":{ts},"nonce":"n","op_hash":"{hash}","sig":"{sig}","kid":18446744073709551616,"x":NaN}},"table":"t","fields":"#).into_bytes();
            body.extend_from_slice(fields);
            body.push(b'}');
            let request = Request::post("/passport/verify")
                .body(Body::from(body))
                .unwrap();
            let reply = router()
                .with_state(app.clone())
                .oneshot(request)
                .await
                .unwrap();
            let reply = axum::body::to_bytes(reply.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                String::from_utf8(reply.to_vec()).unwrap(),
                format!(
                    r#"{{"ok":{},"reason":"{reason}","agent":"agent-pipe","kid":18446744073709551616,"alg":null}}"#,
                    reason == "ok"
                ),
                "{}",
                String::from_utf8_lossy(fields)
            );
        }
        // Also below the depth that serde_json reads by itself.
        let kept = py::Kept::whole(deep("18446744073709551615").as_bytes()).unwrap();
        assert_eq!(
            kept.dumped(&py::json(&kept.value).compact(true, true)),
            deep("18446744073709551615")
        );
    }

    #[test]
    fn json_is_read_in_every_unicode_encoding() {
        let text = r#"{"é":"😀"}"#;
        for mark in ["", "\u{feff}"] {
            let marked = format!("{mark}{text}");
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
    }

    #[tokio::test]
    async fn a_stream_without_text_is_one_error_event() {
        let app = App::for_test("", &[]);
        let body = r#"{"id":"é","method":"message/stream","params":{"message":{"parts":[]}}}"#;
        let event = r#"data: {"jsonrpc": "2.0", "id": "\u00e9", "error": {"code": -32602, "message": "params.message has no text Parts", "data": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "INVALID_ARGUMENT", "domain": "a2a-protocol.org"}]}}"#;
        assert_eq!(
            call(&app, Call::post("/a2a"), body).await,
            (
                200,
                "text/event-stream; charset=utf-8".to_owned(),
                format!("{event}\n\n")
            )
        );
        let off = App::for_test("", &[("MIOS_A2A_STREAM", "0")]);
        let (_, text) = post(&off, "/a2a", body).await;
        assert!(text.contains("-32004"), "{text}");
    }

    fn with_peers(app: &App) {
        let table = app.part::<A2aPeers>();
        let mut table = table.lock();
        let skills = json!([{"id": "sk1", "name": "S1", "description": "d", "tags": ["t"]}]);
        table.peers.insert(
            "p1".into(),
            json!({"id": "p1", "status": "ready", "skills": skills}),
        );
        table
            .peers
            .insert("p2".into(), json!({"id": "p2", "status": "error"}));
        table
            .skills
            .push(("sk1".into(), vec!["p2".into(), "p1".into()]));
    }

    #[tokio::test]
    async fn peer_skills_name_every_peer_and_only_ready_ones_are_picked() {
        let app = App::for_test("", &[]);
        with_peers(&app);
        assert_eq!(
            get(&app, "/v1/a2a/skills").await.1,
            r#"{"object":"mios.a2a.skills","skills":[{"id":"sk1","peers":[{"peer_id":"p2","name":null,"description":null,"tags":[]},{"peer_id":"p1","name":"S1","description":"d","tags":["t"]}]}]}"#
        );
        assert_eq!(ready_peers(&app, "sk1"), ["p1"]);
        assert!(ready_peers(&app, "nope").is_empty());
    }

    #[tokio::test]
    async fn the_peer_list_has_the_served_shape() {
        let app = App::for_test("", &[]);
        with_peers(&app);
        let (_, text) = get(&app, "/v1/a2a/peers").await;
        let first = r#"{"object":"mios.a2a.peers","peers":[{"id":"p1","url":null,"label":null,"status":"ready","protocolVersion":null,"agent_name":null,"skills_count":1,"payload_format":"text","payload_fallback":null,"reasoning_profile":null,"error":null},"#;
        assert!(
            text.starts_with(first) && text.ends_with(r#""reputation":{}}"#),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_message_is_answered_in_the_form_its_sender_asked_for() {
        let (port, seen) = server(200, chat_reply()).await;
        let app = on_port(port, &[("MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS", "300")]);
        let text =
            json!({"role": "user", "contextId": "c", "parts": [{"kind": "text", "text": "hello"}]});
        let task = jsonrpc_dispatch(&app, &send(text, json!(null))).await["result"]["task"].take();
        assert_eq!(task["status"]["state"], TS_COMPLETED);
        let part = json!({"text": "the answer", "mediaType": "text/plain"});
        assert_eq!(task["artifacts"][0]["parts"], json!([part]));
        assert_eq!(task["history"][1]["role"], ROLE_AGENT);
        assert_eq!(task["history"][1]["taskId"], task["id"]);
        assert_eq!(
            app.part::<A2a>().tasks.lock().await[task["id"].as_str().unwrap()],
            task
        );

        let frame =
            json!({"v": 1, "k": "req", "g": "go", "c": ["be brief"], "o": {"max_tokens": 5000}});
        let framed = json!({"parts": [frame_part(&frame)]});
        let task = jsonrpc_dispatch(&app, &send(framed, frame_configuration())).await["result"]
            ["task"]
            .take();
        let reply = json!({"v": 1, "k": "res", "s": "ok", "r": "the answer"});
        assert_eq!(task["artifacts"][0]["parts"][0]["data"], reply);

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, "/v1/chat/completions");
        assert_eq!(
            seen[0].2.to_string(),
            r#"{"model":"MiOS AI","messages":[{"role":"user","content":"hello"}],"stream":false,"metadata":{"chat_id":"c"}}"#
        );
        assert_eq!(
            seen[1].2["messages"][0]["content"],
            "go\nConstraints:\n- be brief"
        );
        assert_eq!(seen[1].2["max_tokens"], 300);
    }

    #[tokio::test]
    async fn a_failed_backend_fails_the_task_and_tells_the_webhook() {
        let (hook, told) = server(200, json!({})).await;
        for (status, reply, why) in [
            (503, json!({}), "chat backend 503"),
            (200, json!([]), "a2a dispatch error: "),
            (
                200,
                json!({"choices": [{"message": "text"}]}),
                "a2a dispatch error: ",
            ),
        ] {
            let (port, _) = server(status, reply).await;
            let app = on_port(port, &[]);
            let task = a2a_make_task(&json!({"parts": [{"text": "password=hunter2"}]}));
            let config = json!({"url": format!("http://127.0.0.1:{hook}/hook"), "token": " tok "});
            let dead = json!({"url": "http://127.0.0.1:1/x"});
            let configs = Map::from_iter([("d".to_owned(), dead), ("h".to_owned(), config)]);
            let id = task["id"].as_str().unwrap().to_owned();
            app.part::<A2a>()
                .push_configs
                .lock()
                .await
                .insert(id, configs);
            let task = a2a_dispatch_send(&app, task, FORMAT_SEMANTIC_FRAME).await;
            assert_eq!(task["status"]["state"], TS_FAILED);
            let frame = &task["status"]["message"]["parts"][0]["data"];
            assert_eq!(frame["s"], "err");
            assert!(frame["r"].as_str().unwrap().starts_with(why), "{frame}");
        }
        let told = told.lock().unwrap();
        let states: Vec<_> = told
            .iter()
            .map(|(_, _, task)| &task["status"]["state"])
            .collect();
        assert_eq!(states, [TS_WORKING, TS_FAILED].repeat(3));
        assert_eq!(
            (told[0].0.as_str(), told[0].1.as_str()),
            ("/hook", "Bearer tok")
        );
        let shown = &told[0].2["history"][0]["parts"][0]["text"];
        assert!(!shown.as_str().unwrap().contains("hunter2"), "{shown}");
    }

    #[tokio::test]
    async fn a_stream_shows_the_working_task_then_the_finished_one() {
        let (port, _) = server(200, chat_reply()).await;
        let body = json!({"id": 1, "method": "message/stream", "params": {"message": {"parts": [{"text": "hi"}]}}});
        let (_, text) = post(&on_port(port, &[]), "/a2a", &body.to_string()).await;
        let states: Vec<Value> = text
            .split_terminator("\n\n")
            .map(|event| serde_json::from_str::<Value>(&event["data: ".len()..]).unwrap())
            .map(|event| event["result"]["task"]["status"]["state"].clone())
            .collect();
        assert_eq!(states, [TS_WORKING, TS_COMPLETED]);
    }

    #[tokio::test]
    async fn the_chat_route_hears_what_the_caller_may_not_do() {
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let keep = heard.clone();
        let answers = Router::new().fallback(move |request: Request| async move {
            let without = request.headers().get("mios-without").cloned();
            keep.lock().unwrap().push(without);
            Json(chat_reply())
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = on_port(listener.local_addr().unwrap().port(), &[]);
        tokio::spawn(async move { axum::serve(listener, answers).await });
        for method in ["message/send", "message/stream"] {
            for without in [None, Some("desktop")] {
                let body = json!({"id": 1, "method": method, "params": {"message": {"parts": [{"text": "hi"}]}}});
                ctx::scope(async {
                    without.map(|without| ctx::set(Without(without.into())));
                    post(&app, "/a2a", &body.to_string()).await;
                })
                .await;
                let got = heard.lock().unwrap().drain(..).collect::<Vec<_>>();
                let want = without.map(header::HeaderValue::from_static);
                assert_eq!(got, [want], "{method} {without:?}");
            }
        }
    }

    /// The JSON-RPC replies of one `message/stream` call.
    async fn streamed(app: &Arc<App>, message: &Value) -> Vec<Value> {
        let body = json!({"id": 4, "method": "message/stream", "params": {"message": message}});
        let (status, kind, text) = call(app, Call::post("/a2a"), &body.to_string()).await;
        assert_eq!(
            (status, kind.as_str()),
            (200, "text/event-stream; charset=utf-8")
        );
        text.split_terminator("\n\n")
            .map(|event| serde_json::from_str(event.strip_prefix("data: ").unwrap()).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn only_enforcing_refuses_an_unsigned_or_forged_message() {
        let (port, seen) = server(200, chat_reply()).await;
        let forged = json!({"mios_principal": {"claims": {"agent": "rogue", "text_sha256": "00"}}});
        for (mode, metadata, refused) in [
            ("off", json!(null), None),
            ("verify", json!(null), None),
            ("verify", forged.clone(), None),
            (
                "enforce",
                json!(null),
                Some("signed principal required: absent"),
            ),
            (
                "enforce",
                forged,
                Some("signed principal required: text_digest_mismatch"),
            ),
        ] {
            let app = on_port(port, &[("MIOS_A2A_PRINCIPAL_MODE", mode)]);
            let message = json!({"parts": [{"text": "hi"}], "metadata": metadata});
            let events = streamed(&app, &message).await;
            let reply = jsonrpc_dispatch(&app, &send(message, json!(null))).await;
            match refused {
                None => {
                    assert_eq!(reply["result"]["task"]["status"]["state"], TS_COMPLETED);
                    assert_eq!(events.len(), 2, "{mode}");
                    let done = &events[1]["result"]["task"]["status"]["state"];
                    assert_eq!(done, TS_COMPLETED);
                }
                Some(why) => {
                    assert_eq!(reply["error"], json!({"code": -32600, "message": why}));
                    assert_eq!(events, [reply], "{mode}");
                    assert!(app.part::<A2a>().tasks.lock().await.is_empty());
                }
            }
        }
        assert_eq!(seen.lock().unwrap().len(), 6, "a refused message ran");
    }

    #[tokio::test]
    async fn a_signed_block_that_reading_changes_is_refused() {
        let (port, seen) = server(200, chat_reply()).await;
        let port = port.to_string();
        let (app, _dir) = with_key(&[
            ("MIOS_PORTS_AGENT_PIPE", &port),
            ("MIOS_A2A_PRINCIPAL_MODE", "enforce"),
        ]);
        let text = "hi \u{fffd}";
        let mut block = a2a_principal_metadata(&app, text, "peer", None).unwrap();
        block["claims"]["n"] = json!([null, 1e30, "\u{fffd}"]);
        let signed = principal::passport_sign(&app, "a2a_delegation", &block["claims"]);
        block["passport"] = signed.unwrap();
        let message = json!({"parts": [{"text": text}], "metadata": {"mios_principal": block}});
        let mut call = json!({"id": 1, "method": "SendMessage", "params": {"message": message}});
        // What nothing signs may hold anything.
        let sent = call
            .to_string()
            .replacen('{', "{\"\\ud800\":1,\"x\":\"\\ud800\",", 1);
        let why = "signed principal required: verify_error:a value cannot be read exactly";
        for (part, other) in [
            ("[null,", "[NaN,"),
            ("1e+30", "1000000000000000000000000000000"),
            (",\"\u{fffd}\"", ",\"\\ud800\""),
            ("hi \u{fffd}", "hi \\ud800"),
        ] {
            assert!(sent.contains(part), "{sent}");
            let altered = sent.replace(part, other);
            // A batch checks each message for itself.
            let (_, reply) = post(&app, "/a2a", &format!("[{altered},7,{sent}]")).await;
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply[0]["error"]["message"], why, "{other}");
            assert!(reply[1]["result"].is_object(), "{reply}");
        }
        call["method"] = "message/stream".into();
        let altered = call.to_string().replace("[null,", "[NaN,");
        let (_, events) = post(&app, "/a2a", &altered).await;
        assert!(events.contains(why), "{events}");
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn an_enforced_stream_serves_a_signed_principal_until_it_is_revoked() {
        let (port, seen) = server(200, chat_reply()).await;
        let port = port.to_string();
        let (app, _dir) = with_key(&[
            ("MIOS_PORTS_AGENT_PIPE", &port),
            ("MIOS_A2A_PRINCIPAL_MODE", "enforce"),
        ]);
        let signed = a2a_principal_metadata(&app, "hi", "peer", None).unwrap();
        let message = json!({"parts": [{"text": "hi"}], "metadata": {"mios_principal": signed}});
        assert_eq!(streamed(&app, &message).await.len(), 2);
        let mut altered = message.clone();
        altered["parts"][0]["text"] = json!("do more");
        let events = streamed(&app, &altered).await;
        let why = "signed principal required: text_digest_mismatch";
        assert_eq!(events[0]["error"], json!({"code": -32600, "message": why}));
        crl_persist_revoke(&app, &["agent-pipe".to_owned()]).unwrap();
        let events = streamed(&app, &message).await;
        let why = "signed principal required: revoked principal: agent-pipe";
        assert_eq!(
            events,
            [json!({"jsonrpc": "2.0", "id": 4, "error": {"code": -32600, "message": why}})]
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// An App whose own passport key exists, in a directory that must outlive it.
    fn with_key(more: &[(&str, &str)]) -> (Arc<App>, tempfile::TempDir) {
        use ed25519_dalek::pkcs8::EncodePrivateKey;
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("agent-pipe");
        std::fs::create_dir(&own).unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        std::fs::write(
            own.join("private.key"),
            key.to_pkcs8_pem(LineEnding::LF).unwrap(),
        )
        .unwrap();
        let public = key
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        std::fs::write(own.join("public.key"), public).unwrap();
        let crl = dir.path().join("crl.json");
        let mut env = vec![
            ("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap()),
            ("MIOS_CRL_PATH", crl.to_str().unwrap()),
        ];
        env.extend(more);
        (App::for_test("", &env), dir)
    }

    #[tokio::test]
    async fn a_revoked_id_stops_the_key_it_names_however_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, crl) = (dir.path().join("keys.json"), dir.path().join("crl.json"));
        std::fs::write(
            &keys,
            r#"{"text": {"id": "123456789012345678901234567890"}, "bare": {"id": 18446744073709551616}, "k1": {"id": "k1"}}"#,
        )
        .unwrap();
        let app = App::for_test(
            "",
            &[
                ("MIOS_AGENT_PIPE_BACKEND_KEY", "admin"),
                ("MIOS_CALLER_KEYS_PATH", keys.to_str().unwrap()),
                ("MIOS_CRL_PATH", crl.to_str().unwrap()),
            ],
        );
        for (key, body, id) in [
            (
                "text",
                r#"{"id": 123456789012345678901234567890}"#,
                "123456789012345678901234567890",
            ),
            (
                "bare",
                r#"{"kid": "18446744073709551616"}"#,
                "18446744073709551616",
            ),
            ("k1", r#"{"id": "\u001fk1"}"#, "k1"),
        ] {
            assert!(check_inbound_principal(&app, key).is_some(), "{key}");
            let revoke =
                Call::post("/v1/admin/keys/revoke").header("Authorization", "Bearer admin");
            let (status, _, text) = call(&app, revoke, body).await;
            assert_eq!(status, 200);
            assert!(text.contains(&format!(r#""revoked":["{id}"]"#)), "{text}");
            assert_eq!(check_inbound_principal(&app, key), None, "{key}");
        }
        // The same list written by hand with bare numbers.
        std::fs::write(&crl, r#"{"revoked": [123456789012345678901234567890]}"#).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&crl)
            .and_then(|file| file.set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
        assert_eq!(check_inbound_principal(&app, "text"), None);
        assert!(check_inbound_principal(&app, "bare").is_some());
    }

    #[tokio::test]
    async fn a_revoked_principal_is_refused_although_its_signature_is_good() {
        let (app, _dir) = with_key(&[("MIOS_AGENT_PIPE_BACKEND_KEY", "admin")]);
        let signed = ctx::scope(async {
            ctx::set(crate::context::grounding::ClientEnv(
                json!({"user_name": " ann "}),
            ));
            a2a_principal_metadata(&app, "hi", "peer", Some("c")).unwrap()
        })
        .await;
        assert_eq!(signed["claims"]["principal"], "ann");
        let message = json!({"parts": [{"text": "hi"}], "metadata": {"mios_principal": signed}});
        assert_eq!(a2a_verify_principal(&app, &message).0, Some(true));

        let revoke = |key: &str| Call::post("/v1/admin/keys/revoke").header("Authorization", key);
        let (status, _, text) = call(&app, revoke("Bearer wrong"), r#"{"principal":"ann"}"#).await;
        assert_eq!(
            (status, text.as_str()),
            (
                401,
                r#"{"error":{"message":"unauthorized","type":"invalid_request_error"}}"#
            )
        );
        assert_eq!(a2a_verify_principal(&app, &message).0, Some(true));
        let (status, _, text) = call(&app, revoke("Bearer admin"), "{}").await;
        assert_eq!(
            (status, text.as_str()),
            (
                400,
                r#"{"error":"missing key identifier (token|id|fingerprint|kid|principal)"}"#
            )
        );
        let body = r#"{"principal":"ann","note":NaN}"#; // Python's reader takes it
        let (_, _, text) = call(&app, revoke("Bearer admin"), body).await;
        assert_eq!(
            text,
            r#"{"object":"mios.crl.revoke","revoked":["ann"],"added":1,"crl_size":1}"#
        );
        let (verdict, reason, _) = a2a_verify_principal(&app, &message);
        assert_eq!(
            (verdict, reason.as_str()),
            (Some(false), "revoked principal: ann")
        );
        assert_eq!(post(&app, "/a2a/peers/reload", "").await.0, 401);
    }

    #[test]
    fn revocation_follows_the_key_that_signed() {
        let (app, dir) = with_key(&[]);
        let (own, peer) = (dir.path().join("agent-pipe"), dir.path().join("peer"));
        let key_dir = dir.path().to_str().unwrap();
        let [sender, five] = ["peer", "5"].map(|name| {
            let theirs = dir.path().join(name);
            std::fs::create_dir(&theirs).unwrap();
            for file in ["private.key", "public.key"] {
                std::fs::copy(own.join(file), theirs.join(file)).unwrap();
            }
            let env = [
                ("MIOS_PASSPORT_KEY_DIR", key_dir),
                ("MIOS_PASSPORT_AGENT_NAME", name),
            ];
            App::for_test("", &env)
        });
        let check = |signed: &Value| {
            let message =
                json!({"parts": [{"text": "hi"}], "metadata": {"mios_principal": signed}});
            let (verdict, reason, _) = a2a_verify_principal(&app, &message);
            (verdict, reason)
        };
        let ok = (Some(true), "ok".to_owned());
        let refused = |why: &str| (Some(false), why.to_owned());
        let revoke = |id: &str| crl_persist_revoke(&app, &[id.to_owned()]).unwrap();

        let from_peer = principal::build_metadata(&sender, "ann", "p", None, "hi");
        let from_us = principal::build_metadata(&app, "ann", "p", None, "hi");
        let mut false_kid = from_peer.clone();
        false_kid["passport"]["kid"] = json!("agent-pipe-v1");
        for signed in [&from_peer, &from_us, &false_kid] {
            assert_eq!(check(signed), ok);
        }

        // Properly signed by the peer, but naming another agent, or none.
        let claiming = |signer, agent: Value| {
            let mut claims = from_peer["claims"].clone();
            claims["agent"] = agent;
            let passport = principal::passport_sign(signer, "a2a_delegation", &claims);
            json!({"claims": claims, "passport": passport})
        };
        let other = claiming(&sender, json!("agent-pipe"));
        let nobody = claiming(&sender, json!(null));
        assert_eq!(check(&other), refused("agent_mismatch"));
        assert_eq!(check(&nobody), refused("agent_mismatch"));
        assert_eq!(
            check(&claiming(&five, json!(5))),
            ok,
            "names compare as text"
        );

        // The key id on file decides, whatever the envelope says.
        revoke("peer-v1");
        for signed in [&from_peer, &false_kid] {
            assert_eq!(check(signed), refused("revoked principal: peer-v1"));
        }
        std::fs::write(peer.join("kid"), "peer-v2\n").unwrap();
        assert_eq!(check(&from_peer), ok);
        revoke("peer-v2");
        assert_eq!(check(&from_peer), refused("revoked principal: peer-v2"));
        revoke("peer");
        assert_eq!(check(&from_peer), refused("revoked principal: peer"));
        assert_eq!(check(&other), refused("agent_mismatch"));

        // A revoked id in the envelope alone does not lock out another sender.
        let mut framed = from_us.clone();
        framed["passport"]["kid"] = json!("peer-v1");
        assert_eq!(check(&framed), ok);
    }

    #[tokio::test]
    async fn the_public_key_is_served_as_pem() {
        let (app, _dir) = with_key(&[]);
        assert_eq!(
            get(&app, "/passport/public-key").await.1,
            r#"{"agent":"agent-pipe","alg":"ed25519","public_key_pem":"-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=\n-----END PUBLIC KEY-----\n"}"#
        );
        assert_eq!(
            get(&app, "/passport/public-key?agent=nobody").await,
            (404, r#"{"error":"no public key for nobody"}"#.to_owned())
        );
        assert_eq!(
            get(&app, "/passport/public-key?agent=%1Cagent-pipe+")
                .await
                .0,
            200
        );
    }

    #[tokio::test]
    async fn the_card_is_signed_and_feeds_the_manifest() {
        let (app, _dir) = with_key(&[
            ("MIOS_PORTS_AGENT_PIPE", "8700"),
            ("MIOS_PORTS_MCP", "8765"),
            ("MIOS_API_REQUIRE_AUTH", "1"),
        ]);
        let card = build_agent_card(&app);
        assert_eq!(card["name"], "MiOS AI");
        assert_eq!(
            card["supportedInterfaces"][0]["url"],
            "http://localhost:8700/a2a"
        );
        assert_eq!(card["security"], json!([{"bearer": []}]));
        assert_eq!(
            card["securitySchemes"]["bearer"]["httpAuthSecurityScheme"]["scheme"],
            "bearer"
        );
        let signature = card["signatures"][0].as_object().unwrap();
        assert_eq!(
            signature.keys().collect::<Vec<_>>(),
            ["protected", "signature"]
        );
        let served: Value =
            serde_json::from_str(&get(&app, "/.well-known/agent.json").await.1).unwrap();
        assert_eq!(served, card);
        let (status, text) = get(&app, "/v1/agntcy/manifest").await;
        assert_eq!(status, 200, "{text}");
        let manifest: Value = serde_json::from_str(&text).unwrap();
        let protocols: Vec<_> = manifest["protocols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["name"])
            .collect();
        assert_eq!(protocols, ["A2A", "MCP", "OpenAI"]);
    }

    #[tokio::test]
    async fn the_skill_directory_lists_what_the_person_may_use() {
        let app = App::for_test("[recipes.disk]\ndescription = 'df'", &[]);
        let (_, text) = get(&app, "/a2a/skills").await;
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (&reply["object"], &reply["ceiling"]),
            (&json!("mios.a2a.skill_directory"), &json!("interactive"))
        );
        let skills = reply["skills"].as_array().unwrap();
        assert_eq!(reply["count"], skills.len());
        assert!(
            skills
                .iter()
                .any(|skill| skill["id"] == "mios_recipe__disk"),
            "{text}"
        );
    }
}
