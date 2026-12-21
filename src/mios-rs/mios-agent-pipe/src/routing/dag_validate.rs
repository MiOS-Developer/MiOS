// AI-hint: Checks an agent task graph before it runs and gives a safe order for one with repeated ids, unknown dependencies or cycles.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_validate.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use serde_json::Value;

/// The Python DAGValidationVerdict.
#[derive(Clone, Debug, PartialEq)]
pub struct DagVerdict {
    pub is_valid: bool,
    /// "acyclic", "cycle_nodes", "dangling_deps" or "duplicate_ids".
    pub status: &'static str,
    /// The nodes in an order that can run; for an invalid graph, copies without the dependencies that cannot be met.
    pub remediation_order: Vec<Value>,
}

/// `dag` is the graph object or its list of nodes; entries without an id are ignored.
pub fn validate_dag(dag: &Value) -> DagVerdict {
    todo!("port")
}
