// AI-hint: Decides whether a self-improvement proposal may be queued: its target must be improvable and unprotected, and its score must not regress.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/selfimprove_act.py, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs
use crate::py;
use serde_json::{json, Value};
use std::collections::HashSet;

/// The configured names, or None when the setting is not a list.
fn names(list: &Value) -> Option<HashSet<String>> {
    match list {
        Value::Array(rows) => Some(rows.iter().map(|v| py::str(v).trim().to_owned()).collect()),
        other => (!py::truthy(other)).then(HashSet::new),
    }
}

/// Whether proposals may target `kind`; anything unlisted or unreadable is refused.
fn target_allowed(kind: &str, improvable: &Value, protected: &Value) -> bool {
    match (names(improvable), names(protected)) {
        (Some(improvable), Some(protected)) => {
            improvable.contains(kind) && !protected.contains(kind)
        }
        _ => false,
    }
}

fn field(proposal: &Value, key: &str) -> String {
    py::str_or_empty(&proposal[key]).trim().to_owned()
}

/// Err holds the reason code. `improvable` and `protected` are the configured lists of target kinds; protected wins.
pub fn validate_proposal(
    proposal: &Value,
    improvable: &Value,
    protected: &Value,
) -> Result<(), &'static str> {
    if !proposal.is_object() {
        return Err("not_a_proposal");
    }
    let kind = field(proposal, "target_kind");
    if kind.is_empty() {
        return Err("missing_target_kind");
    }
    if field(proposal, "target_id").is_empty() {
        return Err("missing_target_id");
    }
    if !target_allowed(&kind, improvable, protected) {
        return Err("target_protected_or_unimprovable");
    }
    Ok(())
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
    let kind = field(proposal, "target_kind");
    let id = field(proposal, "target_id");
    if let Err(why) = validate_proposal(proposal, improvable, protected) {
        return json!({"accept": false, "reason": "isolation_rejected", "detail": why,
            "delta": null, "target_kind": kind, "target_id": id});
    }
    let delta = proposed_score - baseline_score;
    let accept = delta >= -margin.abs() && (!require_improvement || delta > 0.0);
    json!({"accept": accept, "reason": if accept { "accepted" } else { "regression" },
        "delta": delta, "target_kind": kind, "target_id": id})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(kind: &str) -> Value {
        json!({"target_kind": kind, "target_id": "t1", "change": "c", "rationale": "r"})
    }

    #[test]
    fn only_improvable_unprotected_targets_pass() {
        let (may, never) = (json!(["alpha", " dup "]), json!(["guard", "dup"]));
        let check = |p: &Value| validate_proposal(p, &may, &never);
        assert_eq!(check(&proposal(" alpha ")), Ok(()));
        assert_eq!(check(&json!("text")), Err("not_a_proposal"));
        assert_eq!(
            check(&json!({"target_id": "z"})),
            Err("missing_target_kind")
        );
        assert_eq!(
            check(&json!({"target_kind": "alpha", "target_id": " "})),
            Err("missing_target_id")
        );
        for kind in ["guard", "dup", "other"] {
            assert_eq!(
                check(&proposal(kind)),
                Err("target_protected_or_unimprovable"),
                "{kind}"
            );
        }
        // Without a readable list nothing passes; without a protected list the improvable one decides.
        let alpha = proposal("alpha");
        assert!(validate_proposal(&alpha, &json!([]), &never).is_err());
        assert!(validate_proposal(&alpha, &may, &json!(3)).is_err());
        assert!(validate_proposal(&alpha, &may, &json!(null)).is_ok());
    }

    #[test]
    fn a_proposal_is_accepted_only_when_it_does_not_regress() {
        let decide = |from, to, margin, must_gain| {
            let v = decide_proposal(
                &proposal("alpha"),
                from,
                to,
                &json!(["alpha"]),
                &json!([]),
                margin,
                must_gain,
            );
            v["accept"].as_bool().unwrap()
        };
        assert!(decide(0.5, 0.5, 0.0, false));
        assert!(!decide(0.6, 0.4, 0.0, false));
        assert!(decide(0.50, 0.45, 0.1, false) && decide(0.50, 0.45, -0.1, false));
        assert!(!decide(0.50, 0.38, 0.1, false));
        assert!(!decide(0.5, 0.5, 0.0, true));
        assert!(decide(0.5, 0.6, 0.0, true));
        assert!(!decide(0.5, f64::NAN, 1.0, false));
    }

    #[test]
    fn verdicts_match_the_python() {
        let decide = |kind| {
            py::dumps(&decide_proposal(
                &proposal(kind),
                0.75,
                0.5,
                &json!(["alpha"]),
                &json!(["guard"]),
                0.0,
                false,
            ))
        };
        assert_eq!(
            decide("alpha"),
            r#"{"accept": false, "reason": "regression", "delta": -0.25, "target_kind": "alpha", "target_id": "t1"}"#
        );
        assert_eq!(
            decide("guard"),
            r#"{"accept": false, "reason": "isolation_rejected", "detail": "target_protected_or_unimprovable", "delta": null, "target_kind": "guard", "target_id": "t1"}"#
        );
    }
}
