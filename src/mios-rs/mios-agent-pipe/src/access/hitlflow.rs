// AI-hint: Asking a person before an action runs: the by-name approval gate, the stored proposals, the reply that approves one, and /v1/hitl.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/hitlflow.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use crate::app::App;
use axum::{response::Response, Router};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Identity of a call for loop and repeat checks. Holds a NUL, so it cannot be stored in Postgres; see `pending_hash`.
pub fn action_hash(tool: &str, args: &Value) -> String {
    todo!("port")
}

/// SHA-256 of `action_hash`: what `pending_action` stores and `policy::HitlApproved` carries.
pub fn pending_hash(tool: &str, args: &Value) -> String {
    todo!("port")
}

/// Whether this action was approved out of band; false when the store cannot answer.
pub fn hitl_is_approved<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
    action_hash: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// Stores a proposal in the background.
pub fn hitl_record_pending(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    action_hash: &str,
    session_id: Option<&str>,
) {
    todo!("port")
}

/// The `[hitl]` by-name gate: the blocked tool result, or None to proceed.
pub fn hitl_gate<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Runs or drops the chat's pending proposal when `user_text` answers it; None lets the turn go on.
pub fn maybe_run_pending_approval<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    session_id: Option<&'a str>,
    chat_id: &'a str,
    model: &'a str,
    streaming: bool,
) -> BoxFuture<'a, Option<Response>> {
    Box::pin(async move { todo!("port") })
}

/// The session's last four `reflect_corrected` events (`summary`, `ts`), newest first.
pub fn recent_reflections<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// GET /v1/hitl/pending and POST /v1/hitl/approve
pub fn router() -> Router<Arc<App>> {
    todo!("port")
}
