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
            .find(|c: char| c.is_whitespace() != first.is_whitespace())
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
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    const SOON: Duration = Duration::from_secs(5);

    fn parsed(frame: &str) -> Value {
        participant_display::frame(frame).unwrap().payload
    }

    fn delta(frame: &str) -> Value {
        parsed(frame)["choices"][0]["delta"].clone()
    }

    /// True once this value is dropped.
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    async fn becomes_true(flag: &AtomicBool) {
        let wait = async {
            while !flag.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(2)).await;
            }
        };
        timeout(SOON, wait).await.unwrap();
    }

    /// The reply of a server that sends `head` and then each of `pieces` on its own.
    async fn reply(head: &str, pieces: Vec<Vec<u8>>) -> http::Response {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let head = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
        tokio::spawn(async move {
            let (mut to, _) = listener.accept().await.unwrap();
            let _ = to.read(&mut [0; 4096]).await;
            to.write_all(head.as_bytes()).await.unwrap();
            for piece in pieces {
                if to.write_all(&piece).await.is_err() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        });
        http::get(url).timeout(5.0).send().await.unwrap()
    }

    /// What `read_chat_stream` makes of these bytes, and the events it sent.
    async fn collect(
        head: &str,
        pieces: Vec<Vec<u8>>,
    ) -> (Result<Value, ChatStreamError>, Vec<Value>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let sink: EventSink = Arc::new(move |event| {
            kept.lock().unwrap().push(event);
            Box::pin(async {})
        });
        let response = reply(head, pieces).await;
        let read = read_chat_stream(response, "asked".into(), &sink, &["stop", "tool_calls"]);
        let result = timeout(SOON, read).await.unwrap();
        let seen = seen.lock().unwrap().clone();
        (result, seen)
    }

    async fn failure(text: &str) -> String {
        let (result, _) = collect("200 OK", vec![text.into()]).await;
        result.unwrap_err().to_string()
    }

    #[test]
    fn a_plain_no_to_thinking_wins() {
        let payload =
            json!({"max_tokens": 23, "chat_template_kwargs": {"operator_option": "keep"}});
        let on = json!({"enable_thinking": true});
        let off = json!({"chat_template_kwargs": {"enable_thinking": false}});
        assert_eq!(
            visible_thinking_payload(payload.clone(), Some(&off), Some(&on)),
            json!({"max_tokens": 23,
                "chat_template_kwargs": {"operator_option": "keep", "enable_thinking": false}})
        );
        // Only an exact false counts.
        let zero = json!({"enable_thinking": 0});
        let asked = visible_thinking_payload(payload, Some(&json!({})), Some(&zero));
        assert_eq!(asked["chat_template_kwargs"]["enable_thinking"], true);
    }

    #[tokio::test]
    async fn every_line_ending_and_split_gives_the_same_answer() {
        let answer = "Actual café 🌐 final";
        let said = json!({"model": "actual", "choices": [{"delta":
            {"reasoning_content": "Real pensé", "content": answer}}]});
        let end = json!({"choices": [{"delta": {}, "finish_reason": "stop"}], "usage": {"n": 1}});
        for [a, b, c] in [
            ["\r", "\r", "\r"],
            ["\n", "\n", "\n"],
            ["\r\n", "\r\n", "\r\n"],
            ["\r", "\r\n", "\n"],
        ] {
            let wire = format!("data: {said}{a}{a}: note{a}data:{end}{b}{b}data: [DONE]{c}{c}");
            for width in [1, 2, 7, 65536] {
                let mut lines = Lines::default();
                let mut whole: Vec<_> = wire
                    .as_bytes()
                    .chunks(width)
                    .flat_map(|piece| lines.feed(piece))
                    .collect();
                whole.push(lines.held);
                let texts: Vec<_> = whole
                    .into_iter()
                    .map(|line| String::from_utf8(line).unwrap())
                    .collect();
                assert_eq!(
                    texts,
                    [
                        &format!("data: {said}"),
                        "",
                        ": note",
                        &format!("data:{end}"),
                        "",
                        "data: [DONE]",
                        "",
                        ""
                    ]
                );
            }
            let pieces = wire.as_bytes().chunks(7).map(Vec::from).collect();
            let (result, seen) = collect("200 OK", pieces).await;
            assert_eq!(
                result.unwrap(),
                json!({"model": "actual", "choices": [{"index": 0, "message": {"role": "assistant",
                    "content": answer, "reasoning_content": "Real pensé"}, "finish_reason": "stop"}],
                    "usage": {"n": 1}, "buffered": false})
            );
            assert_eq!(
                seen,
                [
                    json!({"kind": "reasoning", "text": "Real pensé", "model": "actual"}),
                    json!({"kind": "content", "text": answer, "model": "actual"})
                ]
            );
        }
    }

    #[tokio::test]
    async fn tool_calls_are_put_together_from_their_fragments() {
        let rows = [
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 1, "id": "b", "function": {"name": "clock", "arguments": "{}"}},
                {"index": 0, "id": "a", "function": {"name": "read", "arguments": "{\"x\":"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [
                {"id": "a", "function": {"name": "read", "arguments": "1}"}}]},
                "finish_reason": "tool_calls"}]}),
        ];
        // No blank line between the events.
        let wire: String = rows.iter().map(|row| format!("data: {row}\n")).collect();
        let (result, _) = collect("200 OK", vec![wire.into()]).await;
        assert_eq!(
            result.unwrap()["choices"][0]["message"]["tool_calls"],
            json!([
                {"id": "a", "type": "function", "function": {"name": "readread", "arguments": "{\"x\":1}"}},
                {"id": "b", "type": "function", "function": {"name": "clock", "arguments": "{}"}}])
        );
    }

    #[tokio::test]
    async fn a_reply_that_is_no_stream_is_marked_as_buffered() {
        let whole = json!({"model": "actual", "choices": [{"finish_reason": "tool_calls", "message":
            {"content": "done", "tool_calls": [{"id": "a", "function": {"name": "f", "arguments": ""}}]}}]});
        let text = serde_json::to_string_pretty(&whole).unwrap();
        let (result, seen) = collect("200 OK", vec![text.into()]).await;
        let result = result.unwrap();
        assert_eq!(result["buffered"], true);
        assert_eq!(result["choices"][0]["message"]["tool_calls"][0]["id"], "a");
        assert_eq!(
            seen,
            [json!({"kind": "content", "text": "done", "model": "actual", "buffered": true})]
        );
        for text in [
            "not json",
            "[1]",
            "{\"choices\": [{}]}",
            "{\"error\": \"private\"}",
        ] {
            assert_eq!(failure(text).await, "invalid_completion_fallback");
        }
    }

    #[tokio::test]
    async fn json_that_only_python_reads_is_no_fault() {
        let body =
            r#"{"n": NaN, "choices": [{"K": {"content": "a \ud83d b"}, "finish_reason": "stop"}]}"#;
        let piece = format!("data: {}\n\n", body.replace('K', "delta"));
        for text in [piece, body.replace('K', "message")] {
            let (result, _) = collect("200 OK", vec![text.into()]).await;
            assert_eq!(
                result.unwrap()["choices"][0]["message"]["content"],
                "a \u{fffd} b"
            );
        }
    }

    #[tokio::test]
    async fn an_emoji_cut_in_two_is_whole_again() {
        let say = |text: &str| {
            let delta = format!(r#"{{"content": "{text}", "reasoning": "{text}"}}"#);
            format!(r#"data: {{"choices": [{{"delta": {delta}, "finish_reason": null}}]}}"#)
                + "\n\n"
        };
        let end = "data: {\"choices\": [{\"delta\": {}, \"finish_reason\": \"stop\"}]}\n\n";
        // The third text ends with a backslash and "ud83d"; the last half stays alone.
        let texts = [
            r"a \ud83d",
            r"\uDE00\ud83d",
            r"\ude01 \\ud83d",
            r"\ude00",
            r"b\ud83d",
        ];
        let text = texts.map(say).concat() + end;
        let (result, _) = collect("200 OK", vec![text.into()]).await;
        let message = &result.unwrap()["choices"][0]["message"];
        assert_eq!(message["content"], "a 😀😁 \\ud83d\u{fffd}b");
        assert_eq!(message["reasoning_content"], message["content"]);
    }

    #[tokio::test]
    async fn a_partial_or_broken_stream_is_never_an_answer() {
        let stop = r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let call = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a"}]}}]}"#;
        for (text, why) in [
            ("", "incomplete_stream"),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\ndata: [DONE]\n\n",
                "incomplete_stream",
            ),
            ("data: private-invalid-json\n\n", "invalid_sse_json"),
            ("data: {\"choices\":", "truncated_sse"),
            ("data: {}\nprivate", "invalid_sse"),
            ("data: {\"error\":\"private\"}\n", "upstream_error"),
            ("data: {\"choices\":[{\"index\":1}]}\n", "invalid_choice"),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":7}}]}\n",
                "invalid_delta",
            ),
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
        ] {
            assert_eq!(failure(text).await, why, "{text}");
        }
    }

    #[tokio::test]
    async fn a_reply_is_bounded_and_uncompressed_before_it_is_read() {
        let endless = || vec![vec![b'x'; 1 << 16]; 200];
        let (result, _) = collect("200 OK", endless()).await;
        assert_eq!(result.unwrap_err().to_string(), "stream_size_limit");
        for status in ["200 OK", "400 Bad Request"] {
            let head = format!("{status}\r\nContent-Encoding: GZip");
            let (result, _) = collect(&head, vec![b"x".into()]).await;
            assert_eq!(
                result.unwrap_err().to_string(),
                "unsupported_content_encoding"
            );
        }
        let (result, _) = collect("400 Bad Request", endless()).await;
        let Err(ChatStreamError::Status(response)) = result else {
            panic!("a refusal is handed over unread")
        };
        assert_eq!(response.status, 400);
        let body = bounded_response_body(*response).await;
        assert_eq!(body.unwrap_err().to_string(), "stream_size_limit");
        let short = reply("400 Bad Request", vec![b"why".into()]).await;
        assert_eq!(bounded_response_body(short).await.unwrap(), b"why");
    }

    #[tokio::test]
    async fn the_reader_waits_for_a_slow_receiver() {
        let (send, mut queue) = mpsc::channel::<Value>(1);
        let sink: EventSink = Arc::new(move |event| {
            let send = send.clone();
            Box::pin(async move { drop(send.send(event).await) })
        });
        let wire = r#"data: {"choices":[{"delta":{"reasoning":"a","content":"b"},"finish_reason":"stop"}]}"#;
        let response = reply("200 OK", vec![wire.into()]).await;
        let task = ctx::spawn_owned(async move {
            read_chat_stream(response, String::new(), &sink, &["stop"]).await
        });
        while queue.is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
        sleep(Duration::from_millis(20)).await;
        assert!(!task.is_finished());
        assert_eq!(queue.recv().await.unwrap()["text"], "a");
        assert_eq!(queue.recv().await.unwrap()["text"], "b");
        assert!(timeout(SOON, task).await.unwrap().unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_drained_task_gives_items_then_heartbeats_then_its_result() {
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
            std::future::pending::<()>().await;
        });
        let mut drained = drain(endless, queue, Duration::from_millis(10));
        assert!(matches!(drained.next().await, Some(Drained::Idle)));
        drop(drained);
        becomes_true(&stopped).await;
    }

    #[test]
    fn participants_keep_their_id_and_count_their_events() {
        let app = app_on("blade", None);
        let mut who = ParticipantStream::new(&app, "turn", "critic", "asked", "cpu", "council", "");
        let start = who.event(&app, "start", EventParts::default());
        let parts = EventParts {
            text: Some("draft"),
            model: Some("actual"),
            ..EventParts::default()
        };
        let said = who.event(&app, "content", parts);
        let parts = EventParts {
            text: Some("cut"),
            error: Some("transport_error"),
            ..EventParts::default()
        };
        let failed = who.event(&app, "error", parts);
        assert_eq!(
            said.to_string(),
            format!(
                "{}{}",
                format_args!(
                    "{{\"id\":\"{}\",\"agent\":\"critic\",\"model\":\"actual\",",
                    who.id
                ),
                r#""lane":"cpu","stage":"council","processor":"CPU","arch":"x86_64","type":"MiOS-DEV","machine":"here","sequence":1,"kind":"content","text":"draft"}"#
            )
        );
        assert_eq!(
            (&failed["model"], &failed["sequence"]),
            (&json!("actual"), &json!(2))
        );
        let again = ParticipantStream::new(&app, "turn", "critic", "x", "gpu", "council", "");
        let other = ParticipantStream::new(&app, "turn", "critic", "x", "gpu", "dag", "");
        assert_eq!((again.id.len(), &again.id), (35, &who.id));
        assert_ne!(other.id, who.id);

        let start = parsed(&sse_participant(&start, "c", "mios-ai"));
        assert_eq!(
            start["mios_status"],
            json!({"label": "council · asked", "done": false, "participant": who.id, "state": "start"})
        );
        let said = parsed(&sse_participant(&said, "c", "mios-ai"));
        assert_eq!(
            said["choices"][0]["delta"],
            json!({"reasoning_content": "draft", "reasoning": "draft"})
        );
        assert!(
            said.get("mios_status").is_none() && said["mios_participant"].get("text").is_none()
        );
        // The words of a failure are not shown as the model's.
        assert_eq!(delta(&sse_participant(&failed, "c", "mios-ai")), json!({}));
    }

    #[test]
    fn statuses_stay_out_of_the_answer_unless_the_surface_is_inline() {
        let clean = App::for_test("", &[]);
        let inline = App::for_test("[observability]\nsurface_default = \"Inline\"", &[]);
        let quiet = App::for_test("", &[("MIOS_STATUS_AS_REASONING", "No")]);
        let status = |app, label, done, detail| {
            let frame = parsed(&sse_status(app, "c", "m", "x", label, done, detail));
            (
                frame["choices"][0]["delta"].clone(),
                frame["mios_status"].clone(),
            )
        };
        let thought = |text: &str| json!({"reasoning_content": text, "reasoning": text});
        assert_eq!(
            status(&clean, "search", false, Some(" cats ")),
            (
                thought("x search · cats\n"),
                json!({"emoji": "x", "label": "search · cats", "done": false, "detail": "cats"})
            )
        );
        assert_eq!(
            status(&clean, "", false, Some("cats")).0,
            thought("x · cats\n")
        );
        assert_eq!(
            status(&inline, "a", false, None).0,
            json!({"content": "x a\n"})
        );
        for (app, label, done) in [
            (&clean, "", false),
            (&clean, "a", true),
            (&quiet, "a", false),
        ] {
            assert_eq!(status(app, label, done, None).0, json!({}));
        }
        assert_eq!(
            delta(&sse_reasoning(&clean, "t", "c", "m", false)),
            thought("t")
        );
        assert_eq!(
            delta(&sse_reasoning(&inline, "t", "c", "m", false)),
            json!({"content": "t"})
        );
        assert_eq!(
            delta(&sse_reasoning(&inline, "t", "c", "m", true)),
            thought("t")
        );
        let phase = |name| parsed(&sse_status_phase(&clean, "c", "m", name, false, None));
        assert_eq!(phase("tool")["mios_status"]["emoji"], "🛠️");
        assert_eq!(
            phase("nope")["mios_status"],
            json!({"emoji": "·", "label": "nope", "done": false})
        );
    }

    #[test]
    fn nodes_say_what_they_are_about() {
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
            assert_eq!(node_context(&node), about);
        }
        let app = App::for_test("", &[]);
        let label = |context| {
            let frame = node_status(&app, "c", "m", &json!({"role": "coder"}), "down", context);
            parsed(&frame)["mios_status"].clone()
        };
        assert_eq!(
            label(" "),
            json!({"emoji": "💤", "label": "coder", "done": false})
        );
        assert_eq!(label("disk")["label"], "disk");
    }

    #[tokio::test]
    async fn an_answer_types_out_whole() {
        let app = App::for_test("", &[("MIOS_ANSWER_CHUNK_CHARS", "4")]);
        let typed = |text: &str| {
            stream_answer(&app, text.into(), "c".into(), "m".into())
                .map(|frame| delta(&frame)["content"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(typed("abcdéfgh").await, ["abcd", "éfgh"]);
        assert!(typed("").await.is_empty());
        for (text, size, pieces) in [
            ("hello world", 0, vec!["hello world"]),
            (
                "alpha beta gamma delta",
                8,
                vec!["alpha ", "beta ", "gamma ", "delta"],
            ),
            ("supercalifragilistic", 5, vec!["supercalifragilistic"]),
            ("", 4, vec![""]),
        ] {
            assert_eq!(iter_answer_chunks(text, size), pieces);
        }
    }

    async fn text(response: Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let bytes = timeout(SOON, body).await.unwrap().unwrap();
        String::from_utf8(bytes.into()).unwrap()
    }

    #[tokio::test]
    async fn a_chat_request_is_checked_before_the_stream_starts() {
        let app = App::for_test("", &[("MIOS_AGENT_PIPE_INGRESS_KEY", "secret")]);
        let none = HeaderMap::new();
        let refused = read_chat_request(&app, &none, b"").await.unwrap_err();
        assert_eq!(refused.status(), 400);
        assert_eq!(
            text(refused).await,
            r#"{"error":{"message":"you must provide a 'messages' array","type":"invalid_request_error","param":"messages","code":null}}"#
        );
        let messages = json!([{"role": "user", "content": "q"}]);
        for (body, why) in [
            (None, "body must be a JSON object"),
            (Some(json!([1])), "body must be a JSON object"),
            (
                Some(json!({"messages": "q"})),
                "you must provide a 'messages' array",
            ),
            (
                Some(json!({"messages": messages, "stream_options": []})),
                "stream_options must be a JSON object",
            ),
        ] {
            let refused = check_chat_request(&app, &none, body).unwrap_err();
            assert_eq!(refused.status(), 400);
            assert!(text(refused).await.contains(why));
        }
        let plain = json!({"messages": messages, "tool_choice": " None "});
        let mut signed = HeaderMap::new();
        signed.insert("authorization", "Bearer secret".parse().unwrap());
        let read = check_chat_request(&app, &signed, Some(plain.clone()));
        assert_eq!(read.unwrap(), plain);
        let open = App::for_test("", &[]);
        assert_eq!(
            check_chat_request(&open, &none, Some(plain.clone())).unwrap(),
            plain
        );
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Who(&'static str);

    fn deferred(
        app: &Arc<App>,
        keepalive_s: f64,
        respond: impl std::future::Future<Output = Result<Response, String>> + Send + 'static,
    ) -> Response {
        deferred_chat_response(app, Box::pin(respond), keepalive_s, "asked", true, ()).unwrap()
    }

    #[tokio::test]
    async fn the_stream_starts_before_the_answer_and_keeps_its_context() {
        let app = app_on("blade", None);
        let (go, ready) = tokio::sync::oneshot::channel::<()>();
        let response = ctx::scope(async {
            deferred(&app, 0.01, async move {
                ctx::set(Who("inside"));
                ready.await.unwrap();
                let seen = futures_util::stream::iter([1, 2]).then(|n| async move {
                    sleep(Duration::from_millis(30)).await;
                    Ok(format!("data: {n} {:?}\n\n", ctx::get::<Who>()))
                });
                Ok(sse_response(Box::pin(seen)))
            })
        })
        .await;
        assert_eq!(response.status(), 200);
        let headers = response.headers();
        assert_eq!(headers["content-type"], "text/event-stream; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-cache");
        assert_eq!(headers["x-accel-buffering"], "no");
        let mut body = response.into_body().into_data_stream();
        for _ in 0..3 {
            let next = timeout(SOON, body.next()).await.unwrap();
            assert_eq!(next.unwrap().unwrap(), KEEPALIVE);
        }
        go.send(()).unwrap();
        let rest: Vec<_> = body.map(|piece| piece.unwrap()).collect().await;
        let rest = String::from_utf8(rest.concat()).unwrap();
        assert!(rest.contains(KEEPALIVE));
        assert_eq!(
            rest.replace(KEEPALIVE, ""),
            "data: 1 Some(Who(\"inside\"))\n\ndata: 2 Some(Who(\"inside\"))\n\n"
        );
    }

    #[tokio::test]
    async fn a_whole_completion_becomes_a_stream() {
        let app = app_on("blade", None);
        let whole = json!({"id": "a", "created": 123, "model": "selected", "system_fingerprint": "fp",
            "choices": [
                {"index": 2, "message": {"role": "assistant", "content": null,
                    "tool_calls": [{"id": "x", "type": "function"}]}, "finish_reason": "tool_calls"},
                {"message": {"content": "second"}, "logprobs": null}],
            "usage": {"total_tokens": 9}});
        let sent = text(deferred(&app, 9.0, async move {
            Ok(Json(whole).into_response())
        }))
        .await;
        // Captured from the Python.
        let base = r#"data: {"id": "a", "object": "chat.completion.chunk", "created": 123, "model": "selected", "system_fingerprint": "fp", "choices": ["#;
        assert_eq!(
            sent,
            format!(
                "{KEEPALIVE}{base}{}{base}{}{base}{}{base}{}{base}{}data: [DONE]\n\n",
                "{\"index\": 2, \"delta\": {\"role\": \"assistant\", \"content\": null, \"tool_calls\": [{\"id\": \"x\", \"type\": \"function\", \"index\": 0}]}, \"finish_reason\": null}]}\n\n",
                "{\"index\": 2, \"delta\": {}, \"finish_reason\": \"tool_calls\"}]}\n\n",
                "{\"index\": 1, \"delta\": {\"content\": \"second\"}, \"finish_reason\": null, \"logprobs\": null}]}\n\n",
                "{\"index\": 1, \"delta\": {}, \"finish_reason\": \"stop\"}]}\n\n",
                "], \"usage\": {\"total_tokens\": 9}}\n\n",
            )
        );
        let error = json!({"error": {"message": "capacity reached", "code": "budget_exhausted"}});
        let refused =
            async move { Ok((StatusCode::TOO_MANY_REQUESTS, Json(error)).into_response()) };
        assert_eq!(
            text(deferred(&app, 9.0, refused)).await,
            format!("{KEEPALIVE}data: {{\"error\": {{\"message\": \"capacity reached\", \"code\": \"budget_exhausted\"}}}}\n\ndata: [DONE]\n\n")
        );
    }

    #[tokio::test]
    async fn a_failure_is_told_in_the_stream_without_its_words() {
        let app = app_on("blade", None);
        let failed = "data: {\"error\":{\"message\":\"The chat pipeline failed\",\"type\":\"server_error\",\"code\":\"pipeline_error\"}}\n\ndata: [DONE]\n\n";
        let private = || Err::<String, _>("private diagnostic".to_owned());
        let early = text(deferred(&app, 9.0, async move { Err("private".into()) })).await;
        assert_eq!(early, format!("{KEEPALIVE}{failed}"));
        let empty = async { Ok(Json(json!({"choices": []})).into_response()) };
        assert_eq!(
            text(deferred(&app, 9.0, empty)).await,
            format!("{KEEPALIVE}{failed}")
        );
        let late = async move {
            let pieces = [Ok("data: one\n\n".to_owned()), private()];
            Ok(sse_response(Box::pin(futures_util::stream::iter(pieces))))
        };
        assert_eq!(
            text(deferred(&app, 9.0, late)).await,
            format!("{KEEPALIVE}data: one\n\n{failed}")
        );
        for keepalive in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let respond = Box::pin(async { Err(String::new()) });
            assert!(deferred_chat_response(&app, respond, keepalive, "m", false, ()).is_err());
        }
    }

    /// A client that leaves while nothing is being sent stops the work, before the reply and in it.
    #[tokio::test]
    async fn a_client_that_leaves_stops_the_work() {
        let app = app_on("blade", None);
        for answering in [false, true] {
            let stopped = Arc::new(AtomicBool::new(false));
            let released = Arc::new(AtomicBool::new(false));
            let (app, guards) = (app.clone(), (stopped.clone(), released.clone()));
            let handler = move || async move {
                let work = Dropped(guards.0);
                let respond = Box::pin(async move {
                    if !answering {
                        let _work = work;
                        std::future::pending::<()>().await;
                        return Err(String::new());
                    }
                    let waiting = futures_util::stream::once(async move {
                        let _work = work;
                        std::future::pending::<Result<String, String>>().await
                    });
                    Ok(sse_response(Box::pin(waiting)))
                });
                let held = Dropped(guards.1);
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
            while !String::from_utf8_lossy(&got).contains(KEEPALIVE) {
                assert!(client.read_buf(&mut got).await.unwrap() > 0);
            }
            sleep(Duration::from_millis(20)).await;
            assert!(!stopped.load(Ordering::SeqCst) && !released.load(Ordering::SeqCst));
            drop(client);
            becomes_true(&stopped).await;
            becomes_true(&released).await;
            server.abort();
        }
    }

    #[tokio::test]
    async fn only_a_stream_gets_headings() {
        let app = app_on("blade", None);
        let mut who = ParticipantStream::new(&app, "t", "a", "m", "cpu", "council", "");
        let parts = EventParts {
            text: Some("one"),
            ..EventParts::default()
        };
        let frame = sse_participant(&who.event(&app, "content", parts), "c", "m");
        let pieces = futures_util::stream::iter([Ok(frame.clone())]);
        let shown = text(disconnect_aware_response(
            &app,
            sse_response(Box::pin(pieces)),
        ))
        .await;
        assert_eq!(delta(&shown)["reasoning"], "\n[CPU] one");
        let plain = (StatusCode::CREATED, frame.clone()).into_response();
        let plain = disconnect_aware_response(&app, plain);
        assert_eq!(plain.status(), 201);
        assert_eq!(text(plain).await, frame);
    }
}
