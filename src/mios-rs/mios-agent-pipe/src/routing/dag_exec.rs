// AI-hint: Runs a graph of agent and tool nodes level by level or saturated, with checkpoints, retries, deepening, deadlines and live events.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py, src/mios-rs/mios-agent-pipe/src/routing/dag_validate.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_plan.rs, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs
//! A result is `{success, summary, nodes_total, nodes_executed, node_results}`, plus `timed_out` (and `superseded` when
//! streaming) for a run that was stopped. Running a graph changes its nodes: `prompt` and `args` gain the facts found so
//! far, and `_grounding` the research added while deepening, which the synthesis reads afterwards.
use crate::{
    app::App,
    kernel::config::{env_set, toml_section},
    py,
};
use futures_util::{future::BoxFuture, Stream};
use serde_json::Value;
use std::{pin::Pin, sync::Arc};

/// RUN_TEMPLATE_ENABLE: MIOS_RUN_TEMPLATE, then `[run_template].enable`, on by default.
pub fn run_template_enable(app: &App) -> bool {
    let text = env_set(app, "MIOS_RUN_TEMPLATE").unwrap_or_else(|| {
        toml_section(app, "run_template")
            .get("enable")
            .map_or_else(|| "true".to_owned(), py::str)
    });
    matches!(text.trim().to_lowercase().as_str(), "1" | "true" | "yes")
}

/// Without a turn deadline, events or deepening; a node that fails is part of the result.
pub fn execute_dag<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// `execute_dag` under the turn deadline. There is no `request`: a client that leaves drops the handler, and dropping
/// this future stops every node.
pub fn execute_dag_bounded<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
    deepen_barrier: bool,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

pub enum DagItem {
    /// One server-sent event, ready to send.
    Event(String),
    /// Always the last item: the result, and the graph as the run left it.
    Result { result: Value, dag: Value },
}

pub type DagStream = Pin<Box<dyn Stream<Item = DagItem> + Send>>;

/// Dropping the stream stops the run. A new run for the same chat, except "" and "default", supersedes the one before it.
pub fn execute_dag_emitting(
    app: &Arc<App>,
    dag: Value,
    session_id: Option<String>,
    chat_id: String,
    model: String,
    deepen_barrier: bool,
) -> DagStream {
    todo!("port")
}
