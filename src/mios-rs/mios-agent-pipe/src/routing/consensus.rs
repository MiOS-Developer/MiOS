// AI-hint: The arithmetic of a judge panel: a lane's weight and the weighted vote with a quorum.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/consensus.py, src/mios-rs/mios-agent-pipe/src/routing/reflect.rs, usr/share/doc/mios/manual/ch52-multi-judge-consensus.md
use crate::py;
use serde_json::Value;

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

/// A lane's weight: `declared` as a number, 1.0 when absent or unusable, never below `floor`.
pub fn resolve_weight(declared: Option<&Value>, floor: f64) -> f64 {
    let weight = declared
        .and_then(py::float)
        .filter(|weight| weight.is_finite())
        .unwrap_or(1.0);
    if weight > floor {
        weight
    } else {
        floor
    }
}

/// Fold the lanes' verdicts and weights into one decision; a None verdict is an abstention.
/// The weights are summed in the order given, which can decide a vote that lands on the threshold.
pub fn weighted_vote(votes: &[(Option<bool>, f64)], threshold: f64, min_lanes: i64) -> Fold {
    let (mut live, mut total, mut yes) = (0, 0.0, 0.0);
    for (verdict, weight) in votes {
        let Some(verdict) = verdict else { continue };
        live += 1;
        if *weight > 0.0 {
            total += weight;
            if *verdict {
                yes += weight;
            }
        }
    }
    if total <= 0.0 {
        return Fold {
            decision: None,
            score: 0.0,
            live: 0,
            agreement: 0.0,
        };
    }
    let score = yes / total;
    let decision = score >= threshold;
    Fold {
        decision: (live as i64 >= min_lanes.max(1)).then_some(decision),
        score,
        live,
        agreement: if decision { score } else { 1.0 - score },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const YES: Option<bool> = Some(true);
    const NO: Option<bool> = Some(false);

    #[test]
    fn weights_fall_back_to_one_and_stop_at_the_floor() {
        for (declared, floor, expected) in [
            (None, 0.1, 1.0),
            (None, 0.25, 1.0),
            (Some(json!(0.8)), 0.1, 0.8),
            (Some(json!(0.3)), 0.1, 0.3),
            (Some(json!("2.5")), 0.1, 2.5),
            (Some(json!(0.0)), 0.25, 0.25),
            (Some(json!(-3)), 0.25, 0.25),
            (Some(json!("junk")), 0.1, 1.0),
            (Some(json!("nan")), 0.1, 1.0),
            (Some(json!("inf")), 0.1, 1.0),
            (Some(json!([1])), 0.1, 1.0),
        ] {
            let got = resolve_weight(declared.as_ref(), floor);
            assert_eq!(got, expected, "{declared:?} above {floor}");
        }
    }

    #[test]
    fn weight_decides_and_abstentions_do_not_count_as_no() {
        let (yes, no, out) = ((YES, 1.0), (NO, 1.0), (None, 1.0));
        let (a, b, c) = ((YES, 0.3), (NO, 0.1), (NO, 0.2));
        let heavy = (YES, 3.0);
        let two_thirds = 1.0 - 1.0 / 3.0;
        // The votes, threshold and least number of lanes; then the decision, score, live lanes and agreement.
        for (label, votes, threshold, min, decision, score, live, agreement) in [
            ("all yes", vec![yes, yes], 0.5, 2, YES, 1.0, 2, 1.0),
            ("all no", vec![no, no], 0.5, 2, NO, 0.0, 2, 1.0),
            ("even", vec![yes, no], 0.5, 2, YES, 0.5, 2, 0.5),
            ("even, raised", vec![yes, no], 0.51, 2, NO, 0.5, 2, 0.5),
            (
                "one heavy lane outvotes two light ones",
                vec![heavy, (NO, 0.5), (NO, 0.5)],
                0.5,
                2,
                YES,
                0.75,
                3,
                0.75,
            ),
            (
                "the same without weights",
                vec![yes, no, no],
                0.5,
                2,
                NO,
                1.0 / 3.0,
                3,
                two_thirds,
            ),
            (
                "a lane without weight",
                vec![heavy, (NO, 0.0), (NO, 0.5)],
                0.5,
                2,
                YES,
                3.0 / 3.5,
                3,
                3.0 / 3.5,
            ),
            (
                "one abstains",
                vec![yes, out, yes],
                0.5,
                2,
                YES,
                1.0,
                2,
                1.0,
            ),
            ("no quorum", vec![yes, out], 0.5, 2, None, 1.0, 1, 1.0),
            ("one is enough", vec![yes, out], 0.5, 1, YES, 1.0, 1, 1.0),
            (
                "three are needed",
                vec![yes, yes],
                0.5,
                3,
                None,
                1.0,
                2,
                1.0,
            ),
            ("all abstain", vec![out, out], 0.5, 2, None, 0.0, 0, 0.0),
        ] {
            let expected = Fold {
                decision,
                score,
                live,
                agreement,
            };
            assert_eq!(weighted_vote(&votes, threshold, min), expected, "{label}");
        }
        // The order of the lanes settles a tie, as in Python.
        for (votes, decision) in [([a, b, c], NO), ([a, c, b], YES)] {
            let fold = weighted_vote(&votes, 0.5, 2);
            assert_eq!(fold.decision, decision, "{votes:?}");
        }
    }
}
