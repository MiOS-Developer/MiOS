// AI-hint: Runs one MiOS tool for a turn: approval, privilege, quota, taint and quarantine gates, then the launcher broker; also serves /v1/dispatch.
// AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py, src/mios-rs/mios-agent-pipe/src/routing/dispatch_cmd.rs, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// `_proposal_var`: the first call of this turn that was held for a person's approval; unset when none was.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub tool: String,
    /// Always an object.
    pub args: Value,
    /// The `pending_hash` of the call.
    pub action_hash: String,
}

/// `_recency_ctx_var`: what a turn about news adds to its web searches; unset for other turns.
#[derive(Clone, Debug, PartialEq)]
pub struct RecencyCtx {
    pub time_range: String,
    pub fanout: i64,
}

/// Runs a tool with every gate, joining an identical call already in flight. A refused or failed tool is an `Ok`
/// result with `success: false`; `Err` is the text of an exception, such as an argument that is not a number.
pub fn dispatch_mios_verb<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move { todo!("port") })
}

/// One step of a desktop task: skips replay, call sharing, the tool conflict guard and the computer-use approval
/// of `dispatch_mios_verb`, and keeps the other gates.
pub fn dispatch_mios_verb_inner<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move { todo!("port") })
}

/// `dispatch_router`: POST /v1/dispatch.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
