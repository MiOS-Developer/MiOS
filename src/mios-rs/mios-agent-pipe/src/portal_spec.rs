// AI-hint: The validated [portal.status] settings, the values a user tier may not move, and the display-text rules the Portal status view shares.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_spec.py, src/mios-rs/mios-agent-pipe/src/portal_status.rs, src/mios-rs/miosd/src/portal_spec.rs, usr/share/mios/mios.toml
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

pub const SPEC_SCHEMA: &str = "mios.status.spec.v1";

/// [portal.status] plus the relay budgets it reuses. The writer-only keys (`probe_timeout_s`,
/// `index_dir`) are validated by `cfg` but not kept.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusConfig {
    pub snapshot_dir: String,
    pub repo_root: String,
    pub goal_state: String,
    pub goal_docs: String,
    pub refresh_s: u64,
    pub cache_s: u64,
    pub stale_after_s: u64,
    pub task_rows: usize,
    pub agent_rows: usize,
    pub request_timeout_s: u64,
    pub max_state_bytes: u64,
    pub max_agents: usize,
}

/// What `pin` puts back over a merged configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct Pins {
    /// [units] as the vendor tier declares it; null when it declares none.
    pub units: Value,
    /// snapshot_dir, repo_root and index_dir as vendor and host set them; null where unset.
    pub status: serde_json::Map<String, Value>,
}

/// None (fail closed) when a key is missing or out of range, or a cadence relation breaks.
pub fn cfg(doc: &Value) -> Option<StatusConfig> {
    todo!("port")
}

/// The pins half of `_file_layers`. Reads the configuration files, so call it off the async threads.
pub fn pins(app: &Arc<App>) -> Pins {
    todo!("port")
}

/// A copy of `doc` with the pinned values in place.
pub fn pin(doc: &Value, pins: &Pins) -> Value {
    todo!("port")
}

/// Display text: control and bidi characters stripped, home paths folded to ~, at most `limit`
/// characters (the Python default is 160); empty for anything but a string.
pub fn text(value: &Value, limit: usize) -> String {
    todo!("port")
}

/// `text`, with None for empty.
pub fn opt(value: &Value, limit: usize) -> Option<String> {
    Some(text(value, limit)).filter(|t| !t.is_empty())
}

/// A non-empty relative path with no `..` part.
pub fn safe_rel(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('/') && !rel.split(['/', '\\']).any(|part| part == "..")
}
