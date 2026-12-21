// AI-hint: The swarm: splits a request into parallel tasks, gives each to an agent, grounds and runs them, and combines their findings into one answer.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/swarm.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs
use crate::app::App;
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// The keyword arguments of `respond_agent_dag`. Python's `request` is not here: when the client leaves, the
/// server drops the response future, and that must stop the running nodes.
pub struct SwarmTurn {
    pub streaming: bool,
    pub chat_id: String,
    pub model: String,
    pub session_id: Option<String>,
    pub last_user_text: String,
    pub persona_system: String,
    /// The request body's `chat_template_kwargs`.
    pub chat_template_kwargs: Option<Value>,
}

/// `{"summary", "nodes"}` with one agent node per task. With `live_agents`, idle live agents also get a copy of a
/// task; None considers every registered agent. `include_research` admits agents marked `research_only`.
pub fn agent_dag_from_tasks(
    app: &Arc<App>,
    tasks: &[Value],
    live_agents: Option<&HashSet<String>>,
    include_research: bool,
) -> Value {
    todo!("port")
}

/// Ground, run and synthesise a DAG: an event stream when `turn.streaming`, else one chat completion as JSON.
/// Err is what Python raises before there is a response; `toolexec` reports it to the model.
pub fn respond_agent_dag<'a>(
    app: &'a Arc<App>,
    dag: Value,
    refined: Option<Value>,
    turn: SwarmTurn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move { todo!("port") })
}

/// `_SWARM_SYSTEM`: the planner's prompt with the agents known at start, listed in the prompt registry as `swarm`.
pub fn swarm_system(app: &Arc<App>) -> String {
    todo!("port")
}

/// The tasks (`target_agent`, `refined_text`, `title`) a request splits into, traced as the "plan" stage; empty when
/// planning is off, fails or the dispatch depth is used up. Without earlier messages `history` is empty.
pub fn plan_swarm<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    history: &'a [Value],
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}
