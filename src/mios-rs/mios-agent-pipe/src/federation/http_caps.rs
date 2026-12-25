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
    py::loads_bytes(body).ok()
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
    use axum::{
        body::Body,
        http::{Request, Uri},
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net,
    };
    use tower::ServiceExt;

    #[test]
    fn verbs_and_requests_are_read_as_in_python() {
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
            ),
            "a verb as an MCP tool"
        );
        let reads = json!({"readOnlyHint": true});
        let writes = json!({"readOnlyHint": false, "destructiveHint": false});
        let destroys = json!({"readOnlyHint": false, "destructiveHint": true});
        for (cfg, hints, permission) in [
            (json!({"permission": "admin"}), &writes, "admin"),
            (
                json!({"permission": "read", "destructive": 1}),
                &reads,
                "read",
            ),
            (
                json!({"permission": "read", "destructive": true}),
                &destroys,
                "read",
            ),
            (json!({"tier": "destructive"}), &destroys, "read"),
            // Without a permission it counts as read elsewhere, but is not advertised as read-only.
            (json!({}), &writes, "read"),
        ] {
            let tool = verb_tool("v", &cfg);
            assert_eq!(&tool["annotations"], hints, "{cfg}");
            assert_eq!(tool["_meta"]["mios/permission"], permission, "{cfg}");
        }

        let named = |name: &str| json!({"function": {"name": name}});
        let tools = ["v", "mios_recipe__r", "mios_skill__s"].map(named);
        let list = counted_tools([&tools[..], &[json!({})]].concat());
        assert_eq!(list["count"], 4, "counted tools");
        let counts = json!({"verbs": 2, "recipes": 1, "skills": 1});
        assert_eq!(list["counts"], counts, "counted tools");

        for (text, number) in [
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
        ] {
            assert_eq!(query_int(text), Some(number), "query integer {text:?}");
        }
        for text in "|abc|+-1|-+1|1.5|1.|.0|1e3|--1|1__0|_1|1_|\u{663}|- 1".split('|') {
            assert_eq!(query_int(text), None, "query integer {text:?}");
        }

        let text = "{\"name\": \"é\u{1f600}\"}";
        let sixteen = |mark: &str, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            let units = mark.encode_utf16().chain(text.encode_utf16());
            units.flat_map(bytes).collect()
        };
        let wide = |bytes: fn(u32) -> [u8; 4]| -> Vec<u8> {
            text.chars().flat_map(|c| bytes(c.into())).collect()
        };
        for (label, body) in [
            ("UTF-8", text.as_bytes().to_vec()),
            ("marked UTF-16LE", sixteen("\u{feff}", u16::to_le_bytes)),
            ("marked UTF-16BE", sixteen("\u{feff}", u16::to_be_bytes)),
            ("UTF-16LE", sixteen("", u16::to_le_bytes)),
            ("UTF-16BE", sixteen("", u16::to_be_bytes)),
            ("UTF-32LE", wide(u32::to_le_bytes)),
            ("UTF-32BE", wide(u32::to_be_bytes)),
        ] {
            assert_eq!(
                parse_json(&body),
                Some(json!({"name": "é\u{1f600}"})),
                "{label}"
            );
        }
        for (body, value) in [
            (&b"5\0"[..], Some("5")),
            (
                br#"{"ok": NaN, "text": "a \ud83d"}"#,
                Some("{\"ok\":null,\"text\":\"a \u{fffd}\"}"),
            ),
            (b"[-0]", Some("[0]")),
            (
                br#"{"intent":"dag","n":NaN}"#,
                Some(r#"{"intent":"dag","n":null}"#),
            ),
            (b"{\0}", None),
            (b"\xff\xfe{\0\0\xd8", None),
            (b"\0", None),
            (b"", None),
        ] {
            let got = parse_json(body).map(|value| value.to_string());
            assert_eq!(got.as_deref(), value, "{}", body.escape_ascii());
        }

        let body = b"\xef\xbb\xbf{\"none\": null, \"blank\": \" \\u001f\\u00a0\", \"params\": [], \"session_id\": 5}";
        let body = json_object(body).unwrap();
        assert_eq!(text_field(&body, "none"), "None", "null as text");
        assert_eq!(text_field(&body, "blank"), "", "blank text");
        assert_eq!(
            object_field(&body, "params"),
            Some(json!({})),
            "empty list as object"
        );
        assert_eq!(
            session_field(&body).as_deref(),
            Some("5"),
            "a number as session"
        );
        assert_eq!(session_field(&Map::new()), None, "no session");
    }

    /// A model server, embeddings backend and SQL endpoint in one.
    async fn answer(headers: HeaderMap, uri: Uri, body: String) -> Response {
        let json = |status: u16, body: Value| reply(StatusCode::from_u16(status).unwrap(), body);
        match uri.path() {
            "/sql" => {
                let skill = json!({"name": "deploy", "description": "d", "status": "promoted", "id": "skill:1",
                    "body": {"steps": [{"verb": "open_app", "args": {"name": "$app"}}]}});
                let app = json!({"short_name": "firefox"});
                let rows = if body.contains("status = \"promoted\"")
                    || body.contains("name = \"deploy\"")
                {
                    json!([skill])
                } else if body.contains("ORDER BY name") {
                    json!([skill, {"name": "draft"}])
                } else if body.contains("phrase = 'browser'") {
                    json!([{"phrase": "browser", "apps": [app]}])
                } else {
                    json!([])
                };
                json(200, json!([{"result": rows}]))
            }
            "/v1/embeddings" => {
                let sent = |name: &str| {
                    headers
                        .get(name)
                        .map(|value| value.to_str().unwrap().to_owned())
                };
                let sent = ["authorization", "content-type", "x-drop"].map(sent);
                json(
                    201,
                    json!({"data": [[0.1, 0.2]], "sent": sent, "body": body}),
                )
            }
            "/busy/embeddings" => json(429, json!({"error": "busy"})),
            "/vectors/embeddings" => r#"{"e": [-9.433050469559873]}"#.into_response(),
            "/html/embeddings" => "<html>".into_response(),
            "/v1/chat/completions" => {
                let said = r#"{"act": "recommend", "content": "go", "confidence": 0.8}"#;
                json(200, json!({"choices": [{"message": {"content": said}}]}))
            }
            path => panic!("{path} was asked for"),
        }
    }

    /// `request` is `METHOD PATH` or `METHOD PATH BODY`.
    async fn call(app: &Arc<App>, request: &str) -> (u16, String) {
        let (method, rest) = request.split_once(' ').unwrap();
        let (path, body) = rest.split_once(' ').unwrap_or((rest, ""));
        let request = Request::builder().method(method).uri(path);
        let request = request
            .header("Authorization", "Bearer k")
            .header("Content-Type", "application/json")
            .header("X-Drop", "y");
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let service = router().with_state(app.clone());
        let response = service.oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let body = body.await.unwrap().to_vec();
        (status, String::from_utf8(body).unwrap())
    }

    /// The part of a value under keys and indexes divided by dots. `*` takes every item, and a text is read as JSON.
    fn part(value: &Value, path: &str) -> Value {
        if let (Some(text), false) = (value.as_str(), path.is_empty()) {
            return part(&serde_json::from_str(text).unwrap(), path);
        }
        let (key, rest) = path.split_once('.').unwrap_or((path, ""));
        match (key, key.parse::<usize>()) {
            ("", _) => value.clone(),
            ("*", _) => value
                .as_array()
                .unwrap()
                .iter()
                .map(|v| part(v, rest))
                .collect(),
            (_, Ok(at)) => part(&value[at], rest),
            _ => part(&value[key], rest),
        }
    }

    /// Each request, with its body if it has one, on an App of its own; after ` => ` the status and, where it is
    /// given, the exact reply. The lines below one are parts of its reply, as `part` finds them.
    const CASES: &str = r#"
        GET /skills/list?limit=7&limit=1.5 => 422 {"detail":[{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"1.5"}]}
        GET /v1/verbs?include_rare=%20off => 422 {"detail":[{"type":"bool_parsing","loc":["query","include_rare"],"msg":"Input should be a valid boolean, unable to interpret input","input":" off"}]}
        GET /v1/tools?include_rare=%20off => 422 {"detail":[{"type":"bool_parsing","loc":["query","include_rare"],"msg":"Input should be a valid boolean, unable to interpret input","input":" off"}]}
        GET /v1/verbs/openai-tools?include_rare=%20off => 422 {"detail":[{"type":"bool_parsing","loc":["query","include_rare"],"msg":"Input should be a valid boolean, unable to interpret input","input":" off"}]}
        POST /skills/run => 400 {"error":"invalid JSON body"}
        POST /skills/run [1] => 500 Internal Server Error
        POST /skills/run {} => 400 {"error":"name required"}
        POST /skills/run {"name":" "} => 400 {"error":"name required"}
        POST /skills/run {"name":"a","params":[1]} => 400 {"error":"params must be an object"}
        POST /dci/deliberate { => 400 {"error":"invalid JSON body"}
        POST /dci/deliberate null => 500 Internal Server Error
        POST /dci/deliberate {} => 400 {"error":"user_text required"}
        POST /dci/deliberate {"user_text":""} => 400 {"error":"user_text required"}
        POST /dci/deliberate MARK{"user_text":"\u001c\u001f"} => 400 {"error":"user_text required"}
        POST /dci/deliberate {"user_text":"q","envelope":"s"} => 400 {"error":"envelope must be an object"}
        GET /skills/show => 400 {"error":"name query param required"}
        GET /skills/show?name=nope => 404 {"skill":null,"name":"nope"}
        GET /kg/lookup?phrase= => 400 {"error":"phrase query param required"}
        GET /kg/lookup?phrase=nope => 404 {"match":null,"phrase":"nope"}
        GET /v1/resources/read => 404 {"error":"unknown resource uri: "}
        GET /v1/resources/read?uri=%1cmios://verb/x%1f => 404 {"error":"no such verb: x"}

        GET /v1/verbs => 200
            tools.*.name = ["open_app","rare_verb","noperm_verb","wipe_verb"]
            tools.*.annotations.readOnlyHint = [true,false,true,false]
            tools.*.annotations.destructiveHint = [null,false,null,true]
            tools.*._meta.mios/permission = ["read","admin","read","write"]
            tools.0.inputSchema = {"type":"object","properties":{"name":{"type":"string","description":"app"}},"required":["name"],"additionalProperties":false}
        GET /v1/verbs?include_rare=false => 200
            tools.*.name = ["open_app","noperm_verb","wipe_verb"]
        GET /v1/verbs/openai-tools => 200
            count = 4
            tools.*.function.name = ["open_app","rare_verb","noperm_verb","wipe_verb"]
        GET /v1/tools => 200
            count = 6
            counts = {"verbs":4,"recipes":1,"skills":1}
        GET /v1/tools?include_rare=0 => 200
            tools.*.function.name = ["open_app","noperm_verb","wipe_verb","mios_recipe__toast","mios_skill__deploy"]
        GET /v1/capabilities => 200
            object = "mios.capability.manifest"
            ceiling = "interactive"
            summary = {"total":4,"by_kind":{"recipe":1,"verb":3},"by_tier":{"read":3,"write":1}}
            data.*.name = ["toast","noperm_verb","open_app","wipe_verb"]
        GET /v1/resources => 200
            count = 7
            resources.*.uri = ["mios://verb/open_app","mios://verb/rare_verb","mios://verb/noperm_verb","mios://verb/wipe_verb","mios://recipe/toast","mios://skill/deploy","mios://skill/draft"]
        GET /v1/resources/read?uri=mios://verb/open_app => 200
            contents.*.uri = ["mios://verb/open_app"]
            contents.0.mimeType = "application/json"
            contents.0.text.desc = "open an app"
            contents.0.text.params = {"name":{"type":"string","desc":"app"}}
        GET /v1/cost => 200 {"object":"mios.cost","enabled":true,"budget_usd":10.0,"over_budget":false,"model":{"gpu_watts":300.0,"usd_per_kwh":0.15,"remote_usd_per_mtok":0.0},"dispatches":1,"usd":0.00015,"energy_wh":1.0,"tokens":5,"by_lane":{"light":{"usd":0.00015,"energy_wh":1.0,"tokens":5,"n":1}}}
        GET /v1/trace/t1 => 200
            object = "mios.trace"
            trace_id = "t1"
            span_count = 1
            spans.*.name = ["root"]
        GET /v1/trace/t2 => 200 {"object":"mios.trace","trace_id":"t2","enabled":true,"span_count":0,"spans":[]}
        GET /v1/trace => 200 {"object":"mios.trace.list","enabled":true,"traces":1,"spans":1,"max_traces":256,"max_spans_per_trace":128,"recent":[{"trace_id":"t1","spans":1,"seen":1,"root":"root"}]}
        GET /v1/offline-status => 200
            object = "mios.offline_status"
            offline = true
            external_endpoints = []
            enforced = true
        GET /v1/peers => 200 {"object":"mios.peer.digest","peers":[{"id":"a","endpoint":"http://host:1","heartbeat":3},{"id":"b","endpoint":"","heartbeat":1}]}
        GET /kg/lookup?phrase=browser => 200 {"match":{"source":"alias","phrase":"browser","app":{"short_name":"firefox"}},"phrase":"browser"}
        GET /skills/list => 200
            count = 1
            skills.*.name = ["deploy"]
        GET /skills/list?status= => 200
            skills.*.name = ["deploy","draft"]
        GET /skills/show?name=deploy => 200
            skill.name = "deploy"
        GET /skills/openai-tools => 200
            count = 1
            tools.*.function.name = ["mios_skill__deploy"]
        POST /skills/run {"name":"deploy","params":{"app":"x"}} => 200
            success = true
            skill = "deploy"
            steps.*.output = ["open x"]
        POST /skills/run {"name":"deploy"} => 422
            success = false
            failures = ["step 0 (open_app): missing params ['$app']"]
        POST /dci/deliberate {"user_text":"hi","r_max":9} => 200
            converged = true
            rounds_used = 1
            decision = {"act":"recommend","content":"go","confidence":0.8,"persona":"integrator","family":"decisional"}
        GET /dci/schema => 200
            enabled = true
            acts.frame.family = "orienting"
            response_schema.required = ["act","content","confidence"]
        POST /v1/embeddings {"input":"hi"} => 201 {"data":[[0.1,0.2]],"sent":["Bearer k","application/json",null],"body":"{\"input\":\"hi\"}"}
        GET /v1/models => 200
            object = "list"
            data.*.id = ["MiOS AI"]
            models.*.id = ["MiOS AI"]
            data.0.name = "MiOS AI"
            data.0.context_length = 65536
            data.0.input_modalities = ["text","image"]
    "#;

    const TOML: &str = r#"
        [cost]
        enable = true
        gpu_watts = 300
        usd_per_kwh = 0.15
        budget_usd = 10
        [recipes.toast]
        description = "t"
        [verbs]
        open_app = {cmd = "open {name!}", desc = "open an app", section = "os", permission = "read", params = {name = {type = "string", desc = "app"}}}
        rare_verb = {cmd = "r", desc = "rare", section = "x", tier = "rare", permission = "admin"}
        noperm_verb = {cmd = "n", desc = "no permission key", section = "x"} # reading the catalog makes it "read"
        wipe_verb = {cmd = "w", desc = "wipe", section = "x", tier = "destructive", permission = "write"}
    "#;

    #[tokio::test]
    async fn routes_answer_as_in_python() {
        let listener = net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let backend = Router::new().fallback(answer);
        tokio::spawn(async move { axum::serve(listener, backend).await });
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut asked) = (BufReader::new(stream), String::new());
                stream.read_line(&mut asked).await.unwrap();
                let ran = asked.trim_end().strip_prefix("CAPTURE_JSON: ").unwrap();
                let done = json!({"stdout": ran, "stderr": "", "exit_code": 0}).to_string();
                stream.write_all(done.as_bytes()).await.unwrap();
            }
        });
        let app = |toml: &str, more: &[(&str, &str)]| {
            let backend = format!("{at}/v1");
            let env = [
                ("MIOS_AGENT_PIPE_BACKEND", backend.as_str()),
                ("MIOS_AGENT_PIPE_DCI_ENDPOINT", &at),
                ("MIOS_DB_URL", &at),
                ("MIOS_PGVECTOR_ENABLE", "false"),
                ("MIOS_PASSPORT_ENABLE", "false"),
                ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
                ("MIOS_SKILLS_SEED_DIR", folder.path().to_str().unwrap()),
            ];
            App::for_test(toml, &[&env, more].concat())
        };

        // The reply the lines below a request look into.
        let mut last = (String::new(), Value::Null);
        for line in CASES.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let Some((request, expected)) = line.split_once(" => ") else {
                let (path, wanted) = line.split_once(" = ").unwrap();
                let found = part(&last.1, path).to_string();
                assert_eq!(found, wanted, "{}: {path}", last.0);
                continue;
            };
            let app = app(TOML, &[]);
            let known = &app.part::<A2aPeers>();
            let peer = json!({"url": "http://host:1", "heartbeat": 3});
            known.lock().peers.insert("a".into(), peer);
            let peer = json!({"heartbeat": 0});
            known.lock().peers.insert("b".into(), peer);
            let tracer = app.part::<Tracer>();
            tracer.record(&tracer.start_span("root", "t1", "", Map::new()));
            let spent = app.part::<CostModel>().estimate("light", 12.0, 2, 3, false);
            app.part::<CostLedger>().record(&spent);

            let (status, said) = call(&app, &request.replace("MARK", "\u{feff}")).await;
            let (code, exact) = expected.split_once(' ').unwrap_or((expected, &said));
            assert_eq!(
                (status.to_string().as_str(), said.as_str()),
                (code, exact),
                "{request}"
            );
            last = (
                request.into(),
                serde_json::from_str(&said).unwrap_or_default(),
            );
        }

        // One unreadable peer empties the whole list, those before it included.
        let odd = app("", &[]);
        for (id, heartbeat) in [("a", json!(3)), ("c", json!("soon"))] {
            let peer = json!({"heartbeat": heartbeat});
            odd.part::<A2aPeers>().lock().peers.insert(id.into(), peer);
        }
        let error = r#"{"object":"mios.peer.digest","error":"the heartbeat of peer c is no number","peers":[]}"#;
        assert_eq!(
            call(&odd, "GET /v1/peers").await,
            (200, error.into()),
            "an unreadable peer"
        );

        let id = "[owui]\nmodel_id = 'mios-ai'\n";
        let name = "[ai]\nagent_model = 'Local'\n";
        for (toml, window, expected) in [
            (name, "65536", json!(["Local", "Local", 65536])),
            (id, " 65_536 ", json!(["mios-ai", "MiOS AI", 65536])),
            (
                &format!("{id}{name}"),
                "8192",
                json!(["mios-ai", "Local", 8192]),
            ),
        ] {
            let app = app(toml, &[("MIOS_AGENT_PIPE_CTX", window)]);
            let (status, said) = call(&app, "GET /v1/models").await;
            let said: Value = serde_json::from_str(&said).unwrap();
            assert_eq!((status, &said["models"]), (200, &said["data"]), "{toml}");
            let got = ["id", "name", "max_model_len"].map(|key| &said["data"][0][key]);
            assert_eq!(json!(got), expected, "{toml}");
            assert_eq!(said["data"].as_array().map(Vec::len), Some(1), "{toml}");
        }

        let raised = "Internal Server Error";
        let gone = r#"{"error":{"message":"error sending request: client error (Connect): tcp connect error: Connection refused (os error 111)","type":"backend_error"}}"#;
        let backend = "MIOS_AGENT_PIPE_BACKEND";
        for (name, value, request, status, text) in [
            ("MIOS_AGENT_PIPE_CTX", "big", "GET /v1/models", 500, raised),
            (
                backend,
                &format!("{at}/busy"),
                "POST /v1/embeddings {}",
                429,
                r#"{"error":"busy"}"#,
            ),
            // The text is passed on as it came: writing the number again would change it.
            (
                backend,
                &format!("{at}/vectors"),
                "POST /v1/embeddings {}",
                200,
                r#"{"e": [-9.433050469559873]}"#,
            ),
            (
                backend,
                &format!("{at}/html"),
                "POST /v1/embeddings {}",
                500,
                raised,
            ),
            (
                backend,
                "http://127.0.0.1:1",
                "POST /v1/embeddings {}",
                502,
                gone,
            ),
        ] {
            let got = call(&app("", &[(name, value)]), request).await;
            assert_eq!(got, (status, text.into()), "{name}={value}: {request}");
        }

        // Work that was started outlives its request.
        let (done, finished) = tokio::sync::oneshot::channel();
        let mut work = Box::pin(to_the_end(async {
            tokio::task::yield_now().await;
            let _ = done.send(());
        }));
        assert!(futures_util::poll!(&mut work).is_pending());
        drop(work);
        assert_eq!(finished.await, Ok(()), "work whose request is gone");
        assert_eq!(
            to_the_end(async { 1 }).await,
            Some(1),
            "work that was waited for"
        );
    }
}
