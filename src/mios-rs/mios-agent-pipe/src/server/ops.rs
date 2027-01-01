// AI-hint: The routes server.py defines itself: CephFS and LoRA state, AST diff and review, verdict drift, the agent directory, kernel pressure, retrieval, webhooks and the event stream; plus load shedding.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/psi.rs, src/mios-rs/mios-agent-pipe/src/events.rs, src/mios-rs/mios-agent-pipe/src/manifest_rag.rs
use crate::{
    access::authn,
    app::{App, Part},
    ast_diff::{self, TwoPeerReviewGate},
    auth, db,
    dbwrite::{self, Create},
    error,
    events::AgentEventHub,
    federation::{a2a, a2a_client::A2aPeers},
    http, info,
    kernel::{
        config::{cfg_bool, cfg_num, env_str, toml_section, Config},
        outbound,
    },
    manifest_rag::{self, ManifestRag, Retrieved, Tuning},
    observability::{drift_monitor, session_events},
    psi::{self, PsiSampler},
    py,
    routing::{
        agentreg::{AgentRegistry, Registry},
        jsonsalvage::loads_lenient,
        reflect,
    },
    schemas::wire::{AgentDirectoryEntry, AgentDirectoryResponse, LoraLoadRequest},
    server::{run::is_websocket, settings::Settings},
    webhook::{Ingested, WebhookReceiver},
};
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{rejection::WebSocketUpgradeRejection, Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, Request, State,
    },
    http::{header, request::Parts, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

fn reply(status: u16, body: Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(body)).into_response()
}

fn refuse(status: u16, why: &str) -> Response {
    reply(status, json!({ "error": why }))
}

/// `{**first, **more}`
fn merged(first: Value, more: Value) -> Value {
    match (first, more) {
        (Value::Object(mut first), Value::Object(more)) => {
            first.extend(more);
            Value::Object(first)
        }
        (first, _) => first,
    }
}

// Load shedding

/// Refuses requests under critical kernel pressure, except health, discovery and other open paths.
/// Layer: `axum::middleware::from_fn_with_state(app, psi_shed_load_mw)`, outside `host_guard_mw`.
pub fn psi_shed_load_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move {
        let sampler = app.part::<PsiSampler>();
        if !is_websocket(request.headers())
            && sampler.is_critical()
            && !stays_open(request.uri().path(), app.part::<Settings>().auth_open_paths)
        {
            return shed(
                psi::throttle_status(&app),
                sampler.get_shed_reason(),
                sampler.get_metrics_dict(),
            );
        }
        next.run(request).await
    })
}

fn stays_open(path: &str, open_paths: &[&str]) -> bool {
    open_paths.contains(&path)
        || [
            "/v1/system/",
            "/v1/cluster/health",
            "/health",
            "/.well-known/",
        ]
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn shed(status: Result<i64, String>, reason: Option<String>, metrics: Value) -> Response {
    let status: u16 = match status {
        Ok(503) => 503,
        _ => 429,
    };
    let reason = reason
        .filter(|why| !why.is_empty())
        .unwrap_or_else(|| "Linux PSI critical pressure stall".into());
    let body = json!({"error": {
        "message": format!("Request throttled due to system saturation: {reason}"),
        "type": "pressure_stall_shed",
        "code": status,
        "psi": metrics,
    }});
    ([(header::RETRY_AFTER, "2")], reply(status, body)).into_response()
}

async fn system_psi(State(app): State<Arc<App>>) -> Response {
    reply(200, app.part::<PsiSampler>().get_metrics_dict())
}

// CephFS

fn ceph_probe_timeout(app: &App) -> f64 {
    py::float(&env_str(app, "MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S", "5").into())
        .filter(|seconds| *seconds > 0.0)
        .unwrap_or(5.0)
}

/// What `ceph <args>` prints, as JSON; None when it exits with an error.
async fn ceph_json(app: &App, args: &[&str]) -> Result<Option<Value>, String> {
    let child = tokio::process::Command::new("ceph")
        .args(args)
        .envs(app.env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run ceph: {e}"))?;
    let limit = Duration::try_from_secs_f64(ceph_probe_timeout(app)).unwrap_or(Duration::MAX);
    let done = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| "ceph did not answer in time")?
        .map_err(|e| e.to_string())?;
    if !done.status.success() {
        return Ok(None);
    }
    let answer = py::loads(&String::from_utf8_lossy(&done.stdout))
        .map_err(|e| format!("ceph did not print JSON: {e}"))?;
    Ok(Some(answer).filter(|answer| !answer.is_null()))
}

fn cephfs_enabled(app: &App) -> bool {
    // Untrimmed, unlike `is_on`: the sandbox reads it the same way.
    let set = env_str(app, "MIOS_STORAGE_CEPHFS_ENABLE", "false").to_lowercase();
    matches!(set.as_str(), "1" | "true" | "yes" | "on")
}

async fn cephfs_users(State(app): State<Arc<App>>) -> Response {
    if !cephfs_enabled(&app) {
        return reply(200, json!({"enabled": false}));
    }
    let group = format!(
        "{}-users",
        env_str(&app, "MIOS_STORAGE_CEPHFS_TENANT_ID", "mios")
    );
    let fs_name = env_str(&app, "MIOS_STORAGE_CEPHFS_FS_NAME", "cephfs");
    let keyrings = PathBuf::from(env_str(
        &app,
        "MIOS_STORAGE_CEPHFS_KEYRING_DIR",
        "/etc/ceph/keyring.d",
    ));
    let mut users = Vec::new();
    if let Ok(mut names) = tokio::fs::read_dir(&keyrings).await {
        while let Ok(Some(entry)) = names.next_entry().await {
            let name = entry.file_name();
            let Some(uid) = name.to_str().and_then(|name| name.strip_prefix("client.")) else {
                continue;
            };
            let Some(number) = uid
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| uid.parse::<u64>().ok())
                .flatten()
            else {
                continue;
            };
            let volume = format!("{uid}-home");
            let found = ceph_json(
                &app,
                &[
                    "fs",
                    "subvolume",
                    "info",
                    &fs_name,
                    &volume,
                    "--group_name",
                    &group,
                    "--format",
                    "json",
                ],
            )
            .await
            .ok()
            .flatten();
            users.push(json!({
                "uid": number,
                // False for a link to nowhere.
                "keyring_present": tokio::fs::try_exists(entry.path()).await.unwrap_or(false),
                "subvolume_exists": found.is_some(),
                "subvolume_path": found
                    .and_then(|info| info.get("path").cloned())
                    .unwrap_or_else(|| "".into()),
            }));
        }
    }
    reply(200, users.into())
}

async fn cephfs_health(State(app): State<Arc<App>>) -> Response {
    if !cephfs_enabled(&app) {
        return reply(200, json!({"enabled": false}));
    }
    let health = match ceph_json(&app, &["health", "--format", "json"]).await {
        Ok(answer) => answer.unwrap_or_else(|| json!({"status": "UNKNOWN"})),
        Err(why) => {
            crate::warning!("CephFS health probe failed: {why}");
            json!({"status": "UNAVAILABLE", "error": "CephFS health probe unavailable"})
        }
    };
    let df = ceph_json(&app, &["df", "--format", "json"])
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| json!({}));
    reply(200, json!({"health": health, "df": df}))
}

// LoRA adapters of the heavy lane

fn single_heavy_engine(app: &App) -> bool {
    env_str(app, "MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE", "dual") == "single"
}

async fn lora_load(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    let wanted = match LoraLoadRequest::from_body(&headers, &body) {
        Ok(wanted) => wanted,
        Err(refusal) => return refusal,
    };
    if !single_heavy_engine(&app) {
        return refuse(
            400,
            "LoRA loading is only supported when heavy_engine_mode is 'single'",
        );
    }
    if wanted.lora_name.is_empty() || wanted.lora_path.is_empty() {
        return refuse(400, "lora_name and lora_path are required");
    }
    if wanted.is_altered(&body) {
        error!("Failed to load LoRA adapter on heavy backend: its name is no valid text");
        return refuse(500, "Failed to load LoRA adapter");
    }
    let request = http::post(
        format!(
            "{}/load_lora_adapter",
            app.part::<Config>().tool_backend_heavy
        ),
        &json!({"lora_name": wanted.lora_name, "lora_path": wanted.lora_path}),
    );
    relay(request.timeout(30.0)).await.unwrap_or_else(|why| {
        error!("Failed to load LoRA adapter on heavy backend: {why}");
        refuse(500, "Failed to load LoRA adapter")
    })
}

/// The backend's own answer: status, content type and body.
async fn relay(request: http::Request) -> Result<Response, String> {
    let answer = request.send().await.map_err(|e| e.to_string())?;
    let mut response = Response::builder().status(answer.status);
    if let Some(kind) = answer.header("content-type") {
        let unnamed = kind.starts_with("text/") && !kind.to_lowercase().contains("charset=");
        let charset = if unnamed { "; charset=utf-8" } else { "" };
        response = response.header(header::CONTENT_TYPE, format!("{kind}{charset}"));
    }
    let body = answer.bytes().await.map_err(|e| e.to_string())?;
    response.body(Body::from(body)).map_err(|e| e.to_string())
}

async fn lora_list(State(app): State<Arc<App>>) -> Response {
    if !single_heavy_engine(&app) {
        return reply(200, json!({"adapters": [], "enabled": false}));
    }
    let adapters = heavy_adapters(&app).await.unwrap_or_else(|why| {
        error!("Failed to list LoRA adapters on heavy backend: {why}");
        Vec::new()
    });
    reply(200, json!({"adapters": adapters, "enabled": true}))
}

async fn heavy_adapters(app: &App) -> Result<Vec<Value>, String> {
    let url = format!("{}/models", app.part::<Config>().tool_backend_heavy);
    let answer = http::get(url)
        .timeout(5.0)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if answer.status != 200 {
        return Ok(Vec::new());
    }
    let models = answer.json().await.map_err(|e| e.to_string())?;
    let models = models.as_object().ok_or("the answer is not an object")?;
    let listed = match models.get("data") {
        Some(Value::Array(listed)) => listed.as_slice(),
        Some(other) if py::truthy(other) => return Err("`data` is not a list".into()),
        _ => &[],
    };
    let mut adapters = Vec::new();
    for item in listed {
        let item = item.as_object().ok_or("a model is not an object")?;
        let set = |key: &str| item.get(key).filter(|value| py::truthy(value));
        if let Some(parent) = set("parent").or_else(|| set("root")) {
            adapters.push(json!({"id": item.get("id"), "parent": parent}));
        }
    }
    Ok(adapters)
}

// AST diff and review

/// A text field, "" when absent; another type is an error.
fn text_field(body: &Map<String, Value>, key: &str, default: &str) -> Result<String, String> {
    match body.get(key) {
        None => Ok(default.to_owned()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("`{key}` is not a string")),
    }
}

fn object(body: &[u8]) -> Result<Map<String, Value>, String> {
    match py::loads_bytes(body)? {
        Value::Object(body) => Ok(body),
        _ => Err("a JSON object is required".into()),
    }
}

/// Parsing and comparing large sources takes too long for the async threads.
async fn compute<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

async fn ast_diff_endpoint(body: Bytes) -> Response {
    let work = move || {
        let body = object(&body)?;
        ast_diff::compute_ast_diff(
            &text_field(&body, "original", "")?,
            &text_field(&body, "modified", "")?,
            &text_field(&body, "language", "python")?,
        )
    };
    match compute(work).await {
        Ok(result) => reply(200, result),
        Err(why) => {
            crate::warning!("AST diff request failed: {why}");
            refuse(400, "Invalid AST diff request")
        }
    }
}

async fn ast_review_endpoint(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let gate = app.part::<TwoPeerReviewGate>();
    match compute(move || review(&gate, &object(&body)?)).await {
        Ok(answer) => answer,
        Err(why) => {
            crate::warning!("AST review request failed: {why}");
            refuse(400, "Invalid AST review request")
        }
    }
}

fn review(gate: &TwoPeerReviewGate, body: &Map<String, Value>) -> Result<Response, String> {
    let text = |key: &str| text_field(body, key, "");
    // Ids, titles and comments keep the type they came with.
    let any = |key: &str| body.get(key).cloned().unwrap_or_else(|| "".into());
    let action = body.get("action").map_or_else(|| "create".into(), py::str);
    let record = match action.as_str() {
        "create" => gate.create_review(
            &text("original")?,
            &text("modified")?,
            &text_field(body, "language", "python")?,
            any("title"),
            any("patch_id"),
        )?,
        "vote" => gate.submit_vote(
            &any("review_id"),
            &text("role")?,
            &text("decision")?,
            any("comment"),
        )?,
        "status" => gate.get_review(&any("review_id"))?,
        other => return Ok(refuse(400, &format!("Unknown action: {other}"))),
    };
    Ok(reply(200, record))
}

// Verdict drift

const DRIFT_AXES: [&str; 2] = ["verdict", "intent"];

/// A value the database gives as an object or as its JSON text; `{}` for anything else.
fn as_dict(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => serde_json::from_str(text)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Some(dict @ Value::Object(_)) => dict.clone(),
        _ => json!({}),
    }
}

/// The non-empty labels the verdict rows carry for one axis; none for an unknown axis.
fn drift_labels(rows: &[Value], axis: &str) -> Vec<String> {
    rows.iter()
        .map(|row| match axis {
            "verdict" => py::str_or_empty(&row["kind"]),
            "intent" => py::str_or_empty(&as_dict(row.get("payload"))["refine_intent"]),
            _ => String::new(),
        })
        .filter(|label| !label.is_empty())
        .collect()
}

/// The stored reference distribution of one axis; `{}` when there is none or the database failed.
async fn drift_baseline(app: &Arc<App>, axis: &str) -> Value {
    let sql = format!(
        "SELECT dist FROM drift_snapshot WHERE axis = '{axis}' \
         AND kind = 'baseline' ORDER BY ts DESC LIMIT 1;"
    );
    let answer = db::read(
        app,
        &sql,
        Some(
            "SELECT dist FROM drift_snapshot WHERE axis = %(axis)s \
             AND kind = 'baseline' ORDER BY ts DESC LIMIT 1",
        ),
        &json!({ "axis": axis }),
    )
    .await
    .unwrap_or_default();
    let last = answer.as_array().and_then(|answers| answers.last());
    as_dict(last.and_then(|last| last["result"][0].get("dist")))
}

fn drift_snapshot(app: &Arc<App>, axis: &str, dist: &Value, samples: usize, kind: &str) {
    dbwrite::db_write(
        app,
        "drift_snapshot",
        &json!({
            "kind": kind,
            "axis": axis,
            "dist": dist,
            "samples": samples,
            "source": "mios-agent-pipe-drift",
        }),
        Create {
            now_fields: &["ts"],
            ..Create::default()
        },
    );
}

async fn drift(State(app): State<Arc<App>>) -> Response {
    let config = app.part::<Config>();
    if !config.drift_monitor_enabled {
        return reply(
            200,
            json!({"enabled": false, "axes": {}, "alerting": false}),
        );
    }
    let rows = reflect::recent_satisfaction_verdicts(&app, config.drift_monitor_window).await;
    let mut axes = config.drift_monitor_axes.clone();
    if axes.is_empty() {
        axes = DRIFT_AXES.map(str::to_owned).to_vec();
    }
    let (mut baseline, mut live, mut counts) = (Map::new(), Map::new(), Map::new());
    let mut seeded = Vec::new();
    for axis in axes {
        let labels = drift_labels(&rows, &axis);
        let window = drift_monitor::histogram(&labels);
        let mut base = drift_baseline(&app, &axis).await;
        if !py::truthy(&base) && py::truthy(&window) {
            // A window compared with itself scores 0, so a new baseline starts the alarm quiet.
            drift_snapshot(&app, &axis, &window, labels.len(), "baseline");
            seeded.push(axis.clone());
            base = window.clone();
        } else if py::truthy(&window) {
            drift_snapshot(&app, &axis, &window, labels.len(), "sample");
        }
        live.insert(axis.clone(), window);
        counts.insert(axis.clone(), labels.len().into());
        baseline.insert(axis, base);
    }
    let counts = Value::Object(counts);
    let report = drift_monitor::compare(
        &baseline.into(),
        &live.into(),
        config.drift_monitor_threshold,
        config.drift_monitor_min_samples,
        &counts,
    );
    if drift_monitor::is_alerting(&report) {
        session_events::emit_session_event(&app, drift_alert(&report), None);
    }
    let head = json!({
        "enabled": true,
        "seeded": seeded,
        "window": config.drift_monitor_window,
        "samples": counts,
    });
    reply(200, merged(head, report))
}

fn drift_alert(report: &Value) -> Value {
    let number = |key: &str| report[key].as_f64().unwrap_or_default();
    json!({
        "kind": "drift_alert",
        "summary": format!(
            "verdict-distribution drift on '{}': JSD {:.3} >= {:.3}",
            py::str(&report["max_axis"]),
            number("max_divergence"),
            number("threshold"),
        ),
        "payload": report,
        "source": "mios-agent-pipe-drift",
    })
}

// Agent directory

/// `str(request.base_url).rstrip("/")`
pub(super) fn base_url(conn: &Parts) -> String {
    let scope = auth::scope(conn);
    let named = conn
        .headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| super::run::is_host(host))
        .map(str::to_owned);
    let host = named.or_else(|| {
        let server = scope.server?;
        let usual = if scope.scheme == "https" { 443 } else { 80 };
        Some(match (server.port() == usual, server.is_ipv6()) {
            (true, true) => format!("[{}]", server.ip()),
            (true, false) => server.ip().to_string(),
            _ => server.to_string(),
        })
    });
    host.map_or_else(String::new, |host| format!("{}://{host}", scope.scheme))
}

async fn agents_directory(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, _) = request.into_parts();
    let card = a2a::build_agent_card(&app);
    let named = |value: &Value| py::truthy(value).then(|| py::str(value));
    let author = named(&card["provider"]["organization"])
        .unwrap_or_else(|| env_str(&app, "MIOS_A2A_AGENT_NAME", "MiOS"));
    let version =
        named(&card["version"]).unwrap_or_else(|| app.part::<Settings>().app_version.to_owned());
    let registry = app.part::<AgentRegistry>().all();
    let peers = app.part::<A2aPeers>();
    let cardless = |peer: &str| {
        let table = peers.lock();
        table
            .peers
            .get(peer)
            .is_some_and(|state| py::truthy(&state["card"]["_cardless"]))
    };
    Json(directory(
        &registry,
        &author,
        &version,
        &base_url(&conn),
        cardless,
    ))
    .into_response()
}

fn directory(
    registry: &Registry,
    author: &str,
    version: &str,
    base: &str,
    cardless: impl Fn(&str) -> bool,
) -> AgentDirectoryResponse {
    let node_card = format!("{base}/.well-known/agent-card.json");
    let mut data: Vec<_> = registry
        .iter()
        .map(|(name, cfg)| {
            // `str(cfg.get(key, default))`
            let text =
                |key: &str, default: &str| cfg.get(key).map_or_else(|| default.to_owned(), py::str);
            let kind = text("kind", "");
            let endpoint = text("endpoint", "");
            let endpoint = endpoint.trim_end_matches('/');
            let remote = !endpoint.is_empty()
                && matches!(
                    kind.to_lowercase().as_str(),
                    "remote-http" | "a2a" | "edge" | "node" | "mobile"
                );
            let peer = cfg.get("a2a_peer_id").and_then(Value::as_str);
            AgentDirectoryEntry {
                author: author.to_owned(),
                name: name.clone(),
                version: version.to_owned(),
                role: text("role", "general"),
                capabilities: match cfg.get("strengths") {
                    Some(Value::Array(all)) => all.iter().map(py::str).collect(),
                    Some(one) if py::truthy(one) => vec![py::str(one)],
                    _ => Vec::new(),
                },
                card: match remote {
                    false => node_card.clone(),
                    true if peer.is_some_and(&cardless) => format!("{endpoint}/v1/models"),
                    true => format!("{endpoint}/.well-known/agent-card.json"),
                },
                a2a: format!("{}/a2a", if remote { endpoint } else { base }),
                kind,
            }
        })
        .collect();
    data.sort_by(|a, b| a.name.cmp(&b.name));
    AgentDirectoryResponse {
        object: "list",
        provider: json!({ "organization": author }),
        version: version.to_owned(),
        count: data.len(),
        card: node_card,
        data,
    }
}

// Manifest retrieval

fn orchestration(app: &App) -> Value {
    toml_section(app, "orchestration")
}

/// `value` as "vector" or "manifest".
fn strategy(value: &Value) -> Option<&'static str> {
    let name = py::strip(&py::str(value)).to_lowercase();
    ["vector", "manifest"]
        .into_iter()
        .find(|known| *known == name)
}

/// How to search for a question of this class: "vector" or "manifest".
fn retrieval_strategy(table: &Value, query_class: Option<&str>) -> &'static str {
    let usual = &table["retrieval_strategy_default"];
    let usual = strategy(usual).unwrap_or("vector");
    query_class
        .and_then(|class| table["retrieval_strategy_by_query_class"].get(py::strip(class)))
        .map_or(usual, |chosen| strategy(chosen).unwrap_or("vector"))
}

fn manifest_retrieval_enabled(app: &App, orchestration: &Value, knowledge: &Value) -> bool {
    cfg_bool(
        app,
        orchestration,
        "MIOS_AGENTS_ORCHESTRATION_MANIFEST_RETRIEVAL_ENABLE",
        "manifest_retrieval_enable",
        false,
    ) && cfg_bool(
        app,
        knowledge,
        "MIOS_KNOWLEDGE_MANIFEST_ENABLE",
        "manifest_enable",
        true,
    )
}

/// Ask the planner model for one field of a JSON object.
async fn ask_planner(
    app: &Arc<App>,
    instructions: &str,
    question: Value,
    schema_name: &str,
    (field, kind): (&str, Value),
    max_tokens: i64,
) -> Result<Value, &'static str> {
    let config = app.part::<Config>();
    if config.planner_model.is_empty() || config.planner_endpoint.is_empty() {
        return Err("no model is set");
    }
    let body = json!({
        "model": config.planner_model,
        "messages": [
            {"role": "system", "content": instructions},
            {"role": "user", "content": py::dumps_utf8(&question)},
        ],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": schema_name, "strict": true,
            "schema": {"type": "object", "properties": {field: kind},
                       "required": [field], "additionalProperties": false}}},
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "stream": false,
    });
    let url = format!("{}/v1/chat/completions", config.planner_endpoint);
    let limit = config.planner_timeout_s as f64;
    let reply = outbound::post_json(app, &url, &body, Vec::new(), limit).await;
    let reply = reply.map_err(|_| "the model did not answer")?;
    if reply.status != 200 {
        return Err("the model refused");
    }
    let reply = reply.json().await.map_err(|_| "the answer is not JSON")?;
    let text = reply["choices"][0]["message"]["content"].as_str();
    let mut found = text
        .and_then(loads_lenient)
        .ok_or("the answer holds no object")?;
    Ok(found[field].take())
}

/// The configured class whose description fits the question best, as the model reads it.
async fn classify_retrieval_query(app: &Arc<App>, table: &Value, query: &str) -> Option<String> {
    let mapping = table["retrieval_strategy_by_query_class"].as_object()?;
    let mut classes: Vec<&str> = mapping.keys().map(String::as_str).collect();
    classes.retain(|class| !py::strip(class).is_empty());
    classes.sort_unstable();
    if classes.is_empty() {
        return None;
    }
    let descriptions = &table["retrieval_query_class_descriptions"];
    let choices: Map<String, Value> = classes
        .iter()
        .map(|class| {
            let text = descriptions.get(class).map(py::str_or_empty);
            let text = text.filter(|text| !text.is_empty());
            (
                (*class).into(),
                text.unwrap_or_else(|| (*class).into()).into(),
            )
        })
        .collect();
    let mut labels = classes.clone();
    labels.push("default");
    let answer = ask_planner(
        app,
        "Classify the information need by meaning, not by matching words. \
         Choose a configured query class only when its description fits; \
         otherwise choose default. Return only the class label.",
        json!({"query": query, "query_classes": choices}),
        "retrieval_query_class",
        ("query_class", json!({"type": "string", "enum": labels})),
        cfg_num(
            app,
            table,
            "MIOS_AGENTS_ORCHESTRATION_RETRIEVAL_CLASSIFY_MAX_TOKENS",
            "retrieval_classify_max_tokens",
            40,
        ),
    );
    match answer.await {
        Ok(answer) => answer
            .as_str()
            .filter(|class| classes.contains(class))
            .map(Into::into),
        Err(why) => {
            info!("retrieval query classification unavailable; using vector: {why}");
            None
        }
    }
}

/// The ids of the `(id, summary)` branches the model finds relevant, each once, in its order; never none.
pub async fn select_branches(
    app: &Arc<App>,
    query: &str,
    branches: &[(String, String)],
) -> Result<Vec<String>, &'static str> {
    let ids: Vec<&str> = branches.iter().map(|(id, _)| id.as_str()).collect();
    let row = |(id, summary): &(String, String)| json!({"id": id, "summary": summary});
    let children: Vec<Value> = branches.iter().map(row).collect();
    let answer = ask_planner(
        app,
        "Choose the child document-tree branches that are relevant to the query. \
         Use only the supplied child summaries; select up to the configured beam \
         width, and return at least one child when uncertain. Do not answer the query.",
        json!({"query": query, "children": children}),
        "manifest_branch_selection",
        (
            "selected_ids",
            json!({"type": "array", "items": {"type": "string", "enum": ids}, "minItems": 1}),
        ),
        cfg_num(
            app,
            &orchestration(app),
            "MIOS_AGENTS_ORCHESTRATION_MANIFEST_SELECT_MAX_TOKENS",
            "manifest_select_max_tokens",
            160,
        ),
    );
    let answer = answer.await?;
    let mut chosen: Vec<String> = Vec::new();
    for id in answer
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if ids.contains(&id) && !chosen.iter().any(|have| have == id) {
            chosen.push(id.into());
        }
    }
    if chosen.is_empty() {
        return Err("the model chose no branch there is");
    }
    Ok(chosen)
}

struct Loaded {
    at: Instant,
    root: PathBuf,
    rag: ManifestRag,
}

/// The tree read from disk last.
#[derive(Default)]
struct ManifestTree(Mutex<Option<Loaded>>);

impl Part for ManifestTree {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

fn manifest_tuning(app: &App, table: &Value) -> Tuning {
    let usual = Tuning::default();
    Tuning {
        top_k: cfg_num(
            app,
            table,
            "MIOS_KNOWLEDGE_MANIFEST_TOP_K",
            "manifest_top_k",
            usual.top_k,
        ),
        beam_width: cfg_num(
            app,
            table,
            "MIOS_KNOWLEDGE_MANIFEST_BEAM_WIDTH",
            "manifest_beam_width",
            usual.beam_width,
        ),
        max_depth: cfg_num(
            app,
            table,
            "MIOS_KNOWLEDGE_MANIFEST_MAX_DEPTH",
            "manifest_max_depth",
            usual.max_depth,
        ),
        min_score: cfg_num(
            app,
            table,
            "MIOS_KNOWLEDGE_MANIFEST_MIN_SCORE",
            "manifest_min_score",
            usual.min_score,
        ),
    }
}

/// The tree on disk with this request's tuning, at most `manifest_cache_s` old unless it must be `fresh`.
async fn manifest_tree(
    app: &Arc<App>,
    table: &Value,
    tuning: Tuning,
    fresh: bool,
) -> Result<ManifestRag, Response> {
    let root = [
        env_str(app, "MIOS_KNOWLEDGE_MANIFEST_ROOT", ""),
        py::str_or_empty(&table["manifest_root"]),
    ]
    .into_iter()
    .find(|root| !root.is_empty())
    .map_or_else(|| "/var/lib/mios/ai/manifest".into(), PathBuf::from);
    let ttl: f64 = cfg_num(
        app,
        table,
        "MIOS_KNOWLEDGE_MANIFEST_CACHE_S",
        "manifest_cache_s",
        300.0,
    );
    let tree = app.part::<ManifestTree>();
    tokio::task::spawn_blocking(move || {
        let mut held = tree.0.lock().unwrap_or_else(PoisonError::into_inner);
        let usable = held
            .as_ref()
            .filter(|have| !fresh && have.root == root && have.at.elapsed().as_secs_f64() < ttl);
        let mut rag = match usable {
            Some(have) => have.rag.clone(),
            None => {
                let rag = manifest_rag::load_manifest_tree(&root);
                *held = Some(Loaded {
                    at: Instant::now(),
                    root,
                    rag: rag.clone(),
                });
                rag
            }
        };
        rag.tuning = tuning;
        rag
    })
    .await
    .map_err(|why| {
        error!("the manifest tree could not be read: {why}");
        refuse(500, "the manifest tree could not be read")
    })
}

/// `min(50, max(1, int(asked or usual)))`; None when it is not a number.
fn top_k(asked: Option<&Value>, usual: i64) -> Option<i64> {
    let wanted = match asked.filter(|asked| py::truthy(asked)) {
        Some(asked) => py::int(asked)?,
        None => usual,
    };
    Some(wanted.clamp(1, 50))
}

/// The body of a search. A number that a `Value` cannot hold (NaN, 300 digits) is there as its text, so that it is read,
/// refused or stored as what was sent; where only text counts it stays no text.
fn search_body(body: &[u8]) -> Result<Map<String, Value>, Response> {
    let read = || {
        let text = py::json_text(body)?;
        py::loads_with(&text, char::REPLACEMENT_CHARACTER, |number| number.into())
    };
    let (Ok(mut plain), Ok(Value::Object(mut exact))) = (object(body), read()) else {
        return Err(refuse(400, "a JSON object is required"));
    };
    for key in ["query", "query_class"] {
        if let (Some(plain), Some(exact)) = (plain.get_mut(key), exact.get_mut(key)) {
            *exact = plain.take();
        }
    }
    Ok(exact)
}

fn asked_query(body: &Map<String, Value>) -> Result<&str, Response> {
    match body.get("query") {
        Some(Value::String(query)) if !py::strip(query).is_empty() => Ok(query),
        _ => Err(refuse(400, "query must be a non-empty string")),
    }
}

fn asked_tuning(body: &Map<String, Value>, mut tuning: Tuning) -> Result<Tuning, Response> {
    tuning.top_k = top_k(body.get("top_k"), tuning.top_k)
        .ok_or_else(|| refuse(400, "top_k must be an integer"))?;
    Ok(tuning)
}

/// Search the stored tree, or the one on disk when there is none: every document when `flat`, else the branches the
/// model chooses.
async fn manifest_query_result(
    app: &Arc<App>,
    table: &Value,
    query: &str,
    tuning: Tuning,
    flat: bool,
) -> Result<Retrieved, Response> {
    if let Some(found) = manifest_rag::pg_retrieve(app, query, flat, tuning.clone()).await {
        return Ok(found);
    }
    let rag = manifest_tree(app, table, tuning, false).await?;
    let max_leaf_embeds = cfg_num(
        app,
        table,
        "MIOS_KNOWLEDGE_MANIFEST_MAX_LEAF_EMBEDS",
        "manifest_max_leaf_embeds",
        64,
    );
    let (documents, mut stats) =
        manifest_rag::aretrieve(app, &rag, query, flat, max_leaf_embeds).await;
    stats["source"] = "manifest".into();
    Ok((documents, stats))
}

fn retrieved(object: &str, query: &str, (documents, stats): Retrieved) -> Response {
    reply(
        200,
        json!({"object": object, "query": query, "documents": documents, "stats": stats}),
    )
}

/// `action` "query" searches the manifest tree, "sync" mirrors it into Postgres, "upsert" stores one document and the
/// nodes above it.
async fn retrieval_manifest(
    State(app): State<Arc<App>>,
    body: Bytes,
) -> Result<Response, Response> {
    let table = toml_section(&app, "knowledge");
    if !manifest_retrieval_enabled(&app, &orchestration(&app), &table) {
        return Err(refuse(404, "manifest retrieval is disabled"));
    }
    let body = search_body(&body)?;
    let tuning = manifest_tuning(&app, &table);
    let settings = app.part::<Settings>();
    let version = settings.emb_version.as_str();
    let (object, done) = match body.get("action").map(py::str_or_empty).as_deref() {
        None | Some("" | "query") => {
            let query = asked_query(&body)?;
            let tuning = asked_tuning(&body, tuning)?;
            let flat = body.get("flat") == Some(&Value::Bool(true));
            let found = manifest_query_result(&app, &table, query, tuning, flat).await?;
            return Ok(retrieved("manifest.retrieval", query, found));
        }
        Some("sync") => {
            let rag = manifest_tree(&app, &table, tuning, true).await?;
            let max_embeds = cfg_num(
                &app,
                &table,
                "MIOS_KNOWLEDGE_MANIFEST_SYNC_MAX_EMBEDS",
                "manifest_sync_max_embeds",
                2000,
            );
            let done = manifest_rag::sync_to_pg(&app, &rag, max_embeds, Some(version)).await;
            ("manifest.sync", done)
        }
        Some("upsert") => {
            let part = |key: &str| body.get(key).unwrap_or(&Value::Null);
            let (nodes, leaf) = (part("nodes"), part("leaf"));
            let done = manifest_rag::upsert_path_to_pg(&app, nodes, leaf, version).await;
            (
                "manifest.path_update",
                done.map_err(|why| refuse(400, why))?,
            )
        }
        Some(other) => return Err(refuse(400, &format!("Unknown action: {other}"))),
    };
    let done = done.ok_or_else(|| refuse(503, "the database is unavailable"))?;
    Ok(reply(200, merged(json!({"object": object}), done)))
}

/// Search every document, or walk the manifest tree when the class of the question calls for it. A question without a
/// class gets one from the model.
async fn retrieval(State(app): State<Arc<App>>, body: Bytes) -> Result<Response, Response> {
    let body = search_body(&body)?;
    let query = asked_query(&body)?;
    let (table, rules) = (toml_section(&app, "knowledge"), orchestration(&app));
    let enabled = manifest_retrieval_enabled(&app, &rules, &table);
    let query_class = match body.get("query_class") {
        Some(Value::String(class)) => Some(class.clone()),
        _ if enabled => classify_retrieval_query(&app, &rules, query).await,
        _ => None,
    };
    let strategy = if enabled {
        retrieval_strategy(&rules, query_class.as_deref())
    } else {
        "vector"
    };
    let tuning = asked_tuning(&body, manifest_tuning(&app, &table))?;
    let flat = strategy == "vector";
    let mut found = manifest_query_result(&app, &table, query, tuning, flat).await?;
    found.1["strategy"] = strategy.into();
    found.1["query_class"] = query_class.into();
    Ok(retrieved("retrieval.results", query, found))
}

// Webhooks and the event stream

async fn incoming_webhook(
    State(app): State<Arc<App>>,
    Path(source): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let receiver = app.part::<WebhookReceiver>();
    match receiver.ingest_webhook(&body, &headers, &source) {
        Ingested::InvalidSignature(details) => reply(
            401,
            json!({"error": "invalid_signature", "details": details}),
        ),
        Ingested::Duplicate(details) => reply(200, merged(json!({"status": "duplicate"}), details)),
        Ingested::Queued(details) => reply(202, merged(json!({"status": "queued"}), details)),
    }
}

/// How often the server pings a websocket and how long it waits for the pong.
fn ws_ping(app: &App) -> (Duration, Duration) {
    let terminal = &toml_section(app, "portal")["terminal"];
    let seconds = |key: &str| {
        let set = terminal[key].as_u64().filter(|seconds| *seconds > 0);
        Duration::from_secs(set.unwrap_or(20))
    };
    (seconds("ws_ping_interval_s"), seconds("ws_ping_timeout_s"))
}

async fn events_websocket(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    conn: Parts,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(upgrade) = upgrade else {
        return reply(404, json!({"detail": "Not Found"}));
    };
    let bearer = conn
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let token = query
        .get("token")
        .map(String::as_str)
        .filter(|token| !token.is_empty())
        .or(bearer);
    // The HTTP gates do not see a websocket, so it asks for the credential of the other /v1 routes itself.
    let scope = auth::scope(&conn);
    let known = || {
        let token = token.unwrap_or("");
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        authn::check_inbound_principal(&app, token).is_some()
    };
    let open = !app.part::<Settings>().api_require_auth
        || scope.principal.is_some()
        || scope.is_unix_socket;
    let hub = app.part::<AgentEventHub>();
    if !(open || known()) || !hub.authenticate(token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (every, patience) = ws_ping(&app);
    upgrade
        .max_message_size(16 << 20)
        .max_frame_size(16 << 20)
        .on_upgrade(move |socket| async move {
            let session = query.get("session_id").map(String::as_str);
            let mut subscription = hub.register(session);
            stream_events(socket, &mut subscription.messages, every, patience).await;
            hub.unregister(subscription.id);
        })
}

/// Sends the messages until the client leaves, sends something other than text or stops answering pings, or the
/// hub drops it as too slow.
async fn stream_events(
    mut socket: WebSocket,
    messages: &mut mpsc::Receiver<String>,
    every: Duration,
    patience: Duration,
) {
    let mut pings = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pong_due = None;
    loop {
        let overdue = async move {
            match pong_due {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let next = tokio::select! {
            message = messages.recv() => match message {
                Some(text) => Message::Text(text.into()),
                None => return,
            },
            got = socket.recv() => match got {
                Some(Ok(Message::Pong(_))) => {
                    pong_due = None;
                    continue;
                }
                Some(Ok(Message::Text(_) | Message::Ping(_))) => continue,
                Some(Ok(Message::Close(_))) => {
                    // The answer to a close goes out with the next read.
                    let _ = tokio::time::timeout(patience, socket.recv()).await;
                    return;
                }
                _ => return,
            },
            _ = pings.tick() => {
                pong_due.get_or_insert(tokio::time::Instant::now() + patience);
                Message::Ping(Bytes::new())
            }
            () = overdue => return,
        };
        // A client that stops reading blocks the send, so no pong could be missed.
        let sent = tokio::time::timeout(every + patience, socket.send(next)).await;
        if !matches!(sent, Ok(Ok(()))) {
            return;
        }
    }
}

/// `/v1/storage/cephfs/{users,health}`, `/v1/inference/lora/{load,list}`, `/v1/ast/{diff,review}`,
/// `/v1/drift`, `/v1/agents`, `/v1/system/psi`, `/v1/retrieval`, `/v1/retrieval/manifest`, `/v1/webhooks/{source}`
/// and the websocket `/v1/events/ws`.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/v1/storage/cephfs/users", get(cephfs_users))
        .route("/v1/storage/cephfs/health", get(cephfs_health))
        .route("/v1/inference/lora/load", post(lora_load))
        .route("/v1/inference/lora/list", get(lora_list))
        .route("/v1/ast/diff", post(ast_diff_endpoint))
        .route("/v1/ast/review", post(ast_review_endpoint))
        .route("/v1/drift", get(drift))
        .route("/v1/agents", get(agents_directory))
        .route("/v1/system/psi", get(system_psi))
        .route("/v1/retrieval", post(retrieval))
        .route("/v1/retrieval/manifest", post(retrieval_manifest))
        .route("/v1/webhooks/{source}", post(incoming_webhook))
        .route("/v1/events/ws", any(events_websocket))
        // The Python server takes a body of any size.
        .layer(DefaultBodyLimit::disable())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::{
        os::unix::fs::symlink,
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
    };
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
    use tower::ServiceExt;

    #[track_caller]
    fn same<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(label: &str, got: A, want: B) {
        assert!(got == want, "{label}: {got:?}, not {want:?}");
    }

    async fn read(answer: Response) -> (u16, Value) {
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        let body = body.unwrap();
        let text = || String::from_utf8_lossy(&body).into();
        (
            status,
            serde_json::from_slice(&body).unwrap_or_else(|_| text()),
        )
    }

    async fn ask(app: &Arc<App>, asked: &str) -> (u16, Value) {
        let mut asked = asked.splitn(3, ' ');
        let request = Request::builder()
            .method(asked.next().unwrap())
            .uri(asked.next().unwrap())
            .header("content-type", "application/json")
            .header("host", "localhost:8640")
            .body(Body::from(asked.next().unwrap_or_default().to_owned()))
            .unwrap();
        let answer = router().with_state(app.clone()).oneshot(request).await;
        read(answer.unwrap()).await
    }

    async fn listen(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }

    /// `script` is the `ceph` of this App.
    fn with_ceph(dir: PathBuf, script: &str) -> Arc<App> {
        std::fs::create_dir(&dir).unwrap();
        // Written by a child: a script this process has open for writing cannot start in a parallel test.
        let written = std::process::Command::new("sh")
            .arg("-c")
            .arg(r#"printf '#!/bin/sh\n%s\n' "$1" >"$0"; chmod +x "$0""#)
            .args([dir.join("ceph").as_os_str(), script.as_ref()])
            .status();
        assert!(written.unwrap().success());
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let keys = dir.join("keys").display().to_string();
        let env = [
            ("PATH", path.as_str()),
            ("MIOS_STORAGE_CEPHFS_ENABLE", "Yes"),
            ("MIOS_STORAGE_CEPHFS_KEYRING_DIR", &keys),
            ("MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S", "2"),
        ];
        App::for_test("", &env)
    }

    #[tokio::test]
    async fn every_route_answers_or_refuses_as_in_python() {
        // Load shedding.
        let tree_search = "[orchestration]\nmanifest_retrieval_enable = true\n";
        let app = App::for_test(tree_search, &[]);
        let layer = axum::middleware::from_fn_with_state(app.clone(), psi_shed_load_mw);
        let _: axum::Router = axum::Router::new().layer(layer);
        for (path, open) in [
            ("/v1/agents", true),
            ("/health", true),
            ("/v1/system/psi", true),
            ("/.well-known/x", true),
            ("/v1/agents/x", false),
            ("/v1/chat/completions", false),
            ("/v1/system", false),
        ] {
            same(path, stays_open(path, &["/v1/agents"]), open);
        }
        let metrics = json!({"level": "CRITICAL"});
        let answer = shed(Ok(418), Some(String::new()), metrics.clone());
        same("shed", &answer.headers()["retry-after"], "2");
        let want = json!({"error": {
            "message": "Request throttled due to system saturation: Linux PSI critical pressure stall",
            "type": "pressure_stall_shed", "code": 429, "psi": metrics}});
        same("shed", read(answer).await, (429, want));
        let status = |set, why: Option<&str>| shed(set, why.map(Into::into), Value::Null).status();
        same("shed: 503", status(Ok(503), Some("memory")), 503);
        same("shed: unset", status(Err("unset".into()), None), 429);

        // Routes: "METHOD path body": [status, answer].
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let healthy = with_ceph(
            at("healthy"),
            r#"case "$*" in
            "fs subvolume info cephfs 1000-home --group_name mios-users --format json") echo '{"path":"/volumes/a"}';;
            "health --format json") echo '{"status":"HEALTH_OK"}';;
            *) exit 2;;
            esac"#,
        );
        let keys = at("healthy/keys");
        std::fs::create_dir(&keys).unwrap();
        for name in ["client.1000", "client.abc", "client.", "other"] {
            std::fs::write(keys.join(name), "").unwrap();
        }
        symlink("/nowhere", keys.join("client.7")).unwrap();
        let hanging = format!("echo $$ > {}; exec sleep 60", at("pid").display());
        let away = json!({"GET /v1/storage/cephfs/health": [200,
            {"health": {"status": "UNAVAILABLE", "error": "CephFS health probe unavailable"}, "df": {}}]});

        let models = json!({"data": [
            {"id": "base-model"},
            {"id": "adapter-coding", "parent": "base-model"},
            {"id": "adapter-reasoning", "parent": "", "root": "base-model"},
        ]});
        let loads = Arc::new(AtomicUsize::new(0));
        let loaded = loads.clone();
        let load = post(move |body: String| async move {
            loaded.fetch_add(1, SeqCst);
            let kind = [(header::CONTENT_TYPE, "text/plain")];
            (StatusCode::CONFLICT, kind, body)
        });
        let odd = get(|| async { Json(json!({"data": [1]})) });
        let heavy = axum::Router::new()
            .route("/v1/models", get(|| async { Json(models) }))
            .route("/odd/models", odd)
            .route("/v1/load_lora_adapter", load.clone())
            .route("/dual/load_lora_adapter", load)
            .route(
                "/new/load_lora_adapter",
                post(|| async { (StatusCode::CREATED, "ok") }),
            );
        let heavy = format!("http://{}", listen(heavy).await);
        let lane = |mode: &str, url: &str| {
            let mode = ("MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE", mode);
            App::for_test("", &[mode, ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", url)])
        };
        let single = |base: &str| lane("single", &format!("{heavy}{base}"));
        let adapter = r#"{"lora_name": "adapter", "lora_path": "/adapter"}"#;
        let load = |answer: Value| {
            let asked = format!("POST /v1/inference/lora/load {adapter}");
            json!({ asked: answer })
        };
        let none = json!({"GET /v1/inference/lora/list": [200, {"adapters": [], "enabled": true}]});

        // The record of the one review, by who approved it and who still has to answer.
        let reviewed = |approvals: Value, pending: Value| {
            json!({"review_id": "p", "title": "t", "language": "python",
                "diff_result": {"language": "python", "has_semantic_diff": true, "is_purely_cosmetic": false,
                    "is_textually_identical": false, "mutations_count": 1, "security_risks": [],
                    "has_security_risks": false, "ast_orig_nodes": 5, "ast_mod_nodes": 5},
                "approvals": approvals, "rejections": {}, "status": "pending", "can_merge": false,
                "pending_roles": pending})
        };

        // Retrieval over a tree of two branches: the model finds every question to be of the class "tree" and
        // answered by the branch b, of a class there is not when asked "odd", or fails when asked "down". No database,
        // no embedding lane.
        let disabled = json!([404, {"error": "manifest retrieval is disabled"}]);
        let papers = at("papers");
        for (path, manifest) in [
            ("", json!({"summary": "all", "children": ["a", "b"]})),
            (
                "a",
                json!({"summary": "old", "leaf_docs": [{"id": "x", "summary": "old"}]}),
            ),
            (
                "b",
                json!({"summary": "é", "leaf_docs": [{"id": "y", "summary": "new"}]}),
            ),
        ] {
            std::fs::create_dir_all(papers.join(path)).unwrap();
            let file = papers.join(path).join("manifest.json");
            std::fs::write(file, manifest.to_string()).unwrap();
        }
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let model = post(move |Json(body): Json<Value>| async move {
            let question = body["messages"][1]["content"].to_string();
            seen.lock().unwrap().push(body);
            let class = if question.contains("odd") {
                "zz"
            } else {
                "tree"
            };
            let content = json!({"query_class": class, "selected_ids": ["b", "zz"]}).to_string();
            let answer = json!({"choices": [{"message": {"content": content}}]});
            let status = if question.contains("down") { 500 } else { 200 };
            reply(status, answer)
        });
        let model = axum::Router::new().route("/v1/chat/completions", model);
        let model = format!("http://{}", listen(model).await);
        let planned = |tree_search: &str| {
            let toml = "[orchestration]
                retrieval_strategy_by_query_class = { tree = 'Manifest ', other = 'vector', ' ' = 'x' }
                retrieval_query_class_descriptions = { tree = 'Grows', other = '' }
                manifest_select_max_tokens = 'x'
                [knowledge]
                manifest_root = '/absent'";
            let env = [
                (
                    "MIOS_AGENTS_ORCHESTRATION_MANIFEST_RETRIEVAL_ENABLE",
                    tree_search,
                ),
                (
                    "MIOS_AGENTS_ORCHESTRATION_RETRIEVAL_CLASSIFY_MAX_TOKENS",
                    "'41'",
                ),
                (
                    "MIOS_KNOWLEDGE_MANIFEST_ROOT",
                    &format!("'{}'", papers.display()),
                ),
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &model),
                ("MIOS_AGENT_PIPE_PLANNER_MODEL", "small"),
                ("MIOS_VERB_EMBED_URL", "http://127.0.0.1:1/"),
                ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
                ("MIOS_PORTS_PGVECTOR", "1"),
            ];
            App::for_test(toml, &env)
        };
        // `ab` is a flat search, `b` a walk to the chosen branch and `both` a walk into every branch.
        let found = |object: &str, query: &str, how: &str, more: Value| {
            let old = json!({"id": "x", "summary": "old", "node": "a", "score": 0.0});
            let new =
                |score: f64| json!({"id": "y", "summary": "new", "node": "b", "score": score});
            let tree = json!({"nodes_total": 3, "leaves_total": 2, "flat_tokens": 2});
            let (documents, stats) = match how {
                "b" => (
                    json!([new(1.0)]),
                    json!({
                    "mode": "hierarchical", "nodes_visited": 2, "branches_pruned": 1, "fallback_expansions": 0,
                    "llm_selects": 1, "llm_fallbacks": 0, "disclosed_tokens": 3, "leaves_scored": 1,
                    "leaf_embeds": 0, "vector": false, "returned": 1, "token_savings": -0.5}),
                ),
                "both" => (
                    json!([old, new(0.0)]),
                    json!({
                    "mode": "hierarchical", "nodes_visited": 3, "branches_pruned": 0, "fallback_expansions": 1,
                    "llm_selects": 1, "llm_fallbacks": 1, "disclosed_tokens": 4, "leaves_scored": 2,
                    "leaf_embeds": 0, "vector": false, "returned": 2, "token_savings": -1.0}),
                ),
                _ => {
                    let documents = if query == "new" {
                        json!([new(1.0)])
                    } else {
                        json!([old, new(0.0)])
                    };
                    let returned = documents.as_array().unwrap().len();
                    (
                        documents,
                        json!({"mode": "flat", "nodes_visited": 3, "leaves_scored": 2, "disclosed_tokens": 2,
                        "returned": returned, "token_savings": 0.0}),
                    )
                }
            };
            let stats = merged(
                merged(tree, stats),
                merged(json!({"source": "manifest"}), more),
            );
            json!([200, {"object": object, "query": query, "documents": documents, "stats": stats}])
        };

        for (label, app, rows) in [
            (
                "ceph",
                healthy,
                json!({
                    "GET /v1/storage/cephfs/users": [200, [
                        {"uid": 7, "keyring_present": false, "subvolume_exists": false, "subvolume_path": ""},
                        {"uid": 1000, "keyring_present": true, "subvolume_exists": true, "subvolume_path": "/volumes/a"}]],
                    "GET /v1/storage/cephfs/health": [200, {"health": {"status": "HEALTH_OK"}, "df": {}}],
                }),
            ),
            ("ceph hangs", with_ceph(at("hangs"), &hanging), away.clone()),
            (
                "ceph prints no JSON",
                with_ceph(at("odd"), "echo nonsense"),
                away,
            ),
            (
                "ceph fails",
                with_ceph(at("fails"), "exit 1"),
                json!({
                    "GET /v1/storage/cephfs/health": [200, {"health": {"status": "UNKNOWN"}, "df": {}}],
                }),
            ),
            (
                "heavy lane",
                single("/v1"),
                json!({
                    "GET /v1/inference/lora/list": [200, {"adapters": [
                        {"id": "adapter-coding", "parent": "base-model"},
                        {"id": "adapter-reasoning", "parent": "base-model"}], "enabled": true}],
                }),
            ),
            ("odd heavy lane", single("/odd"), none.clone()),
            ("absent heavy lane", single("/absent"), none),
            (
                "heavy lane that loads",
                single("/new"),
                load(json!([201, "ok"])),
            ),
            (
                "unreachable heavy lane",
                lane("single", "http://127.0.0.1:1/v1"),
                load(json!([500, {"error": "Failed to load LoRA adapter"}])),
            ),
            (
                "two heavy engines",
                lane("dual", &format!("{heavy}/dual")),
                load(
                    json!([400, {"error": "LoRA loading is only supported when heavy_engine_mode is 'single'"}]),
                ),
            ),
            (
                "one review",
                App::for_test("", &[]),
                json!({
                    "POST /v1/ast/diff {\"original\": \"x = 1\\n\", \"modified\": \"x = 1\\n\"}": [200,
                        {"language": "python", "has_semantic_diff": false, "is_purely_cosmetic": false,
                         "is_textually_identical": true, "mutations_count": 0, "security_risks": [],
                         "has_security_risks": false, "ast_orig_nodes": 5, "ast_mod_nodes": 5}],
                    "POST /v1/ast/review {\"original\": \"x = 1\\n\", \"modified\": \"x = 2\\n\", \"title\": \"t\", \"patch_id\": \"p\"}":
                        [200, reviewed(json!({}), json!(["reviewer", "security_auditor"]))],
                    "POST /v1/ast/review {\"action\": \"vote\", \"review_id\": \"p\", \"role\": \"reviewer\", \"decision\": \"approve\", \"comment\": \"c\"}":
                        [200, reviewed(json!({"reviewer": "c"}), json!(["security_auditor"]))],
                    "POST /v1/ast/review {\"action\": \"status\", \"review_id\": \"p\"}":
                        [200, reviewed(json!({"reviewer": "c"}), json!(["security_auditor"]))],
                    "POST /v1/ast/review {\"action\": \"vote\", \"review_id\": \"no\", \"role\": \"reviewer\", \"decision\": \"approve\"}":
                        [400, {"error": "Invalid AST review request"}],
                    "POST /v1/ast/review {\"action\": \"status\", \"review_id\": \"no\"}":
                        [400, {"error": "Invalid AST review request"}],
                }),
            ),
            (
                "retrieval off",
                App::for_test("", &[]),
                json!({"POST /v1/retrieval/manifest {}": disabled}),
            ),
            (
                "retrieval off by its other switch",
                App::for_test(
                    &format!("{tree_search}[knowledge]\nmanifest_enable = 'off'"),
                    &[],
                ),
                json!({"POST /v1/retrieval/manifest {}": disabled}),
            ),
            (
                "retrieval, tree search off",
                planned("false"),
                json!({
                    "POST /v1/retrieval {\"query\": \"new\", \"query_class\": \"tree\"}":
                        found("retrieval.results", "new", "ab", json!({"strategy": "vector", "query_class": "tree"})),
                    "POST /v1/retrieval {\"query\": \"new\"}":
                        found("retrieval.results", "new", "ab", json!({"strategy": "vector", "query_class": null})),
                }),
            ),
            (
                "retrieval",
                planned("true"),
                json!({
                    "POST /v1/retrieval/manifest {\"query\": \"new\", \"action\": \"query\"}":
                        found("manifest.retrieval", "new", "b", json!({})),
                    "POST /v1/retrieval/manifest {\"query\": \"new\", \"flat\": true}":
                        found("manifest.retrieval", "new", "ab", json!({})),
                    "POST /v1/retrieval {\"query\": \"new\", \"query_class\": \" tree\"}":
                        found("retrieval.results", "new", "b", json!({"strategy": "manifest", "query_class": " tree"})),
                    "POST /v1/retrieval {\"query\": \"new\", \"query_class\": 5}":
                        found("retrieval.results", "new", "b", json!({"strategy": "manifest", "query_class": "tree"})),
                    "POST /v1/retrieval {\"query\": \"down\", \"query_class\": \"tree\"}":
                        found("retrieval.results", "down", "both", json!({"strategy": "manifest", "query_class": "tree"})),
                    "POST /v1/retrieval {\"query\": \"down\"}":
                        found("retrieval.results", "down", "ab", json!({"strategy": "vector", "query_class": null})),
                    "POST /v1/retrieval {\"query\": \"odd\"}":
                        found("retrieval.results", "odd", "ab", json!({"strategy": "vector", "query_class": null})),
                    "POST /v1/retrieval {\"query\": 5}": [400, {"error": "query must be a non-empty string"}],
                    "POST /v1/retrieval {\"query\": NaN}": [400, {"error": "query must be a non-empty string"}],
                    "POST /v1/retrieval {\"query\": \"q\", \"query_class\": \"x\", \"top_k\": NaN}":
                        [400, {"error": "top_k must be an integer"}],
                    "POST /v1/retrieval/manifest {\"action\": 123456789012345678901234567890}":
                        [400, {"error": "Unknown action: 123456789012345678901234567890"}],
                    "POST /v1/retrieval []": [400, {"error": "a JSON object is required"}],
                    "POST /v1/retrieval {\"query\": \"q\", \"query_class\": \"x\", \"top_k\": \"x\"}":
                        [400, {"error": "top_k must be an integer"}],
                    "POST /v1/retrieval/manifest {\"action\": \"upsert\", \"nodes\": [5], \"leaf\": {}}":
                        [400, {"error": "each node must be an object"}],
                    "POST /v1/retrieval/manifest {\"action\": \"upsert\", \"nodes\": [{\"summary\": \"s\"}], \"leaf\": {\"doc_id\": 1, \"summary\": \"s\"}}":
                        [503, {"error": "the database is unavailable"}],
                }),
            ),
            (
                "nothing set",
                app,
                json!({
                    "GET /v1/storage/cephfs/users": [200, {"enabled": false}],
                    "GET /v1/storage/cephfs/health": [200, {"enabled": false}],
                    "GET /v1/inference/lora/list": [200, {"adapters": [], "enabled": false}],
                    "GET /v1/drift": [200, {"enabled": false, "axes": {}, "alerting": false}],
                    "GET /v1/events/ws": [404, {"detail": "Not Found"}],
                    "POST /v1/ast/diff [1]": [400, {"error": "Invalid AST diff request"}],
                    "POST /v1/ast/diff {\"original\": null}": [400, {"error": "Invalid AST diff request"}],
                    "POST /v1/ast/diff {\"original\": \"a\", \"modified\": \"b\", \"language\": null}":
                        [400, {"error": "Invalid AST diff request"}],
                    "POST /v1/ast/review {\"action\": \"vote\", \"role\": 1}": [400, {"error": "Invalid AST review request"}],
                    "POST /v1/ast/review {\"action\": \"nope\"}": [400, {"error": "Unknown action: nope"}],
                    "POST /v1/ast/review {\"action\": null}": [400, {"error": "Unknown action: None"}],
                    "POST /v1/retrieval/manifest [1]": [400, {"error": "a JSON object is required"}],
                    "POST /v1/retrieval/manifest": [400, {"error": "a JSON object is required"}],
                    "POST /v1/retrieval/manifest {\"action\": \"x\"}": [400, {"error": "Unknown action: x"}],
                    "POST /v1/retrieval/manifest {\"action\": 5}": [400, {"error": "Unknown action: 5"}],
                    "POST /v1/retrieval/manifest {\"query\": \" \"}": [400, {"error": "query must be a non-empty string"}],
                    "POST /v1/retrieval/manifest {\"query\": \"\\u001f\", \"x\": NaN}":
                        [400, {"error": "query must be a non-empty string"}],
                    "POST /v1/retrieval/manifest {\"query\": \"q\", \"top_k\": \"x\"}": [400, {"error": "top_k must be an integer"}],
                    "POST /v1/retrieval/manifest {\"query\": \"q\", \"top_k\": [1]}": [400, {"error": "top_k must be an integer"}],
                }),
            ),
        ] {
            for (asked, want) in rows.as_object().unwrap() {
                let (status, mut answer) = ask(&app, asked).await;
                if let Some(users) = answer.as_array_mut() {
                    users.sort_by_key(|user| user["uid"].as_u64());
                }
                same(&format!("{label}: {asked}"), &json!([status, answer]), want);
            }
        }
        same("with two engines no lane is asked", loads.load(SeqCst), 0);
        for (limit, want) in [("abc", 5.0), ("-1", 5.0), ("2.5", 2.5)] {
            let app = App::for_test("", &[("MIOS_STORAGE_CEPHFS_PROBE_TIMEOUT_S", limit)]);
            same(
                &format!("ceph limit {limit}"),
                ceph_probe_timeout(&app),
                want,
            );
        }
        // What the model was asked: the branches three times, and the class before the branches once.
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        let schema = |name: &str, field: &str, kind: Value| {
            json!({"type": "json_schema", "json_schema": {"name": name, "strict": true,
                "schema": {"type": "object", "properties": {field: kind}, "required": [field], "additionalProperties": false}}})
        };
        let request = |system: &str, user: &str, format: Value, max_tokens: i64| {
            let messages =
                json!([{"role": "system", "content": system}, {"role": "user", "content": user}]);
            json!({"model": "small", "messages": messages, "response_format": format,
                "temperature": 0.0, "max_tokens": max_tokens, "stream": false})
        };
        let class = json!({"type": "string", "enum": ["other", "tree", "default"]});
        let class = request(
            "Classify the information need by meaning, not by matching words. Choose a configured query class only when its description fits; otherwise choose default. Return only the class label.",
            r#"{"query": "new", "query_classes": {"other": "other", "tree": "Grows"}}"#,
            schema("retrieval_query_class", "query_class", class),
            41,
        );
        let ids = json!({"type": "array", "items": {"type": "string", "enum": ["a", "b"]}, "minItems": 1});
        let branches = request(
            "Choose the child document-tree branches that are relevant to the query. Use only the supplied child summaries; select up to the configured beam width, and return at least one child when uncertain. Do not answer the query.",
            r#"{"query": "new", "children": [{"id": "a", "summary": "old"}, {"id": "b", "summary": "é"}]}"#,
            schema("manifest_branch_selection", "selected_ids", ids),
            160,
        );
        for (label, want, times) in [("class", class, 1), ("branches", branches, 3)] {
            let have = asked.iter().filter(|body| **body == want).count();
            same(&format!("{label} in {asked:?}"), have, times);
        }
        same("questions to the model", asked.len(), 7);

        let rules = json!({"retrieval_strategy_default": " MANIFEST", "retrieval_strategy_by_query_class":
            {"a": "vector", "b": "tree", "c": false}});
        for (rules, class, want) in [
            (&rules, None, "manifest"),
            (&rules, Some("nope"), "manifest"),
            (&rules, Some("a"), "vector"),
            (&rules, Some("b"), "vector"),
            (&rules, Some("c"), "vector"),
            (&json!({"retrieval_strategy_default": "x"}), None, "vector"),
            (
                &json!({"retrieval_strategy_by_query_class": "a"}),
                Some("a"),
                "vector",
            ),
            (&Value::Null, Some("a"), "vector"),
        ] {
            let label = format!("the way to search for {class:?} by {rules}");
            same(&label, retrieval_strategy(rules, class), want);
        }

        let pid = std::fs::read_to_string(at("pid")).unwrap();
        // Gone, or a zombie the runtime is about to reap.
        let state = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
        let ended = state.map_or(true, |stat| stat.contains(") Z "));
        assert!(ended, "a hanging ceph is killed: {pid}");
        let load = format!("{heavy}/v1/load_lora_adapter");
        let answer = relay(http::post(load, &json!({"a": 1}))).await.unwrap();
        let kind = &answer.headers()["content-type"];
        same("relayed", kind, "text/plain; charset=utf-8");
        same("relayed", read(answer).await, (409, json!({"a": 1})));
        let nobody = relay(http::get("http://127.0.0.1:1/")).await;
        assert!(nobody.is_err(), "nobody listens there");

        // The parts of the answers.
        for (asked, want) in [
            (json!(null), 5),
            (json!(2.9), 2),
            (json!("7"), 7),
            (json!(0), 5),
            (json!(-3), 1),
            (json!(900), 50),
            (json!("99999999999999999999"), 50),
        ] {
            same(
                &format!("top_k {asked}"),
                top_k(Some(&asked), 5),
                Some(want),
            );
        }
        same("top_k unset", top_k(None, 99), Some(50));

        let rows = [
            json!({"kind": "satisfied", "payload": r#"{"refine_intent": "chat"}"#}),
            json!({"kind": null, "payload": {"refine_intent": "web"}}),
            json!({"kind": "x", "payload": "nope"}),
            json!({"kind": 3, "payload": [1]}),
            json!({"kind": "no intent", "payload": {"refine_intent": ""}}),
            json!({"kind": "no payload"}),
        ];
        for (axis, want) in [
            (
                "verdict",
                &["satisfied", "x", "3", "no intent", "no payload"][..],
            ),
            ("intent", &["chat", "web"]),
            ("other", &[]),
        ] {
            same(axis, drift_labels(&rows, axis), want);
        }
        let report = json!({"max_axis": "intent", "max_divergence": 0.12345, "threshold": 0.1});
        let want = "verdict-distribution drift on 'intent': JSD 0.123 >= 0.100";
        same("drift alert", &drift_alert(&report)["summary"], want);

        let registry = json!({
            "zed": {"endpoint": "http://10.0.0.2:8700/v1//", "kind": "A2A", "role": "peer",
                    "strengths": ["code", 3], "a2a_peer_id": "p1"},
            "local": {"endpoint": "http://localhost:1/v1", "strengths": "chat"},
            "node:b": {"endpoint": "http://b", "kind": "node", "role": null, "a2a_peer_id": "p2"},
            "empty": {"kind": "edge"},
        });
        let (registry, base) = (registry.as_object().unwrap(), "http://localhost:8640");
        let listed = directory(registry, "MiOS", "0.2.0", base, |peer| peer == "p1");
        let row = |name, role, kind, can: &[&str], card: &str, a2a: &str| {
            json!({"author": "MiOS", "name": name, "version": "0.2.0", "role": role, "kind": kind,
                   "capabilities": can, "card": card, "a2a": a2a})
        };
        let card = "http://localhost:8640/.well-known/agent-card.json";
        let a2a = "http://localhost:8640/a2a";
        let want = json!({
        "object": "list", "provider": {"organization": "MiOS"}, "version": "0.2.0", "count": 4, "card": card,
        "data": [
            row("empty", "general", "edge", &[], card, a2a),
            row("local", "general", "", &["chat"], card, a2a),
            row("node:b", "None", "node", &[], "http://b/.well-known/agent-card.json", "http://b/a2a"),
            row("zed", "peer", "A2A", &["code", "3"], "http://10.0.0.2:8700/v1/v1/models",
                "http://10.0.0.2:8700/v1/a2a"),
        ]});
        let listed = serde_json::to_string(&listed).unwrap();
        same("each agent's own card", listed, want.to_string());

        let server = Some("[::1]:443");
        for (host, server, scheme, want) in [
            (
                Some("blade.lan:8640"),
                server,
                "https",
                "https://blade.lan:8640",
            ),
            (Some("x:"), server, "https", "https://[::1]"),
            (Some("x:99999"), server, "https", "https://[::1]"),
            (Some("x:http"), server, "https", "https://[::1]"),
            (Some("[fe80::1%25eth0]:1"), server, "https", "https://[::1]"),
            (Some("[fe80::1]:80"), server, "http", "http://[fe80::1]:80"),
            (Some("a@b"), server, "http", "http://[::1]:443"),
            (None, server, "https", "https://[::1]"),
            (None, None, "http", ""),
        ] {
            let mut request = Request::new(Body::empty());
            if let Some(host) = host {
                let host = host.parse().unwrap();
                request.headers_mut().insert(header::HOST, host);
            }
            request.extensions_mut().insert(auth::Scope {
                scheme: scheme.into(),
                server: server.map(|address| address.parse().unwrap()),
                ..Default::default()
            });
            let label = format!("base of {host:?} on {server:?}");
            same(&label, base_url(&request.into_parts().0), want);
        }
    }

    /// A websocket on a real connection, with the sender of its messages.
    async fn events(
        every_ms: u64,
        patience_ms: u64,
    ) -> (
        tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        mpsc::Sender<String>,
    ) {
        let (sender, messages) = mpsc::channel(4);
        let messages = Arc::new(tokio::sync::Mutex::new(messages));
        let [every, patience] = [every_ms, patience_ms].map(Duration::from_millis);
        let stream = any(move |upgrade: WebSocketUpgrade| async move {
            upgrade.on_upgrade(move |socket| async move {
                let mut messages = messages.lock().await;
                stream_events(socket, &mut messages, every, patience).await;
                messages.close();
            })
        });
        let address = listen(axum::Router::new().route("/", stream)).await;
        let stream = tokio::net::TcpStream::connect(&address).await.unwrap();
        let client = tokio_tungstenite::client_async(format!("ws://{address}/"), stream).await;
        (client.unwrap().0, sender)
    }

    /// The HTTP gates do not see a websocket, so what they would refuse must be refused here.
    #[tokio::test]
    async fn events_ask_for_a_credential_like_the_other_routes() {
        let mut keys = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut keys, br#"{"keys": {"good": "worker"}}"#).unwrap();
        let keys = keys.path().to_str().unwrap();
        // The event stream's own key (or none), whether sign-in is required, query, header, caller, answer.
        for row in "
            -    | false | -                  | -             | tcp   | 101
            -    | true  | -                  | -             | tcp   | 403
            -    | true  | ?token=            | -             | tcp   | 403
            -    | true  | ?token=bad         | -             | tcp   | 403
            -    | true  | ?token=good        | -             | tcp   | 101
            -    | true  | ?token=Bearer%20good | -           | tcp   | 101
            -    | true  | ?token=Bearer%20   | Bearer good   | tcp   | 403
            -    | true  | ?token=bad         | Bearer good   | tcp   | 403
            -    | true  | -                  | Bearer good   | tcp   | 101
            -    | true  | -                  | good          | tcp   | 101
            -    | true  | -                  | Bearer bad    | tcp   | 403
            -    | true  | -                  | bearer good   | tcp   | 403
            -    | true  | -                  | -             | unix  | 101
            -    | true  | -                  | -             | known | 101
            both | true  | -                  | Bearer both   | tcp   | 101
            both | true  | -                  | Bearer good   | tcp   | 403
            both | true  | -                  | -             | unix  | 403
            both | false | -                  | -             | tcp   | 403
            both | false | ?token=both        | -             | tcp   | 101"
            .trim()
            .lines()
        {
            let cells: Vec<_> = row.split('|').map(str::trim).collect();
            let [key, gated, query, header, caller, want] = cells[..] else {
                panic!("{row}");
            };
            let mut env = vec![("MIOS_CALLER_KEYS_PATH", keys)];
            if key != "-" {
                env.extend([("MIOS_AI_KEY", key), ("MIOS_AGENT_PIPE_BACKEND_KEY", key)]);
            }
            let app = App::for_test(&format!("[security]\napi_require_auth = {gated}"), &env);
            let scope = auth::Scope {
                is_unix_socket: caller == "unix",
                principal: (caller == "known").then(|| json!({"principal": "ann"})),
                ..Default::default()
            };
            let router = router().layer(axum::Extension(scope)).with_state(app);
            let address = listen(router).await;
            let query = if query == "-" { "" } else { query };
            let url = format!("ws://{address}/v1/events/ws{query}");
            let mut request = url.into_client_request().unwrap();
            if header != "-" {
                let header = header.parse().unwrap();
                request.headers_mut().insert(header::AUTHORIZATION, header);
            }
            let stream = tokio::net::TcpStream::connect(&address).await.unwrap();
            let got = match tokio_tungstenite::client_async(request, stream).await {
                Ok((_, answer)) => answer.status().as_u16(),
                Err(tungstenite::Error::Http(answer)) => answer.status().as_u16(),
                Err(why) => panic!("{row}: {why}"),
            };
            same(row, got.to_string(), want);
        }
    }

    #[tokio::test]
    async fn events_reach_the_client_until_either_side_ends() {
        use tungstenite::Message as Sent;
        let soon = Duration::from_secs(5);
        let (mut client, sender) = events(60_000, 60_000).await;
        client.send(Sent::text("ignored")).await.unwrap();
        client.send(Sent::Ping(Bytes::new())).await.unwrap();
        // The pong shows that the text was read.
        let got = client.next().await.unwrap();
        assert!(
            matches!(got, Ok(Sent::Pong(_))),
            "a text is ignored: {got:?}"
        );
        for text in ["one", "two"] {
            sender.send(text.into()).await.unwrap();
            let got = client.next().await.unwrap().unwrap();
            same("an event", got, Sent::text(text));
        }
        client.send(Sent::binary(vec![1])).await.unwrap();
        let ended = tokio::time::timeout(soon, sender.closed()).await;
        assert!(ended.is_ok(), "bytes end it");

        let (mut client, sender) = events(60_000, 60_000).await;
        client.close(None).await.unwrap();
        let end = tokio::time::timeout(soon, client.next()).await.unwrap();
        let closed = matches!(end, Some(Ok(Sent::Close(_))));
        assert!(closed, "a close is answered: {end:?}");
        let ended = tokio::time::timeout(soon, sender.closed()).await;
        assert!(ended.is_ok(), "a close ends it");

        let (mut client, sender) = events(60_000, 60_000).await;
        drop(sender);
        let end = tokio::time::timeout(soon, client.next()).await.unwrap();
        let more = matches!(end, Some(Ok(Sent::Text(_))));
        assert!(!more, "the hub drops a client that is too slow: {end:?}");

        // Never read, so tungstenite never answers.
        let (_silent, sender) = events(50, 100).await;
        let ended = tokio::time::timeout(soon, sender.closed()).await;
        assert!(ended.is_ok(), "no pong ends it");
        let (mut client, sender) = events(50, 200).await;
        let reading = tokio::time::timeout(Duration::from_millis(600), async {
            while let Some(Ok(_)) = client.next().await {}
        });
        assert!(reading.await.is_err(), "pongs keep it open");
        assert!(!sender.is_closed(), "pongs keep it open");

        let set = "[portal.terminal]\nws_ping_interval_s = 7\nws_ping_timeout_s = true";
        let want = (Duration::from_secs(7), Duration::from_secs(20));
        same("ping settings", ws_ping(&App::for_test(set, &[])), want);
    }
}
