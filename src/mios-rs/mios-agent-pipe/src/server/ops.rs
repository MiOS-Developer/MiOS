// AI-hint: The routes server.py defines itself: CephFS and LoRA state, AST diff and review, verdict drift, the agent directory, kernel pressure, manifest retrieval, webhooks and the event stream; plus load shedding.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/psi.rs, src/mios-rs/mios-agent-pipe/src/events.rs, src/mios-rs/mios-agent-pipe/src/manifest_rag.rs
use crate::{
    app::{App, Part},
    ast_diff::{self, TwoPeerReviewGate},
    auth, db,
    dbwrite::{self, Create},
    events::AgentEventHub,
    federation::{a2a, a2a_client::A2aPeers},
    http,
    kernel::config::{cfg_bool, cfg_num, env_str, toml_section, Config},
    manifest_rag::{self, ManifestRag, Tuning},
    observability::{drift_monitor, session_events},
    psi::{self, PsiSampler},
    py,
    routing::{
        agentreg::{AgentRegistry, Registry},
        reflect,
    },
    schemas::wire::{AgentDirectoryEntry, AgentDirectoryResponse, LoraLoadRequest},
    server::settings::Settings,
    webhook::{Ingested, WebhookReceiver},
};
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{rejection::WebSocketUpgradeRejection, Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, Request, State,
    },
    http::{header, request::Parts, uri::Authority, HeaderMap, Method, StatusCode},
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
        if !is_websocket(&request)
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

/// Opening a terminal or the event stream is never shed.
fn is_websocket(request: &Request) -> bool {
    let upgrade = request.headers().get(header::UPGRADE);
    request.method() == Method::GET
        && upgrade.is_some_and(|to| to.as_bytes().eq_ignore_ascii_case(b"websocket"))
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

/// What `ceph <args>` prints, as JSON; None when it exits with an error.
async fn ceph_json(app: &App, args: &[&str]) -> Result<Option<Value>, String> {
    let limit = py::float(&env_str(app, "MIOS_CEPH_PROBE_TIMEOUT", "5").into())
        .filter(|seconds| *seconds > 0.0)
        .unwrap_or(5.0);
    let child = tokio::process::Command::new("ceph")
        .args(args)
        .envs(app.env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run ceph: {e}"))?;
    let limit = Duration::try_from_secs_f64(limit).unwrap_or(Duration::MAX);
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

/// Only a body labelled as JSON is read as JSON: a page of another site cannot send that label unasked.
fn labelled_json(headers: &HeaderMap) -> bool {
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    kind.strip_prefix("application/")
        .is_some_and(|sub| sub == "json" || sub.ends_with("+json"))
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
    let request = http::post(
        format!(
            "{}/load_lora_adapter",
            app.part::<Config>().tool_backend_heavy
        ),
        &json!({"lora_name": wanted.lora_name, "lora_path": wanted.lora_path}),
    );
    relay(request.timeout(30.0)).await.unwrap_or_else(|why| {
        crate::error!("Failed to load LoRA adapter on heavy backend: {why}");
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
        crate::error!("Failed to list LoRA adapters on heavy backend: {why}");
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
    // An empty value of any type asks for the generated one.
    let label = |key: &str| body.get(key).map_or_else(String::new, py::str_or_empty);
    let action = body.get("action").map_or_else(|| "create".into(), py::str);
    let record = match action.as_str() {
        "create" => {
            let patch_id = label("patch_id");
            gate.create_review(
                &text("original")?,
                &text("modified")?,
                &text_field(body, "language", "python")?,
                &label("title"),
                Some(patch_id.as_str()).filter(|id| !id.is_empty()),
            )?
        }
        "vote" => gate.submit_vote(
            &label("review_id"),
            &text("role")?,
            &text("decision")?,
            &label("comment"),
        )?,
        "status" => gate.get_review(&label("review_id"))?,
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
fn base_url(conn: &Parts) -> String {
    let scope = auth::scope(conn);
    let named = conn
        .headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| {
            !host.contains('@')
                && !(host.starts_with('[') && host.contains('%'))
                && host
                    .parse::<Authority>()
                    .is_ok_and(|a| a.host() == *host || a.port_u16().is_some())
        })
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
        branch_ratio: cfg_num(
            app,
            table,
            "MIOS_KNOWLEDGE_MANIFEST_BRANCH_RATIO",
            "manifest_branch_ratio",
            usual.branch_ratio,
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
) -> Result<ManifestRag, String> {
    let root = [
        app.env()
            .get("MIOS_KNOWLEDGE_MANIFEST_ROOT")
            .cloned()
            .unwrap_or_default(),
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
    .map_err(|e| e.to_string())
}

/// `min(50, max(1, int(asked or usual)))`; None when it is not a number.
fn top_k(asked: Option<&Value>, usual: i64) -> Option<i64> {
    let wanted = match asked.filter(|asked| py::truthy(asked)) {
        Some(asked) => py::int(asked)?,
        None => usual,
    };
    Some(wanted.clamp(1, 50))
}

/// `action` "query" searches the manifest tree, "sync" mirrors it into Postgres.
async fn retrieval_manifest(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let table = toml_section(&app, "knowledge");
    if !cfg_bool(
        &app,
        &table,
        "MIOS_KNOWLEDGE_MANIFEST_ENABLE",
        "manifest_enable",
        true,
    ) {
        return refuse(404, "manifest retrieval is disabled");
    }
    let Ok(body) = object(&body) else {
        return refuse(400, "a JSON object is required");
    };
    let mut tuning = manifest_tuning(&app, &table);
    let unreadable = |why: String| {
        crate::error!("the manifest tree could not be read: {why}");
        refuse(500, "the manifest tree could not be read")
    };
    match body.get("action").map(py::str_or_empty).as_deref() {
        None | Some("" | "query") => {}
        Some("sync") => {
            let rag = match manifest_tree(&app, &table, tuning, true).await {
                Ok(rag) => rag,
                Err(why) => return unreadable(why),
            };
            let max_embeds = cfg_num(
                &app,
                &table,
                "MIOS_KNOWLEDGE_MANIFEST_SYNC_MAX_EMBEDS",
                "manifest_sync_max_embeds",
                2000,
            );
            let settings = app.part::<Settings>();
            let version = Some(settings.emb_version.as_str());
            return match manifest_rag::sync_to_pg(&app, &rag, max_embeds, version).await {
                Some(done) => reply(200, merged(json!({"object": "manifest.sync"}), done)),
                None => refuse(503, "the database is unavailable"),
            };
        }
        Some(other) => return refuse(400, &format!("Unknown action: {other}")),
    }
    // Python also counts the four separators as white space.
    let blank = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let query = match body.get("query") {
        Some(Value::String(query)) if !query.chars().all(blank) => query,
        _ => return refuse(400, "query must be a non-empty string"),
    };
    tuning.top_k = match top_k(body.get("top_k"), tuning.top_k) {
        Some(top_k) => top_k,
        None => return refuse(400, "top_k must be an integer"),
    };
    let flat = body.get("flat") == Some(&Value::Bool(true));
    let stored = if flat {
        None
    } else {
        manifest_rag::pg_retrieve(&app, query, tuning.clone()).await
    };
    let (documents, stats) = match stored {
        Some(found) => found,
        None => {
            let rag = match manifest_tree(&app, &table, tuning, false).await {
                Ok(rag) => rag,
                Err(why) => return unreadable(why),
            };
            let max_leaf_embeds = cfg_num(
                &app,
                &table,
                "MIOS_KNOWLEDGE_MANIFEST_MAX_LEAF_EMBEDS",
                "manifest_max_leaf_embeds",
                64,
            );
            let (documents, mut stats) =
                manifest_rag::aretrieve(&app, &rag, query, flat, max_leaf_embeds).await;
            if let Some(stats) = stats.as_object_mut() {
                stats.entry("source").or_insert_with(|| "manifest".into());
            }
            (documents, stats)
        }
    };
    reply(
        200,
        json!({
            "object": "manifest.retrieval",
            "query": query,
            "documents": documents,
            "stats": stats,
        }),
    )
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
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(upgrade) = upgrade else {
        return reply(404, json!({"detail": "Not Found"}));
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let token = query
        .get("token")
        .map(String::as_str)
        .filter(|token| !token.is_empty())
        .or(bearer);
    let hub = app.part::<AgentEventHub>();
    if !hub.authenticate(token) {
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
/// `/v1/drift`, `/v1/agents`, `/v1/system/psi`, `/v1/retrieval/manifest`, `/v1/webhooks/{source}`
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
    use std::os::unix::fs::symlink;
    use tokio_tungstenite::tungstenite;
    use tower::ServiceExt;

    async fn ask(app: &Arc<App>, method: &str, path: &str, body: &str) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("host", "localhost:8640")
            .body(Body::from(body.to_owned()))
            .unwrap();
        read(router().with_state(app.clone()).oneshot(request).await).await
    }

    async fn read(answer: Result<Response, std::convert::Infallible>) -> (u16, Value) {
        let answer = answer.unwrap();
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        (
            status,
            serde_json::from_slice(&body.unwrap()).unwrap_or_default(),
        )
    }

    async fn listen(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }

    #[test]
    fn fits_as_a_layer() {
        let app = App::for_test("", &[]);
        let _: axum::Router =
            axum::Router::new().layer(axum::middleware::from_fn_with_state(app, psi_shed_load_mw));
    }

    #[tokio::test]
    async fn shedding_answers_as_configured_and_spares_health() {
        let open = ["/v1/agents"];
        for path in ["/v1/agents", "/health", "/v1/system/psi", "/.well-known/x"] {
            assert!(stays_open(path, &open), "{path}");
        }
        for path in ["/v1/agents/x", "/v1/chat/completions", "/v1/system"] {
            assert!(!stays_open(path, &open), "{path}");
        }
        for (method, upgrade, expected) in [
            ("GET", "WebSocket", true),
            ("GET", "h2c", false),
            ("POST", "websocket", false),
        ] {
            let request = Request::builder().method(method).header("upgrade", upgrade);
            let request = request.body(Body::empty()).unwrap();
            assert_eq!(is_websocket(&request), expected, "{method} {upgrade}");
        }
        let metrics = json!({"level": "CRITICAL"});
        let answer = shed(Ok(418), Some(String::new()), metrics.clone());
        assert_eq!(answer.headers()["retry-after"], "2");
        assert_eq!(
            read(Ok(answer)).await,
            (
                429,
                json!({"error": {
                    "message": "Request throttled due to system saturation: Linux PSI critical pressure stall",
                    "type": "pressure_stall_shed", "code": 429, "psi": metrics}})
            )
        );
        let answer = shed(Ok(503), Some("memory".into()), Value::Null);
        assert_eq!(answer.status(), 503);
        assert_eq!(shed(Err("unset".into()), None, Value::Null).status(), 429);
    }

    fn with_ceph(dir: &std::path::Path, script: &str) -> Arc<App> {
        // Written by a child: a script this process has open for writing cannot start in a parallel test.
        let written = std::process::Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$1" >"$0"; chmod +x "$0""#,
            ])
            .args([dir.join("ceph").as_os_str(), script.as_ref()])
            .status();
        assert!(written.unwrap().success());
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let keys = dir.join("keys").display().to_string();
        App::for_test(
            "",
            &[
                ("PATH", path.as_str()),
                ("MIOS_STORAGE_CEPHFS_ENABLE", "Yes"),
                ("MIOS_STORAGE_CEPHFS_KEYRING_DIR", keys.as_str()),
                ("MIOS_CEPH_PROBE_TIMEOUT", "2"),
            ],
        )
    }

    #[tokio::test]
    async fn cephfs_reports_users_and_health() {
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys");
        std::fs::create_dir(&keys).unwrap();
        for name in ["client.1000", "client.abc", "client.", "other"] {
            std::fs::write(keys.join(name), "").unwrap();
        }
        symlink("/nowhere", keys.join("client.7")).unwrap();
        let app = with_ceph(
            dir.path(),
            r#"case "$*" in
            "fs subvolume info cephfs 1000-home --group_name mios-users --format json") echo '{"path":"/volumes/a"}';;
            "health --format json") echo '{"status":"HEALTH_OK"}';;
            *) exit 2;;
            esac"#,
        );
        let (status, mut users) = ask(&app, "GET", "/v1/storage/cephfs/users", "").await;
        users
            .as_array_mut()
            .unwrap()
            .sort_by_key(|user| user["uid"].as_u64());
        assert_eq!(status, 200);
        assert_eq!(
            users,
            json!([
                {"uid": 7, "keyring_present": false, "subvolume_exists": false, "subvolume_path": ""},
                {"uid": 1000, "keyring_present": true, "subvolume_exists": true, "subvolume_path": "/volumes/a"},
            ])
        );
        assert_eq!(
            ask(&app, "GET", "/v1/storage/cephfs/health", "").await,
            (200, json!({"health": {"status": "HEALTH_OK"}, "df": {}}))
        );
        let off = App::for_test("", &[]);
        for path in ["/v1/storage/cephfs/users", "/v1/storage/cephfs/health"] {
            assert_eq!(
                ask(&off, "GET", path, "").await,
                (200, json!({"enabled": false}))
            );
        }
    }

    #[tokio::test]
    async fn a_ceph_that_fails_or_hangs_is_unavailable_and_killed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let hang = format!("echo $$ > {}; exec sleep 60", pid_file.display());
        for script in [hang.as_str(), "echo nonsense"] {
            let app = with_ceph(dir.path(), script);
            assert_eq!(
                ask(&app, "GET", "/v1/storage/cephfs/health", "").await,
                (
                    200,
                    json!({"health": {"status": "UNAVAILABLE", "error": "CephFS health probe unavailable"}, "df": {}})
                )
            );
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        // Gone, or a zombie the runtime is about to reap.
        let state = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
        assert!(state.map_or(true, |stat| stat.contains(") Z ")), "{pid}");
        let failing = with_ceph(dir.path(), "exit 1");
        assert_eq!(
            ask(&failing, "GET", "/v1/storage/cephfs/health", "")
                .await
                .1["health"],
            json!({"status": "UNKNOWN"})
        );
    }

    #[tokio::test]
    async fn adapters_come_from_the_heavy_lane() {
        let models = json!({"data": [
            {"id": "base-model"},
            {"id": "adapter-coding", "parent": "base-model"},
            {"id": "adapter-reasoning", "parent": "", "root": "base-model"},
        ]});
        let heavy = axum::Router::new()
            .route("/v1/models", get(|| async { Json(models) }))
            .route("/odd/models", get(|| async { Json(json!({"data": [1]})) }))
            .route(
                "/v1/load_lora_adapter",
                post(|body: String| async {
                    let kind = [(header::CONTENT_TYPE, "text/plain")];
                    (StatusCode::CONFLICT, kind, body)
                }),
            );
        let address = listen(heavy).await;
        let app = |base: &str| {
            let url = format!("http://{address}{base}");
            App::for_test(
                "",
                &[
                    ("MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE", "single"),
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", url.as_str()),
                ],
            )
        };
        assert_eq!(
            ask(&app("/v1"), "GET", "/v1/inference/lora/list", "").await,
            (
                200,
                json!({"adapters": [
                    {"id": "adapter-coding", "parent": "base-model"},
                    {"id": "adapter-reasoning", "parent": "base-model"},
                ], "enabled": true})
            )
        );
        for base in ["/odd", "/absent"] {
            assert_eq!(
                ask(&app(base), "GET", "/v1/inference/lora/list", "").await,
                (200, json!({"adapters": [], "enabled": true})),
                "{base}"
            );
        }
        let dual = App::for_test("", &[]);
        assert_eq!(
            ask(&dual, "GET", "/v1/inference/lora/list", "").await,
            (200, json!({"adapters": [], "enabled": false}))
        );
        let load = http::post(
            format!("http://{address}/v1/load_lora_adapter"),
            &json!({"a": 1}),
        );
        let answer = relay(load).await.unwrap();
        assert_eq!(
            answer.headers()["content-type"],
            "text/plain; charset=utf-8"
        );
        assert_eq!(read(Ok(answer)).await, (409, json!({"a": 1})));
        assert!(relay(http::get("http://127.0.0.1:1/")).await.is_err());
    }

    #[test]
    fn only_json_labels_make_a_json_body() {
        for (kind, expected) in [
            ("application/json", true),
            ("Application/x+JSON; charset=utf-8", true),
            ("text/plain", false),
            ("text/json", false),
            ("", false),
        ] {
            let headers = HeaderMap::from_iter([(header::CONTENT_TYPE, kind.parse().unwrap())]);
            assert_eq!(labelled_json(&headers), expected, "{kind}");
        }
        assert!(!labelled_json(&HeaderMap::new()));
    }

    #[tokio::test]
    async fn bad_ast_requests_are_refused() {
        let app = App::for_test("", &[]);
        for (path, body, why) in [
            ("diff", "[1]", "Invalid AST diff request"),
            ("diff", r#"{"original": null}"#, "Invalid AST diff request"),
            (
                "diff",
                r#"{"original": "a", "modified": "b", "language": null}"#,
                "Invalid AST diff request",
            ),
            (
                "review",
                r#"{"action": "vote", "role": 1}"#,
                "Invalid AST review request",
            ),
            ("review", r#"{"action": "nope"}"#, "Unknown action: nope"),
            ("review", r#"{"action": null}"#, "Unknown action: None"),
        ] {
            assert_eq!(
                ask(&app, "POST", &format!("/v1/ast/{path}"), body).await,
                (400, json!({ "error": why })),
                "{body}"
            );
        }
    }

    #[test]
    fn drift_reads_labels_from_both_payload_forms() {
        let rows = [
            json!({"kind": "satisfied", "payload": r#"{"refine_intent": "chat"}"#}),
            json!({"kind": null, "payload": {"refine_intent": "web"}}),
            json!({"kind": "x", "payload": "nope"}),
            json!({"kind": 3, "payload": [1]}),
        ];
        assert_eq!(drift_labels(&rows, "verdict"), ["satisfied", "x", "3"]);
        assert_eq!(drift_labels(&rows, "intent"), ["chat", "web"]);
        assert!(drift_labels(&rows, "other").is_empty());
        let report = json!({"max_axis": "intent", "max_divergence": 0.12345, "threshold": 0.1});
        assert_eq!(
            drift_alert(&report)["summary"],
            "verdict-distribution drift on 'intent': JSD 0.123 >= 0.100"
        );
    }

    #[tokio::test]
    async fn drift_is_off_until_configured() {
        assert_eq!(
            ask(&App::for_test("", &[]), "GET", "/v1/drift", "").await,
            (
                200,
                json!({"enabled": false, "axes": {}, "alerting": false})
            )
        );
    }

    #[test]
    fn the_directory_points_at_each_agents_own_card() {
        let registry = json!({
            "zed": {"endpoint": "http://10.0.0.2:8700/v1//", "kind": "A2A", "role": "peer",
                    "strengths": ["code", 3], "a2a_peer_id": "p1"},
            "local": {"endpoint": "http://localhost:1/v1", "strengths": "chat"},
            "node:b": {"endpoint": "http://b", "kind": "node", "role": null, "a2a_peer_id": "p2"},
            "empty": {"kind": "edge"},
        });
        let base = "http://localhost:8640";
        let listed = directory(
            registry.as_object().unwrap(),
            "MiOS",
            "0.2.0",
            base,
            |peer| peer == "p1",
        );
        let row = |name: &str, role: &str, kind: &str, can: Value, card: &str, a2a: &str| {
            json!({"author": "MiOS", "name": name, "version": "0.2.0", "role": role, "kind": kind,
                   "capabilities": can, "card": card, "a2a": a2a})
        };
        let (card, a2a) = (
            "http://localhost:8640/.well-known/agent-card.json",
            "http://localhost:8640/a2a",
        );
        let expected = json!({
        "object": "list", "provider": {"organization": "MiOS"}, "version": "0.2.0", "count": 4, "card": card,
        "data": [
            row("empty", "general", "edge", json!([]), card, a2a),
            row("local", "general", "", json!(["chat"]), card, a2a),
            row("node:b", "None", "node", json!([]), "http://b/.well-known/agent-card.json", "http://b/a2a"),
            row("zed", "peer", "A2A", json!(["code", "3"]), "http://10.0.0.2:8700/v1/v1/models",
                "http://10.0.0.2:8700/v1/a2a"),
        ]});
        assert_eq!(
            serde_json::to_string(&listed).unwrap(),
            expected.to_string()
        );
    }

    #[test]
    fn the_base_url_is_the_name_the_caller_used() {
        let base = |host: Option<&str>, server: Option<&str>, scheme: &str| {
            let mut request = Request::new(Body::empty());
            if let Some(host) = host {
                request
                    .headers_mut()
                    .insert(header::HOST, host.parse().unwrap());
            }
            request.extensions_mut().insert(auth::Scope {
                scheme: scheme.into(),
                server: server.map(|address| address.parse().unwrap()),
                ..Default::default()
            });
            base_url(&request.into_parts().0)
        };
        let server = Some("[::1]:443");
        assert_eq!(
            base(Some("blade.lan:8640"), server, "https"),
            "https://blade.lan:8640"
        );
        for bad in ["x:", "x:99999", "x:http", "[fe80::1%eth0]:1"] {
            assert_eq!(base(Some(bad), server, "https"), "https://[::1]", "{bad}");
        }
        assert_eq!(
            base(Some("[fe80::1]:80"), server, "http"),
            "http://[fe80::1]:80"
        );
        assert_eq!(base(None, server, "https"), "https://[::1]");
        assert_eq!(base(Some("a@b"), server, "http"), "http://[::1]:443");
        assert_eq!(base(None, None, "http"), "");
    }

    #[tokio::test]
    async fn manifest_requests_are_checked_first() {
        let app = App::for_test("", &[]);
        for (body, why) in [
            ("[1]", "a JSON object is required"),
            ("", "a JSON object is required"),
            (r#"{"action": "x"}"#, "Unknown action: x"),
            (r#"{"action": 5}"#, "Unknown action: 5"),
            (r#"{"query": " "}"#, "query must be a non-empty string"),
            (
                "{\"query\": \"\\u001f\", \"x\": NaN}",
                "query must be a non-empty string",
            ),
            (
                r#"{"query": "q", "top_k": "x"}"#,
                "top_k must be an integer",
            ),
            (
                r#"{"query": "q", "top_k": [1]}"#,
                "top_k must be an integer",
            ),
        ] {
            assert_eq!(
                ask(&app, "POST", "/v1/retrieval/manifest", body).await,
                (400, json!({ "error": why })),
                "{body}"
            );
        }
        let off = App::for_test("[knowledge]\nmanifest_enable = false", &[]);
        assert_eq!(
            ask(&off, "POST", "/v1/retrieval/manifest", "{}").await,
            (404, json!({"error": "manifest retrieval is disabled"}))
        );
        for (asked, expected) in [
            (json!(2.9), 2),
            (json!("7"), 7),
            (json!(0), 5),
            (json!(-3), 1),
            (json!(900), 50),
            (json!("99999999999999999999"), 50),
        ] {
            assert_eq!(top_k(Some(&asked), 5), Some(expected), "{asked}");
        }
        assert_eq!(top_k(None, 99), Some(50));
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
        let address = listen(axum::Router::new().route(
            "/",
            any(move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |socket| async move {
                    let (every, patience) = (
                        Duration::from_millis(every_ms),
                        Duration::from_millis(patience_ms),
                    );
                    stream_events(socket, &mut *messages.lock().await, every, patience).await;
                    messages.lock().await.close();
                })
            }),
        ))
        .await;
        let stream = tokio::net::TcpStream::connect(&address).await.unwrap();
        let (client, _) = tokio_tungstenite::client_async(format!("ws://{address}/"), stream)
            .await
            .unwrap();
        (client, sender)
    }

    const SOON: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn events_reach_the_client_until_either_side_ends() {
        let (mut client, sender) = events(60_000, 60_000).await;
        client
            .send(tungstenite::Message::text("ignored"))
            .await
            .unwrap();
        for text in ["one", "two"] {
            sender.send(text.into()).await.unwrap();
            let got = client.next().await.unwrap().unwrap();
            assert_eq!(got.into_text().unwrap().as_str(), text);
        }
        client
            .send(tungstenite::Message::binary(vec![1]))
            .await
            .unwrap();
        tokio::time::timeout(SOON, sender.closed()).await.unwrap();

        let (mut client, sender) = events(60_000, 60_000).await;
        client.close(None).await.unwrap();
        let end = tokio::time::timeout(SOON, client.next()).await.unwrap();
        assert!(matches!(end, Some(Ok(tungstenite::Message::Close(_)))));
        tokio::time::timeout(SOON, sender.closed()).await.unwrap();

        // The hub drops a client that is too slow.
        let (mut client, sender) = events(60_000, 60_000).await;
        drop(sender);
        let end = tokio::time::timeout(SOON, client.next()).await.unwrap();
        assert!(!matches!(end, Some(Ok(tungstenite::Message::Text(_)))));
    }

    #[tokio::test]
    async fn a_client_that_answers_no_pings_is_dropped() {
        // Never read, so tungstenite never answers.
        let (_silent, sender) = events(50, 100).await;
        tokio::time::timeout(SOON, sender.closed()).await.unwrap();

        let (mut client, sender) = events(50, 200).await;
        let reading = tokio::time::timeout(Duration::from_millis(600), async {
            while let Some(Ok(_)) = client.next().await {}
        });
        assert!(reading.await.is_err());
        assert!(!sender.is_closed());
    }

    #[tokio::test]
    async fn only_a_websocket_finds_the_event_stream() {
        let app = App::for_test(
            "[portal.terminal]\nws_ping_interval_s = 7\nws_ping_timeout_s = true",
            &[],
        );
        assert_eq!(
            ask(&app, "GET", "/v1/events/ws", "").await,
            (404, json!({"detail": "Not Found"}))
        );
        assert_eq!(
            ws_ping(&app),
            (Duration::from_secs(7), Duration::from_secs(20))
        );
    }
}
