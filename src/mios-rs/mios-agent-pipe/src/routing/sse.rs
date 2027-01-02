// AI-hint: Chat streams: builds the OpenAI chunks and status frames, reads a model's stream within bounds, checks a chat request, and starts a reply before routing is done.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/sse.py, src/mios-rs/mios-agent-pipe/src/routing/participant_display.rs, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use crate::{
    access::authn,
    app::App,
    ctx::{self, TextStream},
    http,
    kernel::{
        config::{self, Config},
        httpclient,
    },
    py,
    routing::{
        agentreg::AgentRegistry, jsonsalvage, participant_display, participant_display::hardware,
        vision,
    },
    server::{registries, settings::Settings},
};
use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{future::BoxFuture, stream::BoxStream, StreamExt};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fmt,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinError, time::sleep};

/// The most that is read of one model's reply.
const MAX_REPLY: usize = 8 * 1024 * 1024;
const KEEPALIVE: &str = ": keepalive\n\n";

// ---- reading a model's stream ------------------------------------------------------------------

/// Why a model's stream is no answer. Its text never carries an upstream body or secret.
pub enum ChatStreamError {
    /// A public failure code, such as "incomplete_stream".
    Code(String),
    /// The model replied with a status other than 200. The body is unread: see `bounded_response_body`.
    Status(Box<http::Response>),
    /// `httpx.HTTPError`: the connection failed or timed out.
    Transport(http::Error),
}

impl fmt::Display for ChatStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ChatStreamError::Code(code) => code,
            ChatStreamError::Status(_) => "upstream_http_error",
            ChatStreamError::Transport(_) => "transport_error",
        })
    }
}

impl fmt::Debug for ChatStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Receives one event of a stream; the producer waits for it. The one owner of this type for every module.
pub type EventSink = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// Takes one event and never another, as a receiver that stopped reading.
#[cfg(test)]
pub(crate) fn stopped_sink() -> EventSink {
    let open = std::sync::atomic::AtomicBool::new(true);
    Arc::new(
        move |_| match open.swap(false, std::sync::atomic::Ordering::SeqCst) {
            true => Box::pin(async {}),
            false => Box::pin(std::future::pending()),
        },
    )
}

/// Hand `value` to the callback, if there is one.
pub fn emit_stream_event<'a>(callback: Option<&'a EventSink>, value: Value) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if let Some(callback) = callback {
            callback(value).await;
        }
    })
}

/// The payload with `chat_template_kwargs.enable_thinking` on, unless it, the model or the caller says exactly false.
/// `model_config` holds the model's own `chat_template_kwargs`; `caller_template` is the request's.
pub fn visible_thinking_payload(
    payload: Value,
    model_config: Option<&Value>,
    caller_template: Option<&Value>,
) -> Value {
    let mut payload = payload;
    let own = |table: &Value| table["enable_thinking"].as_bool();
    let mut template = match &payload["chat_template_kwargs"] {
        Value::Object(template) => template.clone(),
        _ => Map::new(),
    };
    let off = [
        template.get("enable_thinking").and_then(Value::as_bool),
        model_config.and_then(|config| own(&config["chat_template_kwargs"])),
        caller_template.and_then(own),
    ]
    .contains(&Some(false));
    template.insert("enable_thinking".into(), json!(!off));
    if let Some(payload) = payload.as_object_mut() {
        payload.insert("chat_template_kwargs".into(), template.into());
    }
    payload
}

/// The template policy the agent registry states for exactly this endpoint and model, as a `model_config`; {} if none.
pub fn target_thinking_config(app: &Arc<App>, endpoint: &str, model: &str) -> Value {
    let key = |address: &str| {
        let address = address.trim_end_matches('/');
        let address = address.strip_suffix("/chat/completions").unwrap_or(address);
        address
            .strip_suffix("/v1")
            .unwrap_or(address)
            .to_lowercase()
    };
    let wanted = key(endpoint);
    let modes: Vec<bool> = app
        .part::<AgentRegistry>()
        .all()
        .values()
        .filter_map(|cfg| {
            // Only a stated policy needs its address worked out.
            let mode = cfg["chat_template_kwargs"]["enable_thinking"].as_bool()?;
            let (at, name) = registries::agent_binding(app, cfg, None);
            (key(&at) == wanted && name == model).then_some(mode)
        })
        .collect();
    if modes.is_empty() {
        return json!({});
    }
    json!({"chat_template_kwargs": {"enable_thinking": !modes.contains(&false)}})
}

fn code(text: &str) -> ChatStreamError {
    ChatStreamError::Code(text.into())
}

fn require_identity(response: &http::Response) -> Result<(), ChatStreamError> {
    let plain = response
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .all(|(_, value)| ["", "identity"].contains(&value.trim().to_lowercase().as_str()));
    if plain {
        Ok(())
    } else {
        Err(code("unsupported_content_encoding"))
    }
}

/// The raw pieces of a reply, checked before anything decodes or collects them.
fn bounded_pieces(
    response: http::Response,
) -> Result<BoxStream<'static, Result<Vec<u8>, ChatStreamError>>, ChatStreamError> {
    require_identity(&response)?;
    let mut read = 0;
    Ok(Box::pin(response.chunks().map(move |piece| {
        let piece = piece.map_err(ChatStreamError::Transport)?;
        read += piece.len();
        if read > MAX_REPLY {
            return Err(code("stream_size_limit"));
        }
        Ok(piece)
    })))
}

/// The whole body, at most 8 MiB and not compressed.
pub fn bounded_response_body(
    response: http::Response,
) -> BoxFuture<'static, Result<Vec<u8>, ChatStreamError>> {
    Box::pin(async move {
        let mut pieces = bounded_pieces(response)?;
        let mut all = Vec::new();
        while let Some(piece) = pieces.next().await {
            all.extend(piece?);
        }
        Ok(all)
    })
}

/// Cuts bytes into lines that end in CR, LF or CRLF. Only whole lines are decoded, as a character may be split
/// between two pieces.
#[derive(Default)]
struct Lines {
    held: Vec<u8>,
    /// The last piece ended in CR: an LF at the start of the next one belongs to it.
    after_cr: bool,
}

impl Lines {
    fn feed(&mut self, mut piece: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        if self.after_cr && !piece.is_empty() {
            piece = piece.strip_prefix(b"\n").unwrap_or(piece);
            self.after_cr = false;
        }
        while let Some(at) = piece.iter().position(|b| matches!(b, b'\r' | b'\n')) {
            self.held.extend_from_slice(&piece[..at]);
            let cr = piece[at] == b'\r';
            piece = &piece[at + 1..];
            if cr {
                self.after_cr = piece.is_empty();
                piece = piece.strip_prefix(b"\n").unwrap_or(piece);
            }
            lines.push(std::mem::take(&mut self.held));
        }
        self.held.extend_from_slice(piece);
        lines
    }
}

/// One completion as its pieces add up to it.
struct Completion<'a> {
    on_delta: &'a EventSink,
    buffered: bool,
    model: String,
    content: String,
    reasoning: String,
    /// id, name and arguments, by index
    calls: BTreeMap<u64, [String; 3]>,
    finish: Option<Value>,
    usage: Value,
}

impl Completion<'_> {
    async fn take(&mut self, raw: &Value) -> Result<(), ChatStreamError> {
        if !raw.is_object() || py::truthy(&raw["error"]) {
            return Err(code("upstream_error"));
        }
        if let Some(model) = raw["model"].as_str() {
            self.model = model.to_owned();
        }
        if !raw["usage"].is_null() {
            self.usage = raw["usage"].clone();
        }
        let choices = &raw["choices"];
        if !py::truthy(choices) {
            return Ok(());
        }
        for choice in choices.as_array().ok_or_else(|| code("invalid_choice"))? {
            let first = choice.get("index").is_none_or(|index| {
                index.is_number() && !py::truthy(index) || *index == json!(false)
            });
            if !choice.is_object() || !first {
                return Err(code("invalid_choice"));
            }
            self.take_choice(&choice["delta"], &choice["finish_reason"])
                .await?;
        }
        Ok(())
    }

    async fn take_choice(&mut self, delta: &Value, finish: &Value) -> Result<(), ChatStreamError> {
        let more = py::truthy(delta);
        if more && !delta.is_object() {
            return Err(code("invalid_delta"));
        }
        if self.finish.is_some() && (more || !finish.is_null()) {
            return Err(code("delta_after_finish"));
        }
        let thought = Some(&delta["reasoning_content"])
            .filter(|text| py::truthy(text))
            .unwrap_or(&delta["reasoning"]);
        for (kind, text) in [("reasoning", thought), ("content", &delta["content"])] {
            let text = match text {
                Value::Null => continue,
                Value::String(text) if text.is_empty() => continue,
                Value::String(text) => text,
                _ => return Err(code("invalid_delta")),
            };
            if kind == "content" {
                self.content.push_str(text);
            } else {
                self.reasoning.push_str(text);
            }
            let mut event = json!({"kind": kind, "text": text, "model": self.model});
            if self.buffered {
                event["buffered"] = json!(true);
            }
            (self.on_delta)(event).await;
        }
        let calls = &delta["tool_calls"];
        if py::truthy(calls) {
            for call in calls.as_array().ok_or_else(|| code("invalid_tool_delta"))? {
                self.take_call(call)?;
            }
        }
        if !finish.is_null() {
            self.finish = Some(finish.clone());
        }
        Ok(())
    }

    fn take_call(&mut self, call: &Value) -> Result<(), ChatStreamError> {
        let call = call.as_object().ok_or_else(|| code("invalid_tool_delta"))?;
        let index = call.get("index").map_or(Some(0), Value::as_u64);
        let index = index
            .filter(|index| *index < 128)
            .ok_or_else(|| code("invalid_tool_index"))?;
        let [id, name, arguments] = self.calls.entry(index).or_default();
        if let Some(given) = call.get("id").filter(|id| py::truthy(id)) {
            if !id.is_empty() && *given != json!(id) {
                return Err(code("conflicting_tool_id"));
            }
            *id = py::str(given);
        }
        let function = match call.get("function") {
            Some(function) if py::truthy(function) => function,
            _ => return Ok(()),
        };
        let function = function
            .as_object()
            .ok_or_else(|| code("invalid_tool_delta"))?;
        for (key, whole) in [("name", name), ("arguments", arguments)] {
            match function.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(part)) => whole.push_str(part),
                Some(_) => return Err(code("invalid_tool_delta")),
            }
        }
        Ok(())
    }

    /// A model that ignored `stream`: its whole reply, marked as buffered instead of passed off as pieces.
    async fn take_whole(&mut self, text: &str) -> Result<(), ChatStreamError> {
        let fault = || code("invalid_completion_fallback");
        self.buffered = true;
        let mut raw = py::loads(text).map_err(|_| fault())?;
        let choices = raw.get_mut("choices").and_then(Value::as_array_mut);
        for choice in choices.into_iter().flatten() {
            let mut message = choice.get("message").ok_or_else(fault)?.clone();
            let message_table = message.as_object_mut().ok_or_else(fault)?;
            if let Some(calls) = message_table
                .get_mut("tool_calls")
                .filter(|calls| py::truthy(calls))
            {
                *calls = numbered(calls).ok_or_else(fault)?;
            }
            choice["delta"] = message;
        }
        self.take(&raw).await.map_err(|_| fault())
    }

    fn finish(self, finishes: &[&str]) -> Result<Value, ChatStreamError> {
        let finish = self.finish.as_ref().and_then(Value::as_str);
        let Some(finish) = finish.filter(|finish| finishes.contains(finish)) else {
            return Err(code("incomplete_stream"));
        };
        let called = finish == "tool_calls";
        if called && self.calls.is_empty() {
            return Err(code("missing_tool_calls"));
        }
        if !called && !self.calls.is_empty() {
            return Err(code("invalid_tool_acknowledgement"));
        }
        let mut message = json!({"role": "assistant", "content": self.content});
        if !self.reasoning.is_empty() {
            message["reasoning_content"] = self.reasoning.into();
        }
        if called {
            message["tool_calls"] = self
                .calls
                .into_values()
                .map(|[id, name, arguments]| {
                    json!({"id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments}})
                })
                .collect();
        }
        Ok(json!({
            "model": self.model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": self.usage,
            "buffered": self.buffered,
        }))
    }
}

/// Tool calls with their place in the list as "index"; None unless they are a list of objects.
fn numbered(calls: &Value) -> Option<Value> {
    let numbered = calls.as_array()?.iter().enumerate().map(|(index, call)| {
        let mut call = call.as_object()?.clone();
        call.insert("index".into(), json!(index));
        Some(Value::Object(call))
    });
    numbered.collect()
}

/// POST `payload` with `stream` on and read the reply to its end. Each piece goes to `on_delta` as
/// `{"kind": "content" | "reasoning", "text", "model"}`, with `"buffered": true` when the model ignored `stream`.
/// Returns `{"model", "choices": [{"index", "message", "finish_reason"}], "usage", "buffered"}`.
/// `finishes` are the finish reasons that count as complete: elsewhere `&["stop", "tool_calls"]`.
pub fn collect_chat_stream<'a>(
    app: &'a Arc<App>,
    url: &'a str,
    payload: &'a Value,
    headers: Vec<(String, String)>,
    timeout: http::Timeout,
    on_delta: EventSink,
    finishes: &'a [&'a str],
) -> BoxFuture<'a, Result<Value, ChatStreamError>> {
    Box::pin(async move {
        let mut body = payload.clone();
        if let Some(body) = body.as_object_mut() {
            body.insert("stream".into(), json!(true));
        }
        let headers = headers
            .into_iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("accept-encoding"));
        let request = http::Request::new("POST", url)
            .headers(headers)
            .header("Accept-Encoding", "identity")
            .body(py::dumps(&body))
            .timeout(timeout);
        let response = httpclient::post(app, request)
            .await
            .map_err(ChatStreamError::Transport)?;
        let asked = py::str_or_empty(&body["model"]);
        read_chat_stream(response, asked, &on_delta, finishes).await
    })
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// Some servers cut a text inside an emoji. `event` with `half`, the first half of a surrogate pair that ended a text of the event
/// before, put back where the second one stands, and the half this event ends with, taken out of it. A half whose other never comes
/// is left out.
fn rejoined<'a>(event: &'a str, half: &str) -> (Cow<'a, str>, String) {
    static LAST: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"((?:^|[^\\])(?:\\\\)*)(\\u[dD][89abAB][[:xdigit:]]{2})""#));
    static FIRST: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"([:\[,]\s*")(\\u[dD][c-fC-F][[:xdigit:]]{2})"#));
    let mut event = Cow::Borrowed(event);
    if !half.is_empty() {
        event = FIRST
            .replace_all(&event, format!("${{1}}{half}${{2}}"))
            .into_owned()
            .into();
    }
    let Some(found) = LAST.captures(&event) else {
        return (event, String::new());
    };
    let half = found[2].to_owned();
    let event = LAST.replace_all(&event, "${1}\"").into_owned();
    (event.into(), half)
}

/// The lines of a reply put together. A partial, malformed or unacknowledged stream is never a result.
async fn read_chat_stream(
    response: http::Response,
    asked: String,
    on_delta: &EventSink,
    finishes: &[&str],
) -> Result<Value, ChatStreamError> {
    require_identity(&response)?;
    if response.status != 200 {
        return Err(ChatStreamError::Status(Box::new(response)));
    }
    let mut whole = Completion {
        on_delta,
        buffered: false,
        model: asked,
        content: String::new(),
        reasoning: String::new(),
        calls: BTreeMap::new(),
        finish: None,
        usage: Value::Null,
    };
    let mut pieces = bounded_pieces(response)?;
    let mut lines = Lines::default();
    // The data lines of the event being read, and the lines of a reply that is no event stream.
    let (mut data, mut plain) = (Vec::<String>::new(), Vec::<String>::new());
    let (mut saw_sse, mut over) = (false, false);
    let mut half = String::new();
    'reply: while !over {
        let found = match pieces.next().await {
            Some(piece) => lines.feed(&piece?),
            None => {
                over = true;
                let rest = std::mem::take(&mut lines.held);
                if rest.is_empty() {
                    break;
                }
                vec![rest]
            }
        };
        for line in found {
            let line = String::from_utf8(line).map_err(|_| code("invalid_sse"))?;
            if let Some(text) = line.strip_prefix("data:") {
                saw_sse = true;
                data.push(text.trim_start().to_owned());
            } else if !line.is_empty()
                && ![":", "event:", "id:", "retry:"]
                    .iter()
                    .any(|start| line.starts_with(start))
            {
                if saw_sse {
                    return Err(code("invalid_sse"));
                }
                plain.push(line);
                continue;
            }
            // Some engines leave out the blank line between events: one whole JSON line is an event already.
            let event = data.join("\n");
            if event.is_empty() {
                continue;
            }
            if event == "[DONE]" {
                data.clear();
                break 'reply;
            }
            let (event, rest) = rejoined(&event, &half);
            match py::loads(&event) {
                Ok(raw) => {
                    data.clear();
                    half = rest;
                    whole.take(&raw).await?;
                }
                Err(_) if line.is_empty() => return Err(code("invalid_sse_json")),
                Err(_) => {}
            }
        }
    }
    if !data.is_empty() {
        return Err(code("truncated_sse"));
    }
    if !plain.is_empty() {
        whole.take_whole(&plain.join("\n")).await?;
    }
    whole.finish(finishes)
}

/// What `drain_stream_task` yields.
pub enum Drained<T, R> {
    Item(T),
    /// Nothing came for five seconds (Python's None): time for a heartbeat.
    Idle,
    /// The task's result, once and last, after every queued item.
    Done(Result<R, JoinError>),
}

/// The items of a bounded queue until the task that fills it ends. Dropping the stream cancels the task.
pub fn drain_stream_task<T, R>(
    task: ctx::Owned<R>,
    queue: mpsc::Receiver<T>,
) -> BoxStream<'static, Drained<T, R>>
where
    T: Send + 'static,
    R: Send + 'static,
{
    drain(task, queue, Duration::from_secs(5))
}

fn drain<T, R>(
    task: ctx::Owned<R>,
    queue: mpsc::Receiver<T>,
    keepalive: Duration,
) -> BoxStream<'static, Drained<T, R>>
where
    T: Send + 'static,
    R: Send + 'static,
{
    let running = (task, None, queue, true);
    Box::pin(futures_util::stream::unfold(
        Some(running),
        move |state| async move {
            let (mut task, mut result, mut queue, mut open) = state?;
            let quiet = sleep(keepalive);
            tokio::pin!(quiet);
            loop {
                if result.is_some() {
                    // What the task left in the queue comes before its result.
                    let next = match (queue.try_recv(), result) {
                        (Ok(item), result) => {
                            (Drained::Item(item), Some((task, result, queue, open)))
                        }
                        (Err(_), result) => (Drained::Done(result?), None),
                    };
                    return Some(next);
                }
                tokio::select! {
                    biased;
                    item = queue.recv(), if open => match item {
                        Some(item) => {
                            return Some((Drained::Item(item), Some((task, None, queue, open))));
                        }
                        None => open = false,
                    },
                    ended = &mut task => result = Some(ended),
                    () = &mut quiet => {
                        return Some((Drained::Idle, Some((task, None, queue, open))));
                    }
                }
            }
        },
    ))
}

// ---- participants ------------------------------------------------------------------------------

/// Stable identity and rising sequence number of one model's stream in one stage. Serialized, it is what
/// `participant_display::label` reads.
#[derive(Clone, Debug, Serialize)]
pub struct ParticipantStream {
    pub id: String,
    pub agent: String,
    pub model: String,
    pub lane: String,
    pub stage: String,
    /// `participant_display::hardware` of the endpoint.
    #[serde(flatten)]
    pub hardware: Map<String, Value>,
    pub sequence: u64,
}

/// The optional parts of an event.
#[derive(Clone, Copy, Debug, Default)]
pub struct EventParts<'a> {
    pub text: Option<&'a str>,
    /// The model that really answered; kept for the events after it.
    pub model: Option<&'a str>,
    pub finish_reason: Option<&'a str>,
    pub error: Option<&'a str>,
    /// The address that really answered; its hardware is kept for the events after it.
    pub endpoint: Option<&'a str>,
}

impl ParticipantStream {
    /// `key` is the agent's name; it and `turn` and `stage` decide the id. `endpoint` may be "".
    pub fn new(
        app: &Arc<App>,
        turn: &str,
        key: &str,
        model: &str,
        lane: &str,
        stage: &str,
        endpoint: &str,
    ) -> ParticipantStream {
        let id = Sha256::digest(format!("mios:{turn}:{stage}:{key}"));
        ParticipantStream {
            id: id[..16]
                .iter()
                .fold("ps_".to_owned(), |id, byte| format!("{id}{byte:02x}")),
            agent: key.to_owned(),
            model: model.to_owned(),
            lane: lane.to_owned(),
            stage: stage.to_owned(),
            hardware: hardware(app, endpoint, lane),
            sequence: 0,
        }
    }

    /// The next event: `kind` is start, content, reasoning, done or error. Callers add keys such as "buffered".
    pub fn event(&mut self, app: &Arc<App>, kind: &str, parts: EventParts) -> Value {
        if let Some(model) = parts.model.filter(|model| !model.is_empty()) {
            self.model = model.to_owned();
        }
        if let Some(endpoint) = parts.endpoint.filter(|endpoint| !endpoint.is_empty()) {
            self.hardware = hardware(app, endpoint, &self.lane);
        }
        let mut event = json!({"id": self.id, "agent": self.agent, "model": self.model,
            "lane": self.lane, "stage": self.stage});
        for (key, value) in &self.hardware {
            event[key.as_str()] = value.clone();
        }
        event["sequence"] = json!(self.sequence);
        event["kind"] = json!(kind);
        self.sequence += 1;
        for (key, value) in [
            ("text", parts.text),
            ("finish_reason", parts.finish_reason),
            ("error", parts.error),
        ] {
            if let Some(value) = value {
                event[key] = json!(value);
            }
        }
        event
    }
}

// ---- frames ------------------------------------------------------------------------------------

/// The status lines and the thinking of a turn are part of the answer.
fn shown_inline(app: &Arc<App>) -> bool {
    app.part::<Settings>().surface_default == "inline"
}

/// One event of a stream.
pub(crate) fn data_frame(value: &Value) -> String {
    format!("data: {}\n\n", py::dumps(value))
}

/// The optional parts of a chat chunk.
#[derive(Clone, Copy, Debug, Default)]
pub struct Chunk<'a> {
    pub content: Option<&'a str>,
    pub role: Option<&'a str>,
    pub finish_reason: Option<&'a str>,
    pub mios_status: Option<&'a Value>,
    pub reasoning: Option<&'a str>,
    /// A participant event; its text is left out.
    pub participant: Option<&'a Value>,
}

pub fn sse_chunk(chunk: Chunk, chat_id: &str, model: &str) -> String {
    let mut delta = Map::new();
    if let Some(role) = chunk.role.filter(|role| !role.is_empty()) {
        delta.insert("role".into(), json!(role));
    }
    if let Some(text) = chunk.reasoning {
        delta.insert("reasoning_content".into(), json!(text));
        delta.insert("reasoning".into(), json!(text));
    }
    if let Some(text) = chunk.content {
        delta.insert("content".into(), json!(text));
    }
    let mut frame = json!({
        "id": chat_id,
        "object": "chat.completion.chunk",
        "created": py::now() as i64,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": chunk.finish_reason}],
    });
    if let Some(status) = chunk.mios_status.filter(|status| py::truthy(status)) {
        frame["mios_status"] = status.clone();
    }
    if let Some(event) = chunk.participant {
        let mut event = event.clone();
        if let Some(event) = event.as_object_mut() {
            event.shift_remove("text");
        }
        frame["mios_participant"] = event;
    }
    data_frame(&frame)
}

/// A participant event as a frame that is not part of the answer.
pub fn sse_participant(event: &Value, chat_id: &str, model: &str) -> String {
    let kind = event["kind"].as_str().unwrap_or_default();
    let status = matches!(kind, "start" | "done" | "error").then(|| {
        json!({
            "label": format!("{} · {}", py::str(&event["stage"]), py::str(&event["model"])),
            "done": kind != "start",
            "participant": event["id"],
            "state": kind,
        })
    });
    let chunk = Chunk {
        reasoning: event["text"]
            .as_str()
            .filter(|_| matches!(kind, "content" | "reasoning")),
        participant: Some(event),
        mios_status: status.as_ref(),
        ..Chunk::default()
    };
    sse_chunk(chunk, chat_id, model)
}

/// `reasoning_ok`: the caller is known to show the thinking channel.
pub fn sse_reasoning(
    app: &Arc<App>,
    text: &str,
    chat_id: &str,
    model: &str,
    reasoning_ok: bool,
) -> String {
    // A program that shows only the answer skips the thinking channel; its answer stays clean.
    let inline = !reasoning_ok && shown_inline(app);
    let chunk = Chunk {
        content: inline.then_some(text),
        reasoning: (!inline).then_some(text),
        ..Chunk::default()
    };
    sse_chunk(chunk, chat_id, model)
}

/// The status of a named phase ("prompt", "route", "chat_done", ...) with its fixed emoji.
pub fn sse_status_phase(
    app: &Arc<App>,
    chat_id: &str,
    model: &str,
    phase: &str,
    done: bool,
    detail: Option<&str>,
) -> String {
    let (emoji, label) = match phase {
        "prompt" => ("👂", ""),
        "refine" => ("✨", ""),
        "route" => ("🧭", ""),
        "plan" => ("🗺️", ""),
        "agent_target" => ("🤖", ""),
        "tool" => ("🛠️", ""),
        "tool_done" | "chat_done" | "dag_done" | "subagent_done" => ("✅", ""),
        "tool_done_warn" | "dag_done_warn" => ("😅", ""),
        "chat" => ("💬", ""),
        "reflect" => ("🤔", ""),
        other => ("·", other),
    };
    sse_status(app, chat_id, model, emoji, label, done, detail)
}

pub fn sse_status(
    app: &Arc<App>,
    chat_id: &str,
    model: &str,
    emoji: &str,
    label: &str,
    done: bool,
    detail: Option<&str>,
) -> String {
    let mut status = json!({"emoji": emoji, "label": label, "done": done});
    let mut line = format!("{emoji} {label}").trim().to_owned();
    let detail = py::head(detail.unwrap_or_default().trim(), 80);
    if !detail.is_empty() {
        status["detail"] = json!(detail);
        status["label"] = if label.is_empty() {
            json!(detail)
        } else {
            json!(format!("{label} · {detail}"))
        };
        line = format!("{line} · {detail}")
            .trim_matches([' ', '·'])
            .to_owned();
    }
    line.push('\n');
    let as_reasoning = config::env_str(app, "MIOS_STATUS_AS_REASONING", "true").to_lowercase();
    let as_reasoning = !["false", "0", "no"].contains(&as_reasoning.as_str());
    let says_something = !label.trim().is_empty() || !detail.is_empty();
    let shown = (as_reasoning && says_something && !done).then_some(&*line);
    let inline = app.part::<Settings>().debug_enable && shown_inline(app);
    let chunk = Chunk {
        content: shown.filter(|_| inline),
        reasoning: shown.filter(|_| !inline),
        mios_status: Some(&status),
        ..Chunk::default()
    };
    sse_chunk(chunk, chat_id, model)
}

/// What a plan node is about, in a few words.
pub fn node_context(node: &Value) -> String {
    if py::truthy(&node["agent"]) {
        let about = ["title", "prompt", "task"]
            .iter()
            .map(|key| py::str_or_empty(&node[*key]))
            .find(|text| !text.is_empty())
            .unwrap_or_default();
        return py::head(about.trim(), 64).to_owned();
    }
    let Some(args) = node["args"].as_object() else {
        return String::new();
    };
    let short = |value: &Value| py::head(&py::str(value), 48).to_owned();
    let told = [
        "query", "id", "name", "path", "url", "title", "unit", "text", "content", "script",
    ]
    .iter()
    .find_map(|key| Some((key, args.get(*key).filter(|value| py::truthy(value))?)));
    match told {
        Some((key, value)) => format!("{key}={}", short(value)),
        None => args
            .values()
            .find(|value| py::truthy(value))
            .map(short)
            .unwrap_or_default(),
    }
}

/// `state` is engage, ok or down.
pub fn node_status(
    app: &Arc<App>,
    chat_id: &str,
    model: &str,
    cfg: &Value,
    state: &str,
    context: &str,
) -> String {
    let emoji = match state {
        "ok" => "✅",
        "down" => "💤",
        _ => "🤖",
    };
    let role = py::str_or_empty(&cfg["role"]);
    let label = [context.trim(), role.trim(), "working"]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    let label = py::head(label, 80);
    sse_status(app, chat_id, model, emoji, label, false, None)
}

pub fn sse_done() -> &'static str {
    "data: [DONE]\n\n"
}

/// The finished answer as small chunks with short pauses, so that it types out.
pub fn stream_answer(app: &Arc<App>, text: String, chat_id: String, model: String) -> TextStream {
    let size = config::env_str(app, "MIOS_ANSWER_CHUNK_CHARS", "48");
    let size = py::int(&json!(size)).unwrap_or(48).max(1) as usize;
    ctx::stream(move |out| async move {
        let text: Vec<char> = text.chars().collect();
        let count = text.len().div_ceil(size).max(1);
        let pause = Duration::from_secs_f64((1.2 / count as f64).min(0.03));
        for piece in text.chunks(size) {
            let piece: String = piece.iter().collect();
            let chunk = Chunk {
                content: Some(&piece),
                ..Chunk::default()
            };
            out.send(sse_chunk(chunk, &chat_id, &model)).await;
            sleep(pause).await;
        }
    })
}

/// `text` in pieces of about `size` characters, cut between words; one piece when `size` is 0 or less.
pub fn iter_answer_chunks(text: &str, size: i64) -> Vec<String> {
    let size = match usize::try_from(size) {
        Ok(size) if size > 0 && py::len(text) > size => size,
        _ => return vec![text.to_owned()],
    };
    let (mut chunks, mut chunk, mut length) = (Vec::new(), String::new(), 0);
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        // The next word, or the space between two.
        let end = rest
            .find(|c| py::is_space(c) != py::is_space(first))
            .unwrap_or(rest.len());
        let (token, more) = rest.split_at(end);
        rest = more;
        let more = py::len(token);
        if length > 0 && length + more > size {
            chunks.push(std::mem::take(&mut chunk));
            length = 0;
        }
        chunk.push_str(token);
        length += more;
    }
    chunks.push(chunk);
    chunks
}

// ---- requests and responses --------------------------------------------------------------------

/// `StreamingResponse(chunks, media_type="text/event-stream")`. The content type is what marks a reply as a stream
/// for `deferred_chat_response` and `disconnect_aware_response`. An Err is the failure the Python generator raises:
/// under `deferred_chat_response` it becomes an error frame, elsewhere it breaks the connection.
pub fn sse_response(chunks: BoxStream<'static, Result<String, String>>) -> Response {
    (
        [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
        Body::from_stream(chunks),
    )
        .into_response()
}

fn is_event_stream(response: &Response) -> bool {
    let kind = response.headers().get(header::CONTENT_TYPE);
    kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"))
}

fn refusal(status: StatusCode, message: &str, param: Option<&str>) -> Response {
    let mut error = json!({"message": message, "type": "invalid_request_error"});
    if let Some(param) = param {
        error["param"] = json!(param);
        error["code"] = Value::Null;
    }
    (status, Json(json!({ "error": error }))).into_response()
}

/// The checked body of a chat request, or the 400 or 401 to answer with.
pub fn read_chat_request<'a>(
    app: &'a Arc<App>,
    headers: &'a HeaderMap,
    body: &'a [u8],
) -> BoxFuture<'a, Result<Value, Response>> {
    Box::pin(async move {
        let body = if body.is_empty() {
            Some(json!({}))
        } else {
            jsonsalvage::loads_lenient(&String::from_utf8_lossy(body))
        };
        check_chat_request(app, headers, body)
    })
}

fn check_chat_request(
    app: &Arc<App>,
    headers: &HeaderMap,
    body: Option<Value>,
) -> Result<Value, Response> {
    let refuse = |message, param| Err(refusal(StatusCode::BAD_REQUEST, message, param));
    let Some(body) = body.filter(Value::is_object) else {
        return refuse("body must be a JSON object", None);
    };
    if body["messages"].as_array().is_none_or(Vec::is_empty) {
        return refuse("you must provide a 'messages' array", Some("messages"));
    }
    if !(body["stream_options"].is_null() || body["stream_options"].is_object()) {
        return refuse(
            "stream_options must be a JSON object",
            Some("stream_options"),
        );
    }
    let config = app.part::<Config>();
    let plain = py::str_or_empty(&body["tool_choice"]).trim().to_lowercase() == "none";
    if !config.ingress_key.is_empty()
        && (plain || (config.client_tools_passthrough && vision::has_client_tools(&body)))
    {
        let given = headers.get(header::AUTHORIZATION);
        let given = given.map_or_else(String::new, |value| {
            String::from_utf8_lossy(value.as_bytes()).into_owned()
        });
        let given = given.strip_prefix("Bearer ").unwrap_or(&given).trim();
        let known = given == config.ingress_key
            || (plain && authn::check_inbound_principal(app, given).is_some());
        if !known {
            return Err(refusal(StatusCode::UNAUTHORIZED, "unauthorized", None));
        }
    }
    Ok(body)
}

/// A whole completion as the frames of a stream. On Err the frames before the fault are in `frames`.
fn completion_frames(
    frames: &mut Vec<String>,
    status: StatusCode,
    body: &[u8],
    model: &str,
    include_usage: bool,
) -> Result<(), String> {
    let payload: Value = serde_json::from_slice(body).map_err(|why| why.to_string())?;
    if !payload.is_object() {
        return Err("invalid completion object".into());
    }
    if payload.get("error").is_some() || status.as_u16() >= 400 {
        let error = Some(&payload["error"])
            .filter(|error| py::truthy(error))
            .cloned()
            .unwrap_or_else(|| {
                json!({"message": "The chat backend rejected the request",
                    "type": "server_error", "code": status.as_u16()})
            });
        frames.push(data_frame(&json!({ "error": error })));
        frames.push(sse_done().into());
        return Ok(());
    }
    let choices = payload["choices"]
        .as_array()
        .filter(|choices| !choices.is_empty())
        .ok_or("completion has no choices")?;
    let given = |key: &str| {
        Some(&payload[key])
            .filter(|value| py::truthy(value))
            .cloned()
    };
    let mut base = json!({
        "id": given("id").unwrap_or_else(|| {
            json!(format!("chatcmpl-{}", py::head(&py::uuid_hex(), 24)))
        }),
        "object": "chat.completion.chunk",
        "created": payload.get("created").cloned().unwrap_or_else(|| json!(py::now() as i64)),
        "model": given("model").unwrap_or_else(|| json!(model)),
    });
    for key in ["system_fingerprint", "service_tier"] {
        if let Some(value) = payload.get(key) {
            base[key] = value.clone();
        }
    }
    let frame = |choices: Value| {
        let mut frame = base.clone();
        frame["choices"] = choices;
        frame
    };
    for (position, choice) in choices.iter().enumerate() {
        let mut delta = choice["message"].clone();
        if !delta.is_object() {
            return Err("completion has no message".into());
        }
        if delta["tool_calls"].is_array() {
            delta["tool_calls"] =
                numbered(&delta["tool_calls"]).ok_or("a tool call is not an object")?;
        }
        let index = choice.get("index").cloned().unwrap_or(json!(position));
        let mut said = json!({"index": index, "delta": delta, "finish_reason": null});
        if let Some(logprobs) = choice.get("logprobs") {
            said["logprobs"] = logprobs.clone();
        }
        frames.push(data_frame(&frame(json!([said]))));
        let finish = choice.get("finish_reason").cloned();
        let finish = finish.unwrap_or_else(|| json!("stop"));
        let end = json!([{"index": index, "delta": {}, "finish_reason": finish}]);
        frames.push(data_frame(&frame(end)));
    }
    if include_usage && !payload["usage"].is_null() {
        let mut usage = frame(json!([]));
        usage["usage"] = payload["usage"].clone();
        frames.push(data_frame(&usage));
    }
    frames.push(sse_done().into());
    Ok(())
}

/// Hand the pieces of the reply to the queue. An error's text may hold private data: it is never sent on.
async fn produce(
    respond: BoxFuture<'static, Result<Response, String>>,
    queue: mpsc::Sender<Bytes>,
    model: String,
    include_usage: bool,
) -> Result<(), String> {
    let response = respond.await?;
    let gone = |_| "the reader is gone".to_owned();
    if is_event_stream(&response) {
        let mut pieces = response.into_body().into_data_stream();
        while let Some(piece) = pieces.next().await {
            let piece = piece.map_err(|why| why.to_string())?;
            queue.send(piece).await.map_err(gone)?;
        }
        return Ok(());
    }
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(|why| why.to_string())?;
    let mut frames = Vec::new();
    let done = completion_frames(&mut frames, status, &body, &model, include_usage);
    for frame in frames {
        queue.send(frame.into()).await.map_err(gone)?;
    }
    done
}

/// Start the event stream now and send heartbeats while `respond` (not started before) routes and answers.
/// A failure of `respond` or of its stream becomes an error frame. `activity` is held until the turn is over, as
/// `embedgate::chat_turn` needs. Err: `keepalive_s` is not finite and positive.
pub fn deferred_chat_response<G: Send + 'static>(
    app: &Arc<App>,
    respond: BoxFuture<'static, Result<Response, String>>,
    keepalive_s: f64,
    model: &str,
    include_usage: bool,
    activity: G,
) -> Result<Response, String> {
    if !(keepalive_s.is_finite() && keepalive_s > 0.0) {
        return Err("stream keepalive interval must be finite and positive".into());
    }
    let keepalive = Duration::try_from_secs_f64(keepalive_s).unwrap_or(Duration::MAX);
    let (send, queue) = mpsc::channel(1);
    let model = model.to_owned();
    // The task starts here, inside the request's context: the server reads the body outside it.
    let producer = ctx::spawn_owned(async move {
        let _activity = activity;
        produce(respond, send, model, include_usage).await
    });
    let pieces = drain(producer, queue, keepalive).filter_map(|next| async {
        match next {
            Drained::Item(piece) => Some(piece),
            Drained::Idle => Some(Bytes::from_static(KEEPALIVE.as_bytes())),
            Drained::Done(Ok(Ok(()))) => None,
            // The headers are out, so a failure can only be told in the stream.
            Drained::Done(_) => Some(Bytes::from_static(
                concat!(
                    r#"data: {"error":{"message":"The chat pipeline failed","type":"server_error","code":"pipeline_error"}}"#,
                    "\n\ndata: [DONE]\n\n"
                )
                .as_bytes(),
            )),
        }
    });
    let first = futures_util::stream::iter([Bytes::from_static(KEEPALIVE.as_bytes())]);
    let body = Body::from_stream(first.chain(pieces).map(Ok::<_, std::convert::Infallible>));
    let headers = [
        (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
        (header::HeaderName::from_static("x-accel-buffering"), "no"),
    ];
    Ok(disconnect_aware_response(
        app,
        (headers, body).into_response(),
    ))
}

/// A stream gets the headings of `participant_display`; any other reply is returned as it is.
/// The server drops the body when the client goes away, which stops its producer.
pub fn disconnect_aware_response(app: &Arc<App>, response: Response) -> Response {
    if !is_event_stream(&response) {
        return response;
    }
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, participant_display::participant_display(app, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::participant_display::tests::app_on;
    use futures_util::stream::{self, iter};
    use std::{
        future::{pending, ready},
        sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        },
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::Notify,
        task::JoinHandle,
        time::timeout,
    };

    const SOON: Duration = Duration::from_secs(5);

    fn parsed(frame: &str) -> Value {
        participant_display::frame(frame).unwrap().payload
    }

    /// True once this value is dropped.
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    async fn becomes_true(flag: &AtomicBool, label: &str) {
        let wait = async {
            while !flag.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(2)).await;
            }
        };
        timeout(SOON, wait).await.expect(label);
    }

    // ---- reading -------------------------------------------------------------------------------

    type Pieces = BoxStream<'static, Vec<u8>>;

    fn cut(wire: &str, width: usize) -> Pieces {
        let pieces: Vec<_> = wire.as_bytes().chunks(width).map(Vec::from).collect();
        Box::pin(iter(pieces))
    }

    /// The address of a server that sends `head` and then each of `pieces` on its own, and the request it got once the
    /// caller has closed the connection.
    async fn upstream(head: &str, mut pieces: Pieces) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let head = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            connection.set_nodelay(true).unwrap();
            let (mut from, mut to) = connection.split();
            let mut asked = String::new();
            loop {
                if let Some((head, body)) = asked.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "));
                    if body.len() == length.map_or(0, |length| length.parse().unwrap()) {
                        break;
                    }
                }
                let mut part = [0; 4096];
                let count = from.read(&mut part).await.unwrap();
                asked += &String::from_utf8_lossy(&part[..count]).to_lowercase();
            }
            let closed = async { while matches!(from.read(&mut [0; 64]).await, Ok(1..)) {} };
            tokio::pin!(closed);
            let send = async {
                to.write_all(head.as_bytes()).await?;
                while let Some(piece) = pieces.next().await {
                    to.write_all(&piece).await?;
                    tokio::task::yield_now().await;
                }
                to.shutdown().await
            };
            tokio::select! {
                () = &mut closed => return asked,
                _ = send => {}
            }
            closed.await;
            asked
        });
        (url, server)
    }

    /// What `collect_chat_stream` makes of this reply, and the events it sent. A refusal is its status and body.
    async fn collect(
        app: &Arc<App>,
        label: &str,
        head: &str,
        pieces: Pieces,
    ) -> (Result<Value, String>, Vec<Value>) {
        let (url, server) = upstream(head, pieces).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let sink: EventSink = Arc::new(move |event| {
            kept.lock().unwrap().push(event);
            Box::pin(ready(()))
        });
        let headers = [
            ("aCcEpT-EnCoDiNg", "gzip"),
            ("X-Caller", "unchanged"),
            ("Authorization", "Bearer fixture"),
        ];
        let headers = headers.map(|(name, value)| (name.into(), value.into()));
        let read = async {
            let payload = json!({"model": "asked"});
            let finishes = ["stop", "tool_calls"];
            let read = collect_chat_stream(
                app,
                &url,
                &payload,
                headers.into(),
                5.0.into(),
                sink,
                &finishes,
            );
            match read.await {
                Err(ChatStreamError::Status(reply)) => {
                    let status = reply.status;
                    let body = match bounded_response_body(*reply).await {
                        Ok(body) => String::from_utf8(body).unwrap(),
                        Err(why) => why.to_string(),
                    };
                    Err(format!("{status} {body}"))
                }
                read => read.map_err(|why| why.to_string()),
            }
        };
        let result = timeout(SOON, read).await.expect(label);
        let asked = timeout(SOON, server).await.expect(label).unwrap();
        for sent in [
            "\r\naccept-encoding: identity\r\n",
            "\r\nx-caller: unchanged\r\n",
            "\r\nauthorization: bearer fixture\r\n",
            r#"{"model": "asked", "stream": true}"#,
        ] {
            assert!(asked.contains(sent), "{label}: {asked}");
        }
        assert!(!asked.contains("gzip"), "{label}: {asked}");
        let seen = seen.lock().unwrap().clone();
        (result, seen)
    }

    #[tokio::test]
    async fn a_reply_is_read_to_its_acknowledged_end_or_refused() {
        let app = App::for_test("", &[]);
        let whole = |model: &str, message: Value, finish: &str, usage: Value, buffered: bool| {
            let mut full = json!({"role": "assistant", "content": ""});
            for (key, value) in message.as_object().unwrap() {
                full[key] = value.clone();
            }
            json!({"model": model, "usage": usage, "buffered": buffered,
                "choices": [{"index": 0, "message": full, "finish_reason": finish}]})
        };
        let called = |calls: &[(&str, &str, &str)]| -> Value {
            let calls = calls.iter().map(|(id, name, arguments)| {
                json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
            });
            json!({"tool_calls": calls.collect::<Vec<_>>()})
        };
        let said = |kind: &str, text: &str, model: &str| json!({"kind": kind, "text": text, "model": model});
        let calls = |calls: Value| json!({"choices": [{"delta": {"tool_calls": calls}}]});
        let done = "data: [DONE]\n\n";

        // ---- what is an answer, whole
        let mut rows: Vec<(String, Pieces, Value, Vec<Value>)> = Vec::new();
        let answer = "Actual café 🌐 final";
        let first = json!({"model": "actual", "choices": [{"delta":
            {"reasoning_content": "Real pensé", "content": answer}}]});
        let end = json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"n": 1}});
        for [a, b, c] in [
            ["\r", "\r", "\r"],
            ["\n", "\n", "\n"],
            ["\r\n", "\r\n", "\r\n"],
            ["\r", "\r\n", "\n"],
        ] {
            let wire = format!("data: {first}{a}{a}: note{a}data:{end}{b}{b}data: [DONE]{c}{c}");
            for width in [1, 2, 7, 65536] {
                let label = format!("line ends {a:?} {b:?} {c:?} in pieces of {width}");
                let mut lines = Lines::default();
                let mut found: Vec<_> = wire
                    .as_bytes()
                    .chunks(width)
                    .flat_map(|piece| lines.feed(piece))
                    .collect();
                found.push(lines.held);
                let texts: Vec<_> = found
                    .into_iter()
                    .map(|line| String::from_utf8(line).unwrap())
                    .collect();
                let (first, end) = (format!("data: {first}"), format!("data:{end}"));
                let wanted = [&first, "", ": note", &end, "", "data: [DONE]", "", ""];
                assert_eq!(texts, wanted, "{label}");
                rows.push((
                    label,
                    cut(&wire, width),
                    whole(
                        "actual",
                        json!({"content": answer, "reasoning_content": "Real pensé"}),
                        "stop",
                        json!({"n": 1}),
                        false,
                    ),
                    vec![
                        said("reasoning", "Real pensé", "actual"),
                        said("content", answer, "actual"),
                    ],
                ));
            }
        }
        let mut last = calls(json!([{"id": "a", "function": {"name": "read", "arguments": "1}"}}]));
        last["choices"][0]["finish_reason"] = json!("tool_calls");
        let mut literal =
            calls(json!([{"index": 0, "function": {"name": "read", "arguments": "}"}}]));
        literal["choices"][0]["finish_reason"] = json!("tool_calls");
        let called_end = json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]});
        for (label, between, events, wanted) in [
            (
                "tool calls out of order, without blank lines",
                "\n",
                vec![
                    calls(json!([
                        {"index": 1, "id": "b", "function": {"name": "clock", "arguments": "{}"}},
                        {"index": 0, "id": "a", "function": {"name": "read", "arguments": "{\"x\":"}}])),
                    last,
                ],
                called(&[("a", "readread", "{\"x\":1}"), ("b", "clock", "{}")]),
            ),
            (
                "a name in two pieces",
                "\n\n",
                vec![
                    calls(json!([
                        {"index": 0, "id": "call_a", "function": {"name": "sta", "arguments": "{\"x\":"}},
                        {"index": 1, "id": "call_b", "function": {"name": "clock", "arguments": "{}"}}])),
                    calls(json!([
                        {"index": 0, "id": "call_a", "function": {"name": "tus", "arguments": "1}"}}])),
                    called_end,
                ],
                called(&[("call_a", "status", "{\"x\":1}"), ("call_b", "clock", "{}")]),
            ),
            (
                "a repeated piece is no repeated name",
                "\n\n",
                vec![
                    calls(
                        json!([{"index": 0, "id": "x", "function": {"name": "read", "arguments": "{"}}]),
                    ),
                    literal,
                ],
                called(&[("x", "readread", "{}")]),
            ),
        ] {
            let wire = events
                .iter()
                .map(|event| format!("data: {event}{between}"))
                .chain([done.to_owned()])
                .collect::<String>();
            let wanted = whole("asked", wanted, "tool_calls", Value::Null, false);
            rows.push((label.into(), cut(&wire, 65536), wanted, vec![]));
        }
        let mut held = said("content", "done", "actual");
        held["buffered"] = json!(true);
        let reply = json!({"model": "actual", "choices": [{"finish_reason": "tool_calls", "message":
            {"content": "done", "tool_calls": [{"id": "a", "function": {"name": "f", "arguments": ""}}]}}]});
        let mut message = called(&[("a", "f", "")]);
        message["content"] = json!("done");
        rows.push((
            "a whole reply over many lines".into(),
            cut(&serde_json::to_string_pretty(&reply).unwrap(), 65536),
            whole("actual", message, "tool_calls", Value::Null, true),
            vec![held.clone()],
        ));
        held["text"] = json!("actual completion");
        rows.push((
            "a whole reply".into(),
            cut(
                r#"{"model":"actual","choices":[{"message":{"content":"actual completion"},"finish_reason":"stop"}]}"#,
                65536,
            ),
            whole(
                "actual",
                json!({"content": "actual completion"}),
                "stop",
                Value::Null,
                true,
            ),
            vec![held.clone()],
        ));
        let odd =
            r#"{"n": NaN, "choices": [{"K": {"content": "a \ud83d b"}, "finish_reason": "stop"}]}"#;
        let content = json!({"content": "a \u{fffd} b"});
        rows.push((
            "an event that only Python reads".into(),
            cut(&format!("data: {}\n\n", odd.replace('K', "delta")), 65536),
            whole("asked", content.clone(), "stop", Value::Null, false),
            vec![said("content", "a \u{fffd} b", "asked")],
        ));
        (held["text"], held["model"]) = (json!("a \u{fffd} b"), json!("asked"));
        rows.push((
            "a whole reply that only Python reads".into(),
            cut(&odd.replace('K', "message"), 65536),
            whole("asked", content, "stop", Value::Null, true),
            vec![held],
        ));
        for (label, wire, wanted, events) in rows {
            let read = collect(&app, &label, "200 OK", wire).await;
            assert_eq!(read, (Ok(wanted), events), "{label}");
        }

        // An emoji cut in two between events is whole again. The third text ends with a backslash and "ud83d"; the last half
        // stays alone.
        let say = |text: &str| {
            let delta = format!(r#"{{"content": "{text}", "reasoning": "{text}"}}"#);
            format!(r#"data: {{"choices": [{{"delta": {delta}, "finish_reason": null}}]}}"#)
                + "\n\n"
        };
        let end = "data: {\"choices\": [{\"delta\": {}, \"finish_reason\": \"stop\"}]}\n\n";
        let texts = [
            r"a \ud83d",
            r"\uDE00\ud83d",
            r"\ude01 \\ud83d",
            r"\ude00",
            r"b\ud83d",
        ];
        let wire = cut(&(texts.map(say).concat() + end), 65536);
        let (result, _) = collect(&app, "an emoji cut in two", "200 OK", wire).await;
        let message = &result.unwrap()["choices"][0]["message"];
        assert_eq!(message["content"], "a 😀😁 \\ud83d\u{fffd}b");
        assert_eq!(message["reasoning_content"], message["content"]);

        // ---- what is never one
        let stop = r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let late = r#"data: {"choices":[{"delta":{"content":"late"}}]}"#;
        let partial = r#"data: {"choices":[{"delta":{"content":"x"}}]}"#;
        let call = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a"}]}}]}"#;
        for (text, why) in [
            ("", "incomplete_stream"),
            (&*format!("{partial}\n\n{done}"), "incomplete_stream"),
            ("data: private-invalid-json\n\n", "invalid_sse_json"),
            ("data: {\"choices\":", "truncated_sse"),
            ("data: {}\nprivate", "invalid_sse"),
            ("data: {\"error\":\"private\"}\n", "upstream_error"),
            ("data: {\"choices\":[{\"index\":1}]}\n", "invalid_choice"),
            (&partial.replace("\"x\"", "7"), "invalid_delta"),
            (
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":128}]}}]}\n",
                "invalid_tool_index",
            ),
            (
                &format!("data: {call}\ndata: {}\n", call.replace("\"a\"", "\"b\"")),
                "conflicting_tool_id",
            ),
            (
                &format!("data: {call}\n{stop}\n"),
                "invalid_tool_acknowledgement",
            ),
            (&stop.replace("stop", "tool_calls"), "missing_tool_calls"),
            (&format!("{stop}\n{stop}\n"), "delta_after_finish"),
            (&format!("{stop}\n\n{late}\n\n"), "delta_after_finish"),
            ("not json", "invalid_completion_fallback"),
            ("[1]", "invalid_completion_fallback"),
            ("{\"choices\": [{}]}", "invalid_completion_fallback"),
            ("{\"error\": \"private\"}", "invalid_completion_fallback"),
        ] {
            let (result, _) = collect(&app, text, "200 OK", cut(text, 65536)).await;
            assert_eq!(result, Err(why.into()), "{text}");
        }

        // ---- bounds, checked before anything is decoded or collected
        // One piece more than the 8 MiB that are read, and then no end.
        let endless = || -> Pieces {
            Box::pin(iter(vec![vec![b'x'; 1 << 16]; 129]).chain(stream::pending()))
        };
        let silent = || -> Pieces { Box::pin(stream::pending()) };
        let zipped = "Content-Encoding: GZip";
        for (head, pieces, why) in [
            ("200 OK", endless(), "stream_size_limit"),
            ("400 Bad Request", endless(), "400 stream_size_limit"),
            ("400 Bad Request", cut("why", 1), "400 why"),
            (
                "400 Bad Request\r\nContent-Encoding: Identity",
                cut("why", 9),
                "400 why",
            ),
            (
                &format!("200 OK\r\n{zipped}"),
                silent(),
                "unsupported_content_encoding",
            ),
            (
                &format!("400 Bad Request\r\n{zipped}"),
                silent(),
                "unsupported_content_encoding",
            ),
        ] {
            let read = collect(&app, head, head, pieces).await;
            assert_eq!(read, (Err(why.into()), vec![]), "{head}");
        }
        for status in ["200 OK", "400 Bad Request"] {
            let (url, server) = upstream(&format!("{status}\r\n{zipped}"), silent()).await;
            let response = http::get(url).timeout(5.0).send().await.unwrap();
            let read = timeout(SOON, bounded_response_body(response)).await;
            let why = read.expect(status).unwrap_err().to_string();
            assert_eq!(why, "unsupported_content_encoding", "body of {status}");
            timeout(SOON, server).await.expect(status).unwrap();
        }

        // ---- a receiver that takes one event at a time
        for mode in [
            "all is there",
            "the end comes later",
            "it breaks",
            "the caller leaves",
        ] {
            let go = Arc::new(Notify::new());
            let (rest, broken) = (go.clone(), mode == "it breaks");
            let first = json!({"model": "actual-model", "choices": [{"index": 0,
                "delta": {"reasoning": "actual reason", "content": "actual draft"}}]});
            let first = stream::once(ready(format!("data: {first}\n\n").into_bytes()));
            let end = format!("{stop}\n\n{done}").into_bytes();
            let later = stream::once(async move {
                rest.notified().await;
                if broken {
                    Vec::new()
                } else {
                    end
                }
            });
            let head = if broken {
                "200 OK\r\nContent-Length: 999"
            } else {
                "200 OK"
            };
            if mode == "all is there" {
                go.notify_one();
            }
            let (url, server) = upstream(head, Box::pin(first.chain(later))).await;
            let (send, mut queue) = mpsc::channel::<Value>(1);
            let sink: EventSink = Arc::new(move |event| {
                let send = send.clone();
                Box::pin(async move { drop(send.send(event).await) })
            });
            let at = app.clone();
            let task = ctx::spawn_owned(async move {
                let payload = json!({"model": "asked"});
                collect_chat_stream(&at, &url, &payload, vec![], 5.0.into(), sink, &["stop"]).await
            });
            let wait = async {
                while queue.is_empty() {
                    sleep(Duration::from_millis(1)).await;
                }
            };
            timeout(SOON, wait).await.expect(mode);
            sleep(Duration::from_millis(20)).await;
            assert!(!task.is_finished(), "{mode}: the reader did not wait");
            for (kind, text) in [("reasoning", "actual reason"), ("content", "actual draft")] {
                let event = timeout(SOON, queue.recv()).await.expect(mode);
                assert_eq!(event, Some(said(kind, text, "actual-model")), "{mode}");
            }
            if mode == "the caller leaves" {
                drop(task);
            } else {
                if mode != "all is there" {
                    assert!(!task.is_finished(), "{mode}: held back until the end");
                    go.notify_one();
                }
                let read = timeout(SOON, task).await.expect(mode).unwrap();
                let wanted = whole(
                    "actual-model",
                    json!({"content": "actual draft", "reasoning_content": "actual reason"}),
                    "stop",
                    Value::Null,
                    false,
                );
                let wanted = if broken {
                    Err("transport_error".to_owned())
                } else {
                    Ok(wanted)
                };
                assert_eq!(read.map_err(|why| why.to_string()), wanted, "{mode}");
            }
            timeout(SOON, server).await.expect(mode).unwrap();
        }

        // ---- whether the model may show its thinking
        for (name, thinks) in [("a", true), ("b", false)] {
            let cfg = json!({"endpoint": "https://same.invalid/v1", "model": "same",
                "chat_template_kwargs": {"enable_thinking": thinks}});
            app.part::<AgentRegistry>().insert(name, cfg);
        }
        let off = json!({"chat_template_kwargs": {"enable_thinking": false}});
        let stated = |at: &str| target_thinking_config(&app, at, "same");
        assert_eq!(stated("https://same.invalid/v1"), off, "a stated no wins");
        assert_eq!(stated("https://other.invalid/v1"), json!({}), "not stated");
        for (label, model, caller, wanted) in [
            ("the model says no", Some(&off), Some(json!(true)), false),
            (
                "only an exact no counts",
                Some(&json!({})),
                Some(json!(0)),
                true,
            ),
            ("the caller says no", None, Some(json!(false)), false),
            ("nobody says anything", None, None, true),
        ] {
            let payload =
                json!({"max_tokens": 23, "chat_template_kwargs": {"operator_option": "keep"}});
            let caller = caller.map(|says| json!({ "enable_thinking": says }));
            assert_eq!(
                visible_thinking_payload(payload, model, caller.as_ref()),
                json!({"max_tokens": 23,
                    "chat_template_kwargs": {"operator_option": "keep", "enable_thinking": wanted}}),
                "{label}"
            );
        }

        // ---- a task and the queue it fills
        let (send, queue) = mpsc::channel(4);
        let task = ctx::spawn_owned(async move {
            let _ = send.send(1).await;
            sleep(Duration::from_millis(250)).await;
            let _ = send.send(2).await;
            let _ = send.send(3).await;
            "end"
        });
        let seen: Vec<_> = drain(task, queue, Duration::from_millis(100))
            .map(|next| match next {
                Drained::Item(n) => n.to_string(),
                Drained::Idle => "idle".into(),
                Drained::Done(result) => result.unwrap().to_owned(),
            })
            .collect()
            .await;
        assert_eq!(seen, ["1", "idle", "idle", "2", "3", "end"]);
        let stopped = Arc::new(AtomicBool::new(false));
        let guard = Dropped(stopped.clone());
        let (_send, queue) = mpsc::channel::<u8>(1);
        let endless = ctx::spawn_owned(async move {
            let _guard = guard;
            pending::<()>().await;
        });
        let mut drained = drain(endless, queue, Duration::from_millis(10));
        assert!(matches!(drained.next().await, Some(Drained::Idle)));
        drop(drained);
        becomes_true(&stopped, "a dropped stream stops its task").await;
    }

    // ---- writing -------------------------------------------------------------------------------

    async fn text(label: &str, response: Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let bytes = timeout(SOON, body).await.expect(label).unwrap();
        String::from_utf8(bytes.into()).unwrap()
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Who(&'static str);

    type Turn = BoxFuture<'static, Result<Response, String>>;

    fn deferred(app: &Arc<App>, keepalive_s: f64, include_usage: bool, respond: Turn) -> Response {
        deferred_chat_response(app, respond, keepalive_s, "asked", include_usage, ()).unwrap()
    }

    fn streamed(pieces: Vec<Result<String, String>>) -> Response {
        sse_response(Box::pin(iter(pieces)))
    }

    #[tokio::test]
    async fn a_turn_is_told_in_frames_from_its_first_status_to_its_end() {
        // ---- single frames
        let clean = App::for_test("", &[]);
        let inline = App::for_test("[observability]\nsurface_default = \"Inline\"", &[]);
        let quiet = App::for_test("", &[("MIOS_STATUS_AS_REASONING", "No")]);
        let thought = |text: &str| json!({"reasoning_content": text, "reasoning": text});
        // What is written, for whom, the words that a reader sees, where they stand, and the status.
        let rows = json!([
            [{"content": "hello", "role": "assistant"}, "clean", "hello", "content", null],
            [{"reasoning": "thinking"}, "clean", "thinking", "beside", null],
            [{"content": "", "mios_status": {"emoji": "x"}}, "clean", "", "content", {"emoji": "x"}],
            [["🔎", "search", false, "cats"], "clean", "🔎 search · cats\n", "beside",
                {"emoji": "🔎", "label": "search · cats", "done": false, "detail": "cats"}],
            [["x", "search", false, " cats "], "clean", "x search · cats\n", "beside",
                {"emoji": "x", "label": "search · cats", "done": false, "detail": "cats"}],
            [["x", "", false, "cats"], "clean", "x · cats\n", "beside",
                {"emoji": "x", "label": "cats", "done": false, "detail": "cats"}],
            [["👂", "", false, null], "clean", null, "", {"emoji": "👂", "label": "", "done": false}],
            [["x", "", false, null], "clean", null, "", {"emoji": "x", "label": "", "done": false}],
            [["x", "a", true, null], "clean", null, "", {"emoji": "x", "label": "a", "done": true}],
            [["x", "a", false, null], "quiet", null, "", {"emoji": "x", "label": "a", "done": false}],
            [["x", "a", false, null], "inline", "x a\n", "content", {"emoji": "x", "label": "a", "done": false}],
            [["x", "Refining", false, null], "clean", "x Refining\n", "beside",
                {"emoji": "x", "label": "Refining", "done": false}],
            [["x", "Refining", false, null], "inline", "x Refining\n", "content",
                {"emoji": "x", "label": "Refining", "done": false}],
            [{"thinking": "thought", "shown": false}, "clean", "thought", "beside", null],
            [{"thinking": "t", "shown": false}, "clean", "t", "beside", null],
            [{"thinking": "t", "shown": false}, "inline", "t", "content", null],
            [{"thinking": "t", "shown": true}, "inline", "t", "beside", null],
            [{"phase": "tool"}, "clean", null, "", {"emoji": "🛠️", "label": "", "done": false}],
            [{"phase": "nope"}, "clean", "· nope\n", "beside", {"emoji": "·", "label": "nope", "done": false}],
            [{"node": " "}, "clean", "💤 coder\n", "beside", {"emoji": "💤", "label": "coder", "done": false}],
            [{"node": "disk"}, "clean", "💤 disk\n", "beside", {"emoji": "💤", "label": "disk", "done": false}],
        ]);
        for row in rows.as_array().unwrap() {
            let (what, status) = (&row[0], &row[4]);
            let app = match row[1].as_str().unwrap() {
                "inline" => &inline,
                "quiet" => &quiet,
                _ => &clean,
            };
            let text = |key: &str| what[key].as_str();
            let frame =
                if let Some([emoji, label, done, detail]) = what.as_array().map(Vec::as_slice) {
                    let (emoji, label) = (emoji.as_str().unwrap(), label.as_str().unwrap());
                    sse_status(
                        app,
                        "cid",
                        "m",
                        emoji,
                        label,
                        *done == true,
                        detail.as_str(),
                    )
                } else if let Some(thought) = text("thinking") {
                    sse_reasoning(app, thought, "cid", "m", what["shown"] == true)
                } else if let Some(phase) = text("phase") {
                    sse_status_phase(app, "cid", "m", phase, false, None)
                } else if let Some(context) = text("node") {
                    node_status(app, "cid", "m", &json!({"role": "coder"}), "down", context)
                } else {
                    let chunk = Chunk {
                        content: text("content"),
                        role: text("role"),
                        reasoning: text("reasoning"),
                        mios_status: what.get("mios_status"),
                        ..Chunk::default()
                    };
                    sse_chunk(chunk, "cid", "m")
                };
            let mut delta = match (row[2].as_str(), row[3].as_str()) {
                (Some(words), Some("beside")) => thought(words),
                (Some(words), _) => json!({ "content": words }),
                _ => json!({}),
            };
            if let Some(role) = text("role") {
                delta["role"] = json!(role);
            }
            let mut frame = parsed(&frame);
            let created = frame.as_object_mut().unwrap().remove("created");
            assert!(created.is_some_and(|at| at.is_i64()), "{row}");
            let mut wanted = json!({"id": "cid", "object": "chat.completion.chunk", "model": "m",
                "choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
            if !status.is_null() {
                wanted["mios_status"] = status.clone();
            }
            assert_eq!(frame, wanted, "{row}");
        }
        assert_eq!(sse_done(), "data: [DONE]\n\n");

        // ---- the events of one model
        let app = app_on("blade");
        let mut who = ParticipantStream::new(&app, "turn", "critic", "asked", "cpu", "council", "");
        let id = who.id.clone();
        let said = EventParts {
            text: Some("draft"),
            model: Some("actual"),
            ..EventParts::default()
        };
        let cut = EventParts {
            text: Some("cut"),
            error: Some("transport_error"),
            ..EventParts::default()
        };
        let stop = EventParts {
            finish_reason: Some("stop"),
            ..EventParts::default()
        };
        // The words of a failure are not shown as the model's.
        for (sequence, (kind, parts, rest, delta, status)) in [
            (
                "start",
                EventParts::default(),
                "",
                json!({}),
                json!({"label": "council · asked", "done": false, "participant": id, "state": "start"}),
            ),
            (
                "content",
                said,
                r#","text":"draft""#,
                thought("draft"),
                Value::Null,
            ),
            (
                "error",
                cut,
                r#","text":"cut","error":"transport_error""#,
                json!({}),
                json!({"label": "council · actual", "done": true, "participant": id, "state": "error"}),
            ),
            (
                "done",
                stop,
                r#","finish_reason":"stop""#,
                json!({}),
                json!({"label": "council · actual", "done": true, "participant": id, "state": "done"}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut event = who.event(&app, kind, parts);
            let model = if sequence == 0 { "asked" } else { "actual" };
            assert_eq!(
                event.to_string(),
                format!(
                    r#"{{"id":"{id}","agent":"critic","model":"{model}","lane":"cpu","stage":"council","processor":"CPU","arch":"x86_64","type":"MiOS-DEV","machine":"here","sequence":{sequence},"kind":"{kind}"{rest}}}"#
                )
            );
            let frame = parsed(&sse_participant(&event, "c", "mios-ai"));
            event.as_object_mut().unwrap().remove("text");
            assert_eq!(frame["model"], "mios-ai", "{kind}");
            assert_eq!(
                frame["choices"][0],
                json!({"index": 0, "delta": delta, "finish_reason": null}),
                "{kind}"
            );
            assert_eq!(frame["mios_status"], status, "{kind}");
            assert_eq!(frame["mios_participant"], event, "{kind}");
        }
        let id_of =
            |stage| ParticipantStream::new(&app, "turn", "critic", "x", "gpu", stage, "").id;
        assert_eq!((id_of("council"), id.len()), (id.clone(), 35));
        assert_ne!(id_of("dag"), id, "another stage is another stream");

        // ---- words
        for (node, about) in [
            (
                json!({"agent": "a", "title": "", "prompt": " look "}),
                "look",
            ),
            (
                json!({"args": {"force": true, "path": "/etc", "id": 0}}),
                "path=/etc",
            ),
            (json!({"args": {"force": true}}), "True"),
            (json!({"args": [1]}), ""),
            (json!("text"), ""),
        ] {
            assert_eq!(node_context(&node), about, "{node}");
        }
        let four = App::for_test("", &[("MIOS_ANSWER_CHUNK_CHARS", "4")]);
        for (text, pieces) in [
            ("abcdefgh", vec!["abcd", "efgh"]),
            ("abcdéfgh", vec!["abcd", "éfgh"]),
            ("", vec![]),
        ] {
            let typed: Vec<_> = stream_answer(&four, text.into(), "c".into(), "m".into())
                .map(|frame| py::str(&parsed(&frame)["choices"][0]["delta"]["content"]))
                .collect()
                .await;
            assert_eq!(typed, pieces, "typed {text:?}");
        }
        for (text, size, pieces) in [
            ("hello world", 0, vec!["hello world"]),
            ("hi", 8, vec!["hi"]),
            (
                "alpha beta gamma delta",
                8,
                vec!["alpha ", "beta ", "gamma ", "delta"],
            ),
            ("supercalifragilistic", 5, vec!["supercalifragilistic"]),
            ("a\u{1c}bcd", 2, vec!["a\u{1c}", "bcd"]),
            ("", 4, vec![""]),
        ] {
            assert_eq!(iter_answer_chunks(text, size), pieces, "{text:?} by {size}");
        }

        // ---- a request is checked before its stream starts
        let locked = App::for_test("", &[("MIOS_AGENT_PIPE_INGRESS_KEY", "secret")]);
        let unsigned = HeaderMap::new();
        let mut signed = HeaderMap::new();
        signed.insert("authorization", "Bearer secret".parse().unwrap());
        let messages = json!([{"role": "user", "content": "q"}]);
        let plain = json!({"messages": messages, "tool_choice": " None "});
        let check = |body| check_chat_request(&locked, &unsigned, body);
        let no_object = r#"400 {"error":{"message":"body must be a JSON object","type":"invalid_request_error"}}"#;
        let no_messages = r#"400 {"error":{"message":"you must provide a 'messages' array","type":"invalid_request_error","param":"messages","code":null}}"#;
        for (label, checked, wanted) in [
            (
                "no body",
                read_chat_request(&locked, &unsigned, b"").await,
                Err(no_messages),
            ),
            (
                "broken JSON",
                read_chat_request(&locked, &unsigned, b"{bad_json").await,
                Err(no_object),
            ),
            (
                "a body cut short",
                read_chat_request(&locked, &unsigned, br#"{"messages": [{"role": "user""#).await,
                Err(no_messages),
            ),
            (
                "an empty object",
                read_chat_request(&locked, &unsigned, b"{}").await,
                Err(no_messages),
            ),
            (
                "an empty list of messages",
                read_chat_request(&locked, &unsigned, br#"{"model":"m","messages":[]}"#).await,
                Err(no_messages),
            ),
            ("no JSON", check(None), Err(no_object)),
            ("no object", check(Some(json!([1]))), Err(no_object)),
            (
                "no list of messages",
                check(Some(json!({"messages": "q"}))),
                Err(no_messages),
            ),
            (
                "odd stream options",
                check(Some(json!({"messages": messages, "stream_options": []}))),
                Err(
                    r#"400 {"error":{"message":"stream_options must be a JSON object","type":"invalid_request_error","param":"stream_options","code":null}}"#,
                ),
            ),
            (
                "a plain completion without the key",
                check(Some(plain.clone())),
                Err(r#"401 {"error":{"message":"unauthorized","type":"invalid_request_error"}}"#),
            ),
            (
                "a plain completion with the key",
                check_chat_request(&locked, &signed, Some(plain.clone())),
                Ok(plain.clone()),
            ),
            (
                "a plain completion where no key is set",
                check_chat_request(&clean, &unsigned, Some(plain.clone())),
                Ok(plain),
            ),
        ] {
            let checked = match checked {
                Ok(body) => Ok(body),
                Err(refused) => {
                    let status = refused.status().as_u16();
                    Err(format!("{status} {}", text(label, refused).await))
                }
            };
            assert_eq!(checked, wanted.map_err(str::to_owned), "{label}");
        }

        // ---- a reply that is worked out after its stream has begun
        let failed = "data: {\"error\":{\"message\":\"The chat pipeline failed\",\"type\":\"server_error\",\"code\":\"pipeline_error\"}}\n\ndata: [DONE]\n\n";
        let short = json!({"id": "a", "created": 123, "model": "selected", "system_fingerprint": "fp",
            "choices": [
                {"index": 2, "message": {"role": "assistant", "content": null,
                    "tool_calls": [{"id": "x", "type": "function"}]}, "finish_reason": "tool_calls"},
                {"message": {"content": "second"}, "logprobs": null}],
            "usage": {"total_tokens": 9}});
        let full = json!({"id": "completion-a", "object": "chat.completion", "created": 123,
            "model": "selected", "system_fingerprint": "fp-local",
            "choices": [
                {"index": 2, "finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": null,
                    "tool_calls": [{"id": "call-a", "type": "function",
                        "function": {"name": "lookup", "arguments": "{}"}}],
                    "function_call": {"name": "legacy", "arguments": "{}"},
                    "refusal": "not available", "reasoning_content": "trace", "reasoning": "trace"}},
                {"index": 4, "message": {"role": "assistant", "content": "second"}, "finish_reason": "length"}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9}});
        // The frames as the Python wrote them.
        let short_base = r#"data: {"id": "a", "object": "chat.completion.chunk", "created": 123, "model": "selected", "system_fingerprint": "fp", "choices": ["#;
        let full_base = r#"data: {"id": "completion-a", "object": "chat.completion.chunk", "created": 123, "model": "selected", "system_fingerprint": "fp-local", "choices": ["#;
        let frames = |base: &str, rest: &[&str]| {
            rest.iter()
                .map(|rest| format!("{base}{rest}\n\n"))
                .chain(["data: [DONE]\n\n".to_owned()])
                .collect::<String>()
        };
        let full_frames = [
            r#"{"index": 2, "delta": {"role": "assistant", "content": null, "tool_calls": [{"id": "call-a", "type": "function", "function": {"name": "lookup", "arguments": "{}"}, "index": 0}], "function_call": {"name": "legacy", "arguments": "{}"}, "refusal": "not available", "reasoning_content": "trace", "reasoning": "trace"}, "finish_reason": null}]}"#,
            r#"{"index": 2, "delta": {}, "finish_reason": "tool_calls"}]}"#,
            r#"{"index": 4, "delta": {"role": "assistant", "content": "second"}, "finish_reason": null}]}"#,
            r#"{"index": 4, "delta": {}, "finish_reason": "length"}]}"#,
            r#"], "usage": {"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9}}"#,
        ];
        let refusal = |error: Value| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": error })),
            )
                .into_response()
        };
        for (label, include_usage, reply, wire) in [
            (
                "a completion with gaps",
                true,
                Ok(Json(short).into_response()),
                frames(
                    short_base,
                    &[
                        r#"{"index": 2, "delta": {"role": "assistant", "content": null, "tool_calls": [{"id": "x", "type": "function", "index": 0}]}, "finish_reason": null}]}"#,
                        r#"{"index": 2, "delta": {}, "finish_reason": "tool_calls"}]}"#,
                        r#"{"index": 1, "delta": {"content": "second"}, "finish_reason": null, "logprobs": null}]}"#,
                        r#"{"index": 1, "delta": {}, "finish_reason": "stop"}]}"#,
                        r#"], "usage": {"total_tokens": 9}}"#,
                    ],
                ),
            ),
            (
                "a completion with usage",
                true,
                Ok(Json(full.clone()).into_response()),
                frames(full_base, &full_frames),
            ),
            (
                "a completion without usage",
                false,
                Ok(Json(full).into_response()),
                frames(full_base, &full_frames[..4]),
            ),
            (
                "a short refusal",
                true,
                Ok(refusal(
                    json!({"message": "capacity reached", "code": "budget_exhausted"}),
                )),
                "data: {\"error\": {\"message\": \"capacity reached\", \"code\": \"budget_exhausted\"}}\n\ndata: [DONE]\n\n".into(),
            ),
            (
                "a full refusal",
                false,
                Ok(refusal(json!({"message": "capacity reached", "type": "rate_limit_error",
                    "param": null, "code": "budget_exhausted"}))),
                "data: {\"error\": {\"message\": \"capacity reached\", \"type\": \"rate_limit_error\", \"param\": null, \"code\": \"budget_exhausted\"}}\n\ndata: [DONE]\n\n".into(),
            ),
            (
                "a failure before the reply",
                false,
                Err("private upstream diagnostic".into()),
                failed.into(),
            ),
            (
                "a completion without choices",
                true,
                Ok(Json(json!({"choices": []})).into_response()),
                failed.into(),
            ),
            (
                "a failure in the reply",
                true,
                Ok(streamed(vec![
                    Ok("data: one\n\n".into()),
                    Err("private diagnostic".into()),
                ])),
                format!("data: one\n\n{failed}"),
            ),
        ] {
            let sent = text(
                label,
                deferred(&app, 9.0, include_usage, Box::pin(ready(reply))),
            )
            .await;
            assert_eq!(sent, format!("{KEEPALIVE}{wire}"), "{label}");
        }
        for keepalive in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let respond = Box::pin(ready(Err(String::new())));
            let refused = deferred_chat_response(&app, respond, keepalive, "m", false, ());
            assert!(refused.is_err(), "a heartbeat every {keepalive} s");
        }

        // ---- the headers and heartbeats do not wait for it, and it keeps the context of its request
        let (go, begun) = tokio::sync::oneshot::channel::<()>();
        let (response, outside) = ctx::scope(async {
            ctx::set(Who("outside"));
            let (entered, inside) = tokio::sync::oneshot::channel::<()>();
            let respond = Box::pin(async move {
                ctx::set(Who("inside"));
                entered.send(()).unwrap();
                begun.await.unwrap();
                let seen = iter([1, 2]).then(|n| async move {
                    sleep(Duration::from_millis(30)).await;
                    Ok(format!("data: {n} {:?}\n\n", ctx::get::<Who>()))
                });
                Ok(sse_response(Box::pin(seen)))
            });
            let response = deferred(&app, 0.01, true, respond);
            timeout(SOON, inside).await.unwrap().unwrap();
            (response, ctx::get::<Who>())
        })
        .await;
        assert_eq!(outside, Some(Who("outside")));
        assert_eq!(response.status(), 200);
        for (name, value) in [
            ("content-type", "text/event-stream; charset=utf-8"),
            ("cache-control", "no-cache"),
            ("x-accel-buffering", "no"),
        ] {
            assert_eq!(response.headers()[name], value, "{name}");
        }
        let mut body = response.into_body().into_data_stream();
        for _ in 0..3 {
            let next = timeout(SOON, body.next()).await.unwrap();
            assert_eq!(next.unwrap().unwrap(), KEEPALIVE);
        }
        go.send(()).unwrap();
        let rest: Vec<_> = body.map(|piece| piece.unwrap()).collect().await;
        let rest = String::from_utf8(rest.concat()).unwrap();
        assert!(rest.contains(KEEPALIVE), "heartbeats between the pieces");
        assert_eq!(
            rest.replace(KEEPALIVE, ""),
            "data: 1 Some(Who(\"inside\"))\n\ndata: 2 Some(Who(\"inside\"))\n\n"
        );

        // ---- a client that leaves while nothing is being sent stops the work
        for (label, seen) in [
            ("before the reply", KEEPALIVE),
            ("in the reply", "data: one\n\n"),
            ("before the first piece of a plain stream", "\r\n\r\n"),
        ] {
            let stopped = Arc::new(AtomicBool::new(false));
            let released = Arc::new(AtomicBool::new(false));
            let (app, guards) = (app.clone(), (stopped.clone(), released.clone()));
            let handler = move || async move {
                let (work, held) = (Dropped(guards.0), Dropped(guards.1));
                let waiting = |work: Vec<Dropped>| {
                    stream::once(async move {
                        let _work = work;
                        pending::<Result<String, String>>().await
                    })
                };
                if label == "before the first piece of a plain stream" {
                    let waiting = sse_response(Box::pin(waiting(vec![work, held])));
                    return disconnect_aware_response(&app, waiting);
                }
                let respond = Box::pin(async move {
                    if label == "before the reply" {
                        let _work = work;
                        return pending().await;
                    }
                    let first = stream::once(ready(Ok("data: one\n\n".to_owned())));
                    Ok(sse_response(Box::pin(first.chain(waiting(vec![work])))))
                });
                deferred_chat_response(&app, respond, 60.0, "m", false, held).unwrap()
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            let router = axum::Router::new().route("/", axum::routing::get(handler));
            let server = tokio::spawn(async move { axum::serve(listener, router).await });
            let mut client = TcpStream::connect(at).await.unwrap();
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            let mut got = Vec::new();
            while !String::from_utf8_lossy(&got).contains(seen) {
                let read = timeout(SOON, client.read_buf(&mut got)).await;
                assert!(read.expect(label).unwrap() > 0, "{label}");
            }
            sleep(Duration::from_millis(20)).await;
            let over = stopped.load(Ordering::SeqCst) || released.load(Ordering::SeqCst);
            assert!(!over, "{label}: the work goes on while the client is there");
            let got = String::from_utf8(got).unwrap();
            let ended = got.contains("[DONE]") || got.contains("\"error\"");
            assert!(!ended, "{label}: {got}");
            drop(client);
            becomes_true(&stopped, label).await;
            becomes_true(&released, label).await;
            server.abort();
        }

        // ---- only a stream gets headings, and each stream its own
        for (role, heading) in [
            ("blade", "CPU"),
            (
                "dev",
                "CPU · x86_64 · MiOS-DEV · here · cpu · council · model-a · a · reasoning",
            ),
        ] {
            let app = app_on(role);
            let mut who =
                ParticipantStream::new(&app, "same", "a", "model-a", "cpu", "council", "");
            let parts = EventParts {
                text: Some("first"),
                ..EventParts::default()
            };
            let frame = sse_participant(&who.event(&app, "reasoning", parts), "same", "mios-ai");
            let shown = |piece: &str| {
                let delta = &parsed(piece)["choices"][0]["delta"];
                assert_eq!(*delta, thought(&format!("\n[{heading}] first")), "{role}");
            };
            let left = iter([Ok(frame.clone())]).chain(stream::pending());
            let left = disconnect_aware_response(&app, sse_response(Box::pin(left)));
            let first = left.into_body().into_data_stream().next().await;
            shown(std::str::from_utf8(&first.unwrap().unwrap()).unwrap());
            // The same ids again, after a stream that was left.
            let lost = streamed(vec![Ok(frame.clone()), Err("private".into())]);
            let sent = text(role, deferred(&app, 9.0, false, Box::pin(ready(Ok(lost))))).await;
            let sent = sent.strip_prefix(KEEPALIVE).unwrap();
            let end = sent.find("\n\n").unwrap() + 2;
            shown(&sent[..end]);
            assert_eq!(&sent[end..], failed, "{role}");
            let plain = (StatusCode::CREATED, frame.clone()).into_response();
            let plain = disconnect_aware_response(&app, plain);
            assert_eq!(plain.status(), 201, "{role}");
            assert_eq!(text(role, plain).await, frame, "{role}");
        }
    }
}
