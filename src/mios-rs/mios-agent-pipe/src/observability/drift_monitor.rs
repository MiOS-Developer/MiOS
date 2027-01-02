// AI-hint: Jensen-Shannon divergence between baseline and live label distributions, per named axis, for the drift alarm.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/drift_monitor.py, usr/share/doc/mios/manual/ch53-drift-monitoring.md
use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::py;

/// Label shares that sum to 1, as an object in first-seen order; `{}` for no labels.
pub fn histogram(labels: &[String]) -> Value {
    let mut counts: Vec<(&str, u64)> = Vec::new();
    for label in labels {
        match counts.iter_mut().find(|(seen, _)| seen == label) {
            Some((_, count)) => *count += 1,
            None => counts.push((label, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(label, count)| (label.to_owned(), json!(count as f64 / labels.len() as f64)))
        .collect()
}

/// The shares scaled to sum to 1, without those that are not finite positive numbers or zero;
/// empty when nothing is left.
fn normalize(dist: &Value) -> Vec<(&str, f64)> {
    let mut shares: Vec<(&str, f64)> = dist
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(label, share)| Some((label.as_str(), py::float(share)?)))
        .filter(|(_, share)| share.is_finite() && *share >= 0.0)
        .collect();
    let total: f64 = shares.iter().map(|(_, share)| share).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    for (_, share) in &mut shares {
        *share /= total;
    }
    shares
}

/// The divergence in bits: 0 for equal distributions, 1 for disjoint ones, 0 when either is empty.
fn jensen_shannon(p: &Value, q: &Value) -> f64 {
    let (p, q) = (normalize(p), normalize(q));
    if p.is_empty() || q.is_empty() {
        return 0.0;
    }
    // Half of KL(a || the average of a and b).
    let half = |a: &[(&str, f64)], b: &[(&str, f64)]| -> f64 {
        a.iter()
            .filter(|(_, share)| *share > 0.0)
            .map(|(label, share)| {
                let other = b.iter().find(|(name, _)| name == label);
                let mean = 0.5 * (share + other.map_or(0.0, |(_, share)| *share));
                0.5 * share * (share / mean).log2()
            })
            .sum()
    };
    // Rounding can leave the sum just outside the range.
    (half(&p, &q) + half(&q, &p)).clamp(0.0, 1.0)
}

/// `{axes, max_divergence, max_axis, alerting, threshold}`. `baseline` and `live` map axis to
/// distribution, `live_counts` maps axis to its number of observations. An axis that is missing on
/// one side or has fewer than `min_samples` observations is not compared.
pub fn compare(
    baseline: &Value,
    live: &Value,
    threshold: f64,
    min_samples: i64,
    live_counts: &Value,
) -> Value {
    let names: BTreeSet<&String> = [baseline, live]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .collect();
    let mut axes = Map::new();
    let (mut worst, mut worst_axis, mut alerting) = (0.0, "", false);
    for name in names {
        let (before, now) = (&baseline[name], &live[name]);
        let thin = py::int(&live_counts[name]).is_some_and(|count| count < min_samples);
        let compared = py::truthy(before) && py::truthy(now) && !thin;
        let divergence = if compared {
            jensen_shannon(before, now)
        } else {
            0.0
        };
        let alert = compared && divergence >= threshold;
        axes.insert(
            name.clone(),
            json!({"divergence": divergence, "alerting": alert, "compared": compared}),
        );
        if divergence > worst {
            (worst, worst_axis) = (divergence, name);
        }
        alerting |= alert;
    }
    json!({"axes": axes, "max_divergence": worst, "max_axis": worst_axis,
           "alerting": alerting, "threshold": threshold})
}

/// Whether a `compare` report crossed its threshold; false for a malformed report.
pub fn is_alerting(report: &Value) -> bool {
    report.get("alerting").is_some_and(py::truthy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_become_shares() {
        let shares = r#"{"yes":0.6666666666666666,"no":0.3333333333333333}"#;
        for (labels, shares) in [
            (&["yes", "no", "yes"][..], shares),
            (&["yes", "yes", "no", "no"], r#"{"yes":0.5,"no":0.5}"#),
            (&[], "{}"),
        ] {
            let owned: Vec<String> = labels.iter().map(|label| (*label).into()).collect();
            assert_eq!(histogram(&owned).to_string(), shares, "{labels:?}");
        }
    }

    #[test]
    fn only_axes_with_enough_on_both_sides_are_compared() {
        let before = json!({"a": {"x": 3, "y": 1}, "b": {"x": 1}, "c": {"x": 1}, "d": {"x": 1},
                            "e": {"x": "1", "y": -3}, "f": {"x": 3, "y": -1}});
        let live = json!({"a": {"x": 1, "y": 3}, "b": {"y": 1}, "c": {"y": 1},
                          "e": {"x": 2, "z": "nan"}, "f": {"x": 2}});
        let counts = json!({"a": 9, "b": 5, "c": 4});
        // Reaching the threshold is enough: "b" does at 1.
        for (threshold, a_alerts) in [(0.18, true), (1.0, false)] {
            let mut report = compare(&before, &live, threshold, 5, &counts);
            let a = report["axes"]["a"]["divergence"].take().as_f64().unwrap();
            assert!((a - 0.18872187554086717).abs() < 1e-12, "{threshold}: {a}");
            let skipped = json!({"divergence": 0.0, "alerting": false, "compared": false});
            let same = json!({"divergence": 0.0, "alerting": false, "compared": true});
            assert_eq!(
                report,
                json!({
                    "axes": {
                        "a": {"divergence": null, "alerting": a_alerts, "compared": true},
                        "b": {"divergence": 1.0, "alerting": true, "compared": true},
                        "c": skipped, "d": skipped, "e": same, "f": same,
                    },
                    "max_divergence": 1.0, "max_axis": "b", "alerting": true, "threshold": threshold,
                }),
                "threshold {threshold}"
            );
            assert!(is_alerting(&report), "threshold {threshold}");
        }
        #[rustfmt::skip]
        let pairs = [
            ("one way", json!({"yes": 0.7, "no": 0.3}), json!({"yes": 0.1, "no": 0.9}), 0.2958073480446818),
            ("the other way", json!({"yes": 0.1, "no": 0.9}), json!({"yes": 0.7, "no": 0.3}), 0.2958073480446818),
            ("a small shift", json!({"yes": 0.5, "no": 0.5}), json!({"yes": 0.6, "no": 0.4}), 0.007299156760473963),
            ("a large shift", json!({"yes": 0.5, "no": 0.5}), json!({"yes": 0.95, "no": 0.05}), 0.20534969973663775),
            ("no weight at all", json!({"a": 0}), json!({"a": 0}), 0.0),
            ("unusable weights", json!({"a": 1, "b": -5, "c": "junk"}), json!({"a": 1}), 0.0),
            ("counts against shares", json!({"a": 70, "b": 30}), json!({"a": 0.7, "b": 0.3}), 0.0),
        ];
        for (label, before, live, wanted) in pairs {
            let got = jensen_shannon(&before, &live);
            assert!((got - wanted).abs() < 1e-12, "{label}: {got}");
        }

        let usual = json!({"verdict": {"satisfied": 0.9, "unsatisfied": 0.1}});
        let flipped = json!({"verdict": {"satisfied": 0.1, "unsatisfied": 0.9}});
        for (label, live, threshold, worst, axis, alerting) in [
            ("no shift", &usual, 0.2, 0.0, "", false),
            (
                "a shift below the threshold",
                &flipped,
                0.99,
                0.5310044064107189,
                "verdict",
                false,
            ),
            (
                "the same shift above it",
                &flipped,
                0.2,
                0.5310044064107189,
                "verdict",
                true,
            ),
        ] {
            let report = compare(&usual, live, threshold, 0, &Value::Null);
            let got = report["max_divergence"].as_f64().unwrap();
            assert!((got - worst).abs() < 1e-12, "{label}: {got}");
            assert_eq!(report["max_axis"], axis, "{label}");
            assert_eq!(report["alerting"], alerting, "{label}");
            assert_eq!(is_alerting(&report), alerting, "{label}");
        }
        for quiet in [Value::Null, json!({}), json!({"alerting": false})] {
            assert!(!is_alerting(&quiet), "{quiet}");
        }
    }
}
