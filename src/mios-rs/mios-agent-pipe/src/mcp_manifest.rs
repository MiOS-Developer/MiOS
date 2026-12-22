// AI-hint: Checks one tool entry advertised by a remote MCP server before it enters the inventory.
// AI-related: usr/lib/mios/agent-pipe/mios_mcp_manifest.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs
use serde_json::Value;

/// The tool's name, or None when the entry is malformed.
pub fn validate_tool_manifest(raw: &Value) -> Option<&str> {
    // Python's strip() also takes the four separator controls.
    let blank = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let name = raw.get("name")?.as_str()?;
    let optional = |key: &str, fits: fn(&Value) -> bool| {
        raw.get(key)
            .is_none_or(|value| value.is_null() || fits(value))
    };
    (!name.is_empty()
        && name.trim_matches(blank) == name
        && raw.get("inputSchema")?.is_object()
        && optional("description", Value::is_string)
        && optional("outputSchema", Value::is_object))
    .then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_well_formed_tool_is_kept_with_its_extras() {
        for raw in [
            json!({"name": "x", "inputSchema": {}, "outputSchema": {}, "annotations": {"a": 1}}),
            json!({"name": "x", "inputSchema": {}, "description": null, "outputSchema": null}),
        ] {
            assert_eq!(validate_tool_manifest(&raw), Some("x"), "{raw}");
        }
    }

    #[test]
    fn a_malformed_tool_is_rejected() {
        for raw in [
            json!(null),
            json!([]),
            json!("x"),
            json!({"inputSchema": {}}),
            json!({"name": "", "inputSchema": {}}),
            json!({"name": " x", "inputSchema": {}}),
            json!({"name": "x\u{1f}", "inputSchema": {}}),
            json!({"name": 5, "inputSchema": {}}),
            json!({"name": "x"}),
            json!({"name": "x", "inputSchema": null}),
            json!({"name": "x", "inputSchema": []}),
            json!({"name": "x", "inputSchema": {}, "outputSchema": "s"}),
            json!({"name": "x", "inputSchema": {}, "description": 7}),
        ] {
            assert_eq!(validate_tool_manifest(&raw), None, "{raw}");
        }
    }
}
