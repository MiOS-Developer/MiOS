// AI-hint: MCP client connections over a child process, streamable HTTP or legacy SSE, with the sandbox gatekeeper for child processes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_transport.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport/web.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs, src/mios-rs/mios-agent-pipe/src/routing/gateway_queue.rs, usr/libexec/mios/mcp-server-runner
use crate::{
    app::{App, Part},
    argval::strip,
    ctx::{self, Owned},
    http,
    kernel::config,
    py,
    transport::mcp_schema::{depth, satisfies, NESTING},
};
use base64::Engine;
use futures_util::future::BoxFuture;
use mios_runtime::support::Json;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch, Mutex as AsyncMutex},
    time::{sleep, timeout},
};

mod child;
mod shape;
#[cfg(test)]
pub(super) mod tests;
mod web;

use child::{Child, Launch};
use shape::*;
use web::Http;

enum Target {
    Http {
        url: String,
        headers: Value,
        sse: bool,
    },
    Stdio {
        command: String,
        args: Value,
        env: Value,
        cwd: Option<String>,
    },
}

/// `_McpHttpClient` and `_McpStdioClient`: one long-lived connection to one MCP server.
/// It connects on first use and can be shared as `Arc<McpClient>`; calls may overlap.
pub struct McpClient {
    target: Target,
    /// The connection and what `initialize` said about it.
    session: AsyncMutex<Option<(Arc<Session>, Value)>>,
}

impl McpClient {
    /// `headers` is the configured object, with its `${NAME}` templates still in it.
    /// `transport` "sse" selects legacy SSE; anything else is streamable HTTP.
    pub fn http(url: &str, headers: &Value, transport: &str) -> McpClient {
        McpClient {
            target: Target::Http {
                url: url.trim_end_matches('/').to_owned(),
                headers: headers.clone(),
                sse: transport == "sse",
            },
            session: AsyncMutex::default(),
        }
    }

    /// `args` (list) and `env` (object, templates unexpanded) are as configured; null means none.
    pub fn stdio(command: &str, args: &Value, env: &Value, cwd: Option<&str>) -> McpClient {
        McpClient {
            target: Target::Stdio {
                command: command.to_owned(),
                args: args.clone(),
                env: env.clone(),
                cwd: cwd.map(str::to_owned),
            },
            session: AsyncMutex::default(),
        }
    }

    /// `{"protocolVersion", "serverInfo"}`, or `{"error": {"code", "message"}}` when not connected.
    /// The `error` key is present exactly when Python's `_inited` would be false.
    pub fn initialize<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            match self.connected(app).await {
                Ok((_, info)) => info,
                Err(why) => failure(&why),
            }
        })
    }

    /// `{"result": ...}` or `{"error": ...}`.
    pub fn list_tools<'a>(
        &'a self,
        app: &'a Arc<App>,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let listed = match self.connected(app).await {
                Ok((session, _)) => session.list_cached(cursor, true, None).await,
                Err(why) => Err(why),
            };
            match listed {
                Ok(result) => json!({ "result": result }),
                Err(why) => failure(&why),
            }
        })
    }

    /// `{"result": ...}` or `{"error": ...}`. A failure after sending has code -32001 and
    /// `"outcome": "unknown_effect"`. Python's default for `timeout_s` is 120.
    pub fn call_tool<'a>(
        &'a self,
        app: &'a Arc<App>,
        name: &'a str,
        arguments: &'a Value,
        timeout_s: f64,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let session = match self.connected(app).await {
                Ok((session, _)) => session,
                Err(why) => return failure(&why),
            };
            match session.call(name, arguments, Some(timeout_s)).await {
                Ok(result) => json!({ "result": result }),
                // Whether the server did the work cannot be known from any failure here.
                Err(_) => json!({"error": {
                    "code": -32001,
                    "outcome": "unknown_effect",
                    "message": "MCP call outcome unknown; reconcile before retrying",
                }}),
            }
        })
    }

    /// Ends the connection and its child process; a later call connects again.
    pub fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some((session, _)) = self.session.lock().await.take() {
                session.end().await;
            }
        })
    }

    async fn connected(&self, app: &Arc<App>) -> Result<(Arc<Session>, Value), RpcError> {
        let mut held = self.session.lock().await;
        if let Some(open) = held.as_ref() {
            return Ok(open.clone());
        }
        let mode = app.part::<Mode>();
        if let Mode::Unknown(name) = &*mode {
            return Err(unknown_mode(name));
        }
        let session = match &self.target {
            Target::Http { url, headers, sse } => {
                let headers = mcp_render_headers(app, headers);
                let odd =
                    |(name, value): &&(String, String)| !(name.is_ascii() && value.is_ascii());
                if let Some((name, _)) = headers.iter().find(odd) {
                    let why = format!("the header {name:?} holds text that is not ASCII");
                    return Err(RpcError::fatal(why));
                }
                if *sse {
                    Session::sse(url, headers).await?
                } else {
                    Session::http(url, headers)
                }
            }
            Target::Stdio {
                command,
                args,
                env,
                cwd,
            } => Session::stdio(Launch::plan(app, command, args, env)?, cwd.as_deref())?,
        };
        match session.open(&mode).await {
            Ok(info) => Ok(held.insert((session, info)).clone()),
            Err(why) => {
                session.end().await;
                Err(why)
            }
        }
    }
}

fn failure(why: &RpcError) -> Value {
    json!({"error": {"code": -32000, "message": why.message}})
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Expands `${NAME}` from the environment in each value of an object, for headers and child
/// environments alike. The result holds secrets: never store or log it.
pub fn mcp_render_headers(app: &Arc<App>, values: &Value) -> Vec<(String, String)> {
    static VARIABLE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\$\{([A-Z_][A-Z0-9_]*)\}").ok());
    let render = |value: &Value| {
        let text = py::str(value);
        match &*VARIABLE {
            Some(re) => re
                .replace_all(&text, |found: &regex::Captures| {
                    config::env_str(app, &found[1], "")
                })
                .into_owned(),
            None => text,
        }
    };
    values
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), render(value)))
        .collect()
}

// ---- the protocol ------------------------------------------------------------------------------

const MODERN: &str = "2026-07-28";
/// Revisions that open with `initialize`, oldest first.
const HANDSHAKE: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const DISCOVER_TIMEOUT_S: f64 = 10.0;

/// How a connection finds its protocol, from MIOS_MCP_PROTOCOL_VERSION or `[mcp].protocol_version`.
enum Mode {
    /// Nothing is configured: the newest that the server knows.
    Auto,
    /// "legacy": `initialize`, without asking for the modern protocol.
    Handshake,
    /// The modern protocol, taken for granted: the server is not asked.
    Modern,
    Unknown(String),
}

impl Part for Mode {
    fn build(app: &App) -> Self {
        let configured = config::env_set(app, "MIOS_MCP_PROTOCOL_VERSION").or_else(|| {
            let version = config::toml_section(app, "mcp")["protocol_version"].take();
            py::truthy(&version).then(|| py::str(&version))
        });
        match configured.as_deref().map(strip) {
            None | Some("auto") => Mode::Auto,
            Some("legacy") => Mode::Handshake,
            Some(MODERN) => Mode::Modern,
            Some(other) => Mode::Unknown(other.to_owned()),
        }
    }
}

fn unknown_mode(name: &str) -> RpcError {
    let name = py::repr_str(name);
    let hint = match HANDSHAKE.iter().any(|old| py::repr_str(old) == name) {
        true => format!(" ({name} is a handshake-era version; use mode='legacy')"),
        false => String::new(),
    };
    RpcError::fatal(format!(
        "mode must be 'legacy', 'auto', or one of ['{MODERN}']; got {name}{hint}"
    ))
}
/// How long a cancellation notice may take to leave.
const NOTICE_TIMEOUT: Duration = Duration::from_secs(5);

const CONNECTION_CLOSED: i64 = -32000;
const REQUEST_TIMEOUT: i64 = -32001;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const PARSE_ERROR: i64 = -32700;

/// What went wrong with one request. `message` never holds a URL or a header value from here.
#[derive(Clone, Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Value,
    /// It says nothing about which protocol the server speaks: do not fall back on it.
    fatal: bool,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: Value::Null,
            fatal: false,
        }
    }
    fn fatal(message: impl Into<String>) -> RpcError {
        RpcError {
            fatal: true,
            ..RpcError::new(CONNECTION_CLOSED, message)
        }
    }
    fn closed() -> RpcError {
        RpcError::new(CONNECTION_CLOSED, "Connection closed")
    }
    /// The kind only: the text of a transport error quotes the URL.
    fn network(why: http::Error) -> RpcError {
        RpcError::fatal(match why {
            http::Error::ConnectTimeout(_) => "HTTP request failed: connect timeout",
            http::Error::ReadTimeout(_) => "HTTP request failed: read timeout",
            http::Error::Connect(_) => "HTTP request failed: cannot connect",
            http::Error::Other(_) => "HTTP request failed: transport error",
        })
    }
}

type Outcome = Result<Value, RpcError>;

enum Message {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notice {
        method: String,
    },
    Reply {
        id: Option<i64>,
        outcome: Outcome,
    },
}

impl Message {
    /// None when it is not a JSON-RPC message.
    fn read(mut value: Value) -> Option<Message> {
        if value["jsonrpc"] != "2.0" {
            return None;
        }
        let names_id = value.get("id").is_some();
        let id = value["id"].take();
        let has_id = id.is_i64() || id.is_u64() || id.is_string();
        // A server may send a number id back as text.
        let number = id
            .as_i64()
            .or_else(|| id.as_str().and_then(|text| text.trim().parse().ok()));
        // An error counts whatever else the message holds. Its id may be null, but not absent.
        let mut error = value["error"].take();
        if let (Some(code), Some(message), true) = (
            conform(&Shape::Int, &error["code"]).and_then(|code| code.as_i64()),
            error["message"].as_str().map(str::to_owned),
            names_id && (has_id || id.is_null()),
        ) {
            let error = RpcError {
                data: error["data"].take(),
                ..RpcError::new(code, message)
            };
            return Some(Message::Reply {
                id: number,
                outcome: Err(error),
            });
        }
        if let (Some(method), Value::Null | Value::Object(_)) =
            (value["method"].as_str(), &value["params"])
        {
            let method = method.to_owned();
            return Some(match has_id {
                true => Message::Request {
                    id,
                    method,
                    params: value["params"].take(),
                },
                false => Message::Notice { method },
            });
        }
        (value["result"].is_object() && has_id).then(|| Message::Reply {
            id: number,
            outcome: Ok(value["result"].take()),
        })
    }

    fn parse(text: &[u8]) -> Option<Message> {
        // Servers may send the numbers Python's JSON has. No field used here takes one, so null does for them.
        const NUMBERS: [(&str, &str); 4] = [
            ("NaN", "null"),
            ("Infinity", "null"),
            ("-Infinity", "null"),
            ("-0", "0"),
        ];
        let text = py::reworded(std::str::from_utf8(text).ok()?, &NUMBERS);
        let value = match serde_json::from_str(&text) {
            Ok(value) => Some(value),
            // 1e999: an infinity to Python.
            Err(why) if why.to_string().starts_with("number out of range") => py::loads(&text).ok(),
            Err(_) => nested(&text),
        };
        value.and_then(Message::read)
    }

    /// `parse` for a stream that many requests share. A reply that cannot be read still fails its request, which would
    /// wait until its time is over. Bytes that are no text are read as U+FFFD.
    fn parse_shared(text: &[u8]) -> Option<Message> {
        static ESCAPE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\\.").ok());
        let text = String::from_utf8_lossy(text);
        if let Some(message) = Message::parse(text.as_bytes()) {
            return Some(message);
        }
        if !text.trim().is_empty() {
            crate::warning!("mcp: a server sent something that is not a JSON-RPC message");
        }
        let bare = ESCAPE.as_ref()?.replace_all(&text, "");
        match Message::read(py::loads(&bare).ok()?)? {
            Message::Reply { id, .. } => Some(Message::Reply {
                id,
                outcome: Err(RpcError::new(
                    PARSE_ERROR,
                    "Server response contains undecodable text",
                )),
            }),
            _ => None,
        }
    }
}

/// JSON nested deeper than serde_json reads, but not deeper than Python's client does.
fn nested(text: &str) -> Option<Value> {
    let value = serde_json::to_value(Json::parse_exact(text).ok()?).ok()?;
    (depth(&value) <= NESTING).then_some(value)
}

fn frame(id: Option<i64>, method: &str, params: Map<String, Value>) -> Value {
    let mut frame = Map::from_iter([("jsonrpc".to_owned(), json!("2.0"))]);
    if let Some(id) = id {
        frame.insert("id".into(), json!(id));
    }
    frame.insert("method".into(), json!(method));
    if !params.is_empty() {
        frame.insert("params".into(), Value::Object(params));
    }
    Value::Object(frame)
}

fn client_info() -> Value {
    json!({"name": "mios-agent-pipe", "version": "2"})
}

/// Servers may ask for input; there is no one to ask here, so the answer is `declined`.
fn client_capabilities() -> Value {
    json!({"elicitation": {"form": {}, "url": {}}})
}

fn declined() -> Value {
    json!({"action": "decline"})
}

/// Puts what `version` wants on a request into its parameters; returns the HTTP headers it wants.
fn stamp(version: &str, method: &str, params: &mut Map<String, Value>) -> Vec<(String, String)> {
    let mut headers = vec![("mcp-protocol-version".to_owned(), version.to_owned())];
    if version == MODERN {
        params.insert(
            "_meta".into(),
            json!({
                "io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientInfo": client_info(),
                "io.modelcontextprotocol/clientCapabilities": client_capabilities(),
            }),
        );
        headers.push(("mcp-method".into(), method.into()));
    }
    headers
}

/// What the session shares with the tasks that read its connection.
struct Peer {
    /// Set by whoever sees the connection end; every waiting request then fails.
    closed: watch::Sender<bool>,
    /// Requests whose reply comes on the shared stream (child process and SSE).
    pending: Mutex<HashMap<i64, oneshot::Sender<Outcome>>>,
    version: OnceLock<String>,
    listing: Mutex<Listing>,
}

/// The first page of tools, kept as long as the server said it may be.
#[derive(Default)]
struct Listing {
    /// Raised by each "the tools changed" notice, so that a listing fetched before it is not kept.
    generation: u64,
    kept: Option<(Instant, Value)>,
}

impl Peer {
    fn new() -> Arc<Peer> {
        Arc::new(Peer {
            closed: watch::Sender::new(false),
            pending: Mutex::default(),
            version: OnceLock::new(),
            listing: Mutex::default(),
        })
    }
    fn close(&self) {
        self.closed.send_replace(true);
    }
    fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }
    fn modern(&self) -> bool {
        self.version.get().is_some_and(|version| version == MODERN)
    }
    fn resolve(&self, id: Option<i64>, outcome: Outcome) {
        if let Some(waiter) = id.and_then(|id| locked(&self.pending).remove(&id)) {
            let _ = waiter.send(outcome);
        }
    }
    fn forget_listing(&self) {
        let mut listing = locked(&self.listing);
        listing.generation += 1;
        listing.kept = None;
    }
    fn notice(&self, method: &str) {
        if method == "notifications/tools/list_changed" {
            self.forget_listing();
        }
    }

    /// The answer to a server's own request. This client offers `ping` and declines to give input.
    fn answer(&self, id: Value, method: &str, params: &Value) -> Value {
        let version = self.version.get().map_or(HANDSHAKE[3], String::as_str);
        let refused = match method {
            _ if version == MODERN => None,
            "ping" => return json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "sampling/createMessage" => Some("Sampling not supported"),
            "roots/list" => Some("List roots not supported"),
            "elicitation/create" if HANDSHAKE[2..].contains(&version) => {
                if elicitation(params, false) {
                    return json!({"jsonrpc": "2.0", "id": id, "result": declined()});
                }
                let error = json!({"code": INVALID_PARAMS, "message": "Invalid request parameters", "data": ""});
                return json!({"jsonrpc": "2.0", "id": id, "error": error});
            }
            _ => None,
        };
        let error = match refused {
            Some(why) => json!({"code": INVALID_REQUEST, "message": why}),
            None => {
                json!({"code": METHOD_NOT_FOUND, "message": "Method not found", "data": method})
            }
        };
        json!({"jsonrpc": "2.0", "id": id, "error": error})
    }

    /// Takes in one message of a shared stream; returns an answer to send, if it asks for one.
    fn heard(&self, message: Message) -> Option<Value> {
        match message {
            Message::Reply { id, outcome } => self.resolve(id, outcome),
            Message::Notice { method } => self.notice(&method),
            Message::Request { id, method, params } => {
                return Some(self.answer(id, &method, &params))
            }
        }
        None
    }
}

enum Link {
    Stdio(Box<Child>),
    Http {
        http: Arc<Http>,
        /// Reads what the server sends of its own accord, on a connection with a session id.
        listener: Mutex<Option<Owned<()>>>,
    },
    Sse {
        http: Arc<Http>,
        _reader: Owned<()>,
    },
}

/// One open connection and what was learned over it.
struct Session {
    peer: Arc<Peer>,
    link: Link,
    last_id: AtomicI64,
    tools: Mutex<HashMap<String, Arc<Listed>>>,
}

impl Session {
    fn new(peer: Arc<Peer>, link: Link) -> Arc<Session> {
        Arc::new(Session {
            peer,
            link,
            last_id: AtomicI64::new(0),
            tools: Mutex::default(),
        })
    }

    /// Settles the protocol; what `initialize` reports about it.
    async fn open(&self, mode: &Mode) -> Outcome {
        match mode {
            Mode::Modern => {
                let _ = self.peer.version.set(MODERN.into());
                Ok(json!({"protocolVersion": MODERN, "serverInfo": null}))
            }
            Mode::Handshake => self.handshake().await,
            Mode::Auto => self.negotiate().await,
            Mode::Unknown(name) => Err(unknown_mode(name)),
        }
    }

    /// Connects by the newest protocol the server knows.
    async fn negotiate(&self) -> Outcome {
        let unsupported = |why: &RpcError| {
            let versions = match (&why.data["supported"], &why.data["requested"]) {
                (Value::Array(rows), Value::String(_)) if rows.iter().all(Value::is_string) => {
                    rows.clone()
                }
                _ => return None,
            };
            (why.code == UNSUPPORTED_VERSION).then_some(versions)
        };
        let names_modern =
            |why: &RpcError| unsupported(why).is_some_and(|rows| rows.contains(&json!(MODERN)));
        for attempt in 0..2 {
            let mut params = Map::new();
            let headers = stamp(MODERN, "server/discover", &mut params);
            let probe = self
                .request(
                    "server/discover",
                    params,
                    headers,
                    Some(DISCOVER_TIMEOUT_S),
                    false,
                )
                .await;
            match probe {
                Ok(found) => match discovered(found) {
                    Some(info) => {
                        let _ = self.peer.version.set(MODERN.into());
                        return Ok(json!({"protocolVersion": MODERN, "serverInfo": info}));
                    }
                    None => return self.handshake().await,
                },
                Err(why) if why.fatal => return Err(why),
                Err(why) if attempt == 0 && names_modern(&why) => continue,
                Err(why)
                    if unsupported(&why).is_some_and(|rows| {
                        !rows
                            .iter()
                            .any(|v| HANDSHAKE.contains(&v.as_str().unwrap_or("")))
                    }) =>
                {
                    return Err(why)
                }
                Err(_) => {}
            }
            // Any other error means an older server. If it answers `initialize` by naming the
            // modern version, a slow start made the probe time out: probe once more.
            match self.handshake().await {
                Err(why) if attempt == 0 && !why.fatal && names_modern(&why) => continue,
                done => return done,
            }
        }
        Err(RpcError::closed())
    }

    async fn handshake(&self) -> Outcome {
        let params = Map::from_iter([
            ("protocolVersion".to_owned(), json!(HANDSHAKE[3])),
            ("capabilities".to_owned(), client_capabilities()),
            ("clientInfo".to_owned(), client_info()),
        ]);
        let result = self
            .request("initialize", params, Vec::new(), None, false)
            .await?;
        let shaped = conform(&INITIALIZED, &result)
            .ok_or_else(|| RpcError::fatal("the server's initialize result is not valid"))?;
        let version = shaped["protocolVersion"].as_str().unwrap_or("");
        if !HANDSHAKE.contains(&version) {
            return Err(RpcError::fatal(format!(
                "Unsupported protocol version from the server: {version}"
            )));
        }
        let _ = self.peer.version.set(version.to_owned());
        if let Link::Http { http, listener } = &self.link {
            if locked(&http.session_id).is_some() {
                *locked(listener) = Some(ctx::spawn_owned(http.clone().listen()));
            }
        }
        self.notify("notifications/initialized", Map::new()).await;
        Ok(json!({"protocolVersion": version, "serverInfo": server_info(&shaped["serverInfo"])}))
    }

    /// Best effort: a notification that cannot be sent has nobody to tell.
    async fn notify(&self, method: &str, params: Map<String, Value>) {
        let message = frame(None, method, params);
        match &self.link {
            Link::Stdio(child) => {
                child.send(&message).await;
            }
            Link::Http { http, .. } | Link::Sse { http, .. } => http.tell(message).await,
        }
    }

    /// Sends a request and waits for its result. `cancel` tells the server when nobody waits any more.
    async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
        headers: Vec<(String, String)>,
        limit: Option<f64>,
        cancel: bool,
    ) -> Outcome {
        if self.peer.is_closed() {
            return Err(RpcError::closed());
        }
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let message = frame(Some(id), method, params);
        let mut waiting = Waiting {
            session: self,
            id,
            reason: cancel.then(|| "caller cancelled".to_owned()),
        };
        let exchange = async {
            if let Link::Http { http, .. } = &self.link {
                return http.exchange(id, &message, &headers).await;
            }
            let (send, receive) = oneshot::channel();
            locked(&self.peer.pending).insert(id, send);
            match &self.link {
                Link::Stdio(child) => {
                    if !child.send(&message).await {
                        return Err(RpcError::closed());
                    }
                }
                Link::Http { http, .. } | Link::Sse { http, .. } => {
                    if let Err(why) = http.deliver(&message).await {
                        self.peer.close();
                        return Err(why);
                    }
                }
            }
            receive.await.unwrap_or_else(|_| Err(RpcError::closed()))
        };
        let mut closed = self.peer.closed.subscribe();
        let work = async {
            tokio::select! {
                biased;
                outcome = exchange => outcome,
                _ = closed.wait_for(|closed| *closed) => Err(RpcError::closed()),
            }
        };
        let limit = limit.and_then(|s| Duration::try_from_secs_f64(s.max(0.0)).ok().zip(Some(s)));
        let outcome = match limit {
            None => work.await,
            Some((limit, seconds)) => match timeout(limit, work).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    if waiting.reason.is_some() {
                        let shown = py::str(&json!(seconds));
                        waiting.reason = Some(format!("timed out after {shown}s"));
                    }
                    return Err(RpcError::new(
                        REQUEST_TIMEOUT,
                        format!("Request '{method}' timed out"),
                    ));
                }
            },
        };
        waiting.reason = None;
        outcome
    }

    /// `request` by the negotiated protocol. `extra` headers are for streamable HTTP.
    async fn ask(
        &self,
        method: &str,
        mut params: Map<String, Value>,
        extra: Vec<(String, String)>,
        limit: Option<f64>,
    ) -> Outcome {
        let version = self.peer.version.get().map_or(HANDSHAKE[3], String::as_str);
        let mut headers = stamp(version, method, &mut params);
        headers.extend(extra);
        self.request(method, params, headers, limit, true).await
    }

    /// Closes the connection, politely first. It finishes even if the caller goes away.
    async fn end(self: Arc<Self>) {
        self.peer.close();
        let _ = ctx::spawn(async move {
            match &self.link {
                Link::Stdio(child) => child.stop().await,
                Link::Http { http, listener } => {
                    drop(locked(listener).take());
                    http.end_session().await;
                }
                Link::Sse { .. } => {}
            }
        })
        .await;
    }
}

/// A request in progress. When it is dropped with a `reason`, the server is told to stop working on it.
struct Waiting<'a> {
    session: &'a Session,
    id: i64,
    reason: Option<String>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let peer = &self.session.peer;
        locked(&peer.pending).remove(&self.id);
        let Some(reason) = self.reason.take().filter(|_| !peer.is_closed()) else {
            return;
        };
        let params = Map::from_iter([
            ("requestId".to_owned(), json!(self.id)),
            ("reason".to_owned(), json!(reason)),
        ]);
        let notice = frame(None, "notifications/cancelled", params);
        match &self.session.link {
            Link::Stdio(child) => child.send_now(&notice),
            // Closing the request's own connection is the signal there.
            Link::Http { .. } if peer.modern() => {}
            Link::Http { http, .. } | Link::Sse { http, .. } => {
                if tokio::runtime::Handle::try_current().is_ok() {
                    let http = http.clone();
                    ctx::spawn(
                        async move { timeout(NOTICE_TIMEOUT, http.tell(notice)).await.is_ok() },
                    );
                }
            }
        }
    }
}

// ---- tools -------------------------------------------------------------------------------------

const TOOLS_CHANGED_PAGES: usize = 100;
const MAX_KEPT_MS: u64 = 24 * 60 * 60 * 1000;
const INPUT_ROUNDS: usize = 10;
const FIRST_PAUSE: Duration = Duration::from_millis(50);

/// What a listing said about one tool.
struct Listed {
    output_schema: Option<Value>,
    /// Argument paths to repeat in `Mcp-Param-*` headers.
    mirrored: Vec<(Vec<String>, String)>,
}

impl Session {
    fn listed(&self, name: &str) -> Option<Arc<Listed>> {
        locked(&self.tools).get(name).cloned()
    }

    /// One page of tools from the server.
    async fn list(&self, cursor: Option<&str>, limit: Option<f64>) -> Outcome {
        let mut params = Map::new();
        if let Some(cursor) = cursor {
            params.insert("cursor".into(), json!(cursor));
        }
        let raw = self.ask("tools/list", params, Vec::new(), limit).await?;
        let modern = self.peer.modern();
        let mut result = shaped_listing(raw, modern)
            .ok_or_else(|| RpcError::new(INTERNAL_ERROR, "the server's tool list is not valid"))?;
        let whole = cursor.is_none() && result["nextCursor"].is_null();
        let mut known = locked(&self.tools);
        if whole {
            known.clear();
        }
        if let Some(tools) = result["tools"].as_array_mut() {
            tools.retain(|tool| {
                let name = tool["name"].as_str().unwrap_or("");
                let mirrored = match mirrored_arguments(&tool["inputSchema"]) {
                    _ if !modern => Vec::new(),
                    Ok(mirrored) => mirrored,
                    Err(why) => {
                        crate::warning!("mcp: dropping tool {name:?}: {why}");
                        known.remove(name);
                        return false;
                    }
                };
                let listed = Listed {
                    output_schema: tool.get("outputSchema").cloned(),
                    mirrored,
                };
                known.insert(name.to_owned(), Arc::new(listed));
                true
            });
        }
        Ok(result)
    }

    /// `list`, but the first page may come from memory while the server lets it (`kept` false: never).
    async fn list_cached(&self, cursor: Option<&str>, kept: bool, limit: Option<f64>) -> Outcome {
        if cursor.is_some() {
            let page = self.list(cursor, limit).await;
            // An unknown cursor means that the listing has changed.
            if matches!(&page, Err(why) if why.code == INVALID_PARAMS) {
                self.peer.forget_listing();
            }
            return page;
        }
        let generation = {
            let listing = locked(&self.peer.listing);
            match &listing.kept {
                Some((until, page)) if kept && *until > Instant::now() => return Ok(page.clone()),
                _ => listing.generation,
            }
        };
        let page = self.list(None, limit).await?;
        let mut listing = locked(&self.peer.listing);
        if listing.generation == generation {
            let ttl = page["ttlMs"].as_u64().unwrap_or(0).min(MAX_KEPT_MS);
            listing.kept = (ttl > 0)
                .then(|| {
                    Some((
                        Instant::now().checked_add(Duration::from_millis(ttl))?,
                        page.clone(),
                    ))
                })
                .flatten();
        }
        Ok(page)
    }

    async fn call(&self, name: &str, arguments: &Value, limit: Option<f64>) -> Outcome {
        let arguments = match arguments {
            Value::Object(_) => arguments.clone(),
            other if !py::truthy(other) => json!({}),
            _ => return Err(RpcError::new(INVALID_PARAMS, "arguments must be an object")),
        };
        // What the server wants back: answers to what it asked, and its own state.
        let mut given = Map::new();
        let mut pause = FIRST_PAUSE;
        for round in 0..=INPUT_ROUNDS {
            let mut result = self.call_once(name, &arguments, &given, limit).await;
            // The server refused the headers before doing anything: learn the current schema, try again.
            if matches!(&result, Err(why) if why.code == HEADER_MISMATCH) && self.peer.modern() {
                let relisted = self.find_again(name);
                let relisted = match limit.map(|s| Duration::try_from_secs_f64(s.max(0.0))) {
                    Some(Ok(limit)) => timeout(limit, relisted).await.unwrap_or(false),
                    _ => relisted.await,
                };
                if relisted {
                    result = self.call_once(name, &arguments, &given, limit).await;
                }
            }
            let result = result?;
            if !(self.peer.modern() && result["resultType"] == "input_required") {
                let shaped = shaped_call(&result, self.peer.modern()).ok_or_else(|| {
                    RpcError::new(INTERNAL_ERROR, "the server's tool result is not valid")
                })?;
                if shaped["isError"] == false {
                    self.check_output(name, result.get("structuredContent"), limit)
                        .await?;
                }
                return Ok(shaped);
            }
            let (asked, state) = input_required(&result).ok_or_else(|| {
                RpcError::new(
                    INVALID_REQUEST,
                    "the tool asks for what this client cannot give",
                )
            })?;
            if !asked.is_empty() {
                pause = FIRST_PAUSE;
            } else if round < INPUT_ROUNDS {
                sleep(pause).await;
                pause = (pause * 2).min(Duration::from_millis(250));
            }
            let answers: Map<_, _> = asked.into_iter().map(|key| (key, declined())).collect();
            given = Map::new();
            if !answers.is_empty() {
                given.insert("inputResponses".into(), answers.into());
            }
            if let Some(state) = state {
                given.insert("requestState".into(), state.into());
            }
        }
        Err(RpcError::new(
            INVALID_REQUEST,
            "the tool kept asking for input",
        ))
    }

    async fn call_once(
        &self,
        name: &str,
        arguments: &Value,
        given: &Map<String, Value>,
        limit: Option<f64>,
    ) -> Outcome {
        let mut params = Map::from_iter([
            ("name".to_owned(), json!(name)),
            ("arguments".to_owned(), arguments.clone()),
        ]);
        params.extend(given.clone());
        let mut headers = Vec::new();
        if self.peer.modern() {
            headers.push(("mcp-name".to_owned(), header_value(name)));
            for (path, token) in self.listed(name).iter().flat_map(|tool| &tool.mirrored) {
                let value = path.iter().try_fold(arguments, |at, key| at.get(key));
                let text = match value {
                    Some(Value::Bool(on)) => on.to_string(),
                    Some(value @ (Value::String(_) | Value::Number(_))) => py::str(value),
                    _ => continue,
                };
                headers.push((format!("mcp-param-{token}"), header_value(&text)));
            }
        }
        self.ask("tools/call", params, headers, limit).await
    }

    /// Lists again until a page has `name`; false when that failed.
    async fn find_again(&self, name: &str) -> bool {
        let mut cursor: Option<String> = None;
        for _ in 0..TOOLS_CHANGED_PAGES {
            let Ok(page) = self.list_cached(cursor.as_deref(), false, None).await else {
                return false;
            };
            let mut tools = page["tools"].as_array().into_iter().flatten();
            match page["nextCursor"].as_str() {
                Some(next) if !tools.any(|tool| tool["name"] == name) => {
                    cursor = Some(next.to_owned())
                }
                _ => break,
            }
        }
        true
    }

    /// A result must fit the output schema its tool declared.
    async fn check_output(
        &self,
        name: &str,
        content: Option<&Value>,
        limit: Option<f64>,
    ) -> Result<(), RpcError> {
        if self.listed(name).is_none() {
            self.list(None, limit).await?;
        }
        let Some(tool) = self.listed(name) else {
            crate::warning!("mcp: tool {name:?} is not listed, so its result was not checked");
            return Ok(());
        };
        let Some(schema) = &tool.output_schema else {
            return Ok(());
        };
        let valid = content.and_then(|content| satisfies(schema, content));
        (valid == Some(true)).then_some(()).ok_or_else(|| {
            let why = format!("tool {name} returned content that does not fit its output schema");
            RpcError::new(INTERNAL_ERROR, why)
        })
    }
}

/// Text as an HTTP header value; what a header cannot carry is wrapped in base64.
fn header_value(text: &str) -> String {
    let plain = text.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && text == text.trim()
        && !(text.starts_with("=?base64?") && text.ends_with("?=") && text.len() >= 11);
    if plain {
        return text.to_owned();
    }
    let coded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("=?base64?{coded}?=")
}

/// The arguments whose schema carries `x-mcp-header`, with the header each asks for.
/// Err when an annotation is one the protocol tells clients to refuse the tool for.
fn mirrored_arguments(schema: &Value) -> Result<Vec<(Vec<String>, String)>, String> {
    let mut found = Vec::new();
    annotations(schema, Some(&mut Vec::new()), &mut found)?;
    Ok(found)
}

/// `path` is the chain of `properties` that leads here, None once another keyword was crossed.
fn annotations(
    schema: &Value,
    mut path: Option<&mut Vec<String>>,
    found: &mut Vec<(Vec<String>, String)>,
) -> Result<(), String> {
    let Value::Object(schema) = schema else {
        return Ok(());
    };
    if let Some(header) = schema.get("x-mcp-header") {
        let Some(path) = path.as_deref().filter(|path| !path.is_empty()) else {
            return Err("x-mcp-header is not on a property of the arguments".into());
        };
        let at = path.join(".");
        let token = header.as_str().unwrap_or("");
        let fits = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if token.is_empty() || !token.bytes().all(fits) {
            return Err(format!("property {at}: x-mcp-header is not a header name"));
        }
        let kind = schema.get("type").and_then(Value::as_str).unwrap_or("");
        if !["string", "integer", "boolean"].contains(&kind) {
            return Err(format!(
                "property {at}: x-mcp-header is only allowed on strings, integers and booleans"
            ));
        }
        if found.iter().any(|(_, had)| had.eq_ignore_ascii_case(token)) {
            return Err(format!("property {at}: x-mcp-header {token} is used twice"));
        }
        found.push((path.clone(), token.to_owned()));
    }
    for (keyword, value) in schema {
        match (keyword.as_str(), value) {
            ("properties", Value::Object(properties)) => {
                for (name, inner) in properties {
                    if let Some(path) = path.as_deref_mut() {
                        path.push(name.clone());
                        annotations(inner, Some(path), found)?;
                        path.pop();
                    } else {
                        annotations(inner, None, found)?;
                    }
                }
            }
            (
                "items"
                | "contains"
                | "unevaluatedItems"
                | "additionalProperties"
                | "propertyNames"
                | "unevaluatedProperties"
                | "not"
                | "if"
                | "then"
                | "else"
                | "contentSchema",
                inner,
            ) => annotations(inner, None, found)?,
            ("allOf" | "anyOf" | "oneOf" | "prefixItems", Value::Array(rows)) => {
                for inner in rows {
                    annotations(inner, None, found)?;
                }
            }
            (
                "patternProperties" | "dependentSchemas" | "$defs" | "definitions",
                Value::Object(rows),
            ) => {
                for inner in rows.values() {
                    annotations(inner, None, found)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}
