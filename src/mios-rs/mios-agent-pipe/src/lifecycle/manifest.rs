// AI-hint: Projects the verb catalog into the committed tools manifest and the agent card into the served OASF agent manifest.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, usr/libexec/mios/mios-ai-manifest-gen
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// `{name: spec}` of the `[verbs.*]` entries that have a `section`; an unreadable or invalid file is an error.
pub fn load_verbs_from_toml(app: &Arc<App>, toml_path: &str) -> Result<Value, String> {
    todo!("port")
}

/// The committed tools manifest (version "v1") for a `{name: spec}` verb catalog, in a stable order.
pub fn project_verb_catalog(catalog: &Value) -> Value {
    todo!("port")
}

/// One line per difference between two tools manifests; empty when they agree.
pub fn diff_manifest(generated: &Value, committed: &Value) -> Vec<String> {
    todo!("port")
}

/// The OASF manifest as served (Python's `build_ai_manifest(...).served()`); an error when a field has the wrong type.
/// `cfg` is `[agntcy]`; the agent id and licence can be overridden by the environment.
#[allow(clippy::too_many_arguments)]
pub fn build_ai_manifest(
    app: &Arc<App>,
    card: &Value,
    verb_catalog: &Value,
    agent_count: usize,
    cfg: &Value,
    base: &str,
    mcp_port: i64,
    a2a_version: &str,
) -> Result<Value, String> {
    todo!("port")
}
