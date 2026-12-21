// AI-hint: Decides whether a self-improvement proposal may be queued: its target must be improvable and unprotected, and its score must not regress.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/selfimprove_act.py, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs
use serde_json::Value;

/// Err holds the reason code. `improvable` and `protected` are the configured lists of target kinds; protected wins.
pub fn validate_proposal(
    proposal: &Value,
    improvable: &Value,
    protected: &Value,
) -> Result<(), &'static str> {
    todo!("port")
}

/// `{accept, reason, delta, target_kind, target_id}`, plus `detail` when `validate_proposal` refuses.
pub fn decide_proposal(
    proposal: &Value,
    baseline_score: f64,
    proposed_score: f64,
    improvable: &Value,
    protected: &Value,
    margin: f64,
    require_improvement: bool,
) -> Value {
    todo!("port")
}
