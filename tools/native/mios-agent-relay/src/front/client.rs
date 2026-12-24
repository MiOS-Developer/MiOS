// AI-hint: A small MCP stdio client for the upstream tmux server and caller-owned federation members.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_mcp_federation.py
use super::common::*;
use crate::obj;
use mios_runtime::support::Json;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{
            channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError,
        },
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// The handshake revisions this client speaks; the last one is offered.
const VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// A server line longer than this ends the connection.
const LINE_MAX: u64 = 64 << 20;
/// tools/list pages read before a server that never stops is cut off.
const PAGES_MAX: usize = 100;
/// Messages that may wait for the server's stdin; then senders wait, and its output is no longer read.
const QUEUE_MAX: usize = 16;
/// How deep a result is followed into its schema, which may refer to itself.
const DEPTH_MAX: usize = 100;
/// How many comparisons one check against a schema may take.
const STEPS_MAX: usize = 1_000_000;
/// How long an unfinished write may hold stdin open at close.
const FLUSH: Duration = Duration::from_millis(500);
/// How long each step of the shutdown waits: stdin closed, SIGTERM, SIGKILL.
const GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);
/// How often a waiting call looks whether it was cancelled.
const WATCH: Duration = Duration::from_millis(50);
const CANCELLED: &str = "Request cancelled";

/// One connected child server. Calls may run from several threads at once.
pub struct Client {
    child: Mutex<Child>,
    writer: JoinHandle<()>,
    wire: Arc<Wire>,
    server_info: Json,
}

struct Wire {
    /// Lines for the writer thread, so a server that stops reading holds up no deadline.
    out: Mutex<Option<SyncSender<String>>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: bool,
    last_id: i64,
    /// Dropping a sender tells its caller that the connection closed.
    waiting: BTreeMap<i64, Sender<Res<Json>>>,
    /// The output schema of every listed tool, null without one.
    schemas: BTreeMap<String, Json>,
}

impl Client {
    /// Spawn CMD (stdin and stdout are taken over; the caller sets env, cwd and stderr) and negotiate.
    pub fn connect(mut cmd: Command, timeout: Duration) -> Res<Client> {
        // Its own process group, so that the shutdown reaches every descendant.
        cmd.process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = cmd.spawn().map_err(|error| {
            Fail::Other(format!("{}: {error}", cmd.get_program().to_string_lossy()))
        })?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (out, lines) = sync_channel(QUEUE_MAX);
        let wire = Arc::new(Wire {
            out: Mutex::new(Some(out)),
            state: Mutex::default(),
        });
        let start = |name: &str, work: Box<dyn FnOnce() + Send>| {
            thread::Builder::new().name(name.into()).spawn(work)
        };
        let (reads, writes) = (wire.clone(), wire.clone());
        let writer = start("mcp-write", Box::new(move || write(&writes, stdin, &lines)));
        let reader = start("mcp-read", Box::new(move || listen(&reads, stdout)));
        let (writer, _reader) = match (writer, reader) {
            (Ok(writer), Ok(reader)) => (writer, reader),
            (Err(error), _) | (_, Err(error)) => {
                lock(&wire.out).take();
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        };
        let mut client = Client {
            child: Mutex::new(child),
            writer,
            wire,
            server_info: Json::Null,
        };
        let params = obj! {
            "protocolVersion" => VERSIONS[VERSIONS.len() - 1],
            "capabilities" => obj! {},
            "clientInfo" => obj! { "name" => "mios-mcp-server", "version" => "0.1.0" },
        };
        let hello = client.wire.request("initialize", params, Some(timeout))?;
        let Some(hello) = fit(&hello, "hello") else {
            return fail("the server's initialize result is not valid");
        };
        let version = hello.s("protocolVersion");
        if !VERSIONS.contains(&version) {
            return fail(format!(
                "Unsupported protocol version from the server: {version}"
            ));
        }
        client.server_info = hello.get("serverInfo").cloned().unwrap_or(Json::Null);
        client.wire.send(
            &obj! { "jsonrpc" => "2.0", "method" => "notifications/initialized" },
            None,
        );
        Ok(client)
    }
    /// The server's own description, with the SDK's field names (`website_url`, `mime_type`).
    pub fn server_info(&self) -> Json {
        self.server_info.clone()
    }
    /// Every page's tools; TIMEOUT covers all of them.
    pub fn list_tools(&self, timeout: Duration) -> Res<Vec<Json>> {
        let end = Instant::now() + timeout;
        let (mut tools, mut params) = (Vec::new(), Json::Null);
        for _ in 0..PAGES_MAX {
            let left = end.saturating_duration_since(Instant::now());
            let mut page = self.wire.page(params, Some(left))?;
            if let Some(Json::List(rows)) = page.take("tools") {
                tools.extend(rows);
            }
            match page.s("nextCursor") {
                "" => break,
                cursor => params = obj! { "cursor" => cursor },
            }
        }
        lock(&self.wire.state).schemas = schemas(&tools);
        Ok(tools)
    }
    /// A CallToolResult. Fail::Timeout when no answer came in time (the call is cancelled upstream).
    pub fn call_tool(&self, name: &str, arguments: &Json, timeout: Option<Duration>) -> Res<Json> {
        self.call_tool_until(name, arguments, timeout, &AtomicBool::new(false))
    }
    /// `call_tool`, given up as Fail::Blocked once CANCELLED is set; the server is told to stop.
    pub fn call_tool_until(
        &self,
        name: &str,
        arguments: &Json,
        timeout: Option<Duration>,
        cancelled: &AtomicBool,
    ) -> Res<Json> {
        let mut params = obj! { "name" => name };
        if *arguments != Json::Null {
            params.put("arguments", arguments);
        }
        let raw = self
            .wire
            .request_until("tools/call", params, timeout, cancelled)?;
        let Some(mut result) = fit(&raw, "result") else {
            return fail(format!("the server's result for tool {name} is not valid"));
        };
        if !result.has("isError") {
            result.put("isError", false);
        }
        if result.is_true("isError") {
            return Ok(result);
        }
        let known = lock(&self.wire.state).schemas.get(name).cloned();
        let schema = match known {
            Some(schema) => schema,
            // As in the SDK, a tool nobody listed is looked up once it ran.
            None => {
                let page = self.wire.page(Json::Null, timeout)?;
                let mut state = lock(&self.wire.state);
                state.schemas.append(&mut schemas(page.list("tools")));
                state.schemas.get(name).cloned().unwrap_or(Json::Null)
            }
        };
        if schema != Json::Null {
            let Some(content) = raw.get("structuredContent") else {
                return fail(format!(
                    "Tool {name} has an output schema but did not return structured content"
                ));
            };
            if let Err(why) = conform(content, &schema, &schema, 0, &Cell::new(STEPS_MAX)) {
                return fail(format!(
                    "Invalid structured content returned by tool {name}: {why}"
                ));
            }
        }
        Ok(result)
    }
    pub fn alive(&self) -> bool {
        // One lock at a time: close holds the child for seconds, and the reader needs the state.
        let closed = lock(&self.wire.state).closed;
        !closed && matches!(lock(&self.child).try_wait(), Ok(None))
    }
    /// Close stdin, then escalate as the SDK does, and reap the child. Drop does the same.
    pub fn close(&self) {
        self.wire.hang_up();
        let mut child = lock(&self.child);
        // The writer closes stdin once the queue is written. The kill below ends a write nobody reads.
        lock(&self.wire.out).take();
        let end = Instant::now() + FLUSH;
        while !self.writer.is_finished() && Instant::now() < end {
            thread::sleep(POLL);
        }
        if exited(&mut child, GRACE) {
            return;
        }
        let group = format!("-{}", child.id());
        let signal = |name: &str| {
            let mut kill = Command::new("kill");
            kill.args([name, "--", &group]).stdin(Stdio::null());
            let sent = kill.stdout(Stdio::null()).stderr(Stdio::null()).status();
            sent.is_ok_and(|status| status.success())
        };
        signal("-TERM");
        let end = Instant::now() + GRACE;
        // An unreaped leader keeps its group alive, so it is reaped before the group is asked.
        while !exited(&mut child, Duration::ZERO) || signal("-0") {
            if Instant::now() >= end {
                signal("-KILL");
                let _ = child.kill();
                break;
            }
            thread::sleep(POLL * 5);
        }
        if !exited(&mut child, GRACE) {
            eprintln!(
                "MCP server process {} is still alive after the kill escalation; abandoning it",
                child.id()
            );
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

impl Wire {
    /// The result object of one request.
    fn request(&self, method: &str, params: Json, timeout: Option<Duration>) -> Res<Json> {
        self.request_until(method, params, timeout, &AtomicBool::new(false))
    }
    /// `request`, given up once CANCELLED is set.
    fn request_until(
        &self,
        method: &str,
        params: Json,
        timeout: Option<Duration>,
        cancelled: &AtomicBool,
    ) -> Res<Json> {
        if cancelled.load(SeqCst) {
            return blocked(CANCELLED);
        }
        let end = timeout.and_then(|limit| Instant::now().checked_add(limit));
        let (sender, answer) = channel();
        let id = {
            let mut state = lock(&self.state);
            if state.closed {
                return fail("Connection closed");
            }
            state.last_id += 1;
            let id = state.last_id;
            state.waiting.insert(id, sender);
            id
        };
        let mut message = obj! { "jsonrpc" => "2.0", "id" => id, "method" => method };
        if params != Json::Null {
            message.put("params", params);
        }
        let sent = self.send(&message, end);
        let limit = timeout.unwrap_or_default().as_secs_f64();
        let (reason, failure) = loop {
            let left = end.map(|end| end.saturating_duration_since(Instant::now()));
            match answer.recv_timeout(left.map_or(WATCH, |left| left.min(WATCH))) {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Disconnected) => return fail("Connection closed"),
                Err(RecvTimeoutError::Timeout) if cancelled.load(SeqCst) => {
                    break ("caller cancelled".into(), Fail::Blocked(CANCELLED.into()));
                }
                Err(RecvTimeoutError::Timeout) if left.is_some_and(|left| left <= WATCH) => {
                    let text = format!("Request '{method}' timed out");
                    break (format!("timed out after {limit}s"), Fail::Timeout(text));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        lock(&self.state).waiting.remove(&id);
        // The protocol forbids cancelling initialize, and a request the server never got.
        if sent && method != "initialize" {
            let notice = obj! {
                "jsonrpc" => "2.0",
                "method" => "notifications/cancelled",
                "params" => obj! { "requestId" => id, "reason" => reason },
            };
            self.send(&notice, Some(Instant::now() + FLUSH));
        }
        Err(failure)
    }
    /// One valid page of tools/list.
    fn page(&self, params: Json, timeout: Option<Duration>) -> Res<Json> {
        let page = self.request("tools/list", params, timeout)?;
        fit(&page, "page").ok_or_else(|| "the server's tools/list result is not valid".into())
    }
    /// Queue one message, waiting for room until END. False when it was not queued.
    fn send(&self, message: &Json, end: Option<Instant>) -> bool {
        let Some(out) = lock(&self.out).clone() else {
            return false;
        };
        let mut line = message.compact(false, false) + "\n";
        loop {
            match out.try_send(line) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(back)) => line = back,
            }
            if lock(&self.state).closed || end.is_some_and(|end| Instant::now() >= end) {
                return false;
            }
            thread::sleep(POLL);
        }
    }
    fn hang_up(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.waiting.clear();
    }
    fn settle(&self, id: &Json, outcome: Res<Json>) {
        let id = match id {
            Json::Int(id) => Some(*id),
            Json::Str(id) => id.parse().ok(),
            _ => None,
        };
        if let Some(sender) = id.and_then(|id| lock(&self.state).waiting.remove(&id)) {
            let _ = sender.send(outcome);
        }
    }
    /// One line from the server; anything that is not JSON-RPC is skipped.
    fn receive(&self, line: &str) {
        let mut message = match strict_json(line) {
            Ok(message) => message,
            Err(error) => {
                // An answer that cannot be read still ends its request.
                if let Some(id) = answered(line) {
                    let why = match error.to_string() {
                        why if why.contains("escape") => "contains undecodable text".into(),
                        why => format!("cannot be read: {why}"),
                    };
                    self.settle(&id, fail(format!("Server response {why}")));
                }
                return;
            }
        };
        if message.s("jsonrpc") != "2.0" {
            return;
        }
        let Some(id) = message.take("id") else {
            return;
        };
        if message.has("method") {
            return self.answer(id, message.s("method"));
        }
        let result = message.take("result");
        match (message.get("error"), result) {
            (Some(error @ Json::Dict(_)), _) => self.settle(&id, fail(error.s("message"))),
            (_, Some(result @ Json::Dict(_))) => self.settle(&id, Ok(result)),
            _ => {}
        }
    }
    /// Answer a request the server made: pings only.
    fn answer(&self, id: Json, method: &str) {
        let refuse = |code: i64, text: &str| obj! { "code" => code, "message" => text };
        let error = match method {
            "ping" => None,
            "sampling/createMessage" => Some(refuse(-32600, "Sampling not supported")),
            "elicitation/create" => Some(refuse(-32600, "Elicitation not supported")),
            "roots/list" => Some(refuse(-32600, "List roots not supported")),
            _ => Some(refuse(-32601, "Method not found").with(&obj! { "data" => method })),
        };
        let mut reply = obj! { "jsonrpc" => "2.0", "id" => id };
        match error {
            None => reply.put("result", obj! {}),
            Some(error) => reply.put("error", error),
        }
        self.send(&reply, None);
    }
}

/// Write queued lines until the client closes. A broken pipe ends the connection, so nobody waits for an answer.
fn write(wire: &Wire, stdin: Option<ChildStdin>, lines: &Receiver<String>) {
    let Some(mut stdin) = stdin else {
        return wire.hang_up();
    };
    for line in lines {
        if stdin.write_all(line.as_bytes()).is_err() {
            return wire.hang_up();
        }
    }
}

fn listen(wire: &Wire, stdout: Option<ChildStdout>) {
    let Some(stdout) = stdout else {
        return wire.hang_up();
    };
    let mut pipe = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = pipe.by_ref().take(LINE_MAX).read_until(b'\n', &mut line);
        if read.is_err() || line.last() != Some(&b'\n') {
            break;
        }
        wire.receive(&String::from_utf8_lossy(&line));
    }
    wire.hang_up();
    // A server still writing must not block on a full pipe and miss its chance to exit.
    let _ = io::copy(&mut pipe, &mut io::sink());
}

/// Whether the child ended (and is reaped) within LIMIT.
fn exited(child: &mut Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

/// The id of an unreadable answer: the "id" of the outermost object, unless a "method" there makes it no answer.
fn answered(line: &str) -> Option<Json> {
    let (mut depth, mut id, mut start) = (0, None, None);
    let mut bytes = line.bytes().enumerate();
    while let Some((at, byte)) = bytes.next() {
        match (byte, start) {
            (b'\\', Some(_)) => _ = bytes.next(),
            (b'"', None) => start = Some(at + 1),
            (b'"', Some(from)) => {
                start = None;
                let value = line[at + 1..].trim_start().strip_prefix(':');
                match (depth, &line[from..at], value) {
                    (1, "method", Some(_)) => return None,
                    (1, "id", Some(value)) => {
                        let word = value.split([',', '}']).next().unwrap_or_default();
                        id = strict_json(word.trim()).ok();
                    }
                    _ => {}
                }
            }
            (b'{' | b'[', None) => depth += 1,
            (b'}' | b']', None) => depth -= 1,
            _ => {}
        }
    }
    // A line cut short is no answer.
    id.filter(|_| depth == 0 && start.is_none())
}

fn schemas(tools: &[Json]) -> BTreeMap<String, Json> {
    let schema = |tool: &Json| tool.get("outputSchema").cloned().unwrap_or(Json::Null);
    tools
        .iter()
        .map(|tool| (tool.s("name").to_owned(), schema(tool)))
        .collect()
}

/// The members of the protocol's models as `name:kind`; `!` marks a required one, `*` a list and `=` a new name.
fn members(model: &str) -> Option<&'static str> {
    Some(match model {
        "hello" => "protocolVersion!:str capabilities!:map serverInfo!:about instructions:str _meta:map",
        "about" => "name!:str title:str version!:str description:str websiteUrl=website_url:str icons:logo*",
        "page" => "nextCursor:str tools!:tool* _meta:map",
        "tool" => "name!:str title:str description:str inputSchema!:schema execution:execution outputSchema:schema icons:icon* annotations:hints _meta:map",
        "execution" => "taskSupport:support",
        "hints" => "title:str readOnlyHint:bool destructiveHint:bool idempotentHint:bool openWorldHint:bool",
        "icon" => "src!:str mimeType:str sizes:str* theme:theme",
        "logo" => "src!:str mimeType=mime_type:str sizes:str* theme:theme",
        "result" => "_meta:map content!:block* structuredContent:map isError:bool",
        "text" => "type:str text!:str annotations:notes _meta:map",
        "image" | "audio" => "type:str data!:str mimeType!:str annotations:notes _meta:map",
        "resource_link" => "name!:str title:str uri!:str description:str mimeType:str size:int icons:icon* annotations:notes _meta:map type:str",
        "resource" => "type:str resource!:contents annotations:notes _meta:map",
        "textual" => "uri!:str mimeType:str _meta:map text!:str",
        "binary" => "uri!:str mimeType:str _meta:map blob!:str",
        "notes" => "audience:role* priority:share lastModified:str",
        _ => return None,
    })
}

/// `model_validate(value).model_dump(exclude_none=True)`: unknown and null members go; None when it is not valid.
fn fit(value: &Json, kind: &str) -> Option<Json> {
    if let Some(kind) = kind.strip_suffix('*') {
        let Json::List(rows) = value else { return None };
        let rows: Option<Vec<Json>> = rows.iter().map(|row| fit(row, kind)).collect();
        return rows.map(Json::List);
    }
    if let Some(members) = members(kind) {
        let Json::Dict(_) = value else { return None };
        let mut kept = obj! {};
        for member in members.split(' ') {
            let (name, kind) = member.split_once(':')?;
            let (key, shown) = name.split_once('=').unwrap_or((name, name));
            let (key, shown) = (key.trim_end_matches('!'), shown.trim_end_matches('!'));
            match value.get(key) {
                None | Some(Json::Null) if name.ends_with('!') => return None,
                Some(Json::Null) if key == "isError" => return None,
                None | Some(Json::Null) => {}
                Some(value) => kept.put(shown, fit(value, kind)?),
            }
        }
        return Some(kept);
    }
    let one_of = |names: &[&str]| value.as_str().is_some_and(|text| names.contains(&text));
    let good = match kind {
        "str" => value.as_str().is_some(),
        "map" => matches!(value, Json::Dict(_)),
        "support" => one_of(&["forbidden", "optional", "required"]),
        "theme" => one_of(&["light", "dark"]),
        "role" => one_of(&["user", "assistant"]),
        "schema" => {
            let member = |key: &str, kind: &str| match value.get(key) {
                None | Some(Json::Null) => true,
                Some(value) => fit(value, kind).is_some(),
            };
            value.s("type") == "object"
                && member("required", "str*")
                && member("properties", "map")
                && member("$schema", "str")
        }
        "block" => {
            let kind = value.s("type");
            let known = ["text", "image", "audio", "resource_link", "resource"].contains(&kind);
            return known.then(|| fit(value, kind)).flatten();
        }
        "contents" => return fit(value, "textual").or_else(|| fit(value, "binary")),
        // The SDK reads these leniently.
        "bool" => return truth(value).map(Json::Bool),
        "int" => {
            let number = amount(value).filter(|n| n.fract() == 0.0 && n.abs() < 9e15)?;
            return Some(Json::Int(number as i64));
        }
        "share" => {
            let number = amount(value).filter(|n| (0.0..=1.0).contains(n))?;
            return Some(Json::Float(number));
        }
        _ => false,
    };
    good.then(|| value.clone())
}
fn truth(value: &Json) -> Option<bool> {
    let word = match value {
        Json::Bool(value) => return Some(*value),
        Json::Str(word) => word.to_ascii_lowercase(),
        _ => value.number()?.to_string(),
    };
    match word.as_str() {
        "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
        "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
        _ => None,
    }
}
fn amount(value: &Json) -> Option<f64> {
    match value {
        Json::Bool(value) => Some((*value).into()),
        Json::Str(text) => text.trim().parse().ok(),
        _ => value.number(),
    }
}

/// Text that is the same for equal JSON values: 1 is 1.0, true is not 1, and the order of members does not count.
fn canon(value: &Json) -> String {
    fn plain(value: &Json) -> Json {
        match value {
            Json::Float(n) if n.fract() == 0.0 && n.abs() < 9e15 => Json::Int(*n as i64),
            Json::List(rows) => Json::List(rows.iter().map(plain).collect()),
            Json::Dict(rows) => Json::Dict(
                rows.iter()
                    .map(|(key, row)| (key.clone(), plain(row)))
                    .collect(),
            ),
            _ => value.clone(),
        }
    }
    plain(value).compact(true, false)
}

/// Whether VALUE fits a tool's output SCHEMA, or the first thing that does not. Unknown keywords are ignored.
fn conform(
    value: &Json,
    schema: &Json,
    root: &Json,
    depth: usize,
    steps: &Cell<usize>,
) -> Result<(), String> {
    let shown = || value.dumps(false, false);
    // Both bounds hold against a schema that refers to itself.
    let left = steps.get().checked_sub(1);
    steps.set(left.unwrap_or_default());
    if depth > DEPTH_MAX || left.is_none() {
        return Err("its schema takes too long to check".into());
    }
    let Json::Dict(rules) = schema else {
        return match schema {
            Json::Bool(false) => Err(format!("False schema does not allow {}", shown())),
            _ => Ok(()),
        };
    };
    let fits = |value: &Json, schema: &Json| conform(value, schema, root, depth + 1, steps);
    let count = |schemas: &Json| match schemas {
        Json::List(rows) => rows.iter().filter(|row| fits(value, row).is_ok()).count(),
        _ => 0,
    };
    let typed = |name: &str| match name {
        "null" => *value == Json::Null,
        "boolean" => matches!(value, Json::Bool(_)),
        "string" => value.as_str().is_some(),
        "array" => matches!(value, Json::List(_)),
        "object" => matches!(value, Json::Dict(_)),
        "integer" => value.number().is_some_and(|n| n.fract() == 0.0),
        "number" => value.number().is_some(),
        _ => false,
    };
    let found = |pattern: &str, text: &str| match regex::Regex::new(pattern) {
        Ok(pattern) => pattern.is_match(text),
        // Python has patterns this engine lacks; they cannot be judged here.
        Err(_) => true,
    };
    for (rule, want) in rules {
        // A rule about sizes, or about one type of value, passes every other value.
        let (number, limit) = (value.number(), want.number());
        let within = |size: Option<f64>, ok: fn(&f64, &f64) -> bool| match (size, limit) {
            (Some(size), Some(limit)) => ok(&size, &limit),
            _ => true,
        };
        let length = value.as_str().map(|text| text.chars().count() as f64);
        let rows = match value {
            Json::List(rows) => Some(rows),
            _ => None,
        };
        let items = rows.map(|rows| rows.len() as f64);
        let object = matches!(value, Json::Dict(_));
        let size = object.then(|| value.rows().len() as f64);
        let missing = |names: &Json| match names {
            Json::List(names) if object => {
                let absent = names
                    .iter()
                    .filter_map(Json::as_str)
                    .find(|name| !value.has(name));
                absent.map(str::to_owned)
            }
            _ => None,
        };
        let good = match rule.as_str() {
            "$ref" => {
                let target = want.as_str().and_then(|path| {
                    let path = path.strip_prefix('#')?;
                    path.split('/')
                        .skip(1)
                        .try_fold(root, |node, key| match node {
                            Json::List(rows) => rows.get(key.parse::<usize>().ok()?),
                            _ => node.get(&key.replace("~1", "/").replace("~0", "~")),
                        })
                });
                let Some(target) = target else {
                    return Err(format!("its schema refers to {}", want.dumps(false, false)));
                };
                fits(value, target)?;
                true
            }
            "type" => match want {
                Json::List(names) => names.iter().filter_map(Json::as_str).any(typed),
                _ => want.as_str().is_none_or(typed),
            },
            "enum" => schema
                .list("enum")
                .iter()
                .any(|one| canon(one) == canon(value)),
            "const" => canon(want) == canon(value),
            "required" => {
                if let Some(name) = missing(want) {
                    return Err(format!("'{name}' is a required property"));
                }
                true
            }
            "dependentRequired" => want
                .rows()
                .iter()
                .all(|(name, names)| !value.has(name) || missing(names).is_none()),
            "properties" => {
                for (name, schema) in want.rows() {
                    if let Some(member) = value.get(name) {
                        fits(member, schema)?;
                    }
                }
                true
            }
            "patternProperties" => {
                for (pattern, schema) in want.rows() {
                    for (_, member) in value.rows().iter().filter(|row| found(pattern, &row.0)) {
                        fits(member, schema)?;
                    }
                }
                true
            }
            "additionalProperties" => {
                let named = |name: &str| {
                    schema
                        .get("properties")
                        .is_some_and(|known| known.has(name))
                        || schema
                            .get("patternProperties")
                            .is_some_and(|known| known.rows().iter().any(|row| found(&row.0, name)))
                };
                for (name, member) in value.rows().iter().filter(|row| !named(&row.0)) {
                    if *want == Json::Bool(false) {
                        return Err(format!("'{name}' was unexpected"));
                    }
                    fits(member, want)?;
                }
                true
            }
            "propertyNames" => {
                for (name, _) in value.rows() {
                    fits(&Json::Str(name.clone()), want)?;
                }
                true
            }
            "prefixItems" | "items" => {
                let rows = rows.map(Vec::as_slice).unwrap_or_default();
                match want {
                    Json::List(schemas) => {
                        for (row, schema) in rows.iter().zip(schemas) {
                            fits(row, schema)?;
                        }
                    }
                    _ => {
                        for row in rows.iter().skip(schema.list("prefixItems").len()) {
                            fits(row, want)?;
                        }
                    }
                }
                true
            }
            "contains" => rows.is_none_or(|rows| {
                schema.int("minContains") == Some(0)
                    || rows.iter().any(|row| fits(row, want).is_ok())
            }),
            "uniqueItems" => rows.is_none_or(|rows| {
                let mut seen = BTreeSet::new();
                *want != Json::Bool(true) || rows.iter().all(|row| seen.insert(canon(row)))
            }),
            "allOf" => {
                for schema in schema.list("allOf") {
                    fits(value, schema)?;
                }
                true
            }
            "anyOf" => count(want) > 0,
            "oneOf" => count(want) == 1,
            "not" => fits(value, want).is_err(),
            "if" => {
                let branch = if fits(value, want).is_ok() {
                    "then"
                } else {
                    "else"
                };
                schema
                    .get(branch)
                    .map_or(Ok(()), |schema| fits(value, schema))?;
                true
            }
            "minimum" => within(number, f64::ge),
            "maximum" => within(number, f64::le),
            "exclusiveMinimum" => within(number, f64::gt),
            "exclusiveMaximum" => within(number, f64::lt),
            "multipleOf" => within(number, |n, step| (n / step).fract() == 0.0),
            "minLength" => within(length, f64::ge),
            "maxLength" => within(length, f64::le),
            "minItems" => within(items, f64::ge),
            "maxItems" => within(items, f64::le),
            "minProperties" => within(size, f64::ge),
            "maxProperties" => within(size, f64::le),
            "pattern" => match (want.as_str(), value.as_str()) {
                (Some(pattern), Some(text)) => found(pattern, text),
                _ => true,
            },
            _ => true,
        };
        if !good {
            let want = want.dumps(false, false);
            return Err(match rule.as_str() {
                "type" => format!("{} is not of type {}", shown(), want.replace('"', "'")),
                _ => format!("{} does not fit {rule} {want}", shown()),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    const SECOND: Duration = Duration::from_secs(1);
    const LIMIT: Duration = Duration::from_secs(20);

    /// A shell server: BODY handles each request line as $line with its id as $id, after a normal initialize.
    fn server(body: &str) -> Command {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(format!(
            r#"say() {{ printf '%s\n' "$1"; }}
ok() {{ say "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$1}}"; }}
while IFS= read -r line; do
  id=${{line#*\"id\":}}; id=${{id%%,*}}
  case $line in
  *'"method":"initialize"'*) ok '{{"protocolVersion":"2025-06-18","capabilities":{{}},"serverInfo":{{"name":"s","version":"1","title":null,"websiteUrl":"w"}}}}' ;;
  {body}
  *'"method":"tools/list"'*) ok '{{"tools":[]}}' ;;
  esac
done"#
        ));
        cmd.stderr(Stdio::null());
        cmd
    }
    fn connect(body: &str) -> Client {
        Client::connect(server(body), LIMIT).unwrap()
    }
    fn call(client: &Client, name: &str) -> Res<Json> {
        client.call_tool(name, &obj! {}, Some(LIMIT))
    }
    /// Whether the process ends within the time a loaded machine may take to act on a kill.
    fn gone(pid: u32) -> bool {
        (0..100).any(|_| {
            let alive = matches!(proc_stat(pid.into()), Ok((state, _, _)) if state != 'Z');
            if alive {
                thread::sleep(SECOND / 50);
            }
            !alive
        })
    }

    #[test]
    fn rows_and_structured_content_are_judged_like_the_sdk() {
        let fits = |kind: &str, text: &str| {
            fit(&strict_json(text).unwrap(), kind).map(|row| row.compact(false, false))
        };
        let refused: [(_, &[&str]); 4] = [
            (
                "tool",
                &[
                    r#"{"name":"t","inputSchema":{}}"#,
                    r#"{"name":"t","inputSchema":{"type":"object","required":[1]}}"#,
                    r#"{"name":"t","inputSchema":{"type":"object"},"description":5}"#,
                    r#"{"name":"t","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":"maybe"}}"#,
                ],
            ),
            ("page", &[r#"{"tools":[],"nextCursor":3}"#]),
            (
                "result",
                &[
                    r#"{"content":["x"]}"#,
                    r#"{"content":[],"isError":null}"#,
                    r#"{"content":[],"structuredContent":[1]}"#,
                    r#"{"content":[{"type":"text"}]}"#,
                    r#"{"content":[{"type":"weird","text":"x"}]}"#,
                    r#"{"content":[{"type":"text","text":"","annotations":{"priority":7}}]}"#,
                ],
            ),
            (
                "hello",
                &[r#"{"protocolVersion":"2025-11-25","capabilities":{}}"#],
            ),
        ];
        for (kind, texts) in refused {
            for text in texts {
                assert_eq!(fits(kind, text), None, "{text}");
            }
        }
        assert_eq!(
            fits("result", r#"{"x":1,"content":[{"type":"resource","resource":{"uri":"u","blob":"","mimeType":null,"z":1}},{"type":"resource_link","uri":"a","name":"n","size":"15"}],"isError":"true","_meta":{"k":null}}"#).unwrap(),
            r#"{"_meta":{"k":null},"content":[{"type":"resource","resource":{"uri":"u","blob":""}},{"name":"n","uri":"a","size":15,"type":"resource_link"}],"isError":true}"#
        );

        let judge = |schema: &str, value: &str| {
            let (schema, value) = (strict_json(schema).unwrap(), strict_json(value).unwrap());
            conform(&value, &schema, &schema, 0, &Cell::new(STEPS_MAX)).is_ok()
        };
        // A schema, a value that fits it and one that does not, two spaces apart.
        for row in [
            r#"{"enum":["a",1]}  1.0  true"#,
            r#"{"const":{"a":1,"b":[2]}}  {"b":[2],"a":1.0}  {}"#,
            r#"{"type":["string","null"]}  null  3"#,
            r#"{"minimum":1,"exclusiveMaximum":5,"multipleOf":0.5}  1.5  5"#,
            r#"{"minLength":2,"maxLength":3,"pattern":"^a"}  "aéé"  "é""#,
            r#"{"items":{"type":"integer"},"uniqueItems":true}  [1,2]  [1,1.0]"#,
            r#"{"prefixItems":[{"type":"string"}],"items":false}  ["a"]  ["a",1]"#,
            r#"{"properties":{"a":{}},"patternProperties":{"^x":{"type":"integer"}},"additionalProperties":false}  {"a":1,"x1":2}  {"q":1}"#,
            r#"{"anyOf":[{"type":"string"},{"required":["z"],"type":"object"}]}  {"z":1}  {}"#,
            r#"{"oneOf":[{"type":"integer"},{"minimum":3}]}  1  5"#,
            r#"{"allOf":[{"not":{"type":"string"}}]}  1  "s""#,
            r#"{"if":{"type":"string"},"then":{"minLength":2},"else":{"minimum":3}}  4  "a""#,
            r##"{"type":["object","null"],"properties":{"n":{"$ref":"#"}}}  {"n":{"n":null}}  {"n":{"n":4}}"##,
        ] {
            let [schema, good, bad] = row.split("  ").collect::<Vec<_>>()[..] else {
                panic!("{row}")
            };
            assert!(judge(schema, good) && !judge(schema, bad), "{row}");
        }
        // A schema that only refers to itself ends too.
        assert!(!judge(r##"{"anyOf":[{"$ref":"#"},{"$ref":"#"}]}"##, "1"));
    }

    #[test]
    fn live_servers_are_spoken_to_and_ended_like_the_sdk() {
        let scenarios: [fn(); 5] = [
            requests_and_answers_match_the_sdk,
            failed_calls_say_what_the_sdk_says,
            a_connection_that_cannot_start_fails,
            close_ends_a_quiet_server_and_kills_a_stubborn_tree,
            a_server_that_stops_reading_outlasts_no_timeout_and_no_close,
        ];
        thread::scope(|scope| {
            for scenario in scenarios {
                scope.spawn(scenario);
            }
        });
    }

    fn requests_and_answers_match_the_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let body = r#"
  *notifications/initialized*) say "$line" >> "$LOG"
    say 'not json'; say '[1]'; say ''; say '{"jsonrpc":"2.0","method":"notifications/message"}'
    say '{"jsonrpc":"2.0","id":"r0","method":"ping"}'
    IFS= read -r line; say "$line" >> "$LOG"
    say '{"jsonrpc":"2.0","id":"r1","method":"roots/list"}'
    IFS= read -r line; say "$line" >> "$LOG"
    say '{"jsonrpc":"2.0","id":"r4","method":"weird/x"}'
    IFS= read -r line; say "$line" >> "$LOG"; touch "$LOG.done" ;;
  *'"cursor":"c2"'*) say "$line" >> "$LOG"; ok '{"tools":[{"name":"b","inputSchema":{"type":"object"},"outputSchema":{"type":"object"}}]}' ;;
  *tools/list*) say "$line" >> "$LOG"; ok '{"tools":[{"name":"a","title":null,"junk":1,"inputSchema":{"type":"object","default":null},"annotations":{"x":1,"title":null,"readOnlyHint":true}}],"nextCursor":"c2"}' ;;
  *) say "$line" >> "$LOG"; id="\"$id\""; ok '{"content":[{"type":"text","text":"é","annotations":null}]}' ;;"#;
        let mut cmd = server(body);
        cmd.env("LOG", &log);
        let client = Client::connect(cmd, LIMIT).unwrap();
        assert_eq!(
            client.server_info(),
            obj! { "name" => "s", "version" => "1", "website_url" => "w" }
        );
        let end = Instant::now() + LIMIT;
        while !dir.path().join("log.done").exists() && Instant::now() < end {
            thread::sleep(POLL);
        }
        let tools = client.list_tools(LIMIT).unwrap();
        assert_eq!(
            Json::List(tools).compact(false, false),
            r#"[{"name":"a","inputSchema":{"type":"object","default":null},"annotations":{"readOnlyHint":true}},{"name":"b","inputSchema":{"type":"object"},"outputSchema":{"type":"object"}}]"#
        );
        let args = obj! { "x" => Json::Null, "y" => arr![1.0] };
        assert_eq!(
            client.call_tool("a", &args, None).unwrap(),
            obj! { "content" => arr![obj! { "type" => "text", "text" => "é" }], "isError" => false }
        );
        client.call_tool("a", &Json::Null, None).unwrap();
        assert_eq!(
            call(&client, "b").unwrap_err().to_string(),
            "Tool b has an output schema but did not return structured content"
        );
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":"r0","result":{}}
{"jsonrpc":"2.0","id":"r1","error":{"code":-32600,"message":"List roots not supported"}}
{"jsonrpc":"2.0","id":"r4","error":{"code":-32601,"message":"Method not found","data":"weird/x"}}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"c2"}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"a","arguments":{"x":null,"y":[1.0]}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"a"}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"b","arguments":{}}}
"#
        );
    }

    fn failed_calls_say_what_the_sdk_says() {
        let body = r#"
  *cancelled*) seen=$line ;;
  *tools/list*) ok '{"tools":[{"name":"a","inputSchema":{"type":"object"},"outputSchema":{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]}}]}' ;;
  *'"name":"a"'*) args=${line#*\"arguments\":}; ok "{\"content\":[],\"structuredContent\":${args%\}\}}}" ;;
  *'"name":"err"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"bad\"}}" ;;
  *'"name":"broken"'*) ok '{"content":[{"type":"text","text":"\ud800"}]}' ;;
  *'"name":"nan"'*) ok '{"content":[{"id":7}],"structuredContent":{"a":NaN}}' ;;
  *'"name":"null"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"content\":[]},\"error\":null}" ;;
  *'"name":"empty"'*) ok '{}' ;;
  *'"name":"seen"'*) ok "{\"content\":[],\"structuredContent\":$seen}" ;;
  *'"name":"endless"'*) head -c 70000000 /dev/zero | tr '\0' x; echo; ok '{"content":[]}' ;;
  *'"name":"exit"'*) exit 3 ;;"#;
        let client = connect(body);
        // Nobody listed tool a, so its schema is looked up once it ran. A text that ends in ": " is a prefix.
        for (name, args, want) in [
            (
                "a",
                obj! { "n" => "x" },
                "Invalid structured content returned by tool a: \"x\" is not of type 'integer'",
            ),
            (
                "a",
                obj! {},
                "Invalid structured content returned by tool a: 'n' is a required property",
            ),
            ("a", obj! { "n" => 1.0 }, "ok"),
            ("err", obj! {}, "bad"),
            (
                "broken",
                obj! {},
                "Server response contains undecodable text",
            ),
            (
                "empty",
                obj! {},
                "the server's result for tool empty is not valid",
            ),
            ("nan", obj! {}, "Server response cannot be read: "),
            ("null", obj! {}, "ok"),
        ] {
            let said = client.call_tool(name, &args, Some(LIMIT));
            let said = said.map_or_else(|error| error.to_string(), |_| "ok".into());
            let prefix = want.ends_with(": ") && said.starts_with(want);
            assert!(said == want || prefix, "{name} {args:?}: {said}");
        }
        let timeout = Fail::Timeout("Request 'tools/call' timed out".into());
        for (limit, cancel, failure, reason) in [
            (SECOND * 2, false, timeout, "timed out after 2s"),
            (
                LIMIT,
                true,
                Fail::Blocked(CANCELLED.into()),
                "caller cancelled",
            ),
        ] {
            let mark = AtomicBool::new(false);
            let until = |name, limit| client.call_tool_until(name, &obj! {}, Some(limit), &mark);
            let begun = Instant::now();
            thread::scope(|scope| {
                // A silent call holds up no other.
                let silent = scope.spawn(|| until("silent", limit));
                assert_eq!(call(&client, "err"), fail("bad"), "{reason}");
                thread::sleep(SECOND / 5);
                mark.store(cancel, SeqCst);
                assert_eq!(silent.join().unwrap(), Err(failure), "{reason}");
            });
            assert!(!cancel || begun.elapsed() < SECOND * 2, "{reason}");
            let seen = call(&client, "seen").unwrap();
            let told = seen.at("structuredContent.params.reason");
            assert_eq!(told.and_then(Json::as_str), Some(reason));
            // One that was cancelled before it began is never sent.
            mark.store(true, SeqCst);
            assert_eq!(until("exit", LIMIT), blocked(CANCELLED), "{reason}");
            assert!(client.alive(), "{reason}");
        }
        for (client, last) in [(client, "exit"), (connect(body), "endless")] {
            for name in [last, "err"] {
                assert_eq!(
                    call(&client, name),
                    fail("Connection closed"),
                    "{last}, {name}"
                );
            }
            assert!(!client.alive(), "{last}");
        }
    }

    fn a_connection_that_cannot_start_fails() {
        let old = r#"read -r _; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"1999-01-01","capabilities":{},"serverInfo":{"name":"s","version":"1"}}}'; cat"#;
        let other = |text: &str| Fail::Other(text.into());
        for (argv, limit, failure) in [
            (
                &["/nonexistent/server"][..],
                LIMIT,
                other("/nonexistent/server: No such file or directory (os error 2)"),
            ),
            (&["true"], LIMIT, other("Connection closed")),
            (
                &["bash", "-c", old],
                LIMIT,
                other("Unsupported protocol version from the server: 1999-01-01"),
            ),
            (
                &["bash", "-c", "cat >/dev/null"],
                SECOND / 10,
                Fail::Timeout("Request 'initialize' timed out".into()),
            ),
        ] {
            let mut cmd = Command::new(argv[0]);
            cmd.args(&argv[1..]);
            assert_eq!(Client::connect(cmd, limit).err(), Some(failure), "{argv:?}");
        }
    }

    fn close_ends_a_quiet_server_and_kills_a_stubborn_tree() {
        let quiet = connect("x) ;;");
        let pid = lock(&quiet.child).id();
        let start = Instant::now();
        quiet.close();
        quiet.close();
        assert!(start.elapsed() < SECOND * 2 && gone(pid) && !quiet.alive());

        // Ignores its closed stdin and SIGTERM, floods stdout, and has a child in its group.
        let stubborn = connect(
            r#"
  *stay*) trap '' TERM; sleep 60 & ok "{\"content\":[],\"isError\":true,\"structuredContent\":{\"pid\":$!}}"
    while :; do echo noise; done ;;"#,
        );
        let answer = call(&stubborn, "stay").unwrap();
        let below = answer
            .at("structuredContent.pid")
            .and_then(JsonExt::number)
            .unwrap() as u32;
        let pid = lock(&stubborn.child).id();
        let start = Instant::now();
        drop(stubborn);
        let took = start.elapsed();
        assert!(took >= SECOND * 4 && took < SECOND * 8, "{took:?}");
        assert!(gone(pid) && gone(below));
    }

    fn a_server_that_stops_reading_outlasts_no_timeout_and_no_close() {
        // The second row makes more calls than the queue holds.
        for calls in [0, QUEUE_MAX + 2] {
            let client = connect("*notifications/initialized*) exec sleep 60 ;;");
            let pid = lock(&client.child).id();
            let big = obj! { "text" => "x".repeat(1 << 20) };
            let start = Instant::now();
            for _ in 0..calls {
                assert_eq!(
                    client.call_tool("a", &big, Some(SECOND / 20)),
                    Err(Fail::Timeout("Request 'tools/call' timed out".into()))
                );
            }
            assert!(start.elapsed() < SECOND * 10);
            thread::scope(|scope| {
                let stuck = scope.spawn(|| client.call_tool("a", &big, None));
                thread::sleep(SECOND / 5);
                client.close();
                assert_eq!(stuck.join().unwrap(), fail("Connection closed"), "{calls}");
            });
            assert!(gone(pid), "{calls}");
        }
    }
}
