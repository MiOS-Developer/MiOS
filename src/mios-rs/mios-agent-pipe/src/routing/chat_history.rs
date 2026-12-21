// AI-hint: Conversation history: the stored gateway sessions, dropping and shortening old tool results, and summarising evicted turns.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat_history.py
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// `cap_tool_outputs`'s default `max_chars`.
pub const TOOL_OUTPUT_MAX_CHARS: usize = 8000;

/// Drops tool results that more than `ttl_turns` assistant messages follow.
pub fn drop_stale_tool_results(messages: Vec<Value>, ttl_turns: i64) -> Vec<Value> {
    todo!("port")
}

/// Gives a fixed placeholder text when the model cannot be reached.
pub fn summarize_evicted_messages<'a>(
    app: &'a Arc<App>,
    evicted_messages: &'a [Value],
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// Empty when the session is unknown or the database fails.
pub fn get_gateway_session<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// A database failure is logged, not returned.
pub fn save_gateway_session<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
    messages: &'a [Value],
) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Cuts the middle out of tool results longer than `max_chars` characters.
pub fn cap_tool_outputs(messages: Vec<Value>, max_chars: usize) -> Vec<Value> {
    todo!("port")
}

/// How many recent messages compaction must keep so the last user message and its tool calls survive; at least `min_keep`.
pub fn safe_keep_recent(messages: &[Value], min_keep: usize) -> usize {
    todo!("port")
}
