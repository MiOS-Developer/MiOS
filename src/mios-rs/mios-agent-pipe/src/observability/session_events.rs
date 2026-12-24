// AI-hint: Writes event rows tied to a session, and strips terminal control and text-direction characters from tool output.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py, src/mios-rs/mios-agent-pipe/src/observability/audit.rs
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::Value;

use super::audit;
use crate::{
    app::App,
    dbwrite::{db_create, db_fire_post, pg_mirror, Create},
    memory::pg,
};

/// Stamp an `event` row into the audit chain and write it in the background.
pub fn emit_session_event(app: &Arc<App>, fields: Value, session_id: Option<&str>) {
    let fields = audit::stamp(app, pg::redacted(app, "event", &fields));
    let mut row = fields.clone();
    if let Some(row) = row.as_object_mut() {
        row.insert("session_id".into(), session_id.into());
    }
    pg_mirror(app, "event", &row, None);
    let options = Create {
        now_fields: &["ts"],
        mirror: false,
        ..Create::default()
    };
    let sql = db_create(app, "event", &fields, options);
    db_fire_post(app, linked(sql, session_id));
}

/// The statement with the session set as its last field.
fn linked(sql: String, session_id: Option<&str>) -> String {
    match session_id.filter(|id| !id.is_empty()) {
        Some(id) => format!("{}, session = {id};", sql.trim_end().trim_end_matches(';')),
        None => sql,
    }
}

/// Untrusted tool output without ANSI sequences, bidi overrides and control characters other
/// than tab, newline and carriage return.
pub fn sanitize_tool_text(text: &str) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    ANSI.replace_all(text, "")
        .chars()
        .filter(|&c| {
            (c >= ' ' || matches!(c, '\t' | '\n' | '\r'))
                && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_removed_and_the_session_is_the_last_field() {
        for (text, clean) in [
            (
                "\x1b[31;1mred\x1b[0m\ta\u{202e}b\u{feff}\x07\n\x1b\u{feff}[2Jé\x7f\u{200d}",
                "red\tab\n[2Jé\x7f\u{200d}",
            ),
            ("", ""),
        ] {
            assert_eq!(sanitize_tool_text(text), clean, "{text:?}");
        }
        let sql = "CREATE event SET ts = time::now(); \n";
        let with = "CREATE event SET ts = time::now(), session = session:7;";
        for (session, expected) in [(Some("session:7"), with), (Some(""), sql), (None, sql)] {
            assert_eq!(linked(sql.to_owned(), session), expected, "{session:?}");
        }
    }
}
