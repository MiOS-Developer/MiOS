// AI-hint: The arithmetic of a judge panel: per-lane weights and the weighted vote with a quorum.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/consensus.py, src/mios-rs/mios-agent-pipe/src/routing/reflect.rs, usr/share/doc/mios/manual/ch52-multi-judge-consensus.md
use serde_json::Value;
use std::collections::BTreeMap;

/// The result of `weighted_vote`.
#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    /// None without a quorum.
    pub decision: Option<bool>,
    /// The share of the live weight that voted yes.
    pub score: f64,
    /// Lanes that voted.
    pub live: usize,
    /// The share of the live weight on the winning side.
    pub agreement: f64,
}

/// Each lane's weight: `reliability` as a number, 1.0 when absent or unusable, never below `floor`.
pub fn resolve_weights(
    lanes: &[String],
    reliability: &BTreeMap<String, Value>,
    floor: f64,
) -> BTreeMap<String, f64> {
    todo!("port")
}

/// Fold the lanes' verdicts, None being an abstention, into one decision.
pub fn weighted_vote(
    verdicts: &BTreeMap<String, Option<bool>>,
    weights: &BTreeMap<String, f64>,
    threshold: f64,
    min_lanes: i64,
) -> Fold {
    todo!("port")
}
