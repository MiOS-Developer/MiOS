// AI-hint: Writes event rows tied to a session, and strips terminal control and text-direction characters from tool output.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py, src/mios-rs/mios-agent-pipe/src/observability/audit.rs
use std::sync::Arc;

use serde_json::Value;

use crate::app::App;

/// Stamp an `event` row into the audit chain and write it in the background.
pub fn emit_session_event(app: &Arc<App>, fields: Value, session_id: Option<&str>) {
    todo!("port")
}

/// Untrusted tool output without ANSI sequences, bidi overrides and control characters other
/// than tab, newline and carriage return.
pub fn sanitize_tool_text(text: &str) -> String {
    todo!("port")
}
