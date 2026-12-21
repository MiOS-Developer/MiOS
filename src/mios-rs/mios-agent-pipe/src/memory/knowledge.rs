// AI-hint: Long-term knowledge of the agent: stores answers, recalls them and the agent's own saved facts for a prompt, looks a phrase up in the person's app graph, and evicts stale rows.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs, src/mios-rs/mios-agent-pipe/src/scheduler/evict.rs, src/mios-rs/mios-agent-pipe/src/scheduler/cold_evict.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Whether this turn asks about something that changes by the minute (`_turn_volatile_var`, false when unset).
/// Such a turn neither stores nor recalls knowledge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnVolatile(pub bool);

/// Store an answer with its sources in a background task; failures are only logged.
/// `tool_history` holds `{tool, args, success, result_preview}` objects.
pub fn store_knowledge(
    app: &Arc<App>,
    query: &str,
    answer: &str,
    session_id: Option<&str>,
    tool_history: &[Value],
) {
    todo!("port")
}

/// Earlier answers that match, as a block for the prompt; empty when there are none or recall failed.
pub fn recall_knowledge<'a>(app: &'a Arc<App>, query: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// Facts the agent saved about the person, as a block for the prompt; empty when off, on a miss and on failure.
pub fn recall_agent_memory<'a>(app: &'a Arc<App>, query: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// The app a phrase names, as `{source, phrase, app}`: the person's preference, then an alias, then a similar app name.
pub fn kg_lookup<'a>(app: &'a Arc<App>, phrase: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// The eviction sweep, for ever, waiting before the first one. The server spawns it when eviction or its dry run is on.
pub fn knowledge_evict_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}
