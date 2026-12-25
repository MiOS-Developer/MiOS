// AI-hint: Formats tool history and satisfaction verdicts as prompt text blocks.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/promptfmt.py
use crate::{argval::strip, py};
use serde_json::Value;
use std::fmt::Write;

/// `str(value or "")[:n]`
fn cut(value: &Value, n: usize) -> String {
    py::head(&py::str_or_empty(value), n).to_owned()
}

/// Empty when there are no rows.
pub fn format_satisfaction_block(rows: &[Value]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "Recent satisfaction verdicts from mios-daemon (MOST AUTHORITATIVE ground truth -- \
         daemon AND-folds raw signals across multiple sources):",
    );
    for row in rows {
        let (kind, payload) = (row["kind"].as_str(), &row["payload"]);
        let marker = match kind {
            Some("user_query_satisfied") => "\u{2713} satisfied",
            _ => "\u{2717} UNSATISFIED",
        };
        let _ = write!(text, "\n  {marker}: {}", cut(&row["summary"], 120));
        if kind == Some("user_query_unsatisfied") {
            if py::truthy(&payload["reason"]) {
                let _ = write!(text, "\n    reason: {}", py::str(&payload["reason"]));
            }
            for failed in payload["failed_tools"]
                .as_array()
                .into_iter()
                .flatten()
                .take(3)
            {
                let _ = write!(
                    text,
                    "\n    failed: {} exit={} err={}",
                    py::str(&failed["tool"]),
                    py::str(&failed["exit_code"]),
                    cut(&failed["stderr_preview"], 80)
                );
            }
        }
        let hinted = payload["write_action_unmet"]["hinted"].as_array();
        if let Some(hinted) = hinted.filter(|rows| !rows.is_empty()) {
            let actions: Vec<String> = hinted.iter().take(4).map(py::str).collect();
            let _ = write!(
                text,
                "\n    NOTE: the plan intended a side-effecting action ({}) but NO such action \
                 actually ran this turn -- do NOT claim it was done; state plainly that it was \
                 not performed.",
                actions.join(", ")
            );
        }
    }
    text
}

/// Empty when there are no rows.
pub fn format_tool_history(rows: &[Value]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut text = String::from("Tool history (chronological; CHECK THIS BEFORE WRITING):");
    for (i, row) in rows.iter().enumerate() {
        let tool = row.get("tool").map_or_else(|| "?".into(), py::str);
        let args = match &row["args"] {
            args if py::truthy(args) => py::dumps(args),
            _ => "{}".into(),
        };
        let outcome = match &row["success"] {
            ok if py::truthy(ok) => "ok".into(),
            Value::Bool(false) => format!("FAILED (exit={})", py::str(&row["exit_code"])),
            _ => "?".into(),
        };
        let args = py::head(&args, 120);
        let _ = write!(text, "\n  [{}] {tool}({args}) -> {outcome}", i + 1);
        let preview = cut(&row["result_preview"], 300);
        if !strip(&preview).is_empty() {
            let _ = write!(text, "\n      result: {preview}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_read_as_the_python_wrote_them() {
        const VERDICTS: &str = "Recent satisfaction verdicts from mios-daemon (MOST AUTHORITATIVE \
             ground truth -- daemon AND-folds raw signals across multiple sources):";
        const HISTORY: &str = "Tool history (chronological; CHECK THIS BEFORE WRITING):";
        let unmet = |actions: &str| {
            format!(
                "NOTE: the plan intended a side-effecting action ({actions}) but NO such action \
                 actually ran this turn -- do NOT claim it was done; state plainly that it was not \
                 performed."
            )
        };
        type Block = fn(&[Value]) -> String;
        let (verdicts, history): (Block, Block) = (format_satisfaction_block, format_tool_history);
        for (label, block, rows, expected) in [
            ("no verdicts", verdicts, json!([]), String::new()),
            ("no tools", history, json!([]), String::new()),
            (
                "good and bad verdicts",
                verdicts,
                json!([
                    {"kind": "user_query_satisfied", "summary": "all good"},
                    {"kind": "user_query_satisfied", "summary": "ok",
                        "payload": {"write_action_unmet": {"hinted": ["save_file"]}}},
                    {"kind": "user_query_unsatisfied", "summary": "missed", "payload": {
                        "reason": "no tool ran",
                        "failed_tools": [{"tool": "x", "exit_code": 1, "stderr_preview": "boom"}]}},
                ]),
                format!(
                    "{VERDICTS}\n  \u{2713} satisfied: all good\n  \u{2713} satisfied: ok\n    {}\n  \
                     \u{2717} UNSATISFIED: missed\n    reason: no tool ran\n    \
                     failed: x exit=1 err=boom",
                    unmet("save_file")
                ),
            ),
            (
                "long and empty verdicts",
                verdicts,
                json!([
                    {"kind": "user_query_satisfied", "summary": "\u{e9}".repeat(130), "payload":
                        {"write_action_unmet": {"hinted": ["save_file", "b", "c", "d", "e"]}}},
                    {"kind": "user_query_unsatisfied", "summary": null, "payload": {
                        "reason": "no tool ran", "failed_tools": [
                        {"tool": "x", "exit_code": 1, "stderr_preview": "boom"}, {"stderr_preview": null}, {"tool": "y"}, {"tool": "z"}]}},
                ]),
                format!(
                    "{VERDICTS}\n  \u{2713} satisfied: {}\n    {}\n  \u{2717} UNSATISFIED: \n    \
                     reason: no tool ran\n    failed: x exit=1 err=boom\n    failed: None exit=None err=\n    \
                     failed: y exit=None err=",
                    "\u{e9}".repeat(120),
                    unmet("save_file, b, c, d")
                ),
            ),
            (
                "tools that worked, failed and said nothing",
                history,
                json!([
                    {"tool": "read_file", "args": {"path": "\u{e9}", "n": 1.0}, "success": true,
                        "result_preview": "data"},
                    {"tool": "write_file", "args": {}, "success": false, "exit_code": 2},
                    {"success": false, "exit_code": 2, "result_preview": " \n"},
                    {"tool": "w", "args": {"q": "y".repeat(200)}, "success": null},
                ]),
                format!(
                    "{HISTORY}\n  \
                     [1] read_file({{\"path\": \"\\u00e9\", \"n\": 1.0}}) -> ok\n      result: data\n  \
                     [2] write_file({{}}) -> FAILED (exit=2)\n  [3] ?({{}}) -> FAILED (exit=2)\n  \
                     [4] w({{\"q\": \"{}) -> ?",
                    "y".repeat(113)
                ),
            ),
        ] {
            assert_eq!(block(rows.as_array().unwrap()), expected, "{label}");
        }
    }
}
