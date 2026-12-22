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
        let verb = json!({"section": "Window / app launch", "desc": " launch ", "permission": "write",
            "tier": "core", "model_name": "launch_windows_app"});
        assert_eq!(
            to_a2a_skill("open_app", &verb, "verb"),
            json!({"id": "open_app", "name": "launch_windows_app", "description": "launch",
                "tags": ["verb", "window___app_launch", "perm:write", "tier:core"]})
        );
        let recipe = json!({"description": "df", "section": "recipe"});
        assert_eq!(
            to_a2a_skill("disk", &recipe, "recipe"),
            json!({"id": "mios_recipe__disk", "name": "disk", "description": "df", "tags": ["recipe"]})
        );
        assert_eq!(
            to_a2a_skill("s", &Value::Null, "skill")["id"],
            "mios_skill__s"
        );
        let long = to_a2a_skill("x", &json!({"desc": "é".repeat(999)}), "mcp");
        assert_eq!(py::len(long["description"].as_str().unwrap()), 500);
    }
}
