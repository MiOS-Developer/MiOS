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

    #[test]
    fn proposals_are_isolated_first_and_then_judged_by_their_gain() {
        let proposal = |kind: &str| json!({"target_kind": kind, "target_id": "t1", "change": "c", "rationale": "r"});
        let (may, never) = (json!(["alpha", " dup "]), json!(["guard", "dup"]));
        let padded = json!([" alpha "]);
        let (none, no_list, null) = (json!([]), json!(3), Value::Null);
        let barred = "target_protected_or_unimprovable";
        for (case, proposal, may, never, refusal) in [
            ("improvable", proposal(" alpha "), &may, &never, None),
            ("padded name", proposal("alpha"), &padded, &never, None),
            (
                "padded protected name",
                proposal("alpha"),
                &may,
                &padded,
                Some(barred),
            ),
            ("no protected list", proposal("alpha"), &may, &null, None),
            ("text", json!("text"), &may, &never, Some("not_a_proposal")),
            (
                "no kind",
                json!({"target_id": "z"}),
                &may,
                &never,
                Some("missing_target_kind"),
            ),
            (
                "blank kind",
                proposal(""),
                &may,
                &never,
                Some("missing_target_kind"),
            ),
            (
                "no id",
                json!({"target_kind": "alpha"}),
                &may,
                &never,
                Some("missing_target_id"),
            ),
            (
                "blank id",
                json!({"target_kind": "alpha", "target_id": " "}),
                &may,
                &never,
                Some("missing_target_id"),
            ),
            ("protected", proposal("guard"), &may, &never, Some(barred)),
            (
                "protected wins",
                proposal("dup"),
                &may,
                &never,
                Some(barred),
            ),
            ("unknown", proposal("other"), &may, &never, Some(barred)),
            (
                "nothing improvable",
                proposal("alpha"),
                &none,
                &never,
                Some(barred),
            ),
            (
                "unreadable protected list",
                proposal("alpha"),
                &may,
                &no_list,
                Some(barred),
            ),
        ] {
            let checked = validate_proposal(&proposal, may, never);
            assert_eq!(checked, refusal.map_or(Ok(()), Err), "{case}");
            // The best possible gain does not help a proposal that is refused.
            let verdict = decide_proposal(&proposal, 0.0, 1.0, may, never, 0.0, false);
            let expected = match refusal {
                None => json!([true, "accepted", null, 1.0]),
                Some(why) => json!([false, "isolation_rejected", why, null]),
            };
            let got = json!([
                verdict["accept"],
                verdict["reason"],
                verdict["detail"],
                verdict["delta"]
            ]);
            assert_eq!(got, expected, "{case}");
        }

        for (case, from, to, margin, must_gain, accept, delta) in [
            ("flat", 0.5, 0.5, 0.0, false, true, Some(0.0)),
            ("gain", 0.5, 0.75, 0.0, false, true, Some(0.25)),
            ("regression", 0.75, 0.5, 0.0, false, false, Some(-0.25)),
            ("within the margin", 0.50, 0.45, 0.1, false, true, None),
            (
                "the margin's sign is ignored",
                0.50,
                0.45,
                -0.1,
                false,
                true,
                None,
            ),
            ("beyond the margin", 0.50, 0.38, 0.1, false, false, None),
            (
                "no gain where one is required",
                0.5,
                0.5,
                0.0,
                true,
                false,
                Some(0.0),
            ),
            ("a required gain", 0.5, 0.6, 0.0, true, true, None),
            ("not a number", 0.5, f64::NAN, 1.0, false, false, None),
        ] {
            let verdict = decide_proposal(
                &proposal("alpha"),
                from,
                to,
                &may,
                &never,
                margin,
                must_gain,
            );
            let reason = if accept { "accepted" } else { "regression" };
            assert_eq!(
                (&verdict["accept"], &verdict["reason"]),
                (&json!(accept), &json!(reason)),
                "{case}"
            );
            if let Some(delta) = delta {
                assert_eq!(verdict["delta"], delta, "{case}");
            }
        }

        for (kind, expected) in [
            (
                "alpha",
                r#"{"accept": false, "reason": "regression", "delta": -0.25, "target_kind": "alpha", "target_id": "t1"}"#,
            ),
            (
                "guard",
                r#"{"accept": false, "reason": "isolation_rejected", "detail": "target_protected_or_unimprovable", "delta": null, "target_kind": "guard", "target_id": "t1"}"#,
            ),
        ] {
            let verdict = decide_proposal(&proposal(kind), 0.75, 0.5, &may, &never, 0.0, false);
            assert_eq!(py::dumps(&verdict), expected, "{kind}");
        }
    }
}
