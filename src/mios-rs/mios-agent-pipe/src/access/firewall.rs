// AI-hint: Decides whether a tool call brings in untrusted content, and whether a session already holds some.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py, src/mios-rs/mios-agent-pipe/src/access/secset.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// False for allow-listed, internal and single-label hosts; a URL that cannot be parsed is external.
pub fn is_external_url(app: &Arc<App>, url: &str) -> bool {
    todo!("port")
}

/// Whether running `tool` itself introduces taint, and why ("" when it does not).
pub fn classify_verb_taint(app: &Arc<App>, tool: &str, args: Option<&Value>) -> (bool, String) {
    todo!("port")
}

/// Whether the session has a tainted tool call, and its first few as "tool:reason; ...".
pub fn session_is_tainted<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, (bool, String)> {
    Box::pin(async move { todo!("port") })
}
