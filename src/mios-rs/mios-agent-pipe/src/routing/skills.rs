// AI-hint: Skills of the datastore: reads them, shows them as function tools, runs their steps with a record of each run, and writes finished answers down as episodic skill files.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/skills.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs, src/mios-rs/mios-agent-pipe/src/federation/http_caps.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The skill row with this name, whatever its status; None when it is missing or the database cannot be read.
pub fn skill_fetch<'a>(app: &'a Arc<App>, name: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Skill rows by name; `status` and `source` do not filter when "" or "all". Empty when the database cannot be read.
/// Python's defaults are "promoted", None and 200.
pub fn skill_list<'a>(
    app: &'a Arc<App>,
    status: &'a str,
    source: Option<&'a str>,
    limit: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Run a promoted skill. The result always has `success`, `skill`, `steps` and `failures`, and `error` for a skill
/// that could not run. `params` that is not an object counts as empty.
pub fn execute_skill<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    params: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// The strict function tool `mios_skill__<name>` for a skill row.
pub fn skill_to_openai_tool(row: &Value) -> Value {
    todo!("port")
}

/// Record an answer as an episodic skill file, unless this turn's facts are volatile. Failures are only logged.
pub fn write_skill_md_fire(
    app: &Arc<App>,
    query: &str,
    answer: &str,
    tool_history: &[Value],
    session_id: Option<&str>,
) {
    todo!("port")
}
