// AI-hint: The publication window a news request asks for: its prompt and schema, the check of the model's dates, and today/yesterday/tomorrow.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/time_window.py
use serde_json::{json, Value};
use std::sync::LazyLock;

pub const REQUESTED_TIME_WINDOW_PROMPT: &str = r#"REQUESTED PUBLICATION WINDOW:
Emit requested_time_window=null only when the user has not specified a publication/news-freshness interval.
Otherwise emit {"start_date":"YYYY-MM-DD","end_date":"YYYY-MM-DD","timezone":"IANA zone or null"}.
Bounds are inclusive calendar dates. Resolve relative periods against CURRENT_DATE and CURRENT_TIMEZONE
from this request, including calendar-day, weekly and explicitly historical intervals; do not substitute
the operator's default month filter or the date of retrieved material. A request for the current day
has identical start/end dates equal to CURRENT_DATE. Keep historical bounds in their requested year.
Use the caller timezone unless the user explicitly requests a different one; null means the existing
caller/local timezone. If a requested interval cannot be resolved, emit an object with null unresolved
bounds rather than null for the entire field. Never invent missing bounds or a timezone.
These are publication/freshness bounds; an event date, article modification date or retrieval timestamp
does not establish publication date. This is intent classification, not verification that news occurred.
"#;

pub static REQUESTED_TIME_WINDOW_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": ["object", "null"],
        "additionalProperties": false,
        "description": "Requested publication freshness interval; null only when unspecified.",
        "properties": {
            "start_date": {"type": ["string", "null"]},
            "end_date": {"type": ["string", "null"]},
            "timezone": {"type": ["string", "null"]},
        },
        "required": ["start_date", "end_date", "timezone"],
    })
});

/// The checked `{start_date, end_date, timezone}` and an error text, which is empty when there is none.
/// `reference` is grounding's `temporal_reference`; a null `value` gives `(None, "")`.
pub fn validate_requested_time_window(value: &Value, reference: &Value) -> (Option<Value>, String) {
    todo!("port")
}

pub fn temporal_reference_prompt(reference: &Value) -> String {
    todo!("port")
}

/// Sets `requested_time_window` in `parsed`, and `_requested_time_window_error` when it is not usable.
pub fn refine_requested_time_window(parsed: &mut Value, reference: &Value, user_text: &str) {
    todo!("port")
}
