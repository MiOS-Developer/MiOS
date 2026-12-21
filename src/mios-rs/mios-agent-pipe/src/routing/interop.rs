// AI-hint: Describes one verb, recipe, skill or MCP tool as an agent-to-agent skill entry.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/interop.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use serde_json::Value;

/// `{"id", "name", "description", "tags"}`. `kind` is verb, recipe, skill or mcp; recipes and skills get an id prefix.
pub fn to_a2a_skill(name: &str, spec: &Value, kind: &str) -> Value {
    todo!("port")
}
