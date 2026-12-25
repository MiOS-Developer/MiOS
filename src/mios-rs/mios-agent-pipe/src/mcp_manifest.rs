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
    fn only_a_well_formed_tool_is_kept() {
        for (raw, name) in [
            (
                json!({"name": "x", "inputSchema": {}, "outputSchema": {}, "annotations": {"a": 1}}),
                Some("x"),
            ),
            (
                json!({"name": "x", "inputSchema": {}, "description": null, "outputSchema": null}),
                Some("x"),
            ),
            (json!(null), None),
            (json!([]), None),
            (json!("x"), None),
            (json!({"inputSchema": {}}), None),
            (json!({"name": "", "inputSchema": {}}), None),
            (json!({"name": " x", "inputSchema": {}}), None),
            (json!({"name": "x\u{1f}", "inputSchema": {}}), None),
            (json!({"name": 5, "inputSchema": {}}), None),
            (json!({"name": "x"}), None),
            (json!({"name": "x", "inputSchema": null}), None),
            (json!({"name": "x", "inputSchema": []}), None),
            (
                json!({"name": "x", "inputSchema": {}, "outputSchema": "s"}),
                None,
            ),
            (
                json!({"name": "x", "inputSchema": {}, "description": 7}),
                None,
            ),
        ] {
            assert_eq!(validate_tool_manifest(&raw), name, "{raw}");
        }
    }
}
