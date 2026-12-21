// AI-hint: Jensen-Shannon divergence between baseline and live label distributions, per named axis, for the drift alarm.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/drift_monitor.py, usr/share/doc/mios/manual/ch53-drift-monitoring.md
use serde_json::Value;

use crate::py;

/// Label shares that sum to 1, as an object in first-seen order; `{}` for no labels.
pub fn histogram(labels: &[String]) -> Value {
    todo!("port")
}

/// `{axes, max_divergence, max_axis, alerting, threshold}`. `baseline` and `live` map axis to
/// distribution, `live_counts` maps axis to its number of observations.
pub fn compare(
    baseline: &Value,
    live: &Value,
    threshold: f64,
    min_samples: i64,
    live_counts: &Value,
) -> Value {
    todo!("port")
}

/// Whether a `compare` report crossed its threshold; false for a malformed report.
pub fn is_alerting(report: &Value) -> bool {
    report.get("alerting").is_some_and(py::truthy)
}
