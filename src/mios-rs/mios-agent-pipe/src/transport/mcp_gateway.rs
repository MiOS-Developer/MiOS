// AI-hint: Connects to the configured external MCP servers, keeps the registry of their tools, calls those tools, and serves /v1/mcp/*.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_schema.rs
use crate::{
    app::{App, Part},
    argval::strip,
    kernel::config,
    mcp_manifest::validate_tool_manifest,
    py,
    routing::{toolsearch, toolsurface},
    transport::{
        mcp_schema::{canonical_mcp_arguments, convert_mcp_to_openai_schema},
        mcp_transport::{mcp_render_headers, McpClient},
    },
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::future::{join_all, BoxFuture};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// One registered tool: its key `mcp.<server>.<tool>` and its metadata object (`server_id`, `tool`,
/// `description`, `inputSchema`, `transport`, `namespace`, `tier`, `taint`, `examples`, ...).
/// `_mios_openai_projection`, when present, is the array `[key, OpenAI tool as JSON text]`.
pub type McpItem = (String, Arc<Value>);

/// What `/v1/mcp/clients` says about one server. A newer probe puts a new one in its place.
type Status = Arc<Mutex<Map<String, Value>>>;

/// Every MCP server and tool this process knows. Other modules read it through the functions below.
#[derive(Default)]
pub struct McpClients(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    /// In registration order.
    tools: Vec<McpItem>,
    servers: Vec<(String, Status)>,
    /// The connections to child processes and to URLs, by server id.
    stdio: HashMap<String, Connection>,
    http: HashMap<String, Connection>,
}

struct Connection {
    client: Arc<McpClient>,
    /// What it was opened with, its `${NAME}` templates unexpanded.
    cfg: Value,
}

impl Part for McpClients {
    fn build(_: &App) -> Self {
        McpClients::default()
    }
}

impl McpClients {
    fn held(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Registry {
    fn connections(&mut self, transport: &str) -> &mut HashMap<String, Connection> {
        if transport == "stdio" {
            &mut self.stdio
        } else {
            &mut self.http
        }
    }

    fn drop_tools_of(&mut self, sid: &str) {
        self.tools.retain(|(_, info)| info["server_id"] != sid);
    }
}

fn update<const N: usize>(status: &Status, fields: [(&str, Value); N]) {
    status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(fields.map(|(key, value)| (key.to_owned(), value)));
}

/// `_MCP_CLIENT_TOOLS.get(key)`.
pub fn mcp_client_tool(app: &Arc<App>, key: &str) -> Option<Arc<Value>> {
    let clients = app.part::<McpClients>();
    let held = clients.held();
    held.tools
        .iter()
        .find_map(|(name, info)| (name == key).then(|| info.clone()))
}

/// `_MCP_CLIENT_TOOLS.items()`: every registered tool.
pub fn mcp_client_tools(app: &Arc<App>) -> Vec<McpItem> {
    app.part::<McpClients>().held().tools.clone()
}

/// The registered tools whose server connection still matches its configuration and credentials.
/// An App's environment never changes, so no connection can outlive the credentials it was opened with.
pub fn current_mcp_inventory_items(app: &Arc<App>) -> Vec<McpItem> {
    mcp_client_tools(app)
}

// ---- the configured servers -------------------------------------------------------------------

/// `cfg.get(key) or default`
fn setting(cfg: &Value, key: &str, default: Value) -> Value {
    Some(&cfg[key])
        .filter(|value| py::truthy(value))
        .cloned()
        .unwrap_or(default)
}

fn server_url(cfg: &Value) -> Value {
    setting(cfg, "url", cfg["server_url"].clone())
}

fn enabled(cfg: &Value) -> bool {
    cfg.get("enabled").is_none_or(py::truthy)
}

/// One `[mcp.servers]` table in the shape of the JSON registries; None when it has no id.
fn server_from_toml(cfg: &Value, key: &str) -> Option<(String, Value)> {
    let id = py::str(&setting(
        cfg,
        "id",
        setting(cfg, "server_label", json!(key)),
    ));
    let id = strip(&id).to_owned();
    let url = server_url(cfg);
    let kind = if py::truthy(&url) { "http" } else { "stdio" };
    let text = |name, default: &str| py::str(&setting(cfg, name, json!(default)));
    let texts = |name| match &cfg[name] {
        Value::Array(rows) => rows.iter().map(py::str).collect(),
        _ => Value::Null,
    };
    let table = |name| match &cfg[name] {
        Value::Object(rows) => rows
            .iter()
            .map(|(k, v)| (k.clone(), json!(py::str(v))))
            .collect(),
        _ => Value::Null,
    };
    let mut server = json!({
        "id": id,
        "transport": strip(&text("transport", kind)).to_lowercase(),
        "enabled": enabled(cfg),
        "tier": text("tier", "common"),
        "namespace": text("namespace", ""),
        "taint": text("taint", ""),
    });
    for (name, value) in [
        ("command", cfg["command"].clone()),
        ("args", texts("args")),
        ("env", table("env")),
        ("cwd", cfg["cwd"].clone()),
        ("url", url),
        ("headers", table("headers")),
        ("allowed_tools", texts("allowed_tools")),
        (
            "label",
            setting(cfg, "label", setting(cfg, "server_label", json!(id))),
        ),
        ("examples", texts("examples")),
        ("note", cfg["note"].clone()),
    ] {
        if py::truthy(&value) {
            server[name] = value;
        }
    }
    (!id.is_empty()).then_some((id, server))
}

/// The JSON registries, lowest first; an unreadable one is left out.
fn registry_paths(app: &App) -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/usr/share/mios/ai/v1/mcp.json"),
        PathBuf::from("/etc/mios/ai/v1/mcp.json"),
    ];
    if let Some(home) = app.env().get("HOME") {
        let home = home.trim_end_matches('/');
        paths.push(format!("{home}/.config/mios/ai/v1/mcp.json").into());
    }
    paths
}

/// The servers of one registry file, by id. What a `Value` cannot hold, such as NaN, is its `str` where Python makes text of
/// a setting anyway, and a mere number elsewhere, so that it is no more a list, a path or an address than it is there.
/// A null byte for half a surrogate pair: no command, folder or header takes one.
fn servers_of(text: &str) -> Vec<(String, Value)> {
    const TEXTS: [&str; 7] = [
        "id",
        "server_label",
        "label",
        "transport",
        "command",
        "env",
        "headers",
    ];
    let read = |number: fn(&str) -> Value| py::loads_with(text, '\0', number).unwrap_or_default();
    let (mut numbers, mut texts) = (read(|_| json!(1)), read(|word| json!(word)));
    let mut servers = Vec::new();
    let rows = numbers.get_mut("servers").and_then(Value::as_array_mut);
    for (at, server) in rows.into_iter().flatten().enumerate() {
        for (name, value) in server.as_object_mut().into_iter().flatten() {
            if TEXTS.contains(&name.as_str()) {
                *value = texts["servers"][at][name].take();
            }
        }
        let id = py::str_or_empty(&setting(server, "id", server["server_label"].clone()));
        if server.is_object() && !strip(&id).is_empty() {
            servers.push((strip(&id).to_owned(), server.take()));
        }
    }
    servers
}

/// Vendor < host < user < mios.toml. A later entry replaces the earlier one with its id whole, so an operator can
/// disable a server with `enabled: false`. Reads files: not for the async threads.
fn load_registry(app: &App, paths: &[PathBuf]) -> Vec<Value> {
    let mut by_id = Map::new();
    for path in paths {
        if let Ok(text) = std::fs::read_to_string(path) {
            by_id.extend(servers_of(&text));
        }
    }
    let servers = match config::toml_section(app, "mcp").get_mut("servers") {
        Some(Value::Object(rows)) => std::mem::take(rows).into_iter().collect(),
        Some(Value::Array(rows)) => rows.drain(..).map(|cfg| (String::new(), cfg)).collect(),
        _ => Vec::new(),
    };
    by_id.extend(
        servers
            .iter()
            .filter(|(_, cfg)| cfg.is_object())
            .filter_map(|(key, cfg)| server_from_toml(cfg, key)),
    );
    by_id.into_iter().map(|(_, server)| server).collect()
}

// ---- discovery --------------------------------------------------------------------------------

const MAX_TOOL_PAGES: usize = 32;
const MAX_INVENTORY_TOOLS: usize = 2048;
const MAX_CURSOR_LENGTH: usize = 4096;
const MAX_REUSED_PROJECTION_BYTES: usize = 16 * 1024;
const MAX_REUSED_PROJECTIONS_PER_SERVER: usize = 64;

/// Every page of a server's tools; None when any part is malformed, repeated or over the limits.
async fn list_inventory<F, P>(list_page: F) -> Option<Vec<Value>>
where
    F: Fn(Option<String>) -> P,
    P: Future<Output = Value>,
{
    let (mut tools, mut names, mut cursors) = (Vec::new(), HashSet::new(), HashSet::new());
    let mut cursor = None;
    for _ in 0..MAX_TOOL_PAGES {
        let mut page = list_page(cursor.take()).await;
        if py::truthy(&page["error"]) {
            return None;
        }
        let result = page.get_mut("result")?;
        let Value::Array(batch) = result.get_mut("tools")?.take() else {
            return None;
        };
        if tools.len() + batch.len() > MAX_INVENTORY_TOOLS {
            return None;
        }
        for tool in &batch {
            if !names.insert(validate_tool_manifest(tool)?.to_owned()) {
                return None;
            }
        }
        tools.extend(batch);
        match result.get("nextCursor") {
            None | Some(Value::Null) => return Some(tools),
            Some(Value::String(next)) if !next.is_empty() && py::len(next) <= MAX_CURSOR_LENGTH => {
                if !cursors.insert(next.clone()) {
                    return None;
                }
                cursor = Some(next.clone());
            }
            Some(_) => return None,
        }
    }
    None
}

/// Keeps the OpenAI form of the first tools of a server, so a request need not convert them again.
fn stash_projections(items: &mut [(String, Value)], sid: &str) {
    let mut count = 0;
    for (key, info) in items {
        if count >= MAX_REUSED_PROJECTIONS_PER_SERVER {
            return;
        }
        let tool = convert_mcp_to_openai_schema(
            &json!({"name": key, "description": info["description"], "inputSchema": info["inputSchema"]}),
            sid,
        );
        // Not py::json: its integers stop at i64::MAX, and a schema may name the largest unsigned one.
        let text = tool.to_string();
        if text.len() <= MAX_REUSED_PROJECTION_BYTES {
            info["_mios_openai_projection"] = json!([key, text]);
            count += 1;
        }
    }
}

/// The registry entry of one listed tool.
fn tool_entry(cfg: &Value, sid: &str, transport: &str, tool: &Value) -> (String, Value) {
    let name = strip(&py::str_or_empty(&tool["name"])).to_owned();
    let mut info = json!({
        "server_id": sid,
        "tool": name,
        "description": tool["description"],
        "inputSchema": tool["inputSchema"],
    });
    if let Some(schema) = tool.get("outputSchema") {
        info["outputSchema"] = schema.clone();
    }
    if transport != "stdio" {
        info["url"] = json!(py::str_or_empty(&server_url(cfg)).trim_end_matches('/'));
        info["headers_template"] = setting(cfg, "headers", json!({}));
    }
    info["transport"] = json!(transport);
    info["namespace"] = setting(cfg, "namespace", json!(""));
    info["tier"] = setting(cfg, "tier", json!("common"));
    info["taint"] = setting(cfg, "taint", json!(""));
    info["examples"] = setting(cfg, "examples", json!([]));
    (format!("mcp.{sid}.{name}"), info)
}

/// Whether Python can make a set of `allowed`. Where it cannot, it registers no tool at all.
fn names_tools(allowed: &Value) -> bool {
    match allowed {
        Value::Array(names) => !names.iter().any(|name| name.is_array() || name.is_object()),
        Value::Bool(true) => false,
        Value::Number(_) => !py::truthy(allowed),
        _ => true,
    }
}

/// Puts a server's tools in place of its former ones; None when a newer probe owns the server by now.
fn register(
    app: &Arc<App>,
    cfg: &Value,
    sid: &str,
    transport: &str,
    status: &Status,
    mut tools: Vec<Value>,
) -> Option<usize> {
    let allowed = &cfg["allowed_tools"];
    if py::truthy(allowed) {
        tools.retain(|tool| {
            allowed
                .as_array()
                .is_some_and(|names| names.contains(&tool["name"]))
        });
    }
    let mut items: Vec<_> = tools
        .iter()
        .map(|tool| tool_entry(cfg, sid, transport, tool))
        .collect();
    stash_projections(&mut items, sid);

    let clients = app.part::<McpClients>();
    let mut held = clients.held();
    if !held
        .servers
        .iter()
        .any(|(id, current)| id == sid && Arc::ptr_eq(current, status))
    {
        return None;
    }
    held.drop_tools_of(sid);
    let keys: HashSet<&str> = items.iter().map(|(key, _)| key.as_str()).collect();
    held.tools.retain(|(key, _)| !keys.contains(key.as_str()));
    let count = items.len();
    held.tools
        .extend(items.into_iter().map(|(key, info)| (key, Arc::new(info))));
    Some(count)
}

/// What a connection depends on: another command, address or credential needs another connection.
fn connection_scope(
    app: &Arc<App>,
    cfg: &Value,
    transport: &str,
) -> (Value, Vec<(String, String)>) {
    let (target, secrets) = if transport == "stdio" {
        (
            json!([
                "stdio",
                cfg["command"],
                setting(cfg, "args", json!([])),
                cfg["cwd"]
            ]),
            &cfg["env"],
        )
    } else {
        (json!([transport, server_url(cfg)]), &cfg["headers"])
    };
    (target, mcp_render_headers(app, secrets))
}

/// The server's connection, opened on first use; None when it was made for other settings.
fn connection(app: &Arc<App>, cfg: &Value, sid: &str, transport: &str) -> Option<Arc<McpClient>> {
    let clients = app.part::<McpClients>();
    let known = clients
        .held()
        .connections(transport)
        .get(sid)
        .map(|known| (known.client.clone(), known.cfg.clone()));
    if let Some((client, opened_with)) = known {
        let opened_as = py::str(&setting(&opened_with, "transport", json!("http"))).to_lowercase();
        return (connection_scope(app, &opened_with, &opened_as)
            == connection_scope(app, cfg, transport))
        .then_some(client);
    }
    let client = Arc::new(if transport == "stdio" {
        McpClient::stdio(
            strip(&py::str_or_empty(&cfg["command"])),
            &setting(cfg, "args", json!([])),
            &setting(cfg, "env", json!({})),
            cfg["cwd"].as_str(),
        )
    } else {
        McpClient::http(
            &py::str_or_empty(&server_url(cfg)),
            &setting(cfg, "headers", json!({})),
            transport,
        )
    });
    let opened = Connection {
        client: client.clone(),
        cfg: cfg.clone(),
    };
    clients
        .held()
        .connections(transport)
        .insert(sid.to_owned(), opened);
    Some(client)
}

/// Connects to one server and registers its tools; what went wrong is kept in its status.
async fn probe_server(app: &Arc<App>, cfg: &Value) {
    let sid = strip(&py::str_or_empty(&cfg["id"])).to_owned();
    if sid.is_empty() {
        return;
    }
    let transport = py::str(&setting(cfg, "transport", json!("http"))).to_lowercase();
    let status = Status::default();
    update(
        &status,
        [
            ("id", json!(sid)),
            ("url", server_url(cfg)),
            ("status", json!("connecting")),
            ("protocolVersion", Value::Null),
            ("tools_count", json!(0)),
            (
                "label",
                setting(cfg, "label", setting(cfg, "server_label", json!(sid))),
            ),
            ("transport", json!(transport)),
        ],
    );
    {
        let clients = app.part::<McpClients>();
        let mut held = clients.held();
        match held.servers.iter_mut().find(|(id, _)| *id == sid) {
            Some((_, former)) => *former = status.clone(),
            None => held.servers.push((sid.clone(), status.clone())),
        }
        held.drop_tools_of(&sid);
    }
    toolsurface::invalidate_worker_cache(app);
    if !enabled(cfg) {
        update(&status, [("status", json!("disabled"))]);
        return;
    }

    let failed = |state: &str, error: Value| {
        update(&status, [("status", json!(state)), ("error", error)]);
    };
    match transport.as_str() {
        _ if py::truthy(&cfg["transport"]) && !cfg["transport"].is_string() => {
            return failed("config-error", json!("'transport' must be text"));
        }
        "stdio" if strip(&py::str_or_empty(&cfg["command"])).is_empty() => {
            return failed(
                "config-error",
                json!("missing 'command' for stdio transport"),
            );
        }
        "http" | "sse" | "streamable-http"
            if py::str_or_empty(&server_url(cfg))
                .trim_end_matches('/')
                .is_empty() =>
        {
            return failed("config-error", json!("missing url"));
        }
        "stdio" | "http" | "sse" | "streamable-http" => {}
        _ => {
            let error = format!(
                "unsupported transport {} (http/sse/stdio only)",
                py::repr_str(&transport)
            );
            crate::info!("mcp client: {sid} skipped ({error})");
            return failed("unsupported-transport", json!(error));
        }
    }
    // Python fails on these too, mostly without saying so: the server would be reached without its credentials, or run in
    // another folder.
    let table = if transport == "stdio" {
        "env"
    } else {
        "headers"
    };
    if py::truthy(&cfg[table]) && !cfg[table].is_object() {
        let error = json!(format!("'{table}' must be an object"));
        return failed("config-error", error);
    }
    if transport != "stdio" && !server_url(cfg).is_string() {
        return failed("config-error", json!("'url' must be text"));
    }
    if transport == "stdio" && !(cfg["cwd"].is_null() || cfg["cwd"].is_string()) {
        let error = json!({"code": -32000, "message": "'cwd' must be text"});
        return failed("init-failed", error);
    }
    let Some(client) = connection(app, cfg, &sid, &transport) else {
        return failed(
            "transport-scope-changed",
            json!("MCP transport scope changed; reconnect before reuse"),
        );
    };

    let init = client.initialize(app).await;
    if let Some(error) = init.get("error") {
        // The two transports have always reported this differently: the whole error, or its message.
        let (kind, error) = if transport == "stdio" {
            let fallback = json!("stdio initialize failed");
            ("(stdio)", setting(&init, "error", fallback))
        } else {
            ("", error["message"].clone())
        };
        crate::warning!(
            "mcp client{kind}: initialize failed for {sid}: {}",
            py::str(&error)
        );
        return failed("init-failed", error);
    }
    update(
        &status,
        [
            ("protocolVersion", init["protocolVersion"].clone()),
            ("serverInfo", init["serverInfo"].clone()),
        ],
    );
    let client = &client;
    let page =
        |cursor: Option<String>| async move { client.list_tools(app, cursor.as_deref()).await };
    let Some(tools) = list_inventory(page).await else {
        return failed(
            "tools-list-failed",
            json!("MCP tool inventory invalid, incomplete or exceeds discovery limits"),
        );
    };
    if !names_tools(&cfg["allowed_tools"]) {
        let error = json!("'allowed_tools' must be a list of names");
        return failed("config-error", error);
    }
    let Some(count) = register(app, cfg, &sid, &transport, &status, tools) else {
        return;
    };
    update(
        &status,
        [("tools_count", json!(count)), ("status", json!("ready"))],
    );
    toolsurface::invalidate_worker_cache(app);
    toolsearch::mcp_embed_new_tools(app).await;
    crate::info!(
        "mcp client({transport}): {sid} ready ({count} tools, protocol {})",
        py::str(&init["protocolVersion"])
    );
}

/// Connect to every configured server and register its tools; run it as a background task at start.
pub fn mcp_client_startup(app: &Arc<App>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        let switch = app.env().get("MIOS_MCP_CLIENT_DISABLED");
        let switch = switch.map(|text| strip(text).to_lowercase());
        if matches!(switch.as_deref(), Some("1" | "true" | "yes")) {
            crate::info!("mcp client: disabled by env (MIOS_MCP_CLIENT_DISABLED)");
            return;
        }
        let owner = app.clone();
        let load = move || load_registry(&owner, &registry_paths(&owner));
        let servers = match tokio::task::spawn_blocking(load).await {
            Ok(servers) => servers,
            Err(error) => {
                crate::error!("mcp client: the server registry could not be read: {error}");
                return;
            }
        };
        if servers.is_empty() {
            crate::info!("mcp client: registry empty -- no external servers configured");
            return;
        }
        crate::info!("mcp client: probing {} external server(s)", servers.len());
        join_all(servers.iter().map(|cfg| probe_server(app, cfg))).await;
    })
}

/// Close the stdio servers' processes; the server's shutdown calls it.
pub fn mcp_client_shutdown(app: &Arc<App>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        let clients: Vec<_> = app
            .part::<McpClients>()
            .held()
            .stdio
            .values()
            .map(|opened| opened.client.clone())
            .collect();
        join_all(clients.iter().map(|client| client.close())).await;
    })
}

// ---- calls ------------------------------------------------------------------------------------

const CALL_TIMEOUT_S: f64 = 120.0;

/// Call the tool registered as `key`. Failures come back as an object with `error`, not as a panic or Err.
/// `from_model` says the arguments follow the strict schema a model was shown.
pub fn mcp_call_tool<'a>(
    app: &'a Arc<App>,
    key: &'a str,
    args: &'a Value,
    from_model: bool,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let Some(info) = mcp_client_tool(app, key) else {
            return json!({"error": format!("unknown MCP tool: {key}")});
        };
        let transport = info["transport"].as_str().unwrap_or("http").to_lowercase();
        let client = app
            .part::<McpClients>()
            .held()
            .connections(&transport)
            .get(info["server_id"].as_str().unwrap_or_default())
            .map(|opened| opened.client.clone());
        let Some(client) = client else {
            return json!({"error": format!("MCP client unavailable: {key}"), "tool": key});
        };
        let Ok(wire) = canonical_mcp_arguments(&info["inputSchema"], args, from_model) else {
            return json!({"error": "MCP arguments or admitted input schema failed validation",
                          "code": -32602, "tool": key});
        };
        let tool = info["tool"].as_str().unwrap_or(key);
        let reply = client.call_tool(app, tool, &wire, CALL_TIMEOUT_S).await;
        call_result(app, key, &info, reply)
    })
}

/// The tool's own result, or a flat error. A reply for a tool replaced in the meantime is not passed on.
fn call_result(app: &Arc<App>, key: &str, called: &Arc<Value>, mut reply: Value) -> Value {
    if !mcp_client_tool(app, key).is_some_and(|now| Arc::ptr_eq(&now, called)) {
        return json!({"error": "MCP inventory changed after dispatch; operation outcome unknown",
                      "code": -32001, "tool": key, "outcome": "unknown_effect"});
    }
    let error = &reply["error"];
    if py::truthy(error) {
        let mut result = json!({"error": error["message"], "code": error["code"], "tool": key});
        if error["outcome"] == "unknown_effect" {
            result["outcome"] = json!("unknown_effect");
        }
        return result;
    }
    Some(reply["result"].take())
        .filter(py::truthy)
        .unwrap_or_else(|| json!({}))
}

// ---- routes -----------------------------------------------------------------------------------

async fn clients_route(State(app): State<Arc<App>>) -> Json<Value> {
    let clients = app.part::<McpClients>();
    let held = clients.held();
    let servers: Vec<Value> = held
        .servers
        .iter()
        .map(|(_, status)| {
            Value::Object(
                status
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            )
        })
        .collect();
    Json(json!({"object": "mios.mcp.clients", "servers": servers, "tools_total": held.tools.len()}))
}

async fn tools_route(State(app): State<Arc<App>>) -> Json<Value> {
    let tools: Vec<Value> = current_mcp_inventory_items(&app)
        .iter()
        .map(|(key, info)| {
            json!({"name": key, "description": info["description"],
                   "inputSchema": info["inputSchema"], "server_id": info["server_id"]})
        })
        .collect();
    Json(json!({"object": "mios.mcp.tools", "tools": tools}))
}

/// Body `{"tool": "mcp.<server>.<tool>", "args": {...}}`; `name` and `arguments` are read as well.
async fn dispatch_route(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let refused = |error: &str| (StatusCode::BAD_REQUEST, Json(json!({"error": error})));
    // What a `Value` cannot hold is read in two ways, and shows by the difference.
    let read =
        |lone, number: fn(&str) -> Value| py::loads_with(&py::json_text(&body)?, lone, number);
    let (Ok(body), Ok(other)) = (read('\0', |word| json!(word)), read(' ', |_| json!(0))) else {
        return refused("invalid json").into_response();
    };
    if !body.is_object() {
        return refused("request must be an object").into_response();
    }
    let tool = py::str_or_empty(&setting(&body, "tool", body["name"].clone()));
    let tool = strip(&tool);
    if tool.is_empty() {
        return refused("missing 'tool'").into_response();
    }
    let args = |body: &Value| match body.get("args").or_else(|| body.get("arguments")) {
        Some(args) => args.clone(),
        None => json!({}),
    };
    // Arguments that would not arrive as they were sent count as none, which no tool's schema admits.
    let args = Some(args(&body)).filter(|sent| *sent == args(&other));
    let args = args.unwrap_or_default();
    Json(mcp_call_tool(&app, tool, &args, false).await).into_response()
}

/// GET /v1/mcp/clients, GET /v1/mcp/tools, POST /v1/mcp/dispatch.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/mcp/clients", get(clients_route))
        .route("/v1/mcp/tools", get(tools_route))
        .route(
            "/v1/mcp/dispatch",
            post(dispatch_route).layer(DefaultBodyLimit::disable()),
        )
}

/// Register a tool without a server, for the tests of modules that read the registry.
#[cfg(test)]
pub fn put_test_tool(app: &Arc<App>, key: &str, info: Value) {
    app.part::<McpClients>()
        .held()
        .tools
        .push((key.to_string(), Arc::new(info)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mcp_schema::mcp_tool_to_openai_tool;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn ask(app: &Arc<App>, method: &str, path: &str, body: &str) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::from(body.to_owned()))
            .unwrap();
        let reply = router()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[test]
    fn later_layers_replace_whole_servers() {
        let app = App::for_test(
            r#"
            [mcp.servers.a]
            command = "run"
            args = ["-x", 1]
            env = {K = true}
            tier = "rare"
            [mcp.servers.w]
            server_url = "http://w/"
            enabled = 0
            server_label = "W"
            headers = {H = "${T}"}
            allowed_tools = ["x"]
            examples = ["e"]
            note = "n"
            cwd = ""
            "#,
            &[],
        );
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let paths = [
            file(
                "vendor.json",
                r#"{"servers": [{"id": "a", "url": "http://v"},
                    {"server_label": " b ", "url": "http://b", "note": NaN}, 7, {"url": "x"}]}"#,
            ),
            file("broken.json", "{"),
            dir.path().join("absent.json"),
            file(
                "user.json",
                r#"{"servers": [{"id": "b", "enabled": false}]}"#,
            ),
        ];
        // Captured from _mcp_load_registry with the same files and tables.
        let expected = r#"[{"id": "a", "transport": "stdio", "enabled": true, "tier": "rare", "namespace": "", "taint": "", "command": "run", "args": ["-x", "1"], "env": {"K": "True"}, "label": "a"}, {"id": "b", "enabled": false}, {"id": "W", "transport": "http", "enabled": false, "tier": "common", "namespace": "", "taint": "", "url": "http://w/", "headers": {"H": "${T}"}, "allowed_tools": ["x"], "label": "W", "examples": ["e"], "note": "n"}]"#;
        assert_eq!(
            py::dumps(&Value::Array(load_registry(&app, &paths))),
            expected
        );
    }

    #[test]
    fn a_registry_keeps_what_json_has_no_value_for() {
        let read = |fields: &str| {
            let text = format!(r#"{{"servers": [5, {{{fields}}}]}}"#);
            servers_of(&text).pop().unwrap_or_default()
        };
        let (id, server) = read(
            r#""id": NaN, "label": 123456789012345678901234567890, "allowed_tools": NaN, "cwd": -Infinity, "enabled": NaN,
            "headers": {"A": NaN, "B": -Infinity, "C": 123456789012345678901234567890, "D": 18446744073709551615, "E": -0,
            "F": 1e999, "G": 1e16}, "env": {"V": "\ud800"}, "args": [NaN], "url": NaN"#,
        );
        assert_eq!(id, "nan");
        let sent =
            ["A", "B", "C", "D", "E", "F", "G"].map(|name| py::str(&server["headers"][name]));
        let (big, unsigned) = ("123456789012345678901234567890", "18446744073709551615");
        assert_eq!(sent, ["nan", "-inf", big, unsigned, "0", "inf", "1e+16"]);
        assert_eq!(server["label"], big);
        assert_eq!(server["env"]["V"], "\0");
        for name in ["allowed_tools", "cwd", "url"] {
            assert!(server[name].is_number(), "{name}");
        }
        assert!(server["args"][0].is_number() && enabled(&server));
        assert!(!names_tools(&server["allowed_tools"]));
        for (allowed, usable) in [
            (json!([["echo"]]), false),
            (json!(true), false),
            (json!([null, 5, "echo"]), true),
            (json!("echo"), true),
            (json!(0), true),
            (json!(null), true),
        ] {
            assert_eq!(names_tools(&allowed), usable, "{allowed}");
        }
        assert!(servers_of("[1]").is_empty() && servers_of(r#"{"servers": 5}"#).is_empty());
    }

    /// `list_inventory` over fixed pages, the first for no cursor and the rest for "opaque".
    async fn inventory(first: Value, rest: Value) -> Option<Vec<Value>> {
        list_inventory(|cursor| {
            let page = match cursor.as_deref() {
                None => first.clone(),
                Some("opaque") => rest.clone(),
                Some(other) => panic!("{other}"),
            };
            async move { page }
        })
        .await
    }

    #[tokio::test]
    async fn an_inventory_is_whole_or_nothing() {
        let tool = |name: &str| json!({"name": name, "inputSchema": {}});
        let first = json!({"result": {"tools": [tool("a")], "nextCursor": "opaque"}});
        let second = json!({"name": "b", "inputSchema": {}, "outputSchema": {"type": "object"}});
        assert_eq!(
            inventory(first.clone(), json!({"result": {"tools": [second]}})).await,
            Some(vec![tool("a"), second.clone()])
        );
        let many: Vec<_> = (0..MAX_INVENTORY_TOOLS)
            .map(|n| tool(&n.to_string()))
            .collect();
        for bad in [
            json!({"error": {"message": "failed"}}),
            json!({"result": {"tools": [tool("a")]}}),
            json!({"result": {"tools": [], "nextCursor": "opaque"}}),
            json!({"result": {"tools": [], "nextCursor": ""}}),
            json!({"result": {"tools": [], "nextCursor": "x".repeat(MAX_CURSOR_LENGTH + 1)}}),
            json!({"result": {"tools": [{"name": "b"}]}}),
            json!({"result": {"tools": many}}),
            json!({"result": {}}),
            json!(null),
        ] {
            assert_eq!(inventory(first.clone(), bad.clone()).await, None, "{bad}");
        }
        let endless = |cursor: Option<String>| async move {
            let next = cursor.unwrap_or_default() + "x";
            json!({"result": {"tools": [], "nextCursor": next}})
        };
        assert_eq!(list_inventory(endless).await, None);
    }

    #[test]
    fn small_projections_are_kept_with_their_tool() {
        let key = "mcp.scope.x".to_owned();
        let info = |text: &str| json!({"description": text, "inputSchema": {"type": "object"}});
        let mut items = [
            (key.clone(), info("old é")),
            (key, info(&"x".repeat(17000))),
        ];
        stash_projections(&mut items, "scope");
        let text = r#"{"type":"function","function":{"name":"mcp.scope.x","description":"old é","strict":true,"parameters":{"type":"object","properties":{},"required":[],"additionalProperties":false}},"x-mios-mcp-server":"scope"}"#;
        assert_eq!(
            items[0].1["_mios_openai_projection"],
            json!(["mcp.scope.x", text])
        );
        assert!(items[1].1.get("_mios_openai_projection").is_none());

        let size = json!({"type": "integer", "minimum": i64::MIN, "maximum": u64::MAX});
        let schema = json!({"type": "object", "properties": {"n": size}, "required": ["n"]});
        let mut items = [("k".to_owned(), json!({"inputSchema": schema}))];
        stash_projections(&mut items, "scope");
        let tool = mcp_tool_to_openai_tool("k", &items[0].1);
        assert_eq!(tool["function"]["parameters"]["properties"]["n"], size);
    }

    #[test]
    fn only_the_newest_probe_registers_and_only_allowed_tools() {
        let app = App::for_test("", &[]);
        let clients = app.part::<McpClients>();
        let (old, new) = (Status::default(), Status::default());
        clients.held().servers.push(("s".into(), new.clone()));
        put_test_tool(&app, "mcp.s.gone", json!({"server_id": "s"}));
        put_test_tool(&app, "mcp.other.t", json!({"server_id": "other"}));
        let cfg = json!({"url": "http://s/", "allowed_tools": ["t"], "taint": "ro"});
        let tools = vec![
            json!({"name": "t", "inputSchema": {}, "outputSchema": {}}),
            json!({"name": "u", "inputSchema": {}}),
        ];
        assert_eq!(register(&app, &cfg, "s", "http", &old, tools.clone()), None);
        assert!(mcp_client_tool(&app, "mcp.s.gone").is_some());
        // A limit that is not a list allows nothing, whatever it says about a tool.
        let odd = json!({"allowed_tools": {"t": false}});
        assert_eq!(
            register(&app, &odd, "s", "http", &new, tools.clone()),
            Some(0)
        );
        assert_eq!(register(&app, &cfg, "s", "http", &new, tools), Some(1));
        let keys: Vec<_> = mcp_client_tools(&app).into_iter().map(|t| t.0).collect();
        assert_eq!(keys, ["mcp.other.t", "mcp.s.t"]);
        let mut info = (*mcp_client_tool(&app, "mcp.s.t").unwrap()).clone();
        info.as_object_mut()
            .unwrap()
            .shift_remove("_mios_openai_projection");
        assert_eq!(
            py::dumps(&info),
            r#"{"server_id": "s", "tool": "t", "description": null, "inputSchema": {}, "outputSchema": {}, "url": "http://s", "headers_template": {}, "transport": "http", "namespace": "", "tier": "common", "taint": "ro", "examples": []}"#
        );
    }

    #[test]
    fn a_reply_is_flattened_unless_its_tool_was_replaced() {
        let app = App::for_test("", &[]);
        put_test_tool(&app, "mcp.s.t", json!({"server_id": "s"}));
        let called = mcp_client_tool(&app, "mcp.s.t").unwrap();
        let reply = |value| call_result(&app, "mcp.s.t", &called, value);
        assert_eq!(reply(json!({"result": {"a": 1}})), json!({"a": 1}));
        assert_eq!(reply(json!({"result": null})), json!({}));
        assert_eq!(
            reply(json!({"error": {"code": -32000, "message": "m"}})),
            json!({"error": "m", "code": -32000, "tool": "mcp.s.t"})
        );
        assert_eq!(
            reply(json!({"error": {"code": -32001, "message": "m", "outcome": "unknown_effect"}}))
                ["outcome"],
            "unknown_effect"
        );
        app.part::<McpClients>().held().tools.clear();
        put_test_tool(&app, "mcp.s.t", json!({"server_id": "s"}));
        let lost = reply(json!({"result": {"content": ["stale"]}}));
        assert_eq!(lost["outcome"], "unknown_effect");
        assert!(lost.get("content").is_none());
    }

    #[tokio::test]
    async fn unusable_servers_are_reported_and_not_contacted() {
        let app = App::for_test("", &[]);
        for cfg in [
            json!({"id": "off", "enabled": false, "url": "http://127.0.0.1:1"}),
            json!({"id": "nourl", "command": "run"}),
            json!({"id": "nocmd", "transport": "STDIO", "label": "L"}),
            json!({"id": "odd", "transport": "ws"}),
            json!({"id": " "}),
        ] {
            probe_server(&app, &cfg).await;
        }
        let (status, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
        assert_eq!(status, 200);
        // Captured from mcp_clients_logic after the same probes.
        assert_eq!(py::dumps(&body), CLIENTS);
    }
    const CLIENTS: &str = r#"{"object": "mios.mcp.clients", "servers": [{"id": "off", "url": "http://127.0.0.1:1", "status": "disabled", "protocolVersion": null, "tools_count": 0, "label": "off", "transport": "http"}, {"id": "nourl", "url": null, "status": "config-error", "protocolVersion": null, "tools_count": 0, "label": "nourl", "transport": "http", "error": "missing url"}, {"id": "nocmd", "url": null, "status": "config-error", "protocolVersion": null, "tools_count": 0, "label": "L", "transport": "stdio", "error": "missing 'command' for stdio transport"}, {"id": "odd", "url": null, "status": "unsupported-transport", "protocolVersion": null, "tools_count": 0, "label": "odd", "transport": "ws", "error": "unsupported transport 'ws' (http/sse/stdio only)"}], "tools_total": 0}"#;

    #[tokio::test]
    async fn a_server_is_not_used_without_the_credentials_meant_for_it() {
        let app = App::for_test("", &[]);
        for cfg in [
            json!({"id": "h", "url": "http://127.0.0.1:1", "headers": ["Authorization: x"]}),
            json!({"id": "e", "transport": "stdio", "command": "sh", "env": "TOKEN=x"}),
        ] {
            probe_server(&app, &cfg).await;
        }
        let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
        for (at, name) in ["headers", "env"].iter().enumerate() {
            let server = &body["servers"][at];
            assert_eq!(server["status"], "config-error");
            assert_eq!(server["error"], format!("'{name}' must be an object"));
        }
        for (cfg, status, error) in [
            (
                json!({"url": 5}),
                "config-error",
                json!("'url' must be text"),
            ),
            (
                json!({"url": "http://127.0.0.1:1", "transport": ["http"]}),
                "config-error",
                json!("'transport' must be text"),
            ),
            (
                json!({"transport": "stdio", "command": "true", "cwd": false}),
                "init-failed",
                json!({"code": -32000, "message": "'cwd' must be text"}),
            ),
        ] {
            let mut cfg = cfg;
            cfg["id"] = json!("odd");
            probe_server(&app, &cfg).await;
            let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            assert_eq!(body["servers"][2]["status"], status);
            assert_eq!(body["servers"][2]["error"], error);
        }
        let clients = app.part::<McpClients>();
        assert!(clients.held().http.is_empty() && clients.held().stdio.is_empty());
    }

    #[tokio::test]
    async fn the_routes_refuse_what_they_cannot_forward() {
        let app = App::for_test("", &[]);
        let info = json!({"server_id": "s", "tool": "t", "description": "d",
                          "inputSchema": {"type": "object"}, "taint": "ro"});
        put_test_tool(&app, "mcp.s.t", info);
        assert_eq!(
            ask(&app, "GET", "/v1/mcp/tools", "").await.1,
            json!({"object": "mios.mcp.tools", "tools": [{"name": "mcp.s.t", "description": "d",
                   "inputSchema": {"type": "object"}, "server_id": "s"}]})
        );
        for (body, status, error) in [
            ("{", 400, "invalid json"),
            ("[]", 400, "request must be an object"),
            (r#"{"tool": " "}"#, 400, "missing 'tool'"),
            ("\u{feff}{\"tool\": \"\\u001c \"}", 400, "missing 'tool'"),
            (r#"{"tool": "mcp.x.y"}"#, 200, "unknown MCP tool: mcp.x.y"),
            (r#"{"tool": NaN}"#, 200, "unknown MCP tool: nan"),
            (
                r#"{"name": " mcp.s.t "}"#,
                200,
                "MCP client unavailable: mcp.s.t",
            ),
        ] {
            let reply = ask(&app, "POST", "/v1/mcp/dispatch", body).await;
            assert_eq!((reply.0, &reply.1["error"]), (status, &json!(error)));
        }
    }

    /// A one-tool MCP server on loopback that records what it is asked.
    async fn mcp_server(seen: Arc<Mutex<Vec<Value>>>) -> String {
        let answer = move |headers: axum::http::HeaderMap, Json(call): Json<Value>| {
            let seen = seen.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer sekret");
                let result = match call["method"].as_str().unwrap_or_default() {
                    "initialize" => {
                        json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                                           "serverInfo": {"name": "srv", "version": "1"}})
                    }
                    "tools/list" => json!({"tools": [{"name": "query", "description": "run SQL",
                        "inputSchema": {"type": "object", "properties": {"q": {"type": "string"},
                            "n": {"type": "integer"}}, "required": ["q"]}}]}),
                    "tools/call" => {
                        seen.lock()
                            .unwrap()
                            .push(call["params"]["arguments"].clone());
                        json!({"content": [{"type": "text", "text": "ok"}]})
                    }
                    _ if call.get("id").is_none() => return StatusCode::ACCEPTED.into_response(),
                    _ => {
                        let error = json!({"code": -32601, "message": "unknown method"});
                        return Json(json!({"jsonrpc": "2.0", "id": call["id"], "error": error}))
                            .into_response();
                    }
                };
                Json(json!({"jsonrpc": "2.0", "id": call["id"], "result": result})).into_response()
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let routes = Router::new().route("/mcp", post(answer));
        tokio::spawn(async move { axum::serve(listener, routes).await });
        url
    }

    #[tokio::test]
    async fn a_configured_server_is_discovered_and_called() {
        let seen = Arc::default();
        let url = mcp_server(Arc::clone(&seen)).await;
        let text = format!(
            "[mcp.servers.duck]\nurl = \"{url}\"\nheaders = {{Authorization = \"Bearer ${{TOKEN}}\"}}"
        );
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_str().unwrap();
        let app = App::for_test(&text, &[("TOKEN", "sekret"), ("HOME", home)]);
        mcp_client_startup(&app).await;

        let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
        let server = &body["servers"][0];
        assert_eq!(
            (
                &server["status"],
                &server["tools_count"],
                &server["protocolVersion"]
            ),
            (&json!("ready"), &json!(1), &json!("2025-06-18")),
            "{body}"
        );

        let key = "mcp.duck.query";
        let args = json!({"q": "select 1", "n": null});
        assert_eq!(mcp_call_tool(&app, key, &args, false).await["code"], -32602);
        assert!(seen.lock().unwrap().is_empty());
        let reply = mcp_call_tool(&app, key, &args, true).await;
        assert_eq!(reply["content"][0]["text"], "ok", "{reply}");
        assert_eq!(*seen.lock().unwrap(), [json!({"q": "select 1"})]);

        // Arguments that cannot be passed on as sent are refused; such a number elsewhere in the body does no harm.
        for (args, elsewhere, arrives) in [
            (r#"{"q": "a", "n": 18446744073709551616}"#, "1", false),
            (r#"{"q": "a", "x": NaN}"#, "1", false),
            (r#"{"q": "\ud800"}"#, "1", false),
            (
                r#"{"q": "a", "n": 18446744073709551615}"#,
                "[NaN, 18446744073709551616]",
                true,
            ),
        ] {
            seen.lock().unwrap().clear();
            let body = format!(r#"{{"tool": "{key}", "args": {args}, "note": {elsewhere}}}"#);
            let (status, reply) = ask(&app, "POST", "/v1/mcp/dispatch", &body).await;
            assert_eq!(status, 200);
            assert_eq!(reply["code"] == -32602, !arrives, "{reply}");
            assert_eq!(seen.lock().unwrap().len(), usize::from(arrives));
        }

        // The same settings use the open connection again; another credential may not.
        let mut cfg =
            json!({"id": "duck", "url": url, "headers": {"Authorization": "Bearer sekret"}});
        probe_server(&app, &cfg).await;
        assert!(mcp_client_tool(&app, key).is_some());
        cfg["headers"]["Authorization"] = json!("Bearer other");
        probe_server(&app, &cfg).await;
        assert!(mcp_client_tools(&app).is_empty());
        let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
        assert_eq!(body["servers"][0]["status"], "transport-scope-changed");
        mcp_client_shutdown(&app).await;
    }

    #[tokio::test]
    async fn the_client_can_be_switched_off() {
        let toml = "[mcp.servers.x]\ntransport = \"ws\"";
        for (switch, servers) in [(" TRUE ", 0), ("on", 1)] {
            let app = App::for_test(toml, &[("MIOS_MCP_CLIENT_DISABLED", switch)]);
            mcp_client_startup(&app).await;
            let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            assert_eq!(body["servers"].as_array().unwrap().len(), servers);
        }
    }
}
