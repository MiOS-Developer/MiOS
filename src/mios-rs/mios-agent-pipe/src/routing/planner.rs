// AI-hint: Asks the planner model to split a multi-step request into a DAG of verbs and sub-agents, checks the answer, and orders DAG nodes into concurrent levels.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/planner.py, src/mios-rs/mios-agent-pipe/src/routing/replay.rs, src/mios-rs/mios-agent-pipe/src/routing/run_template.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::{
    app::{App, Part},
    kernel::config::toml_section,
    py,
};

/// `[planner]`: a prompt within both limits is short enough to need no plan.
/// The other PLANNER_* settings are fields of `kernel::config::Config`.
pub struct ShortPrompt {
    /// PLANNER_SHORT_PROMPT_CHARS
    pub chars: i64,
    /// PLANNER_SHORT_PROMPT_WORDS
    pub words: i64,
}

impl Part for ShortPrompt {
    fn build(app: &App) -> Self {
        let table = toml_section(app, "planner");
        ShortPrompt {
            chars: py::int(&table["short_prompt_chars"]).unwrap_or(60),
            words: py::int(&table["short_prompt_words"]).unwrap_or(10),
        }
    }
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
