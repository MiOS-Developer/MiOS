// AI-hint: Checks an agent task graph before it runs and gives a safe order for one with repeated ids, unknown dependencies or cycles.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_validate.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use super::planner::node_deps;
use crate::py;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// The Python DAGValidationVerdict.
#[derive(Clone, Debug, PartialEq)]
pub struct DagVerdict {
    pub is_valid: bool,
    /// "acyclic", "cycle_nodes", "dangling_deps" or "duplicate_ids".
    pub status: &'static str,
    /// The nodes in an order that can run; for an invalid graph, copies without the dependencies that cannot be met.
    pub remediation_order: Vec<Value>,
}

/// The ids a node waits for, as text.
pub(super) fn dep_ids(node: &Value) -> Vec<String> {
    node_deps(node).iter().map(py::str).collect()
}

/// `dag` is the graph object or its list of nodes; entries without an id are ignored.
pub fn validate_dag(dag: &Value) -> DagVerdict {
    let entries = dag.get("nodes").unwrap_or(dag);
    let mut nodes: Vec<(String, &Value)> = Vec::new();
    let mut ids = HashSet::new();
    let mut repeated = false;
    for node in entries.as_array().into_iter().flatten() {
        let Some(id) = node.get("id").map(py::str) else {
            continue;
        };
        if ids.insert(id.clone()) {
            nodes.push((id, node));
        } else {
            repeated = true;
        }
    }

    let mut dangling = false;
    let mut waits_for_itself = false;
    let deps: Vec<BTreeSet<String>> = nodes
        .iter()
        .map(|(id, node)| {
            // As in Python, a self-reference written as a number does not count here; the run copes with it.
            waits_for_itself |= match node.get("deps") {
                Some(Value::Array(deps)) => deps.iter().any(|dep| dep.as_str() == Some(id)),
                Some(Value::String(deps)) => deps.contains(id.as_str()),
                Some(Value::Object(deps)) => deps.contains_key(id),
                _ => false,
            };
            let mut known = BTreeSet::new();
            for dep in dep_ids(node).into_iter().filter(|dep| dep != id) {
                if ids.contains(&dep) {
                    known.insert(dep);
                } else {
                    dangling = true;
                }
            }
            known
        })
        .collect();

    let order = topological(&nodes, &deps);
    let status = if repeated {
        "duplicate_ids"
    } else if dangling {
        "dangling_deps"
    } else if waits_for_itself || order.len() < nodes.len() {
        "cycle_nodes"
    } else {
        return DagVerdict {
            is_valid: true,
            status: "acyclic",
            remediation_order: order.into_iter().map(|at| nodes[at].1.clone()).collect(),
        };
    };
    DagVerdict {
        is_valid: false,
        status,
        remediation_order: linear(&nodes, &deps),
    }
}

/// Kahn's order as positions in `nodes`; nodes on a cycle, or behind one, are missing from it.
fn topological(nodes: &[(String, &Value)], deps: &[BTreeSet<String>]) -> Vec<usize> {
    let mut waiting: Vec<usize> = deps.iter().map(BTreeSet::len).collect();
    let mut followers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, deps) in deps.iter().enumerate() {
        for dep in deps {
            followers.entry(dep).or_default().push(at);
        }
    }
    let mut order: Vec<usize> = (0..nodes.len()).filter(|at| waiting[*at] == 0).collect();
    let mut next = 0;
    while let Some(&at) = order.get(next) {
        next += 1;
        for &follower in followers
            .get(nodes[at].0.as_str())
            .map_or(&[][..], Vec::as_slice)
        {
            waiting[follower] -= 1;
            if waiting[follower] == 0 {
                order.push(follower);
            }
        }
    }
    order
}

/// The nodes in the order they were given, each waiting only for ones before it.
fn linear(nodes: &[(String, &Value)], deps: &[BTreeSet<String>]) -> Vec<Value> {
    let mut before = HashSet::new();
    nodes
        .iter()
        .zip(deps)
        .map(|((id, node), deps)| {
            let mut node = (*node).clone();
            node["deps"] = deps
                .iter()
                .filter(|dep| before.contains(dep.as_str()))
                .cloned()
                .collect();
            before.insert(id.as_str());
            node
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdicts_and_safe_orders_match_the_python() {
        let cases = [
            (
                json!({"nodes": [{"id": "3", "deps": ["1", "2"]}, {"id": "1", "deps": []}, {"id": "2", "deps": ["1"]}]}),
                "acyclic",
                json!([{"id": "1", "deps": []}, {"id": "2", "deps": ["1"]}, {"id": "3", "deps": ["1", "2"]}]),
            ),
            (
                json!({"nodes": [{"id": "1", "deps": ["1"], "tool": "s"}]}),
                "cycle_nodes",
                json!([{"id": "1", "deps": [], "tool": "s"}]),
            ),
            (
                json!({"nodes": [{"id": 1, "deps": [1]}]}),
                "acyclic",
                json!([{"id": 1, "deps": [1]}]),
            ),
            (
                json!({"nodes": [{"id": "1", "deps": ["999"]}, {"id": "2", "deps": ["999", "1"]}]}),
                "dangling_deps",
                json!([{"id": "1", "deps": []}, {"id": "2", "deps": ["1"]}]),
            ),
            (
                json!({"nodes": [{"id": "1", "tool": "x"}, {"id": "1", "tool": "y"}, {"id": "2", "deps": ["1"]}]}),
                "duplicate_ids",
                json!([{"id": "1", "tool": "x", "deps": []}, {"id": "2", "deps": ["1"]}]),
            ),
            (
                json!({"nodes": [{"id": "1", "deps": ["2"]}, {"id": "2", "deps": ["1"]}]}),
                "cycle_nodes",
                json!([{"id": "1", "deps": []}, {"id": "2", "deps": ["1"]}]),
            ),
            (
                json!([{"id": "a", "deps": ["b"]}, {"id": "b", "deps": ["c"]}, {"id": "c", "deps": ["a"]}]),
                "cycle_nodes",
                json!([{"id": "a", "deps": []}, {"id": "b", "deps": []}, {"id": "c", "deps": ["a"]}]),
            ),
            (
                json!([{"id": "r"}, {"id": "a", "deps": ["b", "r"]}, {"id": "b", "deps": ["a"]}, "junk", {"tool": "no id"}]),
                "cycle_nodes",
                json!([{"id": "r", "deps": []}, {"id": "a", "deps": ["r"]}, {"id": "b", "deps": ["a"]}]),
            ),
            (
                json!({"nodes": [{"id": "A"}, {"id": "B", "deps": "A"}]}),
                "acyclic",
                json!([{"id": "A"}, {"id": "B", "deps": "A"}]),
            ),
            (
                json!([{"id": "A", "deps": {"B": "why"}}, {"id": "B"}]),
                "acyclic",
                json!([{"id": "B"}, {"id": "A", "deps": {"B": "why"}}]),
            ),
            (
                json!([{"id": "A", "deps": {"A": 1}}]),
                "cycle_nodes",
                json!([{"id": "A", "deps": []}]),
            ),
            (json!({}), "acyclic", json!([])),
        ];
        for (dag, status, order) in cases {
            let verdict = validate_dag(&dag);
            assert_eq!(
                (verdict.status, json!(verdict.remediation_order)),
                (status, order),
                "{dag}"
            );
            assert_eq!(verdict.is_valid, status == "acyclic", "{dag}");
        }
    }
}
