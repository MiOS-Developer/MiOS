// AI-hint: Decides which saved KV slot files to delete, by age and then by total size.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/kvgc.py
use serde_json::Value;
use std::collections::HashSet;

pub struct GcPlan {
    /// Paths to delete.
    pub evict: Vec<String>,
    pub freed_bytes: i64,
}

/// `files` are `{path, mtime, size}`; a `ttl_s` or `max_bytes` of 0 turns that rule off, and paths in `protect` are never evicted.
pub fn plan_gc(
    files: &[Value],
    ttl_s: f64,
    max_bytes: i64,
    now: f64,
    protect: &HashSet<String>,
) -> GcPlan {
    todo!("port")
}
