// AI-hint: Projects verbs, recipes and skills into one capability list filtered by permission ceiling, its skill graph, and MCP resource rows.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/capreg.py, src/mios-rs/mios-agent-pipe/src/federation/http_caps.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, usr/libexec/mios/mios-ai-capabilities-gen
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// The capabilities `ceiling` admits, as an array of `{name, kind, tier, description, ...}` sorted by kind and name.
/// Each catalog is `{name: spec}` or null; a malformed spec is an error. An unknown ceiling admits nothing.
pub fn build_capability_manifest(
    verbs: &Value,
    recipes: &Value,
    ceiling: &str,
    skills: &Value,
) -> Result<Value, String> {
    todo!("port")
}

/// `{total, by_kind, by_tier}` of a manifest from `build_capability_manifest`.
pub fn manifest_summary(manifest: &Value) -> Value {
    todo!("port")
}

/// `{name: spec}` of the JSON skills in a directory; empty when it cannot be read, unreadable files skipped.
pub fn load_skills_from_dir(app: &Arc<App>, skills_dir: &str) -> Value {
    todo!("port")
}

/// `{nodes, edges, cycles, dangling}`: which capabilities each skill invokes.
pub fn build_capability_dag(
    verbs: &Value,
    recipes: &Value,
    skills: &Value,
) -> Result<Value, String> {
    todo!("port")
}

/// The manifest of one mios.toml and the `skills` directory beside it, for the generator and its drift gate.
pub fn project_from_toml(app: &Arc<App>, toml_path: &str, ceiling: &str) -> Result<Value, String> {
    todo!("port")
}

/// One line per difference between two manifests; empty when they agree.
pub fn diff_capabilities(generated: &Value, committed: &Value) -> Vec<String> {
    todo!("port")
}

/// A `resources/list` row for a skill row `{name, description, status}`.
pub fn skill_to_mcp_resource(srow: &Value) -> Value {
    todo!("port")
}

pub fn recipe_to_mcp_resource(rname: &str, rcfg: &Value) -> Value {
    todo!("port")
}

pub fn verb_to_mcp_resource(vname: &str, vcfg: &Value) -> Value {
    todo!("port")
}
