// AI-hint: Answers image turns through the local vision model, and turns whose caller brought its own tools through the tool backend, running only the tools the server added.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision_context.rs, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use crate::{app::App, ctx::TextStream};
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{collections::HashSet, fmt, sync::Arc};

/// Why a client-tools turn has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientToolsError {
    /// No usable completion from the tool backend (`_ClientToolsBackendError`); the text may be shown to the caller.
    Backend(String),
    /// Anything else; the text is for the log only.
    Other(String),
}

impl fmt::Display for ClientToolsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(text) | Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for ClientToolsError {}

/// True when any message carries an image part.
pub fn messages_have_image(messages: &Value) -> bool {
    todo!("port")
}

/// True when the reply means the vision model did not run, rather than being an answer.
pub fn vision_backend_failed(status: u16, body_text: &str) -> bool {
    todo!("port")
}

/// Answer an image turn with the vision model; an unavailable model or image becomes an ordinary assistant reply saying so.
pub fn vision_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}

/// True when the caller sent a non-empty `tools` list and did not set `tool_choice` to "none".
pub fn has_client_tools(body: &Value) -> bool {
    todo!("port")
}

/// The messages with the clock, agent contract, identity and tool grounding in the leading system message.
pub fn client_tools_inject_identity(app: &Arc<App>, messages: &Value) -> Value {
    todo!("port")
}

/// Run the server-added tools until the model answers or calls a tool of the caller's, at most six rounds.
/// Returns the assistant message and the summed token usage (an empty object when the backend reported none).
pub fn client_tools_loop<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    client_names: &'a HashSet<String>,
    chat_id: &'a str,
) -> BoxFuture<'a, Result<(Value, Value), ClientToolsError>> {
    Box::pin(async move { todo!("port") })
}

/// The message as a `chat.completion` object.
pub fn client_tools_wrap(msg: &Value, chat_id: &str, model: &str, usage: Option<&Value>) -> Value {
    todo!("port")
}

/// The message as `chat.completion.chunk` events, ending with `[DONE]`.
pub fn client_tools_sse(
    msg: Value,
    chat_id: String,
    model: String,
    usage: Option<Value>,
) -> TextStream {
    todo!("port")
}

/// Answer a turn that brought its own tools. Chat goes through fanout's `tools_council_complete`, which wraps this.
pub fn client_tools_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}
