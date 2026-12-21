// AI-hint: Stores each planned DAG as a run template and reads the newest ones back for replay.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/run_template.py, src/mios-rs/mios-agent-pipe/src/routing/replay.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// The newest `limit` templates (1 to 500); empty when capture is off or the read fails.
pub fn load_run_templates<'a>(app: &'a Arc<App>, limit: i64) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Store a DAG in the background; a failure never reaches the run.
pub fn capture_run_template(app: &Arc<App>, dag: &Value, session_id: Option<&str>) {
    todo!("port")
}
