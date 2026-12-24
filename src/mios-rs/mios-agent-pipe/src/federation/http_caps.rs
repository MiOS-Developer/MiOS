// AI-hint: Read-only routes that describe the server (verbs, tools, resources, capabilities, peers, models, cost, traces, prompts), plus the skill, deliberation, graph lookup and embeddings endpoints.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/http_caps.py, src/mios-rs/mios-agent-pipe/src/lifecycle/capreg.rs, src/mios-rs/mios-agent-pipe/src/routing/skills.rs
use crate::{
    access::policy::{match_user_cfg, user_rbac_filter},
    app::App,
    argval::strip,
    context::promptver::PromptRegistry,
    ctx, db,
    federation::a2a_client::A2aPeers,
    http,
    kernel::{
        config::{env_str, toml_section, Config},
        httpclient::DEFAULT_TIMEOUT,
    },
    lifecycle::capreg,
    memory::knowledge,
    observability::{
        cost::{CostLedger, CostModel},
        trace::Tracer,
    },
    py,
    routing::{
        dag_exec::run_template_enable,
        dci,
        embedgate::embed_slot,
        router::route,
        skills::{execute_skill, skill_fetch, skill_list, skill_to_openai_tool},
        verbcatalog::{
            load_recipe_catalog, recipe_to_openai_tool, verb_to_openai_tool, VerbCatalog,
        },
    },
    server::{
        enrich::{cap_skills, offline_posture},
        settings::Settings,
    },
    transport::{mcp_gateway::current_mcp_inventory_items, mcp_schema::mcp_tool_to_openai_tool},
};
use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State},
    http::{header::CONTENT_TYPE, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde_json::{json, Map, Value};
use std::{future::Future, net::SocketAddr, sync::Arc};

type Here = State<Arc<App>>;
type Params = Query<Vec<(String, String)>>;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/peers", get(peers))
        .route("/v1/resources", get(list_resources))
        .route("/v1/resources/read", get(read_resource))
        .route("/v1/capabilities", get(capabilities))
        .route("/v1/capabilities/dag", get(capabilities_dag))
        .route("/v1/route", post(route_plan))
        .route("/v1/cost", get(cost))
        .route("/v1/trace/{trace_id}", get(trace_read))
        .route("/v1/trace", get(trace_recent))
        .route("/v1/offline-status", get(offline_status))
        .route("/v1/prompts", get(prompts))
        .route("/v1/run-templates", get(run_templates))
        .route("/v1/verbs", get(list_verbs))
        .route("/v1/verbs/openai-tools", get(list_verbs_openai_tools))
        .route("/v1/tools", get(list_tools))
        .route("/kg/lookup", get(kg_lookup))
        .route("/skills/list", get(skills_list))
        .route("/skills/show", get(skills_show))
        .route("/skills/run", post(skills_run))
        .route("/skills/openai-tools", get(skills_openai_tools))
        .route("/dci/deliberate", post(dci_deliberate))
        .route("/dci/schema", get(dci_schema))
        .route("/v1/models", get(list_models))
        .route("/v1/embeddings", post(embeddings))
        // The Python service sets no limit; long embedding batches pass the 2 MB default.
        .layer(DefaultBodyLimit::disable())
}

// ---- requests and replies --------------------------------------------------------------------

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn bad_request(why: &str) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({"error": why}))
}

/// What the Python service answers when a handler raises.
fn internal_error() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

/// A query parameter's value; of a repeated one the last counts.
fn param<'a>(query: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = query.iter().rev().find(|(key, _)| key == name);
    found.map(|(_, value)| value.as_str())
}

fn invalid_param(name: &str, input: &str, kind: &str, why: &str) -> Response {
    let detail = json!({"type": kind, "loc": ["query", name], "msg": why, "input": input});
    reply(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({"detail": [detail]}),
    )
}

/// `include_rare`, on by default; what else is not a boolean gets the 422 reply.
fn include_rare(query: &[(String, String)]) -> Result<bool, Box<Response>> {
    let Some(text) = param(query, "include_rare") else {
        return Ok(true);
    };
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Ok(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Ok(false),
        _ => Err(Box::new(invalid_param(
            "include_rare",
            text,
            "bool_parsing",
            "Input should be a valid boolean, unable to interpret input",
        ))),
    }
}

/// An integer as the Python service's query parser reads it: single underscores between digits and a zero
/// fraction are allowed. A value too large for i64 saturates.
pub(crate) fn query_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits = match text.split_once('.') {
        Some((whole, zeros)) if !zeros.is_empty() && zeros.bytes().all(|b| b == b'0') => whole,
        Some(_) => return None,
        None => text,
    };
    let well_formed = digits
        .split('_')
        .all(|run| !run.is_empty() && run.bytes().all(|b| b.is_ascii_digit()));
    if !well_formed {
        return None;
    }
    let size = digits.replace('_', "").parse().unwrap_or(i64::MAX);
    Some(if negative { -size } else { size })
}

/// A request body as JSON; like the Python service it may be UTF-8, UTF-16 or UTF-32, told apart by its first bytes.
fn parse_json(body: &[u8]) -> Option<Value> {
    let read = |text: &str| {
        let text = py::whole_zeros(text);
        // Python's reader takes more: NaN, Infinity and half an emoji.
        let strict = serde_json::from_str(&text).ok();
        strict.or_else(|| py::loads(&text).ok())
    };
    if let Some(text) = wide_text(body) {
        return read(&text?);
    }
    let text = std::str::from_utf8(body).ok()?;
    read(text.strip_prefix('\u{feff}').unwrap_or(text))
}

/// The text of a UTF-16 or UTF-32 body, Some(None) when it is a broken one, and None for any other body.
fn wide_text(body: &[u8]) -> Option<Option<String>> {
    let (wide, big, skip) = match *body {
        [0, 0, 0xfe, 0xff, ..] => (true, true, 4),
        [0xff, 0xfe, 0, 0, ..] => (true, false, 4),
        [0xfe, 0xff, ..] => (false, true, 2),
        [0xff, 0xfe, ..] => (false, false, 2),
        [0, second, _, _, ..] => (second == 0, true, 0),
        [_, 0, third, fourth, ..] => (third == 0 && fourth == 0, false, 0),
        [0, _] => (false, true, 0),
        [_, 0] => (false, false, 0),
        _ => return None,
    };
    let size = if wide { 4 } else { 2 };
    let units = body[skip..].chunks_exact(size);
    if !units.remainder().is_empty() {
        return Some(None);
    }
    let mut codes = units.map(|unit| {
        let join = |all: u32, byte: &u8| all << 8 | u32::from(*byte);
        if big {
            unit.iter().fold(0, join)
        } else {
            unit.iter().rev().fold(0, join)
        }
    });
    Some(if wide {
        codes.map(char::from_u32).collect()
    } else {
        char::decode_utf16(codes.by_ref().map(|code| code as u16))
            .collect::<Result<_, _>>()
            .ok()
    })
}

/// The text of a body that is valid JSON.
fn json_text(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    Some(text)
}

/// The body of a request that needs a JSON object, or the reply to one that has none.
fn json_object(body: &[u8]) -> Result<Map<String, Value>, Box<Response>> {
    match parse_json(body) {
        Some(Value::Object(fields)) => Ok(fields),
        Some(_) => Err(Box::new(internal_error())),
        None => Err(Box::new(bad_request("invalid JSON body"))),
    }
}

/// `str(body.get(key, "")).strip()`
fn text_field(body: &Map<String, Value>, key: &str) -> String {
    strip(&body.get(key).map(py::str).unwrap_or_default()).into()
}

/// `body.get(key) or {}`; None when it is something else than an object.
fn object_field(body: &Map<String, Value>, key: &str) -> Option<Value> {
    match body.get(key) {
        Some(value) if py::truthy(value) => value.is_object().then(|| value.clone()),
        _ => Some(json!({})),
    }
}

/// The session a request names. The callee takes text, so an id of another type goes in as its text, or as
/// none when Python counts it as false.
fn session_field(body: &Map<String, Value>) -> Option<String> {
    let id = body.get("session_id")?;
    (id.is_string() || py::truthy(id)).then(|| py::str(id))
}

/// `value or default`, as text.
fn text_or(value: Option<&Value>, default: &str) -> String {
    match value {
        Some(value) if py::truthy(value) => py::str(value),
        _ => default.to_owned(),
    }
}

/// `{**head, **more}`
fn joined(mut head: Value, more: Value) -> Value {
    if let (Value::Object(head), Value::Object(more)) = (&mut head, more) {
        head.extend(more);
    }
    head
}

/// `{name: items, "count": len(items)}`
fn listed(name: &str, items: Vec<Value>) -> Value {
    let count = items.len();
    json!({name: items, "count": count})
}

fn rows(table: &Value) -> impl Iterator<Item = (&String, &Value)> {
    table.as_object().into_iter().flatten()
}

// ---- verbs, tools and resources --------------------------------------------------------------

/// The verbs in catalog order, rare ones only when asked for.
fn verbs(catalog: &VerbCatalog, rare: bool) -> impl Iterator<Item = (&String, &Value)> {
    rows(&catalog.verbs)
        .filter(move |(_, cfg)| rare || cfg.get("tier").and_then(Value::as_str) != Some("rare"))
}

fn verb_openai_tools(app: &Arc<App>, rare: bool) -> Vec<Value> {
    verbs(&app.part::<VerbCatalog>(), rare)
        .map(|(name, cfg)| verb_to_openai_tool(name, cfg))
        .collect()
}

/// A verb as an MCP tool.
fn verb_tool(name: &str, cfg: &Value) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (arg, about) in cfg.get("params").into_iter().flat_map(rows) {
        if !about.is_object() {
            continue;
        }
        let mut spec = json!({"type": about.get("type").cloned().unwrap_or(json!("string"))});
        if let Some(text) = about.get("desc").filter(|text| py::truthy(text)) {
            spec["description"] = text.clone();
        }
        if let Some(choices) = about.get("enum").filter(|choices| py::truthy(choices)) {
            spec["enum"] = choices.clone();
        }
        match about.get("default") {
            Some(default) => spec["default"] = default.clone(),
            None => required.push(arg),
        }
        properties.insert(arg.clone(), spec);
    }
    let or = |key: &str, default: &str| cfg.get(key).cloned().unwrap_or(json!(default));
    let permission = cfg.get("permission").filter(|tier| py::truthy(tier));
    let destructive = cfg["tier"] == "destructive" || cfg["destructive"] == true;
    // Clients may approve a read-only tool unasked, so only a declared read verb is called one.
    let annotations = if permission.is_some_and(|tier| tier == "read") && !destructive {
        json!({"readOnlyHint": true})
    } else {
        json!({"readOnlyHint": false, "destructiveHint": destructive})
    };
    json!({
        "name": name,
        "description": or("desc", ""),
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": annotations,
        "_meta": {
            "mios/section": or("section", ""),
            "mios/tier": or("tier", "common"),
            "mios/permission": permission.cloned().unwrap_or(json!("read")),
        },
    })
}

async fn list_verbs(State(app): Here, Query(query): Params) -> Response {
    let rare = match include_rare(&query) {
        Ok(rare) => rare,
        Err(refused) => return *refused,
    };
    let tools: Vec<_> = verbs(&app.part::<VerbCatalog>(), rare)
        .map(|(name, cfg)| verb_tool(name, cfg))
        .collect();
    Json(json!({"tools": tools})).into_response()
}

async fn list_verbs_openai_tools(State(app): Here, Query(query): Params) -> Response {
    let mut tools = match include_rare(&query) {
        Ok(rare) => verb_openai_tools(&app, rare),
        Err(refused) => return *refused,
    };
    let external = current_mcp_inventory_items(&app);
    tools.extend(
        external
            .iter()
            .map(|(key, info)| mcp_tool_to_openai_tool(key, info)),
    );
    Json(listed("tools", tools)).into_response()
}

async fn list_tools(State(app): Here, Query(query): Params) -> Response {
    let mut tools = match include_rare(&query) {
        Ok(rare) => verb_openai_tools(&app, rare),
        Err(refused) => return *refused,
    };
    // Recipes that do not load leave the rest of the list standing.
    let recipes = load_recipe_catalog(&app).unwrap_or_default();
    tools.extend(rows(&recipes).map(|(name, cfg)| recipe_to_openai_tool(name, cfg)));
    let skills = skill_list(&app, "promoted", None, 200).await;
    tools.extend(skills.iter().map(skill_to_openai_tool));
    Json(counted_tools(user_rbac_filter(&app, tools))).into_response()
}

fn counted_tools(tools: Vec<Value>) -> Value {
    let named = |prefix: &str| {
        let name = |tool: &Value| py::str_or_empty(&tool["function"]["name"]);
        tools.iter().filter(|t| name(t).starts_with(prefix)).count()
    };
    let (recipes, skills) = (named("mios_recipe__"), named("mios_skill__"));
    let verbs = tools.len() - recipes - skills;
    let mut list = listed("tools", tools);
    list["counts"] = json!({"verbs": verbs, "recipes": recipes, "skills": skills});
    list
}

async fn list_resources(State(app): Here) -> Response {
    let mut resources: Vec<_> = rows(&app.part::<VerbCatalog>().verbs)
        .map(|(name, cfg)| capreg::verb_to_mcp_resource(name, cfg))
        .collect();
    let recipes = load_recipe_catalog(&app).unwrap_or_default();
    resources.extend(rows(&recipes).map(|(name, cfg)| capreg::recipe_to_mcp_resource(name, cfg)));
    let skills = skill_list(&app, "all", None, 1000).await;
    resources.extend(skills.iter().map(capreg::skill_to_mcp_resource));
    Json(listed("resources", resources)).into_response()
}

async fn read_resource(State(app): Here, Query(query): Params) -> Response {
    let uri = py::strip(param(&query, "uri").unwrap_or_default());
    let missing = |why: String| reply(StatusCode::NOT_FOUND, json!({"error": why}));
    let definition = |cfg: &Value| ("application/json", py::json(cfg).pretty(2, false, false));
    let (mime, text) = if let Some(name) = uri.strip_prefix("mios://skill/") {
        let skills = skill_list(&app, "all", None, 1000).await;
        let Some(row) = skills.iter().find(|row| py::str(&row["name"]) == name) else {
            return missing(format!("no such skill: {name}"));
        };
        let about = text_or(row.get("description"), "");
        ("text/markdown", text_or(row.get("body"), &about))
    } else if let Some(name) = uri.strip_prefix("mios://recipe/") {
        let recipes = match load_recipe_catalog(&app) {
            Ok(recipes) => recipes,
            Err(why) => return reply(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": why})),
        };
        match recipes.get(name) {
            Some(cfg) => definition(cfg),
            None => return missing(format!("no such recipe: {name}")),
        }
    } else if let Some(name) = uri.strip_prefix("mios://verb/") {
        match app.part::<VerbCatalog>().verbs.get(name) {
            Some(cfg) => definition(cfg),
            None => return missing(format!("no such verb: {name}")),
        }
    } else {
        return missing(format!("unknown resource uri: {uri}"));
    };
    Json(json!({"contents": [{"uri": uri, "mimeType": mime, "text": text}]})).into_response()
}

// ---- capabilities, peers and routing ---------------------------------------------------------

async fn capabilities(State(app): Here) -> Json<Value> {
    let (_, rules) = match_user_cfg(&app);
    let limit = rules.as_ref().and_then(|rules| rules.get("max_permission"));
    let ceiling = text_or(limit, "interactive");
    let recipes = toml_section(&app, "recipes");
    let verbs = &app.part::<VerbCatalog>().verbs;
    Json(
        match capreg::build_capability_manifest(verbs, &recipes, &ceiling, &cap_skills(&app)) {
            Ok(manifest) => json!({
                "object": "mios.capability.manifest",
                "ceiling": ceiling,
                "summary": capreg::manifest_summary(&manifest),
                "data": manifest,
            }),
            Err(why) => {
                json!({"object": "mios.capability.manifest", "error": why, "data": []})
            }
        },
    )
}

async fn capabilities_dag(State(app): Here) -> Json<Value> {
    let recipes = toml_section(&app, "recipes");
    let verbs = &app.part::<VerbCatalog>().verbs;
    Json(
        match capreg::build_capability_dag(verbs, &recipes, &cap_skills(&app)) {
            Ok(dag) => {
                let count = |key: &str| dag[key].as_array().map_or(0, Vec::len);
                let counts = json!({
                    "nodes": count("nodes"),
                    "edges": count("edges"),
                    "cycles": count("cycles"),
                    "dangling": count("dangling"),
                });
                joined(
                    json!({"object": "mios.capability.dag", "counts": counts}),
                    dag,
                )
            }
            Err(why) => {
                json!({"object": "mios.capability.dag", "error": why, "nodes": [], "edges": []})
            }
        },
    )
}

/// The peers this node knows, which other nodes pull in each gossip round.
async fn peers(State(app): Here) -> Json<Value> {
    let digest: Result<Vec<_>, String> = app
        .part::<A2aPeers>()
        .lock()
        .peers
        .iter()
        .map(|(id, peer)| {
            let beat = peer.get("heartbeat").filter(|beat| py::truthy(beat));
            let beat = beat.map_or(Some(1), py::int);
            Ok(json!({
                "id": id,
                "endpoint": text_or(peer.get("url"), ""),
                "heartbeat": beat.ok_or_else(|| format!("the heartbeat of peer {id} is no number"))?,
            }))
        })
        .collect();
    Json(match digest {
        Ok(peers) => json!({"object": "mios.peer.digest", "peers": peers}),
        Err(why) => json!({"object": "mios.peer.digest", "error": why, "peers": []}),
    })
}

/// How a refined plan, bare or under `refined`, would be routed; nothing runs.
async fn route_plan(State(app): Here, body: Bytes) -> Json<Value> {
    let body = parse_json(&body).unwrap_or_default();
    let refined = body.get("refined").unwrap_or(&body);
    let decision = route(&app, Some(refined));
    Json(joined(
        json!({"object": "mios.route_decision"}),
        decision.to_dict(),
    ))
}

// ---- the state of the service ----------------------------------------------------------------

async fn cost(State(app): Here) -> Json<Value> {
    let settings = app.part::<Settings>();
    let budget = settings.cost_budget_usd;
    let model = app.part::<CostModel>();
    let ledger = app.part::<CostLedger>();
    Json(joined(
        json!({
            "object": "mios.cost",
            "enabled": settings.cost_accounting_enable,
            "budget_usd": budget,
            "over_budget": ledger.over_budget(budget),
            "model": {
                "gpu_watts": model.gpu_watts,
                "usd_per_kwh": model.usd_per_kwh,
                "remote_usd_per_mtok": model.remote_usd_per_mtok,
            },
        }),
        ledger.snapshot(),
    ))
}

async fn trace_read(State(app): Here, Path(trace_id): Path<String>) -> Json<Value> {
    let tracer = app.part::<Tracer>();
    let spans = tracer.get_trace(&trace_id);
    Json(json!({
        "object": "mios.trace",
        "trace_id": trace_id,
        "enabled": tracer.enabled,
        "span_count": spans.len(),
        "spans": spans,
    }))
}

async fn trace_recent(State(app): Here) -> Json<Value> {
    let tracer = app.part::<Tracer>();
    let mut list = joined(json!({"object": "mios.trace.list"}), tracer.stats());
    list["recent"] = tracer.recent(50).into();
    Json(list)
}

async fn offline_status(State(app): Here) -> Json<Value> {
    let mut status = joined(
        json!({"object": "mios.offline_status"}),
        offline_posture(&app),
    );
    status["ts"] = json!(py::now() as i64);
    Json(status)
}

async fn prompts(State(app): Here) -> Json<Value> {
    let prompts = app.part::<PromptRegistry>().snapshot();
    let count = prompts.as_object().map_or(0, Map::len);
    Json(json!({"object": "mios.prompt_registry", "count": count, "prompts": prompts}))
}

async fn run_templates(State(app): Here) -> Json<Value> {
    const RECENT: &str =
        "SELECT class, summary, node_count, ts FROM run_template ORDER BY ts DESC LIMIT 50";
    let answer = db::read(&app, &format!("{RECENT};"), Some(RECENT), &Value::Null).await;
    let statements = answer.as_ref().and_then(Value::as_array);
    let templates = statements
        .into_iter()
        .flatten()
        .rev()
        .find_map(|statement| statement.get("result")?.as_array().cloned())
        .unwrap_or_default();
    Json(json!({
        "object": "mios.run_templates",
        "enabled": run_template_enable(&app),
        "count": templates.len(),
        "templates": templates,
    }))
}

// ---- models and embeddings -------------------------------------------------------------------

async fn list_models(State(app): Here) -> Response {
    let name = text_or(toml_section(&app, "ai").get("agent_model"), "MiOS AI");
    // The web front end keeps its settings under this id, so sharing it avoids a second entry for the same agent.
    let id = text_or(toml_section(&app, "owui").get("model_id"), &name);
    let window = json!(env_str(&app, "MIOS_AGENT_PIPE_CTX", "65536"));
    let Some(window) = py::int(&window) else {
        crate::error!("MIOS_AGENT_PIPE_CTX is not a number");
        return internal_error();
    };
    let models = json!([{
        "id": id,
        "object": "model",
        "created": py::now() as i64,
        "owned_by": "mios",
        "max_model_len": window,
        "context_length": window,
        "max_context_length": window,
        "context_window": window,
        "max_context_window": window,
        "slug": id,
        "name": name,
        "display_name": name,
        "supported_in_api": true,
        "visibility": "list",
        "supported_reasoning_levels": ["low", "medium", "high"],
        "default_reasoning_level": "medium",
        "shell_type": "unified_exec",
        "input_modalities": ["text", "image"],
    }]);
    Json(json!({"object": "list", "data": models, "models": models})).into_response()
}

async fn embeddings(
    State(app): Here,
    client: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let inputs = parse_json(&body)
        .and_then(|body| body.get("input")?.as_array().map(Vec::len))
        .unwrap_or(1);
    let caller = match client {
        Some(Extension(ConnectInfo(from))) => format!("proxy:{}", from.ip()),
        None => "proxy:?".to_owned(),
    };
    let url = format!("{}/embeddings", app.part::<Config>().backend);
    let passed = ["authorization", "content-type"]
        .into_iter()
        .filter_map(|name| {
            let value = headers.get_all(name).iter().next_back()?.to_str().ok()?;
            Some((name.to_owned(), value.to_owned()))
        });
    let request = http::Request::new("POST", url)
        .headers(passed)
        .body(body)
        .timeout(DEFAULT_TIMEOUT);
    let _slot = embed_slot(&app, &caller, true, inputs).await;
    forward(request).await
}

/// The backend's status and JSON; 502 when it cannot be reached. The JSON is checked but passed on as it came:
/// reading and writing the vectors again would change last digits.
async fn forward(request: http::Request) -> Response {
    let answer = async {
        let response = request.send().await?;
        Ok::<_, http::Error>((response.status, response.bytes().await?))
    };
    match answer.await {
        Ok((status, bytes)) => match (StatusCode::from_u16(status), json_text(&bytes)) {
            (Ok(status), Some(text)) => {
                let kind = [(CONTENT_TYPE, "application/json")];
                (status, kind, text.to_owned()).into_response()
            }
            _ => {
                crate::error!("embeddings proxy: the backend's {status} reply is not JSON");
                internal_error()
            }
        },
        Err(why) => {
            crate::warning!("embeddings proxy failed: {why}");
            let error = json!({"message": why.to_string(), "type": "backend_error"});
            reply(StatusCode::BAD_GATEWAY, json!({"error": error}))
        }
    }
}

// ---- graph lookup, skills and deliberation ---------------------------------------------------

async fn kg_lookup(State(app): Here, Query(query): Params) -> Response {
    let phrase = param(&query, "phrase").unwrap_or_default();
    if phrase.is_empty() {
        return bad_request("phrase query param required");
    }
    let found = knowledge::kg_lookup(&app, phrase).await;
    let status = match found {
        Some(_) => StatusCode::OK,
        None => StatusCode::NOT_FOUND,
    };
    reply(status, json!({"match": found, "phrase": phrase}))
}

async fn skills_list(State(app): Here, Query(query): Params) -> Response {
    let limit = param(&query, "limit").unwrap_or("200");
    let Some(limit) = query_int(limit) else {
        return invalid_param(
            "limit",
            limit,
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        );
    };
    let limit = if limit == 0 {
        200
    } else {
        limit.clamp(1, 1000)
    };
    let status = match param(&query, "status") {
        None => "promoted",
        Some("") => "all",
        Some(status) => status,
    };
    let source = param(&query, "source").filter(|source| !source.is_empty());
    let skills = skill_list(&app, status, source, limit).await;
    Json(listed("skills", skills)).into_response()
}

async fn skills_show(State(app): Here, Query(query): Params) -> Response {
    let name = param(&query, "name").unwrap_or_default();
    if name.is_empty() {
        return bad_request("name query param required");
    }
    match skill_fetch(&app, name).await.filter(py::truthy) {
        Some(skill) => Json(json!({"skill": skill})).into_response(),
        None => reply(StatusCode::NOT_FOUND, json!({"skill": null, "name": name})),
    }
}

/// Work with effects and a record of its own: it finishes even when the client leaves, which drops the handler, but
/// not when the client's permission ends.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    ctx::spawn_held(work).await.ok().flatten()
}

async fn skills_run(State(app): Here, body: Bytes) -> Response {
    let body = match json_object(&body) {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let name = text_field(&body, "name");
    if name.is_empty() {
        return bad_request("name required");
    }
    let Some(params) = object_field(&body, "params") else {
        return bad_request("params must be an object");
    };
    let session = session_field(&body);
    let run = async move { execute_skill(&app, &name, &params, session.as_deref()).await };
    let Some(result) = to_the_end(run).await else {
        return internal_error();
    };
    let status = if py::truthy(&result["success"]) {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    reply(status, result)
}

async fn skills_openai_tools(State(app): Here) -> Json<Value> {
    let skills = skill_list(&app, "promoted", None, 200).await;
    let tools: Vec<_> = skills.iter().map(skill_to_openai_tool).collect();
    Json(listed("tools", tools))
}

async fn dci_deliberate(State(app): Here, body: Bytes) -> Response {
    let body = match json_object(&body) {
        Ok(body) => body,
        Err(refused) => return *refused,
    };
    let user_text = text_field(&body, "user_text");
    if user_text.is_empty() {
        return bad_request("user_text required");
    }
    let Some(envelope) = object_field(&body, "envelope") else {
        return bad_request("envelope must be an object");
    };
    // A limit that is no number leaves the configured one in force.
    let rounds = body.get("r_max").and_then(py::int).map(|n| n.clamp(1, 5));
    let session = body.get("session_id").cloned().unwrap_or_default();
    let run = async move { dci::run_dci_flow(&app, &user_text, &envelope, &session, rounds).await };
    match to_the_end(run).await {
        Some(Ok(result)) => Json(result).into_response(),
        Some(Err(why)) => {
            crate::warning!("dci deliberate failed: {why}");
            internal_error()
        }
        None => internal_error(),
    }
}

async fn dci_schema(State(app): Here) -> Json<Value> {
    Json(json!({
        "acts": dci::dci_acts(),
        "act_names": dci::dci_act_names(),
        "response_schema": dci::dci_act_schema(),
        "enabled": app.part::<dci::Dci>().enabled,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn read(response: Response) -> (u16, String) {
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let body = body.await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn call(app: &Arc<App>, method: &str, path: &str, body: &str) -> (u16, String) {
        let request = Request::builder().method(method).uri(path);
        let request = request.body(Body::from(body.to_owned())).unwrap();
        read(
            router()
                .with_state(app.clone())
                .oneshot(request)
                .await
                .unwrap(),
        )
        .await
    }

    #[test]
    fn a_verb_is_described_as_an_mcp_tool() {
        let open = json!({"desc": "open an app", "section": "os", "tier": "common", "permission": "read",
        "params": {
            "name": {"type": "string", "desc": "app", "enum": ["a", "b"]},
            "wait": {"type": "integer", "default": null},
            "note": "not a parameter",
        }});
        assert_eq!(
            verb_tool("open_app", &open).to_string(),
            concat!(
                r#"{"name":"open_app","description":"open an app","inputSchema":{"type":"object","properties":{"#,
                r#""name":{"type":"string","description":"app","enum":["a","b"]},"wait":{"type":"integer","default":null}},"#,
                r#""required":["name"],"additionalProperties":false},"annotations":{"readOnlyHint":true},"#,
                r#""_meta":{"mios/section":"os","mios/tier":"common","mios/permission":"read"}}"#
            )
        );
        let hints = |cfg: Value| verb_tool("v", &cfg)["annotations"].clone();
        let writes = json!({"readOnlyHint": false, "destructiveHint": false});
        let destroys = json!({"readOnlyHint": false, "destructiveHint": true});
        assert_eq!(hints(json!({"permission": "admin"})), writes);
        assert_eq!(
            hints(json!({"permission": "read", "destructive": 1}))["readOnlyHint"],
            true
        );
        assert_eq!(
            hints(json!({"permission": "read", "destructive": true})),
            destroys
        );
        assert_eq!(hints(json!({"tier": "destructive"})), destroys);
        // A verb without a permission counts as read elsewhere, but is not advertised as read-only.
        let undeclared = verb_tool("v", &json!({}));
        assert_eq!(undeclared["annotations"], writes);
        assert_eq!(undeclared["_meta"]["mios/permission"], "read");
    }

    #[test]
    fn integers_in_a_query_are_read_as_before() {
        let read = [
            ("1.0", 1),
            (" 1_000 ", 1000),
            ("+5", 5),
            ("0", 0),
            ("-0", 0),
            ("-3", -3),
            ("007", 7),
            ("3.000", 3),
            ("0_1", 1),
            ("99999999999999999999999", i64::MAX),
        ];
        for (text, number) in read {
            assert_eq!(query_int(text), Some(number), "{text}");
        }
        for text in [
            "", "abc", "+-1", "-+1", "1.5", "1.", ".0", "1e3", "--1", "1__0", "_1", "1_",
            "\u{663}", "- 1",
        ] {
            assert_eq!(query_int(text), None, "{text}");
        }
    }

    #[tokio::test]
    async fn a_malformed_query_gets_the_422_reply() {
        let app = App::for_test("", &[]);
        assert_eq!(
            call(&app, "GET", "/skills/list?limit=7&limit=1.5", "").await,
            (422, r#"{"detail":[{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"1.5"}]}"#.into())
        );
        for path in ["/v1/verbs", "/v1/tools", "/v1/verbs/openai-tools"] {
            assert_eq!(
                call(&app, "GET", &format!("{path}?include_rare=%20off"), "").await,
                (422, r#"{"detail":[{"type":"bool_parsing","loc":["query","include_rare"],"msg":"Input should be a valid boolean, unable to interpret input","input":" off"}]}"#.into())
            );
        }
    }

    #[tokio::test]
    async fn bad_requests_are_refused_before_anything_runs() {
        let app = App::for_test("", &[]);
        for (path, body, status, answer) in [
            ("/skills/run", "", 400, r#"{"error":"invalid JSON body"}"#),
            ("/skills/run", "[1]", 500, "Internal Server Error"),
            (
                "/skills/run",
                r#"{"name":" "}"#,
                400,
                r#"{"error":"name required"}"#,
            ),
            (
                "/skills/run",
                r#"{"name":"a","params":[1]}"#,
                400,
                r#"{"error":"params must be an object"}"#,
            ),
            (
                "/dci/deliberate",
                "{",
                400,
                r#"{"error":"invalid JSON body"}"#,
            ),
            ("/dci/deliberate", "null", 500, "Internal Server Error"),
            (
                "/dci/deliberate",
                "{}",
                400,
                r#"{"error":"user_text required"}"#,
            ),
            (
                "/dci/deliberate",
                r#"{"user_text":"q","envelope":"s"}"#,
                400,
                r#"{"error":"envelope must be an object"}"#,
            ),
        ] {
            assert_eq!(
                call(&app, "POST", path, body).await,
                (status, answer.into()),
                "{path} {body}"
            );
        }
        for (path, status, answer) in [
            (
                "/skills/show",
                400,
                r#"{"error":"name query param required"}"#,
            ),
            (
                "/kg/lookup?phrase=",
                400,
                r#"{"error":"phrase query param required"}"#,
            ),
            (
                "/v1/resources/read",
                404,
                r#"{"error":"unknown resource uri: "}"#,
            ),
            (
                "/v1/resources/read?uri=%1cmios://verb/x%1f",
                404,
                r#"{"error":"no such verb: x"}"#,
            ),
        ] {
            assert_eq!(
                call(&app, "GET", path, "").await,
                (status, answer.into()),
                "{path}"
            );
        }
    }

    #[test]
    fn request_fields_follow_the_python_rules() {
        let body = json_object(b"\xef\xbb\xbf{\"name\": null, \"params\": [], \"session_id\": 5}")
            .unwrap();
        assert_eq!(text_field(&body, "name"), "None");
        let blank = json_object(br#"{"name": " \u001f\u00a0"}"#).unwrap();
        assert_eq!(text_field(&blank, "name"), "");
        assert_eq!(object_field(&body, "params"), Some(json!({})));
        assert_eq!(session_field(&body).as_deref(), Some("5"));
        assert_eq!(session_field(&Map::new()), None);
    }

    #[test]
    fn a_body_may_be_utf16_or_utf32() {
        let text = "{\"name\": \"é\u{1f600}\"}";
        let sixteen = |mark: bool, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            let mark = mark.then_some(0xfeff);
            mark.into_iter()
                .chain(text.encode_utf16())
                .flat_map(bytes)
                .collect()
        };
        let wide = |bytes: fn(u32) -> [u8; 4]| -> Vec<u8> {
            text.chars().flat_map(|c| bytes(c.into())).collect()
        };
        for body in [
            text.as_bytes().to_vec(),
            sixteen(true, u16::to_le_bytes),
            sixteen(true, u16::to_be_bytes),
            sixteen(false, u16::to_le_bytes),
            sixteen(false, u16::to_be_bytes),
            wide(u32::to_le_bytes),
            wide(u32::to_be_bytes),
        ] {
            assert_eq!(parse_json(&body), Some(json!({"name": "é\u{1f600}"})));
        }
        assert_eq!(parse_json(b"5\0"), Some(json!(5)));
        assert_eq!(
            parse_json(br#"{"ok": NaN, "text": "a \ud83d"}"#),
            Some(json!({"ok": null, "text": "a \u{fffd}"}))
        );
        for broken in [&b"{\0}"[..], b"\xff\xfe{\0\0\xd8", b"\0", b""] {
            assert_eq!(parse_json(broken), None);
        }
    }

    #[tokio::test]
    async fn started_work_outlives_its_request() {
        let (done, finished) = tokio::sync::oneshot::channel();
        let work = to_the_end(async {
            tokio::task::yield_now().await;
            let _ = done.send(());
            Value::Null
        });
        let mut work = Box::pin(work);
        assert!(futures_util::poll!(&mut work).is_pending());
        drop(work);
        assert_eq!(finished.await, Ok(()));
        assert_eq!(to_the_end(async { json!(1) }).await, Some(json!(1)));
    }

    #[test]
    fn tools_are_counted_by_the_kind_their_name_shows() {
        let tool = |name: &str| json!({"function": {"name": name}});
        let tools = vec![
            tool("v"),
            tool("mios_recipe__r"),
            tool("mios_skill__s"),
            json!({}),
        ];
        let list = counted_tools(tools);
        assert_eq!(list["count"], 4);
        assert_eq!(
            list["counts"],
            json!({"verbs": 2, "recipes": 1, "skills": 1})
        );
    }

    #[tokio::test]
    async fn peers_are_listed_with_their_heartbeat() {
        let app = App::for_test("", &[]);
        let put = |id: &str, peer: Value| {
            app.part::<A2aPeers>().lock().peers.insert(id.into(), peer);
        };
        put("a", json!({"url": "http://host:1", "heartbeat": 3}));
        put("b", json!({"heartbeat": 0}));
        assert_eq!(
            call(&app, "GET", "/v1/peers", "").await.1,
            r#"{"object":"mios.peer.digest","peers":[{"id":"a","endpoint":"http://host:1","heartbeat":3},{"id":"b","endpoint":"","heartbeat":1}]}"#
        );
        put("c", json!({"heartbeat": "soon"}));
        let (status, body) = call(&app, "GET", "/v1/peers", "").await;
        assert_eq!(status, 200);
        assert!(
            body.contains("error") && body.ends_with(r#""peers":[]}"#),
            "{body}"
        );
    }

    #[tokio::test]
    async fn one_model_is_advertised_under_the_configured_id() {
        let listed = |toml: &'static str, env: &'static [(&str, &str)]| async move {
            let (status, body) = call(&App::for_test(toml, env), "GET", "/v1/models", "").await;
            (
                status,
                serde_json::from_str::<Value>(&body).unwrap_or_default(),
            )
        };
        let (_, plain) = listed("", &[]).await;
        assert_eq!(plain["data"][0]["id"], "MiOS AI");
        assert_eq!(plain["data"][0]["context_length"], 65536);
        let (_, body) = listed(
            "[ai]\nagent_model = 'Local'\n[owui]\nmodel_id = 'mios-ai'",
            &[("MIOS_AGENT_PIPE_CTX", "8192")],
        )
        .await;
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
        assert_eq!(body["models"], body["data"]);
        let model = &body["data"][0];
        assert_eq!(
            (&model["id"], &model["name"]),
            (&json!("mios-ai"), &json!("Local"))
        );
        assert_eq!(model["max_model_len"], 8192);
        assert_eq!(listed("", &[("MIOS_AGENT_PIPE_CTX", "big")]).await.0, 500);
    }

    #[tokio::test]
    async fn the_embeddings_backend_answers_through_the_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let backend = Router::new()
            .route(
                "/busy",
                post(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error": "busy"})),
                    )
                }),
            )
            .route(
                "/vectors",
                post(|| async { r#"{"e": [-9.433050469559873]}"# }),
            )
            .route("/html", post(|| async { "<html>" }));
        let server = tokio::spawn(async move { axum::serve(listener, backend).await });
        let send = |path: &str| {
            let request = http::Request::new("POST", format!("{base}{path}"));
            async { read(forward(request).await).await }
        };
        assert_eq!(send("/busy").await, (429, r#"{"error":"busy"}"#.into()));
        assert_eq!(
            send("/vectors").await,
            (200, r#"{"e": [-9.433050469559873]}"#.into())
        );
        assert_eq!(send("/html").await, (500, "Internal Server Error".into()));
        server.abort();
        let _ = server.await;
        let (status, body) = send("/busy").await;
        assert_eq!(status, 502);
        assert!(body.contains(r#""type":"backend_error""#), "{body}");
    }
}
