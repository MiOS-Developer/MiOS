// AI-hint: Finds a stored run template whose intent matches a new request, by exact key or by word overlap.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/replay.py, src/mios-rs/mios-agent-pipe/src/routing/run_template.rs
use serde_json::Value;

/// Short hash of a request's significant words in any order; empty when it has none, which matches nothing.
pub fn intent_key(text: &str) -> String {
    todo!("port")
}

/// The best stored template or None, its score, and the reason for the log.
pub fn match_template<'a>(
    text: &str,
    templates: &'a [Value],
    threshold: f64,
) -> (Option<&'a Value>, f64, String) {
    todo!("port")
}
