// AI-hint: Self-assessment of a turn: the satisfaction verdict from its tool results, the corrected call after a failed step, and the judge model (or judge panel) deciding whether an answer satisfies its query.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/reflect.py, src/mios-rs/mios-agent-pipe/src/routing/consensus.rs, usr/share/doc/mios/manual/ch52-multi-judge-consensus.md
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Judge the session's last five minutes of tool calls and record the verdict as an event.
/// Returns `{"kind", "payload"}`, or None without a session, a `refined` object or readable tool calls.
pub fn inline_satisfaction_check<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
    refined: &'a Value,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// The refine model's corrected step, an object with a non-empty `tool` and usually `args` and `rationale`;
/// None when it has no fix, fails, or refinement is off.
pub fn reflect_on_step_failure<'a>(
    app: &'a Arc<App>,
    failed_node: &'a Value,
    failed_result: &'a Value,
    plan_context: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// The latest satisfaction events of all sessions, newest first.
pub fn recent_satisfaction_verdicts<'a>(
    app: &'a Arc<App>,
    limit: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// The session's last six tool calls, oldest first.
pub fn recent_tool_history<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Whether `answer` substantively satisfies `query`: false for a blank answer, true when no judge can decide.
pub fn judge_answer_satisfied<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    answer: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}
