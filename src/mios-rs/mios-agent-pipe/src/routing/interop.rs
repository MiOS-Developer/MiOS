// AI-hint: Describes one verb, recipe, skill or MCP tool as an agent-to-agent skill entry.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/interop.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::py;
use serde_json::{json, Value};
use std::collections::HashSet;

/// `{"id", "name", "description", "tags"}`. `kind` is verb, recipe, skill or mcp; recipes and skills get an id prefix.
pub fn to_a2a_skill(name: &str, spec: &Value, kind: &str) -> Value {
    let text = |key: &str| py::str_or_empty(&spec[key]);
    let prefix = match kind {
        "recipe" => "mios_recipe__",
        "skill" => "mios_skill__",
        _ => "",
    };
    let described = Some(text("desc"))
        .filter(|desc| !desc.is_empty())
        .unwrap_or_else(|| text("description"));
    let display = text("model_name");
    let display = match display.trim() {
        "" => name,
        shown => shown,
    };
    let section = text("section")
        .trim()
        .to_lowercase()
        .replace([' ', '/'], "_");
    let mut tags = vec![kind.to_owned(), section];
    for (key, label) in [("permission", "perm"), ("tier", "tier")] {
        let value = text(key);
        if !value.trim().is_empty() {
            tags.push(format!("{label}:{}", value.trim()));
        }
    }
    let mut seen = HashSet::new();
    tags.retain(|tag| !tag.is_empty() && seen.insert(tag.clone()));
    json!({
        "id": format!("{prefix}{name}"),
        "name": display,
        "description": py::head(described.trim(), 500),
        "tags": tags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_become_skill_entries() {
        let verb = json!({"section": "Window / app launch", "desc": " launch an app ", "permission": "write",
            "tier": "core", "model_name": "launch_windows_app"});
        let rows = json!([
            ["verb", "open_app", verb, {"id": "open_app", "name": "launch_windows_app", "description": "launch an app",
                "tags": ["verb", "window___app_launch", "perm:write", "tier:core"]}],
            ["recipe", "disk_usage", {"description": "df", "section": "recipe"},
                {"id": "mios_recipe__disk_usage", "name": "disk_usage", "description": "df", "tags": ["recipe"]}],
            ["skill", "summarize", {"description": "x"},
                {"id": "mios_skill__summarize", "name": "summarize", "description": "x", "tags": ["skill"]}],
            ["verb", "v", {"permission": "read"},
                {"id": "v", "name": "v", "description": "", "tags": ["verb", "perm:read"]}],
            ["verb", "bare", {}, {"id": "bare", "name": "bare", "description": "", "tags": ["verb"]}],
            ["skill", "s", null, {"id": "mios_skill__s", "name": "s", "description": "", "tags": ["skill"]}],
            ["mcp", "x", {"desc": "é".repeat(999)},
                {"id": "x", "name": "x", "description": "é".repeat(500), "tags": ["mcp"]}],
        ]);
        for row in rows.as_array().unwrap() {
            let (kind, name) = (row[0].as_str().unwrap(), row[1].as_str().unwrap());
            assert_eq!(to_a2a_skill(name, &row[2], kind), row[3], "{kind} {name}");
        }
    }
}
