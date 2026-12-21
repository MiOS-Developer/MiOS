// AI-hint: Runs a named workflow file of typed steps, each an allowlisted command or a verb, in order or in parallel groups.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/conductor.py, usr/share/mios/conductor
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// `params` is the object the workflow template is rendered with (null counts as empty).
/// Failures are reported in the returned `{"success", "workflow", "results", "error"}` object.
pub fn execute_conductor_workflow<'a>(
    app: &'a Arc<App>,
    workflow_name: &'a str,
    params: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}
