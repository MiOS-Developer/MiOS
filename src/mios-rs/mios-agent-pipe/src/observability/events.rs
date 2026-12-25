// AI-hint: The stored shapes of cost records and trace spans; field order is the JSON key order.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/events.py
use serde::Serialize;
use serde_json::{Map, Value};

/// One dispatch's estimated cost.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CostRecord {
    pub lane: String,
    pub energy_wh: f64,
    pub usd: f64,
    pub tokens: i64,
    pub elapsed_s: f64,
    pub remote: bool,
}

/// One recorded span.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceSpan {
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: String,
    pub name: String,
    pub status: String,
    pub error: String,
    pub ts: f64,
    pub duration_ms: f64,
    pub attrs: Map<String, Value>,
}

/// Python's `round(value, digits)`.
pub(super) fn round(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::round;

    #[test]
    fn halves_round_as_in_python() {
        for (value, digits, rounded) in [
            (0.125, 2, 0.12),
            (0.375, 2, 0.38),
            (2.0005, 3, 2.001),
            (2.675, 2, 2.67),
            (1e22, 3, 1e22),
        ] {
            assert_eq!(round(value, digits), rounded, "{value} to {digits}");
        }
    }
}
