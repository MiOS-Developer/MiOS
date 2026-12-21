// AI-hint: Chat streams: builds the OpenAI chunks and status frames, reads a model's stream within bounds, checks a chat request, and starts a reply before routing is done.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/sse.py, src/mios-rs/mios-agent-pipe/src/routing/participant_display.rs, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use crate::{
    app::App,
    ctx::{self, TextStream},
    http,
};
use axum::{
    body::Body,
    http::{header, HeaderMap},
    response::{IntoResponse, Response},
};
use futures_util::{future::BoxFuture, stream::BoxStream};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{fmt, sync::Arc};
use tokio::{sync::mpsc, task::JoinError};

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
    todo!("port")
}

/// The template policy the agent registry states for exactly this endpoint and model, as a `model_config`; {} if none.
pub fn target_thinking_config(app: &Arc<App>, endpoint: &str, model: &str) -> Value {
    todo!("port")
}

/// The whole body, at most 8 MiB and not compressed.
pub fn bounded_response_body(
    response: http::Response,
) -> BoxFuture<'static, Result<Vec<u8>, ChatStreamError>> {
    Box::pin(async move { todo!("port") })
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
    Box::pin(async move { todo!("port") })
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
    todo!("port")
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
        todo!("port")
    }

    /// The next event: `kind` is start, content, reasoning, done or error. Callers add keys such as "buffered".
    pub fn event(&mut self, app: &Arc<App>, kind: &str, parts: EventParts) -> Value {
        todo!("port")
    }
}

// ---- frames ------------------------------------------------------------------------------------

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
    todo!("port")
}

/// A participant event as a frame that is not part of the answer.
pub fn sse_participant(event: &Value, chat_id: &str, model: &str) -> String {
    todo!("port")
}

/// `reasoning_ok`: the caller is known to show the thinking channel.
pub fn sse_reasoning(
    app: &Arc<App>,
    text: &str,
    chat_id: &str,
    model: &str,
    reasoning_ok: bool,
) -> String {
    todo!("port")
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
    todo!("port")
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
    todo!("port")
}

/// What a plan node is about, in a few words.
pub fn node_context(node: &Value) -> String {
    todo!("port")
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
    todo!("port")
}

pub fn sse_done() -> &'static str {
    "data: [DONE]\n\n"
}

/// The finished answer as small chunks with short pauses, so that it types out.
pub fn stream_answer(app: &Arc<App>, text: String, chat_id: String, model: String) -> TextStream {
    todo!("port")
}

/// `text` in pieces of about `size` characters, cut between words; one piece when `size` is 0 or less.
pub fn iter_answer_chunks(text: &str, size: i64) -> Vec<String> {
    todo!("port")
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

/// The checked body of a chat request, or the 400 or 401 to answer with.
pub fn read_chat_request<'a>(
    app: &'a Arc<App>,
    headers: &'a HeaderMap,
    body: &'a [u8],
) -> BoxFuture<'a, Result<Value, Response>> {
    Box::pin(async move { todo!("port") })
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
    todo!("port")
}

/// A stream gets the headings of `participant_display`; any other reply is returned as it is.
/// The server drops the body when the client goes away, which stops its producer.
pub fn disconnect_aware_response(app: &Arc<App>, response: Response) -> Response {
    todo!("port")
}
