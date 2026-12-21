// AI-hint: Formats tool history and satisfaction verdicts as prompt text blocks.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/promptfmt.py
use serde_json::Value;

/// Empty when there are no rows.
pub fn format_satisfaction_block(rows: &[Value]) -> String {
    todo!("port")
}

/// Empty when there are no rows.
pub fn format_tool_history(rows: &[Value]) -> String {
    todo!("port")
}
