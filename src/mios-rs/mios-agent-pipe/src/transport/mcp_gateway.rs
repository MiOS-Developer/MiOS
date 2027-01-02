// AI-hint: Connects to the configured external MCP servers, keeps the registry of their tools, calls those tools, and serves /v1/mcp/*.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_schema.rs
use crate::{
    app::{App, Part},
    argval::strip,
    dispatch::{has_inexact_number, INEXACT},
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
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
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

/// Stands before the text of a value that a `Value` cannot hold, such as NaN, until `plain` or `unfit` has dealt with it.
const MARK: char = '\u{10ffff}';

fn marked(text: &str) -> Value {
    json!(format!("{MARK}{text}"))
}

/// `str(value)`, where a marked text is the bare number that it stands for.
fn plain(value: &Value) -> String {
    static MARKED: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(&format!(r"{MARK}|'\\U0010ffff([^']*)'")).ok());
    let text = py::str(value);
    match &*MARKED {
        Some(marked) => marked.replace_all(&text, "$1").into_owned(),
        None => text,
    }
}

/// Text for a value with a marked text in it, for the settings Python makes text of anyway.
fn as_text(value: &mut Value) {
    let text = plain(value);
    if text != py::str(value) {
        *value = text.into();
    }
}

/// A mere number for each marked text, so that it is no more a list, a path or an address than it is in Python.
fn unfit(value: &mut Value) {
    match value {
        Value::String(text) if text.starts_with(MARK) => *value = json!(1),
        Value::Array(rows) => rows.iter_mut().for_each(unfit),
        Value::Object(rows) => rows.values_mut().for_each(unfit),
        _ => {}
    }
}

/// One `[mcp.servers]` table in the shape of the JSON registries; None when it has no id.
fn server_from_toml(cfg: &Value, key: &str) -> Option<(String, Value)> {
    let id = plain(&setting(
        cfg,
        "id",
        setting(cfg, "server_label", json!(key)),
    ));
    let id = strip(&id).to_owned();
    let url = server_url(cfg);
    let kind = if py::truthy(&url) { "http" } else { "stdio" };
    let text = |name, default: &str| plain(&setting(cfg, name, json!(default)));
    let texts = |name| match &cfg[name] {
        Value::Array(rows) => rows.iter().map(plain).collect(),
        _ => Value::Null,
    };
    let table = |name| match &cfg[name] {
        Value::Object(rows) => rows
            .iter()
            .map(|(k, v)| (k.clone(), json!(plain(v))))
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
            match name {
                "command" | "label" => as_text(&mut server[name]),
                _ => unfit(&mut server[name]),
            }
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

/// The servers of one registry file, by id. A null byte for half a surrogate pair: no command, folder or header takes one.
fn servers_of(text: &str) -> Vec<(String, Value)> {
    let mut registry = py::loads_with(text, '\0', marked).unwrap_or_default();
    let mut servers = Vec::new();
    let rows = registry.get_mut("servers").and_then(Value::as_array_mut);
    for server in rows.into_iter().flatten() {
        for (name, value) in server.as_object_mut().into_iter().flatten() {
            match (name.as_str(), value) {
                ("headers" | "env", Value::Object(rows)) => rows.values_mut().for_each(as_text),
                ("examples", Value::Array(rows)) => rows.iter_mut().for_each(as_text),
                (
                    "id" | "server_label" | "label" | "transport" | "command" | "namespace"
                    | "tier" | "taint",
                    value,
                ) => as_text(value),
                (_, value) => unfit(value),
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
    let servers =
        match config::toml_section_with(app, "mcp", &|text| marked(&text)).get_mut("servers") {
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
                "unsupported transport {} (streamable-http/http/sse/stdio only)",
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
        let switch = config::env_str(app, "MIOS_MCP_CLIENT_DISABLED", "");
        if matches!(&*strip(&switch).to_lowercase(), "1" | "true" | "yes") {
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
        if has_inexact_number(args) {
            return json!({"error": INEXACT, "code": -32602, "tool": key});
        }
        let Ok(wire) = canonical_mcp_arguments(&info["inputSchema"], args, from_model) else {
            return json!({"error": "MCP arguments or admitted input schema failed validation",
                          "code": -32602, "tool": key});
        };
        let tool = info["tool"].as_str().unwrap_or(key);
        let reply = client.call_tool(app, tool, &wire, CALL_TIMEOUT_S).await;
        call_result(app, key, &info, reply)
    })
}

/// Run a chat's agent command with the local server named in the settings. No other server is ever asked.
pub async fn dispatch_agent_command(app: &Arc<App>, command: &str) -> Value {
    let agents = config::toml_section(app, "mcp")["agents"].clone();
    if !(agents.is_null() || agents.is_object()) {
        return json!({"error": "node-local agent command failed; inspect the private service status"});
    }
    let server = py::truthy(&agents["enabled"]).then_some(&agents["command_server"]);
    let server = server.map(py::str_or_empty).unwrap_or_default();
    if server.is_empty() {
        return json!({"error": "node-local agent command source is not configured"});
    }
    let key = format!("mcp.{server}.mios_agent_command");
    if !mcp_client_tool(app, &key).is_some_and(|info| info["transport"] == "stdio") {
        return json!({"error": "node-local agent command tool is unavailable"});
    }
    // A chat has no relay lease: the tool itself refuses changes that need a caller's identity.
    mcp_call_tool(app, &key, &json!({"command": command}), false).await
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
    use crate::transport::{
        mcp_schema::mcp_tool_to_openai_tool,
        mcp_transport::tests::{data, rows, SERVER},
    };
    use axum::{body::Body, http::HeaderMap, http::Request};
    use std::sync::OnceLock;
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

    /// A registry entry without its projection.
    fn bare(info: &Value) -> String {
        let mut info = info.clone();
        info.as_object_mut()
            .unwrap()
            .shift_remove("_mios_openai_projection");
        py::dumps(&info)
    }

    fn keys(app: &Arc<App>) -> Vec<String> {
        mcp_client_tools(app).into_iter().map(|t| t.0).collect()
    }

    /// Everything that needs no server. The expected texts are those of the Python.
    #[tokio::test]
    async fn registries_listings_and_replies_are_read_like_the_python() {
        let dir = tempfile::tempdir().unwrap();
        for (label, toml, files, expected) in [
            (
                "every layer",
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
                [
                    r#"{"servers": [{"id": "a", "url": "http://v"},
                        {"server_label": " b ", "url": "http://b", "note": NaN}, 7, {"url": "x"}]}"#,
                    "{",
                    r#"{"servers": [{"id": "b", "enabled": false}]}"#,
                ],
                r#"[{"id": "a", "transport": "stdio", "enabled": true, "tier": "rare", "namespace": "", "taint": "", "command": "run", "args": ["-x", "1"], "env": {"K": "True"}, "label": "a"}, {"id": "b", "enabled": false}, {"id": "W", "transport": "http", "enabled": false, "tier": "common", "namespace": "", "taint": "", "url": "http://w/", "headers": {"H": "${T}"}, "allowed_tools": ["x"], "label": "W", "examples": ["e"], "note": "n"}]"#,
            ),
            (
                "files only",
                "",
                [
                    r#"{"servers": [{"id": "a", "url": "http://v"}, {"id": "b", "url": "http://b"}]}"#,
                    "[1]",
                    r#"{"servers": [{"id": "a", "enabled": false}]}"#,
                ],
                r#"[{"id": "a", "enabled": false}, {"id": "b", "url": "http://b"}]"#,
            ),
            (
                "a server without its command beside a whole one",
                r#"
                [mcp.servers.incomplete]
                transport = "stdio"
                enabled = true
                [mcp.servers.http_server]
                transport = "http"
                url = "http://127.0.0.1:9999/mcp"
                allowed_tools = ["tool_a", "tool_b"]"#,
                ["{}"; 3],
                r#"[{"id": "incomplete", "transport": "stdio", "enabled": true, "tier": "common", "namespace": "", "taint": "", "label": "incomplete"}, {"id": "http_server", "transport": "http", "enabled": true, "tier": "common", "namespace": "", "taint": "", "url": "http://127.0.0.1:9999/mcp", "allowed_tools": ["tool_a", "tool_b"], "label": "http_server"}]"#,
            ),
            ("no server", "", ["[1]", r#"{"servers": 5}"#, "{}"], "[]"),
            (
                "what JSON has no form for",
                r#"
                [mcp.servers.a]
                command = "run"
                args = [nan, 07:32:00.5]
                cwd = nan
                tier = [inf, "q'x"]
                examples = [2026-01-02T03:04:05Z]
                headers = {A = 2026-01-02T03:04:05.120-02:30, B = [nan, "x"], C = nan}
                label = 2026-01-02"#,
                ["{}"; 3],
                r#"[{"id": "a", "transport": "stdio", "enabled": true, "tier": "[inf, \"q'x\"]", "namespace": "", "taint": "", "command": "run", "args": ["nan", "07:32:00.500000"], "cwd": 1, "headers": {"A": "2026-01-02 03:04:05.120000-02:30", "B": "[nan, 'x']", "C": "nan"}, "label": "2026-01-02", "examples": ["2026-01-02 03:04:05+00:00"]}]"#,
            ),
        ] {
            let mut paths = vec![dir.path().join("absent.json")];
            for (at, text) in files.iter().enumerate() {
                paths.push(dir.path().join(at.to_string()));
                std::fs::write(&paths[at + 1], text).unwrap();
            }
            let read = load_registry(&App::for_test(toml, &[]), &paths);
            assert_eq!(py::dumps(&Value::Array(read)), expected, "{label}");
        }

        let odd = r#"{"servers": [5, {"id": NaN, "label": 123456789012345678901234567890, "allowed_tools": NaN,
            "cwd": -Infinity, "enabled": NaN, "headers": {"A": NaN, "B": -Infinity, "C": 123456789012345678901234567890,
            "D": 18446744073709551615, "E": -0, "F": 1e999, "G": 1e16, "H": [NaN, 1.0, null, "NaN"]},
            "namespace": NaN, "tier": 123456789012345678901234567890, "taint": {"a": [Infinity]}, "examples": [NaN, "x", 1], "env": {"V": "\ud800"}, "args": [NaN], "url": NaN}]}"#;
        let (id, server) = servers_of(odd).pop().unwrap();
        assert_eq!(id, "nan");
        let big = "123456789012345678901234567890";
        let sent = server["headers"].as_object().unwrap().values().map(py::str);
        let sent = sent.collect::<Vec<_>>().join(" ");
        assert_eq!(
            sent,
            format!("nan -inf {big} 18446744073709551615 0 inf 1e+16 [nan, 1.0, None, 'NaN']")
        );
        assert_eq!(
            json!(["namespace", "tier", "taint", "examples"].map(|name| &server[name])),
            json!(["nan", big, "{'a': [inf]}", ["nan", "x", 1]])
        );
        assert_eq!([&server["label"], &server["env"]["V"]], [big, "\0"]);
        for at in ["/allowed_tools", "/cwd", "/url", "/args/0"] {
            assert!(server.pointer(at).is_some_and(Value::is_number), "{at}");
        }
        assert!(enabled(&server));
        assert!(!names_tools(&server["allowed_tools"]));
        for [allowed, usable] in rows(
            r#"[["echo"]] | false
            true | false
            [null, 5, "echo"] | true
            "echo" | true
            0 | true
            null | true"#,
        ) {
            assert_eq!(names_tools(&data(allowed)).to_string(), usable, "{allowed}");
        }

        // The page after a first one that holds the tool "a" and the cursor "opaque".
        let many: Vec<_> = (0..MAX_INVENTORY_TOOLS)
            .map(|n| json!({"name": n.to_string(), "inputSchema": {}}))
            .collect();
        let many = json!({"result": {"tools": many}}).to_string();
        let long =
            json!({"result": {"tools": [], "nextCursor": "x".repeat(MAX_CURSOR_LENGTH + 1)}});
        let long = long.to_string();
        let first = data(
            r#"{"result": {"tools": [{"name": "a", "inputSchema": {}}], "nextCursor": "opaque"}}"#,
        );
        let table = r#"
            whole | {"result": {"tools": [{"name": "b", "inputSchema": {}, "outputSchema": {"type": "object"}}]}}
            an error | {"error": {"message": "failed"}}
            a name twice | {"result": {"tools": [{"name": "a", "inputSchema": {}}]}}
            a cursor twice | {"result": {"tools": [], "nextCursor": "opaque"}}
            an empty cursor | {"result": {"tools": [], "nextCursor": ""}}
            no schema | {"result": {"tools": [{"name": "b"}]}}
            no tools | {"result": {}}
            nothing | null"#;
        let sizes = [["too many", &many], ["a long cursor", &long]];
        for [label, page] in rows(table).into_iter().chain(sizes) {
            let page = data(page);
            let asked = Mutex::new(Vec::new());
            let read = list_inventory(|cursor| {
                let page = if cursor.is_none() { &first } else { &page };
                asked.lock().unwrap().push(cursor);
                std::future::ready(page.clone())
            });
            let all = json!([first["result"]["tools"][0], page["result"]["tools"][0]]);
            let expected = (label == "whole").then_some(all);
            assert_eq!(read.await.map(Value::from), expected, "{label}");
            assert_eq!(
                *asked.lock().unwrap(),
                [None, Some("opaque".to_owned())],
                "{label}"
            );
        }
        let pages = Mutex::new(0);
        let endless = |cursor: Option<String>| {
            *pages.lock().unwrap() += 1;
            let next = cursor.unwrap_or_default() + "x";
            async move { json!({"result": {"tools": [], "nextCursor": next}}) }
        };
        assert_eq!(list_inventory(endless).await, None, "endless");
        assert_eq!(*pages.lock().unwrap(), MAX_TOOL_PAGES, "endless");

        // Each projection belongs to its own row, also when the key is the same.
        let key = "mcp.scope.x";
        let empty =
            r#"{"type":"object","properties":{},"required":[],"additionalProperties":false}"#;
        let large = "x".repeat(17000);
        let plain = r#"{"type":"object"}"#;
        let sized = r#"{"type":"object","properties":{"n":{"type":"integer","minimum":-9223372036854775808,"maximum":18446744073709551615}},"required":["n"]}"#;
        let strict = &sized.replace("]}", r#"],"additionalProperties":false}"#);
        let shown = [
            ("old é", plain, empty, true),
            ("new", plain, empty, true),
            (&large, plain, empty, false),
            ("sized", sized, strict, true),
        ];
        let mut items = shown.map(|(description, schema, ..)| {
            (
                key.to_owned(),
                json!({"description": description, "inputSchema": data(schema)}),
            )
        });
        stash_projections(&mut items, "scope");
        for ((description, _, schema, kept), (_, info)) in shown.iter().zip(&items) {
            let label = py::head(description, 9);
            let text = json!([
                key,
                format!(
                    r#"{{"type":"function","function":{{"name":"{key}","description":"{description}","strict":true,"parameters":{schema}}},"x-mios-mcp-server":"scope"}}"#
                )
            ]);
            assert_eq!(
                info.get("_mios_openai_projection"),
                kept.then_some(&text),
                "{label}"
            );
            let tool = &mcp_tool_to_openai_tool(key, info)["function"];
            assert_eq!(
                [&tool["description"], &tool["parameters"]],
                [&json!(description), &data(schema)],
                "{label}"
            );
        }

        let registered = |cfg: Value, newest: bool| {
            let app = App::for_test("", &[]);
            let status = [Status::default(), Status::default()];
            let clients = app.part::<McpClients>();
            clients.held().servers.push(("s".into(), status[1].clone()));
            put_test_tool(&app, "mcp.s.gone", json!({"server_id": "s"}));
            put_test_tool(&app, "mcp.other.t", json!({"server_id": "other"}));
            let tools = vec![
                json!({"name": "t", "inputSchema": {}, "outputSchema": {}}),
                json!({"name": "u", "inputSchema": {}}),
            ];
            let status = &status[usize::from(newest)];
            let count = register(&app, &cfg, "s", "http", status, tools);
            (count, keys(&app), mcp_client_tool(&app, "mcp.s.t"))
        };
        let cfg = r#"{"url": "http://s/", "allowed_tools": ["t"], "taint": "ro"}"#;
        let table = format!(
            r#"false | {cfg} | None | mcp.s.gone mcp.other.t
            true | {cfg} | Some(1) | mcp.other.t mcp.s.t
            true | {{"allowed_tools": {{"t": false}}}} | Some(0) | mcp.other.t
            true | {{}} | Some(2) | mcp.other.t mcp.s.t mcp.s.u"#
        );
        for [newest, cfg, count, expected] in rows(&table) {
            let (registered, keys, _) = registered(data(cfg), newest == "true");
            let done = [format!("{registered:?}"), keys.join(" ")];
            assert_eq!(done, [count, expected], "newest: {newest} {cfg}");
        }
        assert_eq!(
            bare(&registered(data(cfg), true).2.unwrap()),
            r#"{"server_id": "s", "tool": "t", "description": null, "inputSchema": {}, "outputSchema": {}, "url": "http://s", "headers_template": {}, "transport": "http", "namespace": "", "tier": "common", "taint": "ro", "examples": []}"#
        );

        for [label, reply, expected] in rows(
            r#"a result | {"result": {"a": 1}} | {"a": 1}
            no result | {"result": null} | {}
            an error | {"error": {"code": -32000, "message": "m"}} | {"error": "m", "code": -32000, "tool": "mcp.s.t"}
            an unknown outcome | {"error": {"code": -32001, "message": "m", "outcome": "unknown_effect"}} | {"error": "m", "code": -32001, "tool": "mcp.s.t", "outcome": "unknown_effect"}
            replaced | {"result": {"content": ["stale"]}} | {"error": "MCP inventory changed after dispatch; operation outcome unknown", "code": -32001, "tool": "mcp.s.t", "outcome": "unknown_effect"}"#,
        ) {
            let app = App::for_test("", &[]);
            put_test_tool(&app, "mcp.s.t", json!({"server_id": "s"}));
            let mut called = mcp_client_tool(&app, "mcp.s.t").unwrap();
            if label == "replaced" {
                called = Arc::new((*called).clone());
            }
            assert_eq!(
                call_result(&app, "mcp.s.t", &called, data(reply)),
                data(expected),
                "{label}"
            );
        }
    }

    /// An MCP server on loopback that is also the embedding lane, and notes what it is asked.
    #[derive(Clone, Default)]
    struct Peer {
        protocol: String,
        tools: Value,
        /// Method and arguments, or "embed" and the text.
        seen: Arc<Mutex<Vec<(String, Value)>>>,
        /// Whose registry a call of the tool "swap" empties.
        app: Arc<OnceLock<Arc<App>>>,
        url: String,
    }

    impl Peer {
        fn got(&self, method: &str) -> Vec<Value> {
            let seen = self.seen.lock().unwrap();
            let of_method = seen.iter().filter(|(asked, _)| asked == method);
            of_method.map(|(_, noted)| noted.clone()).collect()
        }
    }

    async fn answer(
        State(peer): State<Peer>,
        headers: HeaderMap,
        Json(call): Json<Value>,
    ) -> Response {
        let method = call["method"].as_str().unwrap_or("embed").to_owned();
        let (id, params) = (&call["id"], &call["params"]);
        let mut noted = params["arguments"].clone();
        if method == "embed" {
            noted = call["input"].clone();
        } else {
            assert_eq!(headers["authorization"], "Bearer sekret");
        }
        peer.seen.lock().unwrap().push((method.clone(), noted));
        let modern = peer.protocol == "2026-07-28";
        let result = match (method.as_str(), params["name"].as_str()) {
            ("embed", _) => return Json(json!({"data": [{"embedding": [1.0]}]})).into_response(),
            ("server/discover", _) if modern => {
                json!({"supportedVersions": [peer.protocol], "capabilities": {}})
            }
            ("initialize", _) => {
                json!({"protocolVersion": peer.protocol, "capabilities": {"tools": {}},
                "serverInfo": {"name": "srv", "version": "1"}})
            }
            ("tools/list", _) => {
                json!({"tools": peer.tools, "resultType": "complete", "ttlMs": 0, "cacheScope": "private"})
            }
            ("tools/call", Some("fails")) => {
                return (StatusCode::BAD_GATEWAY, "private details must not leak").into_response();
            }
            ("tools/call", name) => {
                if name == Some("swap") {
                    let clients = peer.app.get().unwrap().part::<McpClients>();
                    clients.held().tools.clear();
                }
                json!({"content": [{"type": "text", "text": "ok"}]})
            }
            _ if id.is_null() => return StatusCode::ACCEPTED.into_response(),
            _ => {
                let error = json!({"code": -32601, "message": "unknown method"});
                return Json(json!({"jsonrpc": "2.0", "id": id, "error": error})).into_response();
            }
        };
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
    }

    /// The app after its startup with one server, `duck`, configured.
    async fn started(protocol: &str, tools: Value) -> (Arc<App>, Peer, tempfile::TempDir) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lane = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{lane}/mcp");
        let peer = Peer {
            protocol: protocol.into(),
            tools,
            url,
            ..Peer::default()
        };
        let routes = Router::new()
            .fallback(post(answer))
            .with_state(peer.clone());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let text = format!(
            "[mcp.servers.duck]\nurl = \"{}\"\nheaders = {{Authorization = \"Bearer ${{TOKEN}}\"}}\n\
             namespace = \"duckdb_\"\ntier = \"rare\"\ntaint = \"ro\"\nexamples = [\"select 1\"]",
            peer.url
        );
        let home = tempfile::tempdir().unwrap();
        let at = home.path().to_str().unwrap();
        let cache = format!("{at}/embeddings.json");
        let app = App::for_test(
            &text,
            &[
                ("TOKEN", "sekret"),
                ("HOME", at),
                ("MIOS_VERB_EMBED_URL", &lane),
                ("MIOS_MCP_EMBED_PERSIST", &cache),
            ],
        );
        let _ = peer.app.set(app.clone());
        // Kept from now on, until a probe says that it is out of date.
        assert_eq!(offered(&app).await, [""; 0]);
        mcp_client_startup(&app).await;
        (app, peer, home)
    }

    async fn offered(app: &Arc<App>) -> Vec<String> {
        let tools = toolsurface::worker_tools_surface_async(app, 0, "").await;
        let names = tools.iter().map(|tool| py::str(&tool["function"]["name"]));
        names.filter(|name| name.starts_with("mcp.")).collect()
    }

    #[tokio::test]
    async fn servers_are_probed_listed_and_called_only_as_configured() {
        // From "h" on: not used without the credentials or the folder meant for it.
        let table = r#"
            {"id": "off", "enabled": false, "url": "http://127.0.0.1:1"} | disabled | http | null
            {"id": "nourl", "command": "run"} | config-error | http | "missing url"
            {"id": "nocmd", "transport": "STDIO", "label": "L"} | config-error | stdio | "missing 'command' for stdio transport"
            {"id": "odd", "transport": "ws"} | unsupported-transport | ws | "unsupported transport 'ws' (streamable-http/http/sse/stdio only)"
            {"id": "h", "url": "http://127.0.0.1:1", "headers": ["Authorization: x"]} | config-error | http | "'headers' must be an object"
            {"id": "e", "transport": "stdio", "command": "sh", "env": "TOKEN=x"} | config-error | stdio | "'env' must be an object"
            {"id": "u", "url": 5} | config-error | http | "'url' must be text"
            {"id": "t", "url": "http://127.0.0.1:1", "transport": ["http"]} | config-error | ['http'] | "'transport' must be text"
            {"id": "c", "transport": "stdio", "command": "true", "cwd": false} | init-failed | stdio | {"code": -32000, "message": "'cwd' must be text"}"#;
        let app = App::for_test("", &[]);
        probe_server(&app, &json!({"id": " "})).await;
        let mut servers = Vec::new();
        for [cfg, status, transport, error] in rows(table) {
            let (cfg, error) = (data(cfg), data(error));
            probe_server(&app, &cfg).await;
            let label = setting(&cfg, "label", cfg["id"].clone());
            let mut server = json!({"id": cfg["id"], "url": cfg["url"], "status": status, "protocolVersion": null,
                                    "tools_count": 0, "label": label, "transport": transport});
            if !error.is_null() {
                server["error"] = error;
            }
            servers.push(server);
            let expected =
                json!({"object": "mios.mcp.clients", "servers": servers, "tools_total": 0});
            let (status, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            assert_eq!(
                (status, py::dumps(&body)),
                (200, py::dumps(&expected)),
                "{cfg}"
            );
        }
        let clients = app.part::<McpClients>();
        assert!(clients.held().http.is_empty() && clients.held().stdio.is_empty());

        for (switch, servers) in [(" TRUE ", 0), ("1", 0), ("'yes'", 0), ("on", 1)] {
            let env = [("MIOS_MCP_CLIENT_DISABLED", switch)];
            let app = App::for_test("[mcp.servers.x]\ntransport = \"ws\"", &env);
            mcp_client_startup(&app).await;
            assert_eq!(
                app.part::<McpClients>().held().servers.len(),
                servers,
                "{switch}"
            );
        }

        let app = App::for_test("", &[]);
        let info = json!({"server_id": "s", "tool": "t", "description": "d",
                          "inputSchema": {"type": "object"}, "taint": "ro"});
        put_test_tool(&app, "mcp.s.t", info);
        assert_eq!(
            ask(&app, "GET", "/v1/mcp/tools", "").await,
            (
                200,
                json!({"object": "mios.mcp.tools", "tools": [{"name": "mcp.s.t", "description": "d",
                         "inputSchema": {"type": "object"}, "server_id": "s"}]})
            )
        );
        let table = r#"
            { | 400 | invalid json
            [] | 400 | request must be an object
            {} | 400 | missing 'tool'
            {"tool": " "} | 400 | missing 'tool'
            BOM{"tool": "\u001c "} | 400 | missing 'tool'
            {"tool": "mcp.nope.x"} | 200 | unknown MCP tool: mcp.nope.x
            {"tool": NaN} | 200 | unknown MCP tool: nan
            {"name": " mcp.s.t "} | 200 | MCP client unavailable: mcp.s.t"#;
        for [body, status, error] in rows(table) {
            let body = &body.replace("BOM", "\u{feff}");
            let reply = ask(&app, "POST", "/v1/mcp/dispatch", body).await;
            assert_eq!(
                (reply.0.to_string(), &reply.1["error"]),
                (status.to_owned(), &json!(error)),
                "{body}"
            );
        }

        let plain = |name: &str| json!({"name": name, "description": "run SQL", "inputSchema": {"type": "object"}});
        let table = "a current server | 2026-07-28 | query ping | ready | query ping
            an older server | 2025-06-18 | t | ready | t
            a tool twice | 2025-06-18 | t t | tools-list-failed | -";
        for [label, protocol, tools, status, names] in rows(table) {
            let tools = tools.split(' ').map(plain).collect();
            let names: Vec<_> = names.split(' ').filter(|name| *name != "-").collect();
            let (app, peer, _home) = started(protocol, tools).await;
            let expected: Vec<_> = names
                .iter()
                .map(|name| format!("mcp.duck.{name}"))
                .collect();
            assert_eq!(keys(&app), expected, "{label}");
            let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            let server = &body["servers"][0];
            assert_eq!(
                json!([
                    server["id"],
                    server["status"],
                    server["protocolVersion"],
                    server["tools_count"],
                    body["tools_total"]
                ]),
                json!(["duck", status, protocol, names.len(), names.len()]),
                "{label}: {body}"
            );
            let offered: HashSet<_> = offered(&app).await.into_iter().collect();
            assert_eq!(offered, expected.into_iter().collect(), "{label}");
            for (key, info) in mcp_client_tools(&app) {
                let tool = &key["mcp.duck.".len()..];
                let expected = format!(
                    r#"{{"server_id": "duck", "tool": "{tool}", "description": "run SQL", "inputSchema": {{"type": "object"}}, "url": "{}", "headers_template": {{"Authorization": "Bearer sekret"}}, "transport": "http", "namespace": "duckdb_", "tier": "rare", "taint": "ro", "examples": ["select 1"]}}"#,
                    peer.url
                );
                assert_eq!(bare(&info), expected, "{label}");
            }
            let text = |name: &&str| {
                format!("search_document: duckdb_{name}: run SQL\nExample requests: select 1")
            };
            assert_eq!(
                peer.got("embed"),
                names.iter().map(text).collect::<Vec<_>>(),
                "{label}"
            );
        }

        let tools = data(
            r#"[{"name": "query", "inputSchema": {"type": "object", "properties": {"q": {"type": "string"},
                "n": {"type": "integer"}}, "required": ["q"]}},
            {"name": "pick", "inputSchema": {"type": "object", "properties": {"choice": {"type": "string", "enum": ["a"]},
                "nullable": {"type": ["string", "null"]}, "needed": {"type": "string"}},
                "required": ["needed"], "additionalProperties": false}},
            {"name": "remote", "inputSchema": {"type": "object", "$ref": "https://example.invalid/blocked.json"}},
            {"name": "spare", "inputSchema": {"type": "object", "properties": {"a": {"$ref": "https://example.invalid/a.json"},
                "b": {"not": {"$ref": "https://example.invalid/b.json#/definitions/x"}},
                "d": {"anyOf": [{"type": "string"}, {"$ref": "other.json#name"}]}}}},
            {"name": "swap", "inputSchema": {"type": "object"}}, {"name": "fails", "inputSchema": {"type": "object"}}]"#,
        );
        // Arguments that cannot be passed on as sent are refused; such a number elsewhere in the body does no harm.
        // The last column is what the server was sent; a reply other than its own is an error.
        let table = r#"
            query | {"q": "select 1", "n": null} | route | refused | []
            query | {"q": "select 1", "n": null} | model | ok | [{"q": "select 1"}]
            query | {"q": "a", "n": 18446744073709551616} | route | refused | []
            query | {"q": "a", "n": 18446744073709551616} | model | inexact | []
            query | {"q": "a", "x": NaN} | route | refused | []
            query | {"q": "\ud800"} | route | refused | []
            query | {"q": "a", "n": 18446744073709551615}, "note": [NaN, 18446744073709551616] | route | ok | [{"q": "a", "n": 18446744073709551615}]
            pick | {"choice": null, "nullable": null, "needed": "ok"} | route | refused | []
            pick | {"choice": null, "nullable": null, "needed": "ok"} | model | ok | [{"nullable": null, "needed": "ok"}]
            pick | {"choice": "b", "needed": "ok"} | route | refused | []
            pick | {"needed": null} | route | refused | []
            pick | {"needed": null} | model | refused | []
            remote | {} | route | refused | []
            spare | {"c": 1} | route | ok | [{"c": 1}]
            spare | {"a": 1} | route | refused | []
            spare | {"b": 1} | route | refused | []
            spare | {"d": "x"} | route | ok | [{"d": "x"}]
            spare | {"d": 1} | route | refused | []
            hidden | {} | route | hidden | []
            swap | {} | route | replaced | [{}]
            fails | {} | route | unknown | [{}]"#;
        for [tool, args, from, outcome, arrived] in rows(table) {
            let (app, peer, _home) = started("2025-06-18", tools.clone()).await;
            let label = format!("{tool} {args} {from}");
            let key = format!("mcp.duck.{tool}");
            let reply = if from == "model" {
                mcp_call_tool(&app, &key, &data(args), true).await
            } else {
                let body = format!(r#"{{"tool": "{key}", "args": {args}}}"#);
                let (status, reply) = ask(&app, "POST", "/v1/mcp/dispatch", &body).await;
                assert_eq!(status, 200, "{label}");
                reply
            };
            let lost = |error: &str| json!({"error": error, "code": -32001, "tool": key, "outcome": "unknown_effect"});
            let expected = match outcome {
                "ok" => {
                    json!({"content": [{"type": "text", "text": "ok"}], "isError": false, "resultType": "complete"})
                }
                "refused" => {
                    json!({"error": "MCP arguments or admitted input schema failed validation",
                                    "code": -32602, "tool": key})
                }
                "inexact" => json!({"error": INEXACT, "code": -32602, "tool": key}),
                "replaced" => {
                    lost("MCP inventory changed after dispatch; operation outcome unknown")
                }
                "unknown" => lost("MCP call outcome unknown; reconcile before retrying"),
                _ => json!({"error": "unknown MCP tool: mcp.duck.hidden"}),
            };
            assert_eq!(reply, expected, "{label}");
            assert_eq!(
                Value::from(peer.got("tools/call")),
                data(arrived),
                "{label}"
            );
        }

        // The same settings use the open connection again; another credential may not.
        let (app, peer, _home) = started("2025-06-18", json!([plain("t")])).await;
        for (secret, status, tools) in [
            ("sekret", "ready", 1),
            ("other", "transport-scope-changed", 0),
        ] {
            let headers = json!({"Authorization": format!("Bearer {secret}")});
            probe_server(
                &app,
                &json!({"id": "duck", "url": peer.url, "headers": headers}),
            )
            .await;
            let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            assert_eq!(body["servers"][0]["status"], status, "{secret}");
            assert_eq!(
                (keys(&app).len(), offered(&app).await.len()),
                (tools, tools),
                "{status}"
            );
        }
        let reply = mcp_call_tool(&app, "mcp.duck.t", &json!({}), false).await;
        assert_eq!(reply, json!({"error": "unknown MCP tool: mcp.duck.t"}));
        let count = ["initialize", "tools/list", "tools/call"].map(|method| peer.got(method).len());
        assert_eq!(count, [1, 2, 0]);
        mcp_client_shutdown(&app).await;

        // A child process is registered, limited to its tools and called in the same way.
        let path = std::env::var("PATH").unwrap();
        for (mode, protocol) in [("legacy", "2025-11-25"), ("modern", "2026-07-28")] {
            let app = App::for_test("", &[("PATH", &path)]);
            let cfg = json!({"id": "calc", "transport": "stdio", "command": "python3",
                             "args": ["-c", SERVER, mode], "allowed_tools": ["echo"]});
            probe_server(&app, &cfg).await;
            let (_, body) = ask(&app, "GET", "/v1/mcp/clients", "").await;
            let server = &body["servers"][0];
            let got = ["status", "protocolVersion", "tools_count", "transport"].map(|k| &server[k]);
            assert_eq!(
                json!(got),
                json!(["ready", protocol, 1, "stdio"]),
                "{mode}: {body}"
            );
            assert_eq!(keys(&app), ["mcp.calc.echo"], "{mode}");
            let said = json!([{"type": "text", "text": "40.0"}]);
            for (tool, answered) in [("echo", &said), ("typed", &Value::Null)] {
                let args = json!({"reply": {"content": said}});
                // Each name that a tool and its arguments may have.
                let [named, given] = if mode == "modern" {
                    ["tool", "args"]
                } else {
                    ["name", "arguments"]
                };
                let body = json!({ named: format!("mcp.calc.{tool}"), given: args }).to_string();
                let (status, reply) = ask(&app, "POST", "/v1/mcp/dispatch", &body).await;
                assert_eq!(
                    (status, &reply["content"]),
                    (200, answered),
                    "{mode} {tool}: {reply}"
                );
                assert_eq!(reply["error"].is_null(), tool == "echo", "{mode} {tool}");
            }
            mcp_client_shutdown(&app).await;
        }
    }
}
