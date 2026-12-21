// AI-hint: Asks the planner model to split a multi-step request into a DAG of verbs and sub-agents, checks the answer, and orders DAG nodes into concurrent levels.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/planner.py, src/mios-rs/mios-agent-pipe/src/routing/replay.rs, src/mios-rs/mios-agent-pipe/src/routing/run_template.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// PLANNER_SHORT_PROMPT_CHARS and PLANNER_SHORT_PROMPT_WORDS: a prompt within both is short enough to need no plan.
/// They are `Settings::planner_short_prompt_chars` and `_words`, or 60 and 10 where those are unset.
/// The other PLANNER_* settings are fields of `kernel::config::Config`.
pub fn short_prompt_limits(app: &Arc<App>) -> (i64, i64) {
    todo!("port")
}

/// `_PLANNER_SYSTEM`: the full system prompt, with every catalogue in it.
pub fn planner_system(app: &Arc<App>) -> String {
    todo!("port")
}

/// The DAG for a request (`nodes`, `summary`, `intent`; `replayed` and `replay_score` when a stored one was
/// reused), or None when it needs no plan or the planner gave no usable one.
pub fn decompose_intent<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Nodes grouped into rounds that can run at once; a cycle is broken one node at a time.
pub fn dag_levels(nodes: &[Value]) -> Vec<Vec<Value>> {
    todo!("port")
}
