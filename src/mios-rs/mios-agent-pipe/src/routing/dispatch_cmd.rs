// AI-hint: Turns a tool name and its arguments into the shell command line the launcher broker runs.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py, src/mios-rs/mios-agent-pipe/src/dispatch.rs, src/mios-rs/mios-agent-pipe/src/context/template.rs
use std::sync::Arc;

use serde_json::Value;

use crate::app::App;

/// The command line, or `Ok(None)` for an unknown tool or refused arguments; `Err` when an argument that must be a
/// number is not one. Container commands inside a script argument are rewritten in `args` itself.
pub fn build_dispatch_cmd(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
) -> Result<Option<String>, String> {
    todo!("port")
}
