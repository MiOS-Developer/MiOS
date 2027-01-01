// AI-hint: The verb, recipe and skill catalog from agent-pipe with its cache and SSOT floor, scopes, and dispatch.
// AI-related: usr/libexec/mios/mios-mcp-server, tools/native/mios-agent-relay/src/front/server.rs
use super::common::*;
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::BTreeSet,
    io::{ErrorKind, Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

pub const SERVER_NAME: &str = "mios-mcp-server";
pub const SERVER_VERSION: &str = "0.1.0";
pub const WIRE_VERSION: &str = "2026-07-28";
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const WELL_KNOWN_CARD: &str = "/.well-known/mcp/server-card.json";
pub const WELL_KNOWN_REGISTRY: &str = "/.well-known/mcp/registry.json";
const AGENT_PIPE: &str = "unix:///run/mios-agent-pipe/agent-pipe.sock";
const VENDOR_TOML: &str = "/usr/share/mios/mios.toml";
const TIMEOUT_S: u64 = 60;
const ANSWER_MAX: u64 = 256 << 20;

const HEAD_TOOLS: [&str; 18] = [
    "mios_agent_next",
    "mios_agent_plan",
    "mios_agent_ack",
    "mios_agent_list",
    "mios_agent_observe",
    "mios_agent_receive",
    "mios_agent_register",
    "mios_agent_send",
    "mios_agent_unregister",
    "mios_tmux_nested_workflow",
    "mios_tmux_fleet_start",
    "mios_tmux_fleet_stop",
    "mios_tmux_worker_context",
    "mios_tmux_worker_launch",
    "mios_tmux_worker_status",
    "mios_tmux_worker_stop",
    "mios_workspace_release_slot",
    "mios_workspace_slots",
];
const WORKER_TOOLS: [&str; 9] = [
    "mios_agent_ack",
    "mios_agent_list",
    "mios_agent_observe",
    "mios_agent_probe",
    "mios_agent_receive",
    "mios_agent_register",
    "mios_agent_send",
    "mios_agent_unregister",
    "mios_agent_worker_context",
];
const OPERATOR_TOOLS: [&str; 6] = [
    "mios_agent_ack",
    "mios_agent_list",
    "mios_agent_observe",
    "mios_agent_receive",
    "mios_agent_register",
    "mios_agent_unregister",
];

/// A log nobody reads any more must not end the call or the refresh.
fn say(text: String) {
    let _ = writeln!(std::io::stderr(), "[mios-mcp] {text}");
}

/// agent-pipe's own socket, where the kernel tells it the caller's account; an http address only when named.
pub fn agent_pipe_url() -> String {
    let named = env("MIOS_AGENT_PIPE_URL");
    let url = named.as_deref().unwrap_or(AGENT_PIPE);
    url.trim_end_matches('/').into()
}

static CLI_SCOPES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Lossy, so a scope that is not text stays an unknown scope, which allows nothing.
pub fn tool_scope() -> String {
    std::env::var_os("MIOS_MCP_TOOL_SCOPE")
        .map(|raw| raw.to_string_lossy().trim().to_lowercase())
        .unwrap_or_default()
}
pub fn add_scope(scope: &str) {
    lock(&CLI_SCOPES).push(scope.into());
}
/// Whether this server's own arguments or its caller's identity set SCOPE.
pub fn has_scope(scope: &str) -> bool {
    lock(&CLI_SCOPES).iter().any(|held| held == scope)
}
pub fn active_scopes() -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for raw in std::iter::once(&tool_scope()).chain(lock(&CLI_SCOPES).iter()) {
        for token in raw.to_lowercase().split(',').map(str::trim) {
            if !token.is_empty() && !tokens.iter().any(|held| held == token) {
                tokens.push(token.into());
            }
        }
    }
    tokens
}
fn workspace_tools(scope: &str) -> Option<&'static [&'static str]> {
    match scope {
        "workspace_head" => Some(&HEAD_TOOLS),
        "workspace_worker" => Some(&WORKER_TOOLS),
        "workspace_operator" => Some(&OPERATOR_TOOLS),
        _ => None,
    }
}
/// `str(value).strip()` of each entry, without the empty ones.
fn words(rows: &[Json]) -> impl Iterator<Item = String> + '_ {
    rows.iter()
        .map(|row| plain(row).trim().to_owned())
        .filter(|word| !word.is_empty())
}
fn plain(value: &Json) -> String {
    value
        .as_str()
        .map_or_else(|| value.dumps(false, false), str::to_owned)
}
/// The model-facing name of a verb.
fn facing(verb: &str, row: Option<&Json>) -> String {
    match row.map(|row| row.s("model_name").trim()) {
        Some(name) if !name.is_empty() => name.into(),
        _ => verb.into(),
    }
}
/// Every name `[ai.tool_catalogue]` lets a catalogue-scoped client list and call.
fn catalogue_names(data: &toml::Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Some(table) = support::at(data, "ai.tool_catalogue").map(from_toml) else {
        return names;
    };
    if table.get("enable") == Some(&Json::Bool(false)) {
        return names;
    }
    for category in words(table.list("categories")) {
        let Some(row) = table.get(&category) else {
            continue;
        };
        for verb in words(row.list("verbs")) {
            if let Some(held) = data.get("verbs").and_then(|verbs| verbs.get(&verb)) {
                names.insert(facing(&verb, Some(&from_toml(held))));
            }
        }
        names.extend(words(row.list("mcp_tools")));
    }
    names
}
fn scope_names() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        merged()
            .map(|data| catalogue_names(&data))
            .unwrap_or_default()
    })
}
/// Scopes intersect, and an unknown one allows nothing. Reads common::verified_workspace().
pub fn scope_allows(name: &str) -> bool {
    active_scopes().iter().all(|scope| {
        if scope == "catalogue" {
            return scope_names().contains(name);
        }
        // Identity, relay, admission and pane tools stay bound to their role; a proven
        // workspace session may use the ordinary task tools too.
        workspace_tools(scope).is_some_and(|tools| {
            tools.contains(&name)
                || (verified_workspace().as_deref() == Some(scope)
                    && !["mios_tmux_", "mios_workspace_", "mios_agent_"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix)))
        })
    })
}
/// Only witnessed local stdio may dispatch native workspace tools.
pub fn local_worker_tools(terminal_only: bool, http: bool, has_request: bool) -> bool {
    !http
        && !has_request
        && (!terminal_only
            || active_scopes()
                .iter()
                .any(|scope| scope == "workspace_head" || scope == "workspace_worker"))
}
pub fn scope_uses_workspace_only() -> bool {
    active_scopes()
        .iter()
        .any(|scope| workspace_tools(scope).is_some())
}

fn vendor_toml() -> PathBuf {
    env("MIOS_TOML")
        .or_else(|| env("MIOS_VENDOR_TOML"))
        .unwrap_or_else(|| VENDOR_TOML.into())
        .into()
}
/// [mcp] of the vendor, host and user files, read again only when one of them changes,
/// so an edited confirm_tools holds for the next call. An unreadable layer is left out.
fn mcp_section() -> Arc<Json> {
    type Seen = (Vec<Option<(u64, i64, i64, u64)>>, Arc<Json>);
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let layers = [
        vendor_toml(),
        "/etc/mios/mios.toml".into(),
        home().join(".config/mios/mios.toml"),
    ];
    let stamp = layers.iter().map(|path| {
        let node = std::fs::metadata(path).ok()?;
        Some((node.ino(), node.mtime(), node.mtime_nsec(), node.size()))
    });
    let stamp: Vec<_> = stamp.collect();
    let mut seen = lock(&SEEN);
    if let Some((held, section)) = &*seen {
        if *held == stamp {
            return section.clone();
        }
    }
    let mut merged = toml::Table::new();
    for path in &layers {
        let layer = std::fs::read_to_string(path).ok();
        let layer = layer.and_then(|text| text.parse::<toml::Table>().ok());
        if let Some(toml::Value::Table(section)) = layer.and_then(|mut layer| layer.remove("mcp")) {
            mios_resolver::merge::deep_merge_table(&mut merged, section);
        }
    }
    let section = Arc::new(from_toml(&toml::Value::Table(merged)));
    *seen = Some((stamp, section.clone()));
    section
}
/// The revision this server declares, fixed for the life of the process.
pub fn protocol_version() -> String {
    static HELD: OnceLock<String> = OnceLock::new();
    HELD.get_or_init(|| {
        if let Some(named) = env("MIOS_MCP_PROTOCOL_VERSION") {
            if !named.trim().is_empty() {
                return named.trim().into();
            }
        }
        match mcp_section().get("protocol_version") {
            Some(value) if value.truthy() => plain(value).trim().into(),
            _ => WIRE_VERSION.into(),
        }
    })
    .clone()
}
pub fn elicit_confirm_tools() -> Vec<String> {
    match mcp_section().at("elicitation.confirm_tools") {
        Some(Json::List(rows)) => rows.iter().map(plain).collect(),
        _ => Vec::new(),
    }
}
/// None to proceed, else the refusal text. `elicit(message, schema)` returns (action, content).
pub type Elicit<'a> = dyn Fn(&str, &Json) -> Result<(String, Json), String> + Send + Sync + 'a;
/// A client that cannot be asked is let through: agent-pipe's own gates still apply.
pub fn elicit_gate(elicit: Option<&Elicit>, tool: &str, confirm: &[String]) -> Option<String> {
    let elicit = elicit.filter(|_| confirm.iter().any(|name| name == tool))?;
    let schema = obj! {
        "type" => "object",
        "properties" => obj! { "approve" => obj! {
            "type" => "boolean", "title" => "Approve", "description" => format!("Run {tool}?"),
        } },
        "required" => arr!["approve"],
    };
    match elicit(
        &format!("MiOS tool {tool} needs operator approval."),
        &schema,
    ) {
        Err(error) if error.to_lowercase().contains("back") => None,
        Err(error) => Some(format!("elicitation failed: {error}")),
        Ok((action, content)) if action == "accept" && content.is_true("approve") => None,
        Ok((action, _)) if action == "decline" => Some("operator declined".into()),
        Ok(_) => Some("operator did not approve".into()),
    }
}

/// Why agent-pipe gave no usable answer.
struct NoAnswer {
    /// No connection was made at all.
    unreachable: bool,
    text: String,
}
impl NoAnswer {
    fn rpc(self, what: &str) -> RpcError {
        let text = self.text;
        rpc_error(
            -32000,
            if self.unreachable {
                format!("agent-pipe unreachable: {text}")
            } else {
                format!("{what} failed: {text}")
            },
        )
    }
}
fn other(text: impl Into<String>) -> NoAnswer {
    NoAnswer {
        unreachable: false,
        text: text.into(),
    }
}
/// `str(OSError)`
fn errno(error: &std::io::Error) -> String {
    let text = error.to_string();
    match (error.raw_os_error(), text.split_once(" (os error")) {
        (Some(code), Some((what, _))) => format!("[Errno {code}] {what}"),
        _ => text,
    }
}
/// The reasons people know from the Python client, whatever the HTTP library calls them.
fn no_answer(error: &(dyn std::error::Error + Send + Sync + 'static)) -> NoAnswer {
    let text = error.to_string();
    let unreachable = |text| NoAnswer {
        unreachable: true,
        text,
    };
    // curl, which serves https: no such host, no connection.
    for code in ["curl: (6) ", "curl: (7) "] {
        if let Some(what) = text.strip_prefix(code) {
            return unreachable(what.into());
        }
    }
    if let Some(cause) = error.downcast_ref::<std::io::Error>() {
        return other(match cause.kind() {
            ErrorKind::WouldBlock => "timed out".into(),
            _ => errno(cause),
        });
    }
    match error.downcast_ref::<ureq::Error>() {
        Some(ureq::Error::Timeout(ureq::Timeout::Connect)) => unreachable("timed out".into()),
        Some(ureq::Error::Timeout(_)) => other("timed out"),
        Some(ureq::Error::HostNotFound | ureq::Error::ConnectionFailed) => unreachable(text),
        Some(ureq::Error::Io(cause)) => match (cause.kind(), cause.raw_os_error()) {
            (ErrorKind::ConnectionReset | ErrorKind::BrokenPipe, _) => other(cause.to_string()),
            (ErrorKind::UnexpectedEof, _) => other("Remote end closed connection without response"),
            (_, Some(_)) => unreachable(errno(cause)),
            _ => match text.split_once("failed to lookup address information: ") {
                Some((_, what)) => unreachable(what.into()),
                None => other(text),
            },
        },
        _ => other(text),
    }
}
/// One request over a Unix socket. In HTTP/1.0 the answer comes whole, never in chunks, and then the
/// connection ends. The limit holds for each step.
fn send_unix(
    socket: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    limit: Duration,
) -> support::Outcome<support::Reply> {
    let mut pipe = UnixStream::connect(socket)?;
    pipe.set_read_timeout(Some(limit))?;
    pipe.set_write_timeout(Some(limit))?;
    let mut request = format!("{method} {path} HTTP/1.0\r\nHost: localhost\r\n");
    for (name, value) in headers {
        if value.contains(|c: char| c.is_control() && c != '\t') {
            return Err(format!("invalid {name} header").into());
        }
        request += &format!("{name}: {value}\r\n");
    }
    let body = body.unwrap_or_default();
    request += &format!("Content-Length: {}\r\n\r\n", body.len());
    pipe.write_all(&[request.as_bytes(), body].concat())?;
    let mut answer = Vec::new();
    pipe.take(ANSWER_MAX + 1).read_to_end(&mut answer)?;
    let short = "Remote end closed connection without response";
    let end = answer.windows(4).position(|part| part == b"\r\n\r\n");
    let head = String::from_utf8_lossy(&answer[..end.ok_or(short)?]).to_ascii_lowercase();
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
    let body = answer.split_off(end.unwrap_or_default() + 4);
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"));
    if length.is_some_and(|length| length.trim() != body.len().to_string()) {
        return Err(format!("IncompleteRead({} bytes read)", body.len()).into());
    }
    Ok(support::Reply {
        status: status.ok_or("the answer has no status")?,
        body,
    })
}
/// `support::http`, but straight to agent-pipe: a proxy in the environment must neither see tool
/// arguments nor stand between two programs of this machine. The limit holds for each step.
fn send(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    limit: Duration,
) -> support::Outcome<support::Reply> {
    if url.starts_with("https://") {
        return support::http(method, url, headers, body, limit);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_connect(Some(limit))
        .timeout_per_read(Some(limit))
        .timeout_per_write(Some(limit))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = match body {
        Some(bytes) => agent.run(request.body(bytes)?)?,
        None => agent.run(request.body(())?)?,
    };
    Ok(support::Reply {
        status: response.status().as_u16(),
        body: response
            .body_mut()
            .with_config()
            .limit(ANSWER_MAX)
            .read_to_vec()?,
    })
}
/// One agent-pipe call. An error status is an answer too: its JSON, or its text as an error.
fn ask(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Json>,
    timeout_s: u64,
) -> Result<Json, NoAnswer> {
    let base = agent_pipe_url();
    let headers = [&[("Accept", "application/json")], headers].concat();
    let body = body.map(|body| body.dumps(false, true));
    let body = body.as_ref().map(|body| body.as_bytes());
    let limit = Duration::from_secs(timeout_s);
    let reply = match base.strip_prefix("unix://") {
        Some(socket) => send_unix(socket, method, path, &headers, body, limit),
        None => send(method, &format!("{base}{path}"), &headers, body, limit),
    }
    .map_err(|error| no_answer(error.as_ref()))?;
    let raw = String::from_utf8_lossy(&reply.body);
    match strict_json(&raw) {
        Ok(data) => Ok(data),
        Err(_) if reply.status >= 300 => Ok(obj! {
            "success" => false, "error" => format!("HTTP {}: {raw}", reply.status),
        }),
        Err(error) => Err(other(error.to_string())),
    }
}
fn get(path: &str, timeout_s: u64) -> Result<Json, NoAnswer> {
    ask("GET", path, &[], None, timeout_s)
}
/// A positive whole number of seconds from the environment.
fn seconds(name: &str, default: u64) -> u64 {
    env(name)
        .and_then(|text| text.trim().parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

type Tools = Arc<Vec<Json>>;
/// The last good catalog. Saving holds the lock, so two saves never share the temporary file.
static HELD: Mutex<Option<Tools>> = Mutex::new(None);

fn cache_file() -> PathBuf {
    std::env::var_os("MIOS_MCP_TOOLS_CACHE").map_or_else(
        || "/var/lib/mios/mcp/tools.cache.json".into(),
        PathBuf::from,
    )
}
fn save(tools: Vec<Json>) {
    let path = cache_file();
    let write = |text: String| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut partial = path.clone().into_os_string();
        partial.push(".tmp");
        std::fs::write(&partial, text)?;
        std::fs::rename(&partial, &path)
    };
    let tools = Json::List(tools);
    let text = tools.dumps(false, true);
    let Json::List(tools) = tools else { return };
    let mut held = lock(&HELD);
    *held = Some(Arc::new(tools));
    // Without a writable cache the catalog lives in memory only.
    let _ = write(text);
}
fn from_disk() -> Option<Tools> {
    match strict_json(&std::fs::read_to_string(cache_file()).ok()?) {
        Ok(Json::List(rows)) if !rows.is_empty() => Some(Arc::new(rows)),
        _ => None,
    }
}
pub fn tools_cache_load() -> Option<Arc<Vec<Json>>> {
    lock(&HELD).clone().or_else(from_disk)
}
/// Serve the saved catalog, or the one mios.toml describes, before the first client connects.
pub fn ensure_warm() {
    let mut held = lock(&HELD);
    if held.is_some() {
        return;
    }
    *held = from_disk();
    if let Some(tools) = &*held {
        return say(format!("primed {} tools from disk cache", tools.len()));
    }
    let floor = ssot_floor();
    if !floor.is_empty() {
        say(format!(
            "seeded {} tools from mios.toml SSOT floor",
            floor.len()
        ));
        *held = Some(Arc::new(floor));
    }
}

/// Without property descriptions that say nothing: empty, or "value for <arg>".
fn lean_schema(schema: Option<&Json>) -> Json {
    let Some(schema @ Json::Dict(_)) = schema else {
        return obj! { "type" => "object", "properties" => obj! {} };
    };
    let mut schema = schema.clone();
    let Json::Dict(rows) = &mut schema else {
        return schema;
    };
    let props = rows.iter_mut().find(|row| row.0 == "properties");
    if let Some((_, Json::Dict(props))) = props {
        for (key, spec) in props {
            let empty = spec.get("description").is_some_and(|text| {
                let told = text.as_str().and_then(|t| t.strip_prefix("value for "));
                !text.truthy() || told.is_some_and(|t| t.strip_prefix('$').unwrap_or(t) == key)
            });
            if empty {
                spec.take("description");
            }
        }
    }
    schema
}
/// agent-pipe's function tools as MCP tools; rows already in that shape pass through.
/// readOnlyHint needs a declared read permission, because clients may approve on it alone.
fn mcp_tools(rows: &[Json]) -> Vec<Json> {
    let settings = config().ok();
    let open = settings.as_ref().and_then(|all| all.at("mcp.catalog"));
    let listed = |key: &str, value: Option<&Json>| {
        value.is_some_and(|value| open.is_some_and(|open| open.list(key).contains(value)))
    };
    let mut out = Vec::new();
    for tool in rows {
        let named = tool.get("name").is_some_and(Json::truthy);
        if named && !matches!(tool.get("inputSchema"), None | Some(Json::Null)) {
            out.push(tool.clone());
            continue;
        }
        let function = tool.get("function");
        let field = |key| function.and_then(|row| row.get(key));
        let Some(name) = field("name").filter(|name| name.truthy()) else {
            continue;
        };
        let mut row = obj! { "name" => name };
        if let Some(text) = field("description").filter(|text| text.truthy()) {
            row.put("description", text);
        }
        row.put("inputSchema", lean_schema(field("parameters")));
        // A row with no declared tier says only that it may write.
        let mut hints = obj! { "readOnlyHint" => false };
        if tool.has("x-mios-permission") {
            let destructive = tool.is_true("x-mios-destructive");
            if tool.is_true("x-mios-read-only") && !destructive {
                hints.put("readOnlyHint", true);
            } else {
                hints.put("destructiveHint", destructive);
            }
            hints.put(
                "openWorldHint",
                listed("open_world_verbs", tool.get("x-mios-verb"))
                    || listed("open_world_verbs", Some(name))
                    || listed("open_world_sections", tool.get("x-mios-section")),
            );
        }
        row.put("annotations", hints);
        out.push(row);
    }
    out
}
/// A verb as agent-pipe lists it: every parameter required, one with a default nullable.
fn verb_row(verb: &str, row: &Json) -> Json {
    let (mut props, mut required) = (obj! {}, Vec::new());
    for (name, param) in row.get("params").map_or(&[][..], Json::rows) {
        if !matches!(param, Json::Dict(_)) {
            continue;
        }
        let mut spec = obj! {};
        if let Some(text) = param.get("desc").filter(|text| text.truthy()) {
            spec.put("description", text);
        }
        let mut kind = param.get("type").map_or("string".to_json(), Json::clone);
        let mut choices = param.list("enum").to_vec();
        let nullable = param.has("default");
        if nullable {
            kind = arr![kind, "null"];
        }
        if !choices.is_empty() {
            choices.extend(nullable.then_some(Json::Null));
            spec.put("enum", choices);
        }
        spec.put("type", kind);
        required.push(name);
        props.put(name, spec);
    }
    let read = row.s("permission") == "read";
    obj! {
        "function" => obj! {
            "name" => facing(verb, Some(row)),
            "description" => row.get("desc"),
            "parameters" => obj! {
                "type" => "object", "properties" => props,
                "required" => required, "additionalProperties" => false,
            },
        },
        "x-mios-verb" => verb,
        "x-mios-permission" => row.get("permission"),
        "x-mios-section" => row.get("section"),
        "x-mios-destructive" => row.s("tier") == "destructive" || row.is_true("destructive"),
        "x-mios-read-only" => read,
    }
}
/// A recipe as agent-pipe lists it: optional text arguments and the target `os`.
fn recipe_row(name: &str, row: &Json) -> Json {
    let mut props = obj! {};
    for arg in row.list("args").iter().filter_map(Json::as_str) {
        if !arg.is_empty() {
            props.put(arg, obj! { "type" => "string" });
        }
    }
    if !props.has("os") {
        let spec = obj! { "type" => "string", "description" => "Target OS; defaults to host" };
        props.put("os", spec);
    }
    let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    let about = row.get("description").filter(|text| text.truthy());
    obj! {
        "function" => obj! {
            "name" => format!("mios_recipe__{}", name.chars().map(safe).collect::<String>()),
            "description" => about.cloned().unwrap_or_else(|| format!("MiOS OS recipe {name}").to_json()),
            "parameters" => obj! {
                "type" => "object", "properties" => props,
                "required" => arr![], "additionalProperties" => true,
            },
        },
        "x-mios-permission" => row.get("permission"),
    }
}
/// The verbs and recipes mios.toml declares, in its order: what a client gets when agent-pipe
/// is down and nothing is cached. Skills live in the database and are not in it.
fn ssot_floor() -> Vec<Json> {
    match floor_of(&vendor_toml()) {
        Ok(tools) => tools,
        Err(error) => {
            say(format!("SSOT floor build failed: {error}"));
            Vec::new()
        }
    }
}
fn floor_of(path: &Path) -> Res<Vec<Json>> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Fail::Other(format!("{}: '{}'", errno(&error), path.display())))?;
    let data: toml::Table = text
        .parse()
        .map_err(|error: toml::de::Error| Fail::Other(error.message().into()))?;
    let table = |name: &str| data.get(name).map_or(Json::Null, from_toml);
    let mut rows = Vec::new();
    for (name, row) in table("verbs").rows() {
        if row.has("section") {
            rows.push(verb_row(name, row));
        }
    }
    for (name, row) in table("recipes").rows() {
        if matches!(row, Json::Dict(_)) {
            rows.push(recipe_row(name, row));
        }
    }
    Ok(mcp_tools(&rows))
}

fn skills(tools: &[Json]) -> BTreeSet<&str> {
    tools
        .iter()
        .map(|tool| tool.s("name"))
        .filter(|name| name.starts_with("mios_skill__"))
        .collect()
}
/// A partial answer that must not replace the last good catalog: under half its size, or skills
/// gone and none new, which is what agent-pipe serves without an error while its database is down.
fn partial(live: &[Json], cached: &[Json]) -> bool {
    if live.len() < (cached.len() / 2).max(1) {
        return true;
    }
    let (before, now) = (skills(cached), skills(live));
    !before.is_subset(&now) && now.is_subset(&before)
}
fn fetch(timeout_s: u64) -> Result<Vec<Json>, NoAnswer> {
    let data = get("/v1/tools", timeout_s)?;
    if let Some(error) = data.get("error").filter(|error| error.truthy()) {
        return Err(other(format!("agent-pipe error: {}", plain(error))));
    }
    match data {
        Json::Dict(_) => Ok(mcp_tools(data.list("tools"))),
        _ => Err(other("the tool list is not an object")),
    }
}
fn refresh_once() -> bool {
    let Ok(live) = fetch(TIMEOUT_S) else {
        return false;
    };
    if live.is_empty() || tools_cache_load().is_some_and(|cached| partial(&live, &cached)) {
        return false;
    }
    save(live);
    true
}
/// Keep the last good catalog fresh. Never returns; give it its own thread.
pub fn refresh_loop() {
    let interval = seconds("MIOS_MCP_REFRESH_INTERVAL", 30);
    let names = || {
        let tools = tools_cache_load().unwrap_or_default();
        let mut names: Vec<String> = tools.iter().map(|tool| tool.s("name").into()).collect();
        names.sort_unstable();
        names
    };
    let mut before = names();
    loop {
        let refreshed = refresh_once();
        if refreshed {
            let now = names();
            if now != before {
                say(format!(
                    "catalog changed ({} tools); uncached list available",
                    now.len()
                ));
                before = now;
            }
        }
        std::thread::sleep(Duration::from_secs(if refreshed {
            interval
        } else {
            (interval / 6).max(5)
        }));
    }
}

pub fn handle_tools_list() -> Result<Vec<Json>, RpcError> {
    let cached = tools_cache_load();
    let live = match fetch(seconds("MIOS_MCP_LIST_TIMEOUT", 8)) {
        Ok(live) => live,
        Err(NoAnswer { unreachable, text }) => {
            let why = if unreachable {
                format!("<urlopen error {text}>")
            } else {
                text
            };
            if let Some(cached) = cached {
                say(format!(
                    "/v1/tools unreachable ({why}); served {} CACHED tools",
                    cached.len()
                ));
                return Ok(Arc::unwrap_or_clone(cached));
            }
            let floor = ssot_floor();
            if floor.is_empty() {
                return Err(rpc_error(
                    -32000,
                    format!("agent-pipe unreachable + no cache + no SSOT floor: {why}"),
                ));
            }
            say(format!(
                "/v1/tools unreachable + cold cache; served {} SSOT-floor tools (verbs+recipes from mios.toml)",
                floor.len()
            ));
            return Ok(floor);
        }
    };
    if let Some(cached) = cached.filter(|cached| partial(&live, cached)) {
        say(format!(
            "/v1/tools returned a partial set ({} tools vs {} cached); serving CACHED set (agent-pipe warming up / degrade-open)",
            live.len(),
            cached.len()
        ));
        return Ok(Arc::unwrap_or_clone(cached));
    }
    if !live.is_empty() {
        save(live.clone());
    }
    Ok(live)
}
/// `without` is the mios_callers header value passed on to agent-pipe; returns a CallToolResult.
pub fn handle_tools_call(name: &str, arguments: &Json, without: &str) -> Result<Json, RpcError> {
    if name.is_empty() {
        return Err(rpc_error(-32602, "missing tool name"));
    }
    if !scope_allows(name) {
        let scope = tool_scope();
        return Err(rpc_error(
            -32601,
            format!("{name} is outside MIOS_MCP_TOOL_SCOPE={scope}"),
        ));
    }
    let mut args = if arguments.truthy() {
        arguments.clone()
    } else {
        obj! {}
    };
    let (path, body) = if let Some(skill) = name.strip_prefix("mios_skill__") {
        ("/skills/run", obj! { "name" => skill, "params" => args })
    } else if let Some(recipe) = name.strip_prefix("mios_recipe__") {
        let os = args.take("os").filter(|os| *os != Json::Null);
        let mut call = obj! { "name" => recipe, "params" => args };
        if let Some(os) = os {
            call.put("os", os);
        }
        (
            "/v1/dispatch",
            obj! { "tool" => "os_recipe", "args" => call },
        )
    } else {
        ("/v1/dispatch", obj! { "tool" => name, "args" => args })
    };
    let mut headers = vec![("Content-Type", "application/json")];
    if !without.is_empty() {
        headers.push(("mios-without", without));
    }
    let reply = ask("POST", path, &headers, Some(&body), TIMEOUT_S);
    let mut data = match reply.map_err(|error| error.rpc("dispatch"))? {
        data @ Json::Dict(_) => data,
        result => obj! { "success" => true, "result" => result },
    };
    let success = data.get("success").is_some_and(Json::truthy);
    data.put("success", success);
    Ok(obj! {
        "content" => arr![obj! { "type" => "text", "text" => data.dumps(false, false) }],
        "structuredContent" => data,
        "isError" => !success,
    })
}
fn resources(path: &str, key: &str, what: &str, refused: i64) -> Result<Vec<Json>, RpcError> {
    let mut data = get(path, TIMEOUT_S).map_err(|error| error.rpc(what))?;
    if let Some(error) = data.get("error").filter(|error| error.truthy()) {
        return Err(rpc_error(refused, plain(error)));
    }
    match data.take(key) {
        Some(Json::List(rows)) => Ok(rows),
        _ if matches!(data, Json::Dict(_)) => Ok(Vec::new()),
        _ => Err(other("the answer is not an object").rpc(what)),
    }
}
pub fn handle_resources_list() -> Result<Vec<Json>, RpcError> {
    resources("/v1/resources", "resources", "resources fetch", -32000)
}
pub fn handle_resources_read(uri: &str) -> Result<Vec<Json>, RpcError> {
    if uri.is_empty() {
        return Err(rpc_error(-32602, "missing resource uri"));
    }
    let mut path = String::from("/v1/resources/read?uri=");
    for byte in uri.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            path.push(byte.into());
        } else {
            path.push_str(&format!("%{byte:02X}"));
        }
    }
    resources(&path, "contents", "resource read", -32002)
}

/// Give a tool that declares no output schema the one every agent-pipe reply follows.
pub fn with_output_schema(mut tools: Vec<Json>) -> Vec<Json> {
    let schema = obj! {
        "type" => "object",
        "properties" => obj! {
            "success" => obj! { "type" => "boolean" },
            "result" => obj! { "description" => "Tool-specific payload." },
            "error" => obj! { "type" => arr!["string", "null"] },
        },
        "required" => arr!["success"],
        "additionalProperties" => true,
    };
    for tool in &mut tools {
        if !tool.get("outputSchema").is_some_and(Json::truthy) {
            tool.put("outputSchema", &schema);
        }
    }
    tools
}
pub fn server_card(base_url: &str, tools: &[Json]) -> Json {
    let version = protocol_version();
    let mut versions = vec![version.as_str()];
    versions.extend(LEGACY_VERSIONS);
    let listed = tools
        .iter()
        .filter(|tool| tool.get("name").is_some_and(Json::truthy));
    let listed = listed.map(|tool| {
        obj! {
            "name" => tool.get("name"),
            "description" => tool.get("description").unwrap_or(&Json::Str(String::new())),
            "hasOutputSchema" => tool.get("outputSchema").is_some_and(Json::truthy),
        }
    });
    obj! {
        "$schema" => "https://modelcontextprotocol.io/schemas/server-card.json",
        "name" => SERVER_NAME,
        "version" => SERVER_VERSION,
        "description" => "MiOS verb, recipe and skill catalogue (local-only).",
        "protocolVersion" => version,
        "supportedProtocolVersions" => versions,
        "remotes" => arr![obj! {
            "type" => "streamable-http",
            "url" => format!("{}/mcp", base_url.trim_end_matches('/')),
        }],
        "transports" => arr!["streamable-http", "stdio"],
        "capabilities" => obj! { "tools" => obj! {}, "resources" => obj! {}, "elicitation" => obj! {} },
        "structuredOutput" => true,
        "tools" => listed.collect::<Vec<_>>(),
    }
}
pub fn registry(cards: &[Json]) -> Json {
    let servers = cards.iter().map(|card| {
        obj! {
            "name" => card.s("name"),
            "version" => card.s("version"),
            "description" => card.s("description"),
            "remotes" => card.list("remotes"),
            "card" => WELL_KNOWN_CARD,
        }
    });
    obj! {
        "object" => "mios.mcp.registry.local",
        "protocolVersion" => WIRE_VERSION,
        "servers" => servers.collect::<Vec<_>>(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` lines in a process of its own, so its environment and cache are its own.
    #[test]
    #[ignore = "the process `play` starts"]
    fn child() {
        let Some(out) = env("CATALOG_CHILD_OUT") else {
            return;
        };
        let rows = |rows: Result<Vec<Json>, RpcError>| match rows {
            Ok(rows) => Json::List(rows),
            Err(error) => arr![error.code, error.message],
        };
        let mut seen = Vec::new();
        for line in env("CATALOG_CHILD").unwrap_or_default().lines() {
            let (step, rest) = line.split_once(' ').unwrap_or((line, ""));
            seen.push(match step {
                "warm" => {
                    ensure_warm();
                    tools_cache_load().map_or(Json::Null, |t| t.to_vec().to_json())
                }
                "list" => rows(handle_tools_list()),
                "refresh" => refresh_once().to_json(),
                "loop" => {
                    std::thread::spawn(refresh_loop);
                    std::thread::sleep(Duration::from_millis(rest.parse().unwrap()));
                    Json::Null
                }
                "card" => server_card(
                    "http://h:1/",
                    &with_output_schema(tools_cache_load().unwrap_or_default().to_vec()),
                ),
                "resources" => rows(handle_resources_list()),
                "read" => rows(handle_resources_read(rest)),
                "scope" => {
                    add_scope(rest);
                    Json::Null
                }
                "verified" => {
                    set_verified_workspace(Some(rest.into()));
                    Json::Null
                }
                "allows" => rest
                    .split(' ')
                    .map(scope_allows)
                    .collect::<Vec<_>>()
                    .to_json(),
                // The worker tools the scopes let through.
                "workers" => {
                    let rows = crate::front::worker::tool_rows();
                    let names = rows.iter().map(|row| row.s("name"));
                    let mut names: Vec<_> = names.filter(|name| scope_allows(name)).collect();
                    names.sort_unstable();
                    names.to_json()
                }
                // Terminal-only stdio, terminal-only HTTP server, a request that came over HTTP.
                "local" => [
                    (true, false, false),
                    (true, true, false),
                    (false, false, true),
                ]
                .map(|(only, http, request)| local_worker_tools(only, http, request))
                .to_vec()
                .to_json(),
                "bind-http" => {
                    crate::front::server::bind_workspace_stdio(true, false);
                    Json::Null
                }
                // A stdio server whose witness is this role.
                "bind" => {
                    crate::front::server::bind_workspace(false, || Some(rest.into()));
                    Json::Null
                }
                "confirm" => elicit_confirm_tools().to_json(),
                "write" => {
                    let (path, text) = rest.split_once(' ').unwrap();
                    std::fs::write(path, text.replace("\\n", "\n")).unwrap();
                    Json::Null
                }
                "call" => {
                    let (name, args) = rest.split_once(' ').unwrap();
                    handle_tools_call(name, &strict_json(args).unwrap(), "desktop")
                        .unwrap_or_else(|error| arr![error.code, error.message])
                }
                _ => unreachable!("{line}"),
            });
        }
        std::fs::write(out, Json::List(seen).dumps(false, true)).unwrap();
    }

    const FIXTURE: &str = r#"
[ports]
agent_pipe = 1
[mcp]
protocol_version = " 2030-01-01 "
[mcp.elicitation]
confirm_tools = ["risky"]
[mcp.catalog]
open_world_verbs = ["zfetch"]
open_world_sections = ["Messaging"]
[ai.tool_catalogue]
categories = ["web", "none"]
[ai.tool_catalogue.web]
verbs = ["zfetch", "alpha", "gone"]
mcp_tools = ["mios_tmux_x"]
[verbs.zfetch]
section = "Web"
desc = "Fetch \u00e9"
permission = "read"
[verbs.zfetch.params.url]
desc = "value for $url"
[verbs.zfetch.params.mode]
desc = "How"
enum = ["fast", "slow"]
default = "fast"
[verbs.alpha]
section = "Messaging"
model_name = " Facing "
tier = "destructive"
permission = "read"
[verbs.nosection]
desc = "left out"
[recipes.open-folder]
args = ["path", ""]
"#;

    type Routes = Vec<(&'static str, u16, String)>;
    /// What each step of `script` gave and what the process said. agent-pipe answers a path with
    /// its routes in turn, the last one again and again; without routes nothing listens.
    /// It listens on its socket, or on a port where `extra` has a proxy that must not matter.
    /// `expected` is the text of the steps in `shown`.
    fn play(
        script: &str,
        routes: Routes,
        extra: &[(&str, &str)],
        shown: impl std::slice::SliceIndex<[Json], Output = [Json]>,
        expected: &str,
    ) -> (Vec<Json>, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("mios.toml"), FIXTURE).unwrap();
        let port = extra.iter().any(|row| row.0 == "HTTP_PROXY");
        let server = match port {
            true => tiny_http::Server::http("127.0.0.1:0"),
            false => tiny_http::Server::http_unix(&at("pipe")),
        };
        let server = Arc::new(server.unwrap());
        let url = match routes.is_empty() {
            true => "http://127.0.0.1:1/".into(),
            false if port => format!("http://{}", server.server_addr()),
            false => format!("unix://{}", at("pipe").display()),
        };
        let serving = server.clone();
        let pipe = std::thread::spawn(move || {
            let mut routes = routes;
            for mut request in serving.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let hits: Vec<usize> = (0..routes.len())
                    .filter(|at| routes[*at].0 == request.url())
                    .collect();
                let without = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("mios-without"));
                let without = without.map(|h| h.value.to_string());
                let (status, text) = match hits[..] {
                    [] => (
                        200,
                        obj! { "success" => true, "at" => request.url(), "got" => body, "without" => without }
                            .dumps(false, true),
                    ),
                    [only] => (routes[only].1, routes[only].2.clone()),
                    [first, ..] => {
                        let row = routes.remove(first);
                        (row.1, row.2)
                    }
                };
                let answer = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(answer).unwrap();
            }
        });
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "front::catalog::tests::child"])
            .args(["--ignored", "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.path())
            .env("MIOS_TOML", at("mios.toml"))
            .env("MIOS_AGENT_PIPE_URL", url)
            .env("MIOS_MCP_TOOLS_CACHE", at("cache/tools.json"))
            .env("CATALOG_CHILD", script)
            .env("CATALOG_CHILD_OUT", at("out"))
            .envs(extra.iter().copied());
        let done = capture(cmd, None, Duration::from_secs(30)).unwrap();
        server.unblock();
        pipe.join().unwrap();
        assert_eq!(done.code, 0, "{script}: {}", text(&done.stderr));
        let out = std::fs::read_to_string(at("out")).unwrap();
        let cache = std::fs::read_to_string(at("cache/tools.json")).unwrap_or_default();
        let Json::List(seen) = strict_json(&out).unwrap() else {
            panic!("{script}: {out}")
        };
        let shown = Json::List(seen[shown].to_vec()).dumps(false, false);
        assert_eq!(shown, expected, "{script}");
        (seen, text(&done.stderr), cache)
    }
    fn tools(names: &[&str]) -> (&'static str, u16, String) {
        let rows: Vec<Json> = names
            .iter()
            .map(|name| obj! { "function" => obj! { "name" => name } })
            .collect();
        (
            "/v1/tools",
            200,
            obj! { "tools" => rows }.dumps(false, true),
        )
    }
    fn names(rows: &Json) -> Vec<&str> {
        match rows {
            Json::List(rows) => rows.iter().map(|row| row.s("name")).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_gated_tool_needs_a_yes() {
        let [yes, no, one] =
            [Json::Bool(true), Json::Bool(false), Json::Int(1)].map(|v| obj! { "approve" => v });
        let declined = Some("operator declined");
        let unclear = Some("operator did not approve");
        for (tool, reply, refusal) in [
            ("risky", Ok(("accept", yes.clone())), None),
            ("safe", Ok(("decline", Json::Null)), None),
            ("risky", Err("no Back-channel"), None),
            ("risky", Ok(("decline", yes.clone())), declined),
            ("risky", Ok(("cancel", yes)), unclear),
            ("risky", Ok(("accept", one)), unclear),
            ("risky", Ok(("accept", no)), unclear),
            ("risky", Err("boom"), Some("elicitation failed: boom")),
        ] {
            let row = format!("{tool} {reply:?}");
            let reply = reply.map(|(a, c)| (a.to_string(), c)).map_err(String::from);
            let gate = elicit_gate(Some(&move |_, _| reply.clone()), tool, &["risky".into()]);
            assert_eq!(gate.as_deref(), refusal, "{row}");
        }
        assert_eq!(elicit_gate(None, "risky", &["risky".into()]), None);
    }

    /// The expected texts are what the Python server gave for the same file.
    #[test]
    fn a_server_process_answers_from_agent_pipe_its_cache_or_the_ssot() {
        let (_, said, cache) = play(
            "list\nresources\ncall zfetch {}\nrefresh",
            vec![],
            &[],
            ..,
            r#"[[{"name": "zfetch", "description": "Fetch é", "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}, "mode": {"description": "How", "enum": ["fast", "slow", null], "type": ["string", "null"]}}, "required": ["url", "mode"], "additionalProperties": false}, "annotations": {"readOnlyHint": true, "openWorldHint": true}}, {"name": "Facing", "inputSchema": {"type": "object", "properties": {}, "required": [], "additionalProperties": false}, "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true}}, {"name": "mios_recipe__open_folder", "description": "MiOS OS recipe open-folder", "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}, "os": {"type": "string", "description": "Target OS; defaults to host"}}, "required": [], "additionalProperties": true}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}], [-32000, "agent-pipe unreachable: [Errno 111] Connection refused"], [-32000, "agent-pipe unreachable: [Errno 111] Connection refused"], false]"#,
        );
        assert_eq!(
            said,
            "[mios-mcp] /v1/tools unreachable + cold cache; served 3 SSOT-floor tools (verbs+recipes from mios.toml)\n"
        );
        assert_eq!(cache, "");
        let (seen, said, _) = play(
            "warm\ncard",
            vec![],
            &[],
            1..,
            r##"[{"$schema": "https://modelcontextprotocol.io/schemas/server-card.json", "name": "mios-mcp-server", "version": "0.1.0", "description": "MiOS verb, recipe and skill catalogue (local-only).", "protocolVersion": "2030-01-01", "supportedProtocolVersions": ["2030-01-01", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"], "remotes": [{"type": "streamable-http", "url": "http://h:1/mcp"}], "transports": ["streamable-http", "stdio"], "capabilities": {"tools": {}, "resources": {}, "elicitation": {}}, "structuredOutput": true, "tools": [{"name": "zfetch", "description": "Fetch é", "hasOutputSchema": true}, {"name": "Facing", "description": "", "hasOutputSchema": true}, {"name": "mios_recipe__open_folder", "description": "MiOS OS recipe open-folder", "hasOutputSchema": true}]}]"##,
        );
        assert_eq!(
            said,
            "[mios-mcp] seeded 3 tools from mios.toml SSOT floor\n"
        );
        assert_eq!(
            registry(&seen[1..]).dumps(false, false),
            r##"{"object": "mios.mcp.registry.local", "protocolVersion": "2026-07-28", "servers": [{"name": "mios-mcp-server", "version": "0.1.0", "description": "MiOS verb, recipe and skill catalogue (local-only).", "remotes": [{"type": "streamable-http", "url": "http://h:1/mcp"}], "card": "/.well-known/mcp/server-card.json"}]}"##
        );

        let listed = strict_json(r#"[{"name":"a"},{"name":"b","outputSchema":{"type":"object"}}]"#);
        let Json::List(listed) = listed.unwrap() else {
            panic!()
        };
        assert_eq!(
            Json::List(with_output_schema(listed)).dumps(false, false),
            r#"[{"name": "a", "outputSchema": {"type": "object", "properties": {"success": {"type": "boolean"}, "result": {"description": "Tool-specific payload."}, "error": {"type": ["string", "null"]}}, "required": ["success"], "additionalProperties": true}}, {"name": "b", "outputSchema": {"type": "object"}}]"#
        );

        let user = tempfile::tempdir().unwrap();
        let home = user.path().to_str().unwrap();
        let file = user.path().join(".config/mios/mios.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let confirm = format!(
            "confirm\nwrite {0} [mcp.elicitation]\\nconfirm_tools = [\"u\"]\nconfirm\nwrite {0} [broken\nconfirm",
            file.display()
        );
        let dispatched = vec![
            ("/v1/dispatch", 200, "[1]".into()),
            (
                "/v1/dispatch",
                200,
                r#"{"success": true, "result": {"a": 1}}"#.into(),
            ),
            ("/v1/dispatch", 200, r#"{"success": false}"#.into()),
            ("/v1/dispatch", 200, r#""x""#.into()),
            ("/v1/dispatch", 502, "bad é".into()),
        ];
        for (script, routes, extra, expected) in [
            (
                "list",
                vec![],
                ("MIOS_TOML", "/nonexistent/mios.toml"),
                r#"[[-32000, "agent-pipe unreachable + no cache + no SSOT floor: <urlopen error [Errno 111] Connection refused>"]]"#,
            ),
            (
                "card",
                vec![],
                ("MIOS_TOML", "/nonexistent/mios.toml"),
                r#"[{"$schema": "https://modelcontextprotocol.io/schemas/server-card.json", "name": "mios-mcp-server", "version": "0.1.0", "description": "MiOS verb, recipe and skill catalogue (local-only).", "protocolVersion": "2026-07-28", "supportedProtocolVersions": ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"], "remotes": [{"type": "streamable-http", "url": "http://h:1/mcp"}], "transports": ["streamable-http", "stdio"], "capabilities": {"tools": {}, "resources": {}, "elicitation": {}}, "structuredOutput": true, "tools": []}]"#,
            ),
            (
                "allows zfetch alpha Facing gone mios_tmux_x\ncall x {}\nscope workspace_head\nallows zfetch mios_agent_send\n\
                 verified workspace_head\nallows zfetch mios_tmux_x mios_agent_send",
                vec![],
                ("MIOS_MCP_TOOL_SCOPE", " Catalogue "),
                r#"[[true, false, true, false, true], [-32601, "x is outside MIOS_MCP_TOOL_SCOPE=catalogue"], null, [false, false], null, [true, false, false]]"#,
            ),
            (
                "allows x\nscope workspace_worker\nallows x mios_agent_probe\nverified workspace_worker\n\
                 allows x mios_agent_probe mios_agent_next mios_tmux_worker_launch\nscope odd\nallows x mios_agent_probe",
                vec![],
                ("MIOS_MCP_TOOL_SCOPE", ""),
                "[[true], null, [false, true], null, [true, true, false, false], null, [false, false]]",
            ),
            (
                confirm.as_str(),
                vec![],
                ("HOME", home),
                r#"[["risky"], null, ["u"], null, ["risky"]]"#,
            ),
            (
                "call x {}\ncall x {}\ncall x {}\ncall x {}\ncall x {}",
                dispatched,
                ("PATH", "/usr/bin:/bin"),
                r#"[{"content": [{"type": "text", "text": "{\"success\": true, \"result\": [1]}"}], "structuredContent": {"success": true, "result": [1]}, "isError": false}, {"content": [{"type": "text", "text": "{\"success\": true, \"result\": {\"a\": 1}}"}], "structuredContent": {"success": true, "result": {"a": 1}}, "isError": false}, {"content": [{"type": "text", "text": "{\"success\": false}"}], "structuredContent": {"success": false}, "isError": true}, {"content": [{"type": "text", "text": "{\"success\": true, \"result\": \"x\"}"}], "structuredContent": {"success": true, "result": "x"}, "isError": false}, {"content": [{"type": "text", "text": "{\"success\": false, \"error\": \"HTTP 502: bad é\"}"}], "structuredContent": {"success": false, "error": "HTTP 502: bad é"}, "isError": true}]"#,
            ),
        ] {
            play(script, routes, &[extra], .., expected);
        }

        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let head = r#"["mios_tmux_fleet_start", "mios_tmux_fleet_stop", "mios_tmux_worker_context", "mios_tmux_worker_launch", "mios_tmux_worker_status", "mios_tmux_worker_stop"]"#;
        let named = "allows file_edit run_in_shell web_search skill_lookup mios_tmux_fleet_start mios_tmux_fleet_stop mios_tmux_worker_launch mios_workspace_release_slot mios_tmux_send_keys";
        let bound = |role: &str| {
            format!("verified {role}\nbind-http\nallows file_edit\nbind {role}\n{named}\nscope unknown\nallows file_edit")
        };
        for (scope, script, expected) in [
            // The catalogue of the vendor file.
            (
                "catalogue",
                "allows launch_windows_app windows_desktop_type_text windows_desktop_press_key windows_desktop_screenshot create_file file_edit web_search fetch_page run_in_shell mios_tmux_execute_command\n\
                 allows agent_route delegate_subtask_to_peer_agent mios_agent_send transfer_session_to_agent service_restart mios_recipe__reboot mios_tmux_nested_workflow"
                    .to_owned(),
                format!("[[{}true], [{}false]]", "true, ".repeat(9), "false, ".repeat(6)),
            ),
            ("", "allows agent_route\nlocal".into(), "[[true], [false, false, false]]".into()),
            (
                "workspace_head",
                "workers\nlocal".into(),
                format!("[{head}, [true, false, false]]"),
            ),
            (
                "workspace_worker",
                "workers\nlocal".into(),
                r#"[["mios_agent_worker_context"], [true, false, false]]"#.into(),
            ),
            ("workspace_operator", "workers".into(), "[[]]".into()),
            ("workspace_head,workspace_worker", "workers".into(), "[[]]".into()),
            ("workspace_head,unknown", "workers".into(), "[[]]".into()),
            (
                "workspace_head",
                bound("workspace_head"),
                format!("[null, null, [false], null, [{}false], null, [false]]", "true, ".repeat(8)),
            ),
            (
                "workspace_worker",
                bound("workspace_worker"),
                format!(
                    "[null, null, [false], null, [{}{}false], null, [false]]",
                    "true, ".repeat(4),
                    "false, ".repeat(4)
                ),
            ),
        ] {
            let extra = [("MIOS_TOML", vendor), ("MIOS_MCP_TOOL_SCOPE", scope)];
            play(&script, vec![], &extra, .., &expected);
        }
        // An older agent-pipe sends descriptions that say nothing; an undeclared tier is not read-only.
        let live = r#"{"tools": [
            {"type": "function", "x-mios-verb": "crawl", "x-mios-permission": "read", "x-mios-read-only": true,
             "x-mios-section": "Discovery / resolution",
             "function": {"name": "fetch_url_markdown", "description": "d", "parameters": {
                 "type": "object", "properties": {"url": {"type": "string", "description": ""},
                                                  "os": {"type": "string", "description": "value for os"},
                                                  "keep": {"type": "string", "description": "value for other"}}}}},
            {"type": "function", "x-mios-permission": "write", "x-mios-destructive": true,
             "function": {"name": "wipe", "description": "", "parameters": {"type": "object", "properties": {}}}},
            {"type": "function", "x-mios-skill": "s",
             "function": {"name": "mios_skill__s", "description": "s", "parameters": null}},
            {"type": "function", "x-mios-verb": "handoff", "x-mios-permission": "read",
             "function": {"name": "transfer_session_to_agent", "description": "d",
                          "parameters": {"type": "object", "properties": {}}}}]}"#;
        play(
            "list",
            vec![("/v1/tools", 200, live.into())],
            &[("MIOS_TOML", vendor)],
            ..,
            r#"[[{"name": "fetch_url_markdown", "description": "d", "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}, "os": {"type": "string"}, "keep": {"type": "string", "description": "value for other"}}}, "annotations": {"readOnlyHint": true, "openWorldHint": true}}, {"name": "wipe", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": false}}, {"name": "mios_skill__s", "description": "s", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": false}}, {"name": "transfer_session_to_agent", "description": "d", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}]]"#,
        );

        let broken = user.path().join("mios.toml");
        std::fs::write(&broken, "[ports]\nagent_pipe = 2\n[broken\n").unwrap();
        let (seen, said, _) = play(
            "allows zfetch x\ncall zfetch {}\nlist",
            vec![],
            &[
                ("MIOS_USER_TOML", broken.to_str().unwrap()),
                ("MIOS_AGENT_PIPE_URL", "http://localhost:2"),
                ("MIOS_MCP_TOOL_SCOPE", "catalogue"),
            ],
            ..2,
            r#"[[true, false], [-32000, "agent-pipe unreachable: [Errno 111] Connection refused"]]"#,
        );
        let Json::List(rows) = &seen[2] else { panic!() };
        assert!(rows[0].at("annotations").unwrap().is_true("openWorldHint"));
        assert_eq!(said.lines().count(), 1, "{said}");

        // Python's words when nobody answers on the socket.
        let gone = [("MIOS_AGENT_PIPE_URL", "unix:///nonexistent/pipe")];
        play(
            "call zfetch {}\nread q",
            vec![],
            &gone,
            ..,
            r#"[[-32000, "dispatch failed: [Errno 2] No such file or directory"], [-32000, "resource read failed: [Errno 2] No such file or directory"]]"#,
        );

        // A partial or failed answer never replaces the last good catalog.
        let good = ["a", "b", "c", "mios_skill__x"];
        let routes = vec![
            tools(&good),
            tools(&good[..3]),
            tools(&good[..1]),
            ("/v1/tools", 200, r#"{"error": "boom"}"#.into()),
            ("/v1/tools", 500, "oops".into()),
            tools(&["a", "mios_skill__y"]),
        ];
        let (seen, said, cache) = play(
            "list\nlist\nrefresh\nlist\nlist\nrefresh\nlist",
            routes,
            &[],
            2..3,
            "[false]",
        );
        for held in [0, 1, 3, 4] {
            assert_eq!(names(&seen[held]), good, "step {held}");
        }
        assert_eq!(seen[5], Json::Bool(true));
        assert_eq!(names(&seen[6]), ["a", "mios_skill__y"]);
        assert_eq!(cache, seen[6].dumps(false, true));
        assert_eq!(
            said,
            "[mios-mcp] /v1/tools returned a partial set (3 tools vs 4 cached); serving CACHED set (agent-pipe warming up / degrade-open)\n\
             [mios-mcp] /v1/tools unreachable (agent-pipe error: boom); served 4 CACHED tools\n\
             [mios-mcp] /v1/tools unreachable (agent-pipe error: HTTP 500: oops); served 4 CACHED tools\n"
        );

        let routes = vec![
            ("/v1/resources", 200, r#"{"error": "db"}"#.into()),
            (
                "/v1/resources/read?uri=mios%3A%2F%2Fa%20%C3%A9~",
                200,
                r#"{"contents": [{"text": "x"}]}"#.into(),
            ),
            (
                "/v1/resources/read?uri=q",
                404,
                r#"{"error": "none"}"#.into(),
            ),
        ];
        let script = "call zfetch {\"a\": \"é\"}\ncall mios_skill__my.s null\ncall mios_recipe__o {\"os\": \"linux\", \"p\": 1}\n\
                      call mios_recipe__o {\"os\": null}\ncall  {}\nresources\nread mios://a é~\nread q\nread ";
        // The same over the socket and over a port. A proxy is for the outside: agent-pipe is asked directly.
        let proxy = [
            ("HTTPS_PROXY", "http://127.0.0.1:1"),
            ("HTTP_PROXY", "http://127.0.0.1:1"),
        ];
        for extra in [&proxy[..], &[]] {
            let (seen, _, _) = play(
                script,
                routes.clone(),
                extra,
                4..,
                r#"[[-32602, "missing tool name"], [-32000, "db"], [{"text": "x"}], [-32002, "none"], [-32602, "missing resource uri"]]"#,
            );
            let sent: Vec<_> = seen[..4]
                .iter()
                .map(|row| row.get("structuredContent").unwrap())
                .map(|row| [row.s("at"), row.s("without"), row.s("got")].join(" "))
                .collect();
            assert_eq!(
                sent,
                [
                    r#"/v1/dispatch desktop {"tool": "zfetch", "args": {"a": "\u00e9"}}"#,
                    r#"/skills/run desktop {"name": "my.s", "params": {}}"#,
                    r#"/v1/dispatch desktop {"tool": "os_recipe", "args": {"name": "o", "params": {"p": 1}, "os": "linux"}}"#,
                    r#"/v1/dispatch desktop {"tool": "os_recipe", "args": {"name": "o", "params": {}}}"#,
                ]
            );
        }
    }
}
