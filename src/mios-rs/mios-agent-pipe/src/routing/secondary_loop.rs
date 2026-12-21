// AI-hint: The tool loop behind every lane: asks the model, runs the tools it calls, retries failures, and stops at its round, time and repetition limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/secondary_loop.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs
use crate::{app::App, http::Timeout};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::sync::Arc;

/// Receives one `{"kind", "text", "model", "round", ...}` event; the loop waits for it, so a slow reader slows the model.
pub type DeltaSink = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// The arguments of `v1_secondary_tool_loop`.
pub struct ToolLoop<'a> {
    /// The lane's base URL, without `/chat/completions`.
    pub endpoint: &'a str,
    pub model: &'a str,
    pub headers: &'a [(String, String)],
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    pub timeout: Timeout,
    /// Short progress notes.
    pub push: &'a (dyn Fn(&str) + Send + Sync),
    pub allow_write: bool,
    /// Applies to the first round only.
    pub tool_choice: Option<Value>,
    /// Resumes from, and saves, this session's checkpoints.
    pub session_id: Option<&'a str>,
    pub max_tokens: Option<i64>,
    /// How many action categories the request has; 0 is a lookup, which a processor lane ends after two rounds.
    pub action_steps: usize,
    /// Some streams the model's reply; None waits for it whole.
    pub on_delta: Option<DeltaSink>,
    /// The request's `chat_template_kwargs`, used only with `on_delta`.
    pub chat_template_kwargs: Option<Value>,
    /// Lets a processor lane think before it calls a tool.
    pub keep_thinking: bool,
}

/// The conversation after the loop, and what Python left in `terminal_response`.
pub struct LoopEnd {
    pub messages: Vec<Value>,
    /// The model's finished answer (not yet in `messages`); None when the caller must still ask for one.
    pub answer: Option<Map<String, Value>>,
    /// Of the last completion received (`_finish_reason`).
    pub finish_reason: Option<String>,
    /// The lane failed or its reply was cut off (`_backend_failed`).
    pub backend_failed: bool,
}

/// A tool call's name and sorted arguments as one text, equal for repeated calls.
pub fn tool_call_sig(call: &Value) -> String {
    todo!("port")
}

pub fn v1_secondary_tool_loop<'a>(
    app: &'a Arc<App>,
    turn: ToolLoop<'a>,
) -> BoxFuture<'a, Result<LoopEnd, String>> {
    Box::pin(async move { todo!("port") })
}
