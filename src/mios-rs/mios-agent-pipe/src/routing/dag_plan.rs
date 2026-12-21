// AI-hint: Reads the claims and their sources out of a research node's answer, whether it came as JSON or as prose.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_plan.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use serde_json::Value;

/// `{"claim", "source"}` objects with a non-empty claim; from JSON both keep the type the model gave them, and `source` may be null.
pub fn parse_research_claims(output: &str) -> Vec<Value> {
    todo!("port")
}
