// AI-hint: Finds failing tools, slow tools and unreliable peers in recorded tool calls and peer reputation.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/selfimprove.py, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs
use crate::py;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default)]
struct Tally {
    calls: i64,
    failed: i64,
    latency_sum: f64,
    timed: i64,
}

/// A number, or a bool read as one.
fn number(value: &Value) -> Option<f64> {
    (value.is_number() || value.is_boolean())
        .then(|| py::float(value))
        .flatten()
}

fn tally(tool_calls: &Value) -> Result<BTreeMap<String, Tally>, String> {
    let rows = match tool_calls {
        Value::Array(rows) => rows.as_slice(),
        other if !py::truthy(other) => &[],
        _ => return Err("tool calls are not a list".into()),
    };
    let mut tools = BTreeMap::<String, Tally>::new();
    for row in rows.iter().filter(|row| row.is_object()) {
        let name = py::str_or_empty(&row["tool"]);
        let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("?");
        let tool = tools.entry(name.to_owned()).or_default();
        tool.calls += 1;
        let exit = &row["exit_code"];
        let failed = match &row["success"] {
            Value::Bool(ok) => !ok,
            Value::Null => !exit.is_null() && number(exit) != Some(0.0),
            _ => false,
        };
        tool.failed += i64::from(failed);
        if let Some(ms) = number(&row["latency_ms"]).filter(|ms| *ms >= 0.0) {
            tool.latency_sum += ms;
            tool.timed += 1;
        }
    }
    Ok(tools)
}

/// `{findings, tools_analyzed, samples}` for an array of `tool_call` rows and a `{peer: {score, ok, bad}}` snapshot (or null).
/// Values it cannot judge are an error, which the report shows as unavailable.
pub fn analyze(
    tool_calls: &Value,
    reputation: &Value,
    min_samples: i64,
    fail_threshold: f64,
    slow_ms: f64,
) -> Result<Value, String> {
    let tools = tally(tool_calls)?;
    let mut findings = Vec::new();
    for (name, tool) in &tools {
        let rate = tool.failed as f64 / tool.calls as f64;
        if tool.calls >= min_samples && rate >= fail_threshold {
            findings.push(json!({
                "kind": "failing_tool", "subject": name,
                "severity": if rate >= 0.6 { "high" } else { "medium" },
                "detail": format!("{}/{} calls failed ({:.0}%)", tool.failed, tool.calls, rate * 100.0),
                "suggestion": format!("inspect {name}: stderr patterns, preconditions, or routing"),
            }));
        }
        if tool.timed >= min_samples {
            if tool.timed == 0 {
                return Err(format!("no latency was recorded for {name}"));
            }
            let average = tool.latency_sum / tool.timed as f64;
            if average >= slow_ms {
                findings.push(json!({
                    "kind": "slow_tool", "subject": name, "severity": "low",
                    "detail": format!("avg latency {average:.0}ms over {} calls", tool.timed),
                    "suggestion": format!("consider a faster lane or a cache for {name}"),
                }));
            }
        }
    }
    let peers = match reputation {
        Value::Object(peers) => Some(peers),
        other if !py::truthy(other) => None,
        _ => return Err("peer reputation is not a table".into()),
    };
    for (peer, record) in peers.into_iter().flatten().filter(|(_, r)| r.is_object()) {
        let count = |key: &str| match record.get(key) {
            None => Ok(0),
            Some(value) => {
                py::int(value).ok_or_else(|| format!("peer {peer}: {key} is not a number"))
            }
        };
        let seen = count("ok")?.saturating_add(count("bad")?);
        if let Some(score) = number(&record["score"]).filter(|s| *s < 0.4 && seen >= 3) {
            findings.push(json!({
                "kind": "unreliable_peer", "subject": peer, "severity": "medium",
                "detail": format!("reputation {score:.2} over {seen} delegations"),
                "suggestion": format!("deprioritize or investigate peer {peer}"),
            }));
        }
    }
    findings.sort_by_key(|f| match f["severity"].as_str() {
        Some("high") => 0,
        Some("medium") => 1,
        _ => 2,
    });
    Ok(json!({
        "findings": findings,
        "tools_analyzed": tools.len(),
        "samples": tools.values().map(|t| t.calls).sum::<i64>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(tool: &str, n: usize, failed: usize, latency: i64) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"tool": tool, "success": i >= failed, "exit_code": i32::from(i < failed), "latency_ms": latency}))
            .collect()
    }

    const RANKED: &str = r#"{"findings": [{"kind": "failing_tool", "subject": "dead", "severity": "high", "detail": "9/10 calls failed (90%)", "suggestion": "inspect dead: stderr patterns, preconditions, or routing"}, {"kind": "failing_tool", "subject": "flaky", "severity": "high", "detail": "5/8 calls failed (62%)", "suggestion": "inspect flaky: stderr patterns, preconditions, or routing"}, {"kind": "failing_tool", "subject": "eighth", "severity": "medium", "detail": "3/8 calls failed (38%)", "suggestion": "inspect eighth: stderr patterns, preconditions, or routing"}, {"kind": "unreliable_peer", "subject": "bad", "severity": "medium", "detail": "reputation 0.20 over 10 delegations", "suggestion": "deprioritize or investigate peer bad"}, {"kind": "slow_tool", "subject": "slowpoke", "severity": "low", "detail": "avg latency 20000ms over 6 calls", "suggestion": "consider a faster lane or a cache for slowpoke"}], "tools_analyzed": 5, "samples": 34}"#;

    #[test]
    fn recorded_outcomes_become_findings() {
        let mixed = [
            calls("slowpoke", 6, 0, 20000),
            calls("flaky", 8, 5, 100),
            calls("dead", 10, 9, 100),
            calls("eighth", 8, 3, 100),
            calls("rare", 2, 2, 100),
        ]
        .concat();
        let peers = json!({"bad": {"score": 0.2, "ok": 1, "bad": "9"},
            "fresh": {"score": 0.1, "ok": 0, "bad": 0}, "new": {"score": 0.5, "ok": 0, "bad": 0}, "odd": 4});
        let row = |exit: Value| json!({"exit_code": exit, "latency_ms": -1});
        let no_verdict = json!([
            row(json!(null)),
            row(json!(0)),
            row(json!(false)),
            row(json!(2)),
            row(json!("0")),
            "not a row",
        ]);
        let none = Value::Null;
        let one = |findings: &str, tools, samples| {
            format!(
                r#"{{"findings": [{findings}], "tools_analyzed": {tools}, "samples": {samples}}}"#
            )
        };
        let failing = |tool: &str, severity: &str, detail: &str| {
            format!(
                r#"{{"kind": "failing_tool", "subject": "{tool}", "severity": "{severity}", "detail": "{detail}", "suggestion": "inspect {tool}: stderr patterns, preconditions, or routing"}}"#
            )
        };
        for (case, rows, peers, least, expected) in [
            (
                "ranked by severity",
                json!(mixed),
                &peers,
                5,
                Ok(RANKED.into()),
            ),
            (
                "half of the calls failed",
                json!(calls("flaky", 10, 5, 100)),
                &none,
                5,
                Ok(one(
                    &failing("flaky", "medium", "5/10 calls failed (50%)"),
                    1,
                    10,
                )),
            ),
            (
                "most calls failed",
                json!(calls("dead", 10, 8, 100)),
                &none,
                5,
                Ok(one(
                    &failing("dead", "high", "8/10 calls failed (80%)"),
                    1,
                    10,
                )),
            ),
            (
                "too few samples",
                json!(calls("rare", 2, 2, 100)),
                &none,
                5,
                Ok(one("", 1, 2)),
            ),
            (
                "a healthy tool",
                json!(calls("good", 20, 0, 50)),
                &json!({}),
                5,
                Ok(one("", 1, 20)),
            ),
            (
                "without a verdict the exit code decides",
                no_verdict,
                &none,
                5,
                Ok(one(&failing("?", "medium", "2/5 calls failed (40%)"), 1, 5)),
            ),
            (
                "calls that are no list",
                json!(3),
                &none,
                5,
                Err("tool calls are not a list"),
            ),
            (
                "a peer count that is no number",
                json!([]),
                &json!({"p": {"ok": null}}),
                5,
                Err("peer p: ok is not a number"),
            ),
            (
                "no latency at all",
                json!([{"tool": "t"}]),
                &none,
                0,
                Err("no latency was recorded for t"),
            ),
        ] {
            let got = analyze(&rows, peers, least, 0.3, 10000.0).map(|found| py::dumps(&found));
            assert_eq!(got, expected.map_err(String::from), "{case}");
        }
    }
}
