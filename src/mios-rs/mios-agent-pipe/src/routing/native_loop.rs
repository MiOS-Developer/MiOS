// AI-hint: Answers a turn with one agent: the main model with the full tool surface, or a plain report of what the local read tools say.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop_step.rs, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs
use crate::{
    app::{App, Part},
    kernel::config::dispatch_num,
};
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The `[dispatch]` limits of lanes that think along; the mesh council keeps the same ones.
pub struct CouncilLimits {
    pub review_timeout_s: f64,
    pub review_max_tokens: i64,
    /// How long the others may still take once the answer is there.
    pub settle_s: f64,
    pub thinking_max_tokens: i64,
    /// A lane that said a word this recently is still thinking: no window, settle time or deadline cuts it off.
    pub quiet_s: f64,
    /// The longest any lane may keep talking, from the question on.
    pub talk_max_s: f64,
}

impl Part for CouncilLimits {
    fn build(app: &App) -> Self {
        CouncilLimits {
            review_timeout_s: dispatch_num(
                app,
                "MIOS_COUNCIL_REVIEW_TIMEOUT_S",
                "council_review_timeout_s",
                15.0,
            ),
            review_max_tokens: dispatch_num(
                app,
                "MIOS_COUNCIL_REVIEW_MAX_TOKENS",
                "council_review_max_tokens",
                96,
            ),
            settle_s: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_SETTLE_S",
                "council_settle_s",
                1.0,
            ),
            thinking_max_tokens: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_THINKING_MAX_TOKENS",
                "council_thinking_max_tokens",
                0,
            ),
            quiet_s: dispatch_num(app, "MIOS_DISPATCH_COUNCIL_QUIET_S", "council_quiet_s", 0.0),
            talk_max_s: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_TALK_MAX_S",
                "council_talk_max_s",
                0.0,
            ),
        }
    }
}

/// The arguments of both responders. The caller's connection is not among them: dropping the future or the
/// response body stops the work.
#[derive(Clone)]
pub struct NativeTurn {
    pub refined: Option<Value>,
    pub streaming: bool,
    pub chat_id: String,
    pub model: String,
    pub session_id: Option<String>,
    pub last_user_text: String,
    pub persona_system: String,
    /// Keep the question and answer as knowledge; true by default.
    pub persist_response: bool,
    /// The conversation as a JSON array. This and the fields below are not read by `respond_local_state`.
    pub messages: Value,
    pub tool_choice: Option<Value>,
    pub force_delegate: Option<String>,
    pub target_agents: Vec<String>,
    /// None: true when `force_delegate` or `target_agents` names someone.
    pub explicit_route: Option<bool>,
    /// The request's own `max_tokens`, `model` and `chat_template_kwargs`.
    pub max_tokens: Option<Value>,
    pub requested_model: Option<String>,
    pub chat_template_kwargs: Option<Value>,
}

impl Default for NativeTurn {
    fn default() -> Self {
        NativeTurn {
            refined: None,
            streaming: false,
            chat_id: String::new(),
            model: String::new(),
            session_id: None,
            last_user_text: String::new(),
            persona_system: String::new(),
            persist_response: true,
            messages: Value::Array(Vec::new()),
            tool_choice: None,
            force_delegate: None,
            target_agents: Vec::new(),
            explicit_route: None,
            max_tokens: None,
            requested_model: None,
            chat_template_kwargs: None,
        }
    }
}

/// The tool loop, then polish: a chat completion, an event stream when `streaming`, or a 503 error body.
/// A plain completion carries its sources in `mios_sources`.
pub fn respond_native_loop_direct(app: &Arc<App>, turn: NativeTurn) -> BoxFuture<'_, Response> {
    Box::pin(async move { todo!("port") })
}

/// Run the local read tools and report what they say. None, only when not streaming: they said nothing or the
/// report could not be written. A stream goes on with the tool loop instead.
pub fn respond_local_state(app: &Arc<App>, turn: NativeTurn) -> BoxFuture<'_, Option<Response>> {
    Box::pin(async move { todo!("port") })
}
