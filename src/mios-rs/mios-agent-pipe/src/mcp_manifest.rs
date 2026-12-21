// AI-hint: Checks one tool entry advertised by a remote MCP server before it enters the inventory.
// AI-related: usr/lib/mios/agent-pipe/mios_mcp_manifest.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs
use serde_json::Value;

/// The tool's name, or None when the entry is malformed.
pub fn validate_tool_manifest(raw: &Value) -> Option<&str> {
    todo!("port")
}
