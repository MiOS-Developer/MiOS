// AI-hint: Serves chat completions and responses: checks a turn's budget, plans it, and answers it as conversation, one verb, several tasks or an agent run.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// `_record_active`: model and tool calls of this turn are stored in the `session` table. Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordActive(pub bool);

/// `_replay_active`: model and tool calls of this turn are answered from the recorded queues. Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReplayActive(pub bool);

/// `_in_exec_tool_calls`: the tool loop records and replays the verbs it dispatches, so the dispatcher must not.
/// Unset means false.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InExecToolCalls(pub bool);

/// Recorded `session` rows (`kind`, `meta`), oldest first. Clones share one queue, so a row taken in one task is
/// gone for all of them.
#[derive(Clone, Default)]
pub struct ReplayQueue(Arc<Mutex<VecDeque<Value>>>);

impl ReplayQueue {
    pub fn new(rows: Vec<Value>) -> Self {
        ReplayQueue(Arc::new(Mutex::new(rows.into())))
    }

    /// `q.pop(0)`, or None when nothing recorded is left.
    pub fn pop(&self) -> Option<Value> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

/// `_replay_llm_queue`: `meta.completion` of each row is a model's reply.
#[derive(Clone, Default)]
pub struct ReplayLlmQueue(pub ReplayQueue);

/// `_replay_tool_queue`: `meta.output` and `meta.success` of each row are a verb's result.
#[derive(Clone, Default)]
pub struct ReplayToolQueue(pub ReplayQueue);

/// What the kernel handlers read of the `**ctx` that `chat_completions_logic` passes through the dispatcher.
/// Python's `request` is not here: when the client leaves, the handler is dropped.
#[derive(Clone, Debug)]
pub struct Turn {
    /// The refined plan; an empty object when there is none.
    pub refined: Value,
    /// The request body.
    pub body: Value,
    pub messages: Vec<Value>,
    pub last_user_text: String,
    pub streaming: bool,
    pub chat_id: String,
    pub model: String,
    pub session_id: String,
    pub persona_system: String,
    pub force_council: bool,
    /// `mios_flags.force_delegate` as the client sent it, None when falsy; only a string names an agent.
    pub force_delegate: Option<Value>,
    pub force_tool: bool,
    /// The routing decision for a message that follows up on an earlier launch.
    pub launch_followup: Option<Value>,
    /// The request came from another agent-pipe's turn (it carries the source-turn header).
    pub incoming_turn: bool,
    /// False when the client asked for `store: false`.
    pub store_response: bool,
}

/// Dispatcher mode "chat". Like the next two handlers, it goes on as an agent turn when its own mode does not fit.
/// Err is what Python raises.
pub fn kernel_chat_handler<'a>(
    app: &'a Arc<App>,
    turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move { todo!("port") })
}

/// Dispatcher mode "dispatch".
pub fn kernel_dispatch_handler<'a>(
    app: &'a Arc<App>,
    turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move { todo!("port") })
}

/// Dispatcher mode "multi_task".
pub fn kernel_multi_task_handler<'a>(
    app: &'a Arc<App>,
    turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move { todo!("port") })
}

/// Dispatcher mode "agent", also the default for an unknown mode.
pub fn kernel_agent_handler<'a>(
    app: &'a Arc<App>,
    turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move { todo!("port") })
}

/// `chat_router`: POST /v1/chat/completions and /v1/responses.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
