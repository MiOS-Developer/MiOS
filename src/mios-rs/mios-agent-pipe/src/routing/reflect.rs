// AI-hint: Self-assessment of a turn: the satisfaction verdict from its tool results, the corrected call after a failed step, and the judge model (or judge panel) deciding whether an answer satisfies its query.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/reflect.py, src/mios-rs/mios-agent-pipe/src/routing/consensus.rs, usr/share/doc/mios/manual/ch52-multi-judge-consensus.md
use crate::{
    access::hitlflow::recent_reflections,
    app::App,
    db,
    dbwrite::{self, Create},
    http, info,
    kernel::{config::Config, httpclient},
    observability::session_events::emit_session_event,
    py,
    routing::{
        consensus::{resolve_weight, weighted_vote},
        jsonsalvage::loads_lenient,
        lanes_resolver::{inference_headers, pick_inference_backend},
        verbcatalog::VerbCatalog,
    },
    warning,
};
use futures_util::future::{join_all, BoxFuture};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
    time::Instant,
};

const REFINE_ENDPOINT_ENV: &[&str] = &["MIOS_REFINE_ENDPOINT"];
const REFINE_MODEL_ENV: &[&str] = &["MIOS_REFINE_MODEL"];

/// Judge the session's last five minutes of tool calls and record the verdict as an event.
/// Returns `{"kind", "payload"}`, or None without a session, a `refined` object or readable tool calls.
pub fn inline_satisfaction_check<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
    refined: &'a Value,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let session = session_id.filter(|id| !id.is_empty())?;
        if !refined.is_object() {
            return None;
        }
        let answer = db::read(
            app,
            &format!(
                "SELECT ts, tool, args, result_preview, success, exit_code, latency_ms FROM tool_call \
                 WHERE session = {session}   AND ts > time::now() - 5m ORDER BY ts ASC;"
            ),
            Some(
                "SELECT ts, tool, args, result_preview, success, exit_code, latency_ms FROM tool_call \
                 WHERE session_id = %(sid)s AND ts > now() - interval '5 minutes' ORDER BY ts ASC",
            ),
            &json!({ "sid": session }),
        )
        .await;
        let calls = rows(answer)?;
        let is_write = |verb: &str| {
            let permission = &app.part::<VerbCatalog>().verbs[verb]["permission"];
            py::str(permission).to_lowercase() == "write"
        };
        let (verdict, summary) = judge_calls(&calls, refined, is_write);
        let kind = verdict["kind"].clone();
        let severity = if kind == "user_query_satisfied" {
            "info"
        } else {
            "warn"
        };
        dbwrite::db_write(
            app,
            "event",
            &json!({
                "source": "mios-agent-pipe",
                "kind": kind,
                "severity": severity,
                "summary": summary,
                "payload": verdict,
            }),
            Create {
                now_fields: &["ts"],
                ..Create::default()
            },
        );
        Some(json!({ "kind": kind, "payload": verdict }))
    })
}

/// The event payload for these tool calls, and its one-line summary.
fn judge_calls(
    calls: &[Value],
    refined: &Value,
    is_write: impl Fn(&str) -> bool,
) -> (Value, String) {
    let intent = py::str_or_empty(&refined["intent"]).trim().to_owned();
    let intended = py::str_or_empty(&refined["intended_outcome"]);
    let intended = py::head(&intended, 200);
    let failed: Vec<Value> = calls
        .iter()
        .filter(|call| !py::truthy(&call["success"]))
        .map(|call| {
            json!({
                "tool": call["tool"],
                "exit_code": call["exit_code"],
                "stderr_preview": py::head(&py::str_or_empty(&call["result_preview"]), 200),
            })
        })
        .collect();
    let satisfied = failed.is_empty() && (!calls.is_empty() || intent == "chat");
    let kind = if satisfied {
        "user_query_satisfied"
    } else {
        "user_query_unsatisfied"
    };
    let mut verdict = json!({
        "refine_intent": intent,
        "intended_outcome": intended,
        "source": "mios-agent-pipe-inline",
        "kind": kind,
    });
    if calls.is_empty() {
        verdict["reason"] = if satisfied {
            "chat_no_tools_expected".into()
        } else {
            "no_tools_seen".into()
        };
    } else {
        verdict["tools_checked"] = calls.len().into();
        if satisfied {
            verdict["all_succeeded"] = true.into();
        } else {
            verdict["failed_tools"] = failed.into();
        }
    }
    if ["agent", "multi_task"].contains(&intent.as_str()) {
        let hinted: BTreeSet<String> = refined["hint_tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(py::str)
            .filter(|verb| is_write(verb))
            .collect();
        let mut done = calls.iter().filter(|call| py::truthy(&call["success"]));
        if !hinted.is_empty() && !done.any(|call| is_write(&py::str(&call["tool"]))) {
            verdict["write_action_unmet"] = json!({
                "hinted": hinted,
                "reason": "plan_intended_write_action_none_invoked",
            });
        }
    }
    let shown = if intent.is_empty() { "?" } else { &intent };
    let summary = format!("{kind}: {shown} ({})", py::head(intended, 60));
    (verdict, summary)
}

/// The refine model's corrected step, an object with a non-empty `tool` and usually `args` and `rationale`;
/// None when it has no fix, fails, or refinement is off.
pub fn reflect_on_step_failure<'a>(
    app: &'a Arc<App>,
    failed_node: &'a Value,
    failed_result: &'a Value,
    plan_context: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let config = app.part::<Config>();
        if !config.refine_enabled {
            return None;
        }
        let error = error_preview(failed_result);
        let prior = recent_reflections(app, session_id).await;
        let prompt = failure_prompt(failed_node, failed_result, plan_context, &error, &prior);
        let (endpoint, model) = pick_inference_backend(
            app,
            &config.refine_endpoint,
            &config.refine_model,
            REFINE_ENDPOINT_ENV,
            REFINE_MODEL_ENV,
            false,
        )
        .await
        .map_err(|why| warning!("reflect: no backend: {why}"))
        .ok()?;
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": REFLECT_SYSTEM},
                {"role": "user", "content": prompt},
            ],
            "stream": false,
            "temperature": 0.0,
            "max_tokens": 400,
            "response_format": {"type": "json_object"},
        });
        let started = Instant::now();
        let elapsed = || started.elapsed().as_secs_f64();
        let reply = async {
            let reply = complete(app, &endpoint, &body, config.refine_timeout_s as f64).await?;
            if reply.status == 200 {
                return reply.json().await.map(Some);
            }
            let status = reply.status;
            let text = reply.text().await?;
            let text = py::head(&text, 200);
            warning!("reflect: backend {status} in {:.1}s: {text}", elapsed());
            Ok(None)
        };
        let reply = reply
            .await
            .map_err(|why: http::Error| warning!("reflect: failed after {:.1}s: {why}", elapsed()))
            .ok()??;
        let took = elapsed();
        let content = reply["choices"][0]["message"]["content"].as_str();
        let content = content.unwrap_or_default().trim();
        if content.is_empty() {
            warning!("reflect: {took:.1}s empty_content");
            return None;
        }
        let corrected = loads_lenient(&unwrapped(content))?;

        let failed_tool = or_unknown(failed_node, "tool");
        let tool = py::str_or_empty(&corrected["tool"]).trim().to_owned();
        let elapsed_s: f64 = format!("{took:.1}").parse().unwrap_or(took);
        let mut payload = json!({
            "failed_node": failed_node,
            "failed_result_preview": error,
        });
        let (kind, severity, summary) = if tool.is_empty() {
            info!("reflect: {took:.1}s marked unfixable");
            let rationale = py::str_or_empty(&corrected["rationale"]);
            payload["rationale"] = py::head(&rationale, 200).into();
            let summary = format!("reflection declined: {failed_tool}");
            ("reflect_unfixable", "warn", summary)
        } else {
            info!("reflect: {took:.1}s corrected tool={failed_tool} -> {tool}");
            payload["corrected"] = corrected.clone();
            let summary = format!("{failed_tool} -> {tool}");
            ("reflect_corrected", "info", summary)
        };
        payload["elapsed_s"] = elapsed_s.into();
        let event = json!({
            "source": "mios-agent-pipe",
            "kind": kind,
            "severity": severity,
            "summary": summary,
            "payload": payload,
        });
        emit_session_event(app, event, session_id);
        (!tool.is_empty()).then_some(corrected)
    })
}

/// `str(node.get(key, "?"))`
fn or_unknown(node: &Value, key: &str) -> String {
    node.get(key).map_or_else(|| "?".into(), py::str)
}

/// The first of stderr, error and output that says anything.
fn error_preview(result: &Value) -> String {
    ["stderr", "error", "output"]
        .iter()
        .map(|key| py::str_or_empty(&result[*key]))
        .find(|text| !text.is_empty())
        .map_or_else(|| "(empty)".into(), |text| py::head(&text, 400).to_owned())
}

fn failure_prompt(
    node: &Value,
    result: &Value,
    plan: &Value,
    error: &str,
    prior: &[Value],
) -> String {
    let args = match &node["args"] {
        args if py::truthy(args) => py::json(args).compact(false, true),
        _ => "{}".into(),
    };
    let fixes: String = prior
        .iter()
        .map(|event| py::str_or_empty(&event["summary"]).trim().to_owned())
        .filter(|summary| !summary.is_empty())
        .map(|summary| format!("\n  - {summary}"))
        .collect();
    let fixes = if fixes.is_empty() {
        fixes
    } else {
        format!("\nPrior fixes this session (reuse the pattern if it matches this failure):{fixes}")
    };
    format!(
        "Plan summary: {}\nFailed step: tool={} args={}\nExit code: {}\nStderr/error: {error}{fixes}\n/no_think",
        py::head(&py::str_or_empty(&plan["summary"]), 200),
        or_unknown(node, "tool"),
        py::head(&args, 300),
        or_unknown(result, "exit_code"),
    )
}

/// A model's answer without its thinking and without a code fence around it.
fn unwrapped(content: &str) -> String {
    static NOISE: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"(?is)<think>.*?</think>\s*",
            r"^\s*```(?:json)?\s*\n?",
            r"\n?```\s*$",
        ]
        .map(|pattern| Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}")))
    });
    NOISE.iter().fold(content.to_owned(), |text, noise| {
        noise.replace_all(&text, "").into_owned()
    })
}

/// Post a chat completion with the destination's own credential.
async fn complete(
    app: &Arc<App>,
    endpoint: &str,
    body: &Value,
    timeout_s: f64,
) -> Result<http::Response, http::Error> {
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    // The body already set its content type.
    let auth = inference_headers(app, endpoint)
        .into_iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    let request = http::post(url, body).headers(auth).timeout(timeout_s);
    httpclient::post(app, request).await
}

/// The rows of the last statement of a `db::read`; None when the read failed or gave no list.
fn rows(answer: Option<Value>) -> Option<Vec<Value>> {
    let result = match answer?.as_array_mut()?.last_mut()? {
        Value::Object(last) => last.remove("result").unwrap_or_default(),
        last => last.take(),
    };
    match result {
        Value::Array(rows) => Some(rows),
        other => (!py::truthy(&other)).then(Vec::new),
    }
}

/// The latest satisfaction events of all sessions, newest first.
pub fn recent_satisfaction_verdicts<'a>(
    app: &'a Arc<App>,
    limit: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        const SELECT: &str = "SELECT ts, kind, summary, payload FROM event \
            WHERE kind = 'user_query_satisfied' OR kind = 'user_query_unsatisfied' ORDER BY ts DESC LIMIT";
        let answer = db::read(
            app,
            &format!("{SELECT} {limit};"),
            Some(&format!("{SELECT} %(lim)s")),
            &json!({ "lim": limit }),
        )
        .await;
        rows(answer).unwrap_or_default()
    })
}

/// The session's last six tool calls, oldest first.
pub fn recent_tool_history<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        const SELECT: &str =
            "SELECT ts, tool, args, success, result_preview, exit_code FROM tool_call";
        let Some(session) = session_id.filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        let answer = db::read(
            app,
            &format!("{SELECT} WHERE session = {session} ORDER BY ts DESC LIMIT 6;"),
            Some(&format!(
                "{SELECT} WHERE session_id = %(sid)s ORDER BY ts DESC LIMIT %(lim)s"
            )),
            &json!({ "sid": session, "lim": 6 }),
        )
        .await;
        let mut calls = rows(answer).unwrap_or_default();
        calls.reverse();
        calls
    })
}

/// Ask one judge. `lane` may name its own `endpoint` and `model`; the refine lane's stand in for either.
/// `Ok(None)` is an abstention: no answer, or an unusable one. Err when no backend could be chosen.
async fn judge_vote(
    app: &Arc<App>,
    query: &str,
    answer: &str,
    lane: &Value,
    timeout_s: f64,
) -> Result<Option<bool>, String> {
    let config = app.part::<Config>();
    let own = |key| Some(py::str_or_empty(&lane[key])).filter(|text| !text.is_empty());
    let (own_endpoint, own_model) = (own("endpoint"), own("model"));
    let endpoint = own_endpoint.as_deref().unwrap_or(&config.refine_endpoint);
    let endpoint = endpoint.trim_end_matches('/');
    if endpoint.is_empty() {
        return Ok(None);
    }
    let unless = |own: &Option<String>, names| if own.is_some() { &[][..] } else { names };
    let (endpoint, model) = pick_inference_backend(
        app,
        endpoint,
        own_model.as_deref().unwrap_or(&config.refine_model),
        unless(&own_endpoint, REFINE_ENDPOINT_ENV),
        unless(&own_model, REFINE_MODEL_ENV),
        own_model.is_some(),
    )
    .await?;
    let timeout_s = if timeout_s == 0.0 {
        config.refine_timeout_s as f64
    } else {
        timeout_s
    };
    let body = judge_body(&model, &config.judge_examples, query, answer);
    let reply = match complete(app, &endpoint, &body, timeout_s).await {
        Ok(reply) if reply.status == 200 => reply.json().await,
        _ => return Ok(None),
    };
    Ok(reply.ok().and_then(|reply| said_yes(&reply)))
}

fn judge_body(model: &str, examples: &str, query: &str, answer: &str) -> Value {
    let examples = if examples.is_empty() {
        "a punt, refusal, 'I cannot', or 'where to look'"
    } else {
        examples
    };
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": format!(
                "Reply ONLY 'yes' or 'no'. Does the ANSWER substantively satisfy the QUERY with concrete \
                 specifics -- NOT {examples}?"
            )},
            {"role": "user", "content": format!(
                "QUERY: {}\n\nANSWER:\n{} /no_think",
                py::head(query, 400),
                py::head(answer, 2000),
            )},
        ],
        "temperature": 0.0,
        "max_tokens": 8,
        "stream": false,
    })
}

/// Anything but a word starting with n is a yes; None when the judge said nothing.
fn said_yes(reply: &Value) -> Option<bool> {
    let message = &reply["choices"][0]["message"];
    let said = ["content", "reasoning_content"]
        .into_iter()
        .map(|key| &message[key])
        .find(|said| py::truthy(said))?;
    let said = said.as_str()?.trim().to_lowercase();
    (!said.is_empty()).then(|| !said.starts_with('n'))
}

/// The panel's decision; None when it is off, has too few lanes or no quorum.
async fn judge_panel(app: &Arc<App>, query: &str, answer: &str) -> Option<bool> {
    let config = app.part::<Config>();
    let lanes = &config.consensus_lanes;
    if !config.consensus_enabled || (lanes.len() as i64) < config.consensus_min_lanes.max(2) {
        return None;
    }
    let ask = |lane| judge_vote(app, query, answer, lane, config.consensus_timeout_s);
    let verdicts = join_all(lanes.iter().map(ask)).await;
    let verdicts = verdicts.into_iter().map(|vote| vote.unwrap_or(None));
    let votes = panel_votes(lanes, verdicts, config.consensus_weight_floor);
    weighted_vote(
        &votes,
        config.consensus_threshold,
        config.consensus_min_lanes,
    )
    .decision
}

/// One verdict and weight per lane name, in the order of the lanes. Lanes of one name count once, with the
/// last verdict and the last weight given.
fn panel_votes(
    lanes: &[Value],
    verdicts: impl Iterator<Item = Option<bool>>,
    floor: f64,
) -> Vec<(Option<bool>, f64)> {
    let mut named: Vec<(String, Option<bool>, Option<&Value>)> = Vec::new();
    for (i, (lane, verdict)) in lanes.iter().zip(verdicts).enumerate() {
        let name = match &lane["name"] {
            name if py::truthy(name) => py::str(name),
            _ => format!("lane{i}"),
        };
        let weight = lane.get("weight").filter(|weight| !weight.is_null());
        match named.iter_mut().find(|(have, ..)| *have == name) {
            Some(held) => (held.1, held.2) = (verdict, weight.or(held.2)),
            None => named.push((name, verdict, weight)),
        }
    }
    named
        .into_iter()
        .map(|(_, verdict, weight)| (verdict, resolve_weight(weight, floor)))
        .collect()
}

/// Whether `answer` substantively satisfies `query`: false for a blank answer, true when no judge can decide.
/// It is also false when no model backend can be chosen at all, so that a step keeps looking.
pub fn judge_answer_satisfied<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    answer: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        if answer.trim().is_empty() {
            return false;
        }
        if let Some(decision) = judge_panel(app, query, answer).await {
            return decision;
        }
        judge_vote(app, query, answer, &Value::Null, 0.0)
            .await
            .is_ok_and(|vote| vote.unwrap_or(true))
    })
}

/// The instructions of `reflect_on_step_failure`; the prompt registry holds them as "reflect".
pub const REFLECT_SYSTEM: &str = r#"You are MiOS-Agent's single-step reflection pass. A planner
emitted a multi-step plan; one step's dispatch FAILED. Read the
failed step + the captured error + the surrounding plan, and
emit ONE corrected step as JSON. Do NOT re-plan the whole
chain. Do NOT add commentary. Just the correction.

Output shape (EXACT):
{"tool": "<verb>", "args": {...}, "rationale": "<one line>"}

Rules:
- Keep the same node id if possible; downstream nodes may have
  #E<id> refs to it.
- If the failure was 'unknown verb', pick a different verb that
  does the same thing (open_app vs launch_app, etc.).
- If the failure was 'missing arg', add the arg.
- If the failure was 'tool returned exit 2 with stderr X', look
  at stderr for the actual cause + adjust args (a path that
  doesn't exist, a flag the tool doesn't accept, a query that
  needs quoting differently).
- If the failure looks irrecoverable from a single-step swap,
  emit {"tool":"","args":{},"rationale":"unfixable"} and
  the dispatcher will abort the chain.
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path, http::StatusCode, routing::post, Json, Router};

    /// `judge_calls` with one verb that writes.
    fn judged(calls: Value, refined: Value) -> (Value, String) {
        judge_calls(calls.as_array().unwrap(), &refined, |verb| {
            verb == "write_file"
        })
    }

    #[test]
    fn a_turn_is_judged_by_its_tool_calls() {
        let (verdict, summary) = judged(json!([]), json!({"intent": "chat"}));
        assert_eq!(
            verdict,
            json!({"refine_intent": "chat", "intended_outcome": "", "source": "mios-agent-pipe-inline",
                "kind": "user_query_satisfied", "reason": "chat_no_tools_expected"})
        );
        assert_eq!(summary, "user_query_satisfied: chat ()");

        let (verdict, summary) = judged(json!([]), json!({"intended_outcome": "x".repeat(201)}));
        assert_eq!(verdict["reason"], "no_tools_seen");
        assert_eq!(verdict["intended_outcome"], "x".repeat(200));
        let shown = "x".repeat(60);
        assert_eq!(summary, format!("user_query_unsatisfied: ? ({shown})"));

        let calls = json!([{"tool": "ls", "success": true},
            {"tool": "write_file", "success": false, "exit_code": 2, "result_preview": "b".repeat(201)}]);
        let refined = json!({"intent": "multi_task", "hint_tools": ["write_file"]});
        let (verdict, _) = judged(calls, refined);
        assert_eq!(
            verdict,
            json!({"refine_intent": "multi_task", "intended_outcome": "", "source": "mios-agent-pipe-inline",
                "kind": "user_query_unsatisfied", "tools_checked": 2,
                "failed_tools": [{"tool": "write_file", "exit_code": 2, "stderr_preview": "b".repeat(200)}],
                "write_action_unmet": {"hinted": ["write_file"], "reason": "plan_intended_write_action_none_invoked"}})
        );
    }

    #[test]
    fn a_planned_write_must_have_succeeded() {
        let refined =
            json!({"intent": " agent ", "hint_tools": ["write_file", "ls", "write_file"]});
        let (verdict, _) = judged(json!([{"tool": "ls", "success": true}]), refined.clone());
        assert_eq!(verdict["all_succeeded"], true);
        assert_eq!(
            verdict["write_action_unmet"]["hinted"],
            json!(["write_file"])
        );
        let (verdict, _) = judged(json!([{"tool": "write_file", "success": 1}]), refined);
        assert!(verdict.get("write_action_unmet").is_none());
    }

    #[test]
    fn a_failed_read_differs_from_an_empty_one() {
        assert_eq!(rows(None), None);
        assert_eq!(rows(Some(json!([]))), None);
        assert_eq!(rows(Some(json!([{"result": "text"}]))), None);
        assert_eq!(rows(Some(json!(["refused"]))), None);
        assert_eq!(rows(Some(json!([{"result": null}]))), Some(vec![]));
        assert_eq!(rows(Some(json!([null]))), Some(vec![]));
        let two = json!([{"result": [1]}, {"result": [2]}]);
        assert_eq!(rows(Some(two)), Some(vec![json!(2)]));
    }

    #[test]
    fn the_prompt_names_the_failure_and_earlier_fixes() {
        let node = json!({"tool": "broken", "args": {"x": 1, "é": [true, null, "a b"]}});
        let result = json!({"stderr": "", "error": "unknown verb", "exit_code": 2});
        let prior = [
            json!({"summary": " a -> b "}),
            json!({"summary": null}),
            json!({"summary": "c -> d"}),
        ];
        let error = error_preview(&result);
        let plan = json!({"summary": "do a thing"});
        assert_eq!(
            failure_prompt(&node, &result, &plan, &error, &prior),
            r#"Plan summary: do a thing
Failed step: tool=broken args={"x":1,"\u00e9":[true,null,"a b"]}
Exit code: 2
Stderr/error: unknown verb
Prior fixes this session (reuse the pattern if it matches this failure):
  - a -> b
  - c -> d
/no_think"#
        );
        let none = json!({});
        assert_eq!(
            failure_prompt(&none, &none, &none, &error_preview(&none), &[]),
            "Plan summary: \nFailed step: tool=? args={}\nExit code: ?\nStderr/error: (empty)\n/no_think"
        );
    }

    #[test]
    fn thinking_and_fences_are_removed() {
        let content = "<THINK>x\ny</think>\n```json\n{\"tool\": \"a\"}\n```\n";
        assert_eq!(unwrapped(content), "{\"tool\": \"a\"}");
        assert_eq!(unwrapped("{\"a\": \"```\"}"), "{\"a\": \"```\"}");
    }

    #[test]
    fn a_silent_judge_abstains() {
        let said = |message: Value| said_yes(&json!({"choices": [{ "message": message }]}));
        assert_eq!(said(json!({"content": " Yes."})), Some(true));
        assert_eq!(said(json!({"content": "No"})), Some(false));
        let thinks = json!({"content": "", "reasoning_content": "no, it is a punt"});
        assert_eq!(said(thinks), Some(false));
        assert_eq!(said(json!({"content": " "})), None);
        assert_eq!(said(json!({"content": ["no"]})), None);
        assert_eq!(said_yes(&json!({"choices": []})), None);
        let body = judge_body("m", "", &"é".repeat(401), "a");
        let user = body["messages"][1]["content"].as_str().unwrap();
        let query = "é".repeat(400);
        assert_eq!(user, format!("QUERY: {query}\n\nANSWER:\na /no_think"));
    }

    #[test]
    fn lanes_of_one_name_vote_once() {
        let lanes = [
            json!({"name": "a", "weight": 3}),
            json!({"weight": 0}),
            json!({"name": "a"}),
        ];
        let votes = panel_votes(&lanes, [Some(true), None, Some(false)].into_iter(), 0.1);
        assert_eq!(votes, [(Some(false), 3.0), (None, 0.1)]);
    }

    /// A model server: `/NAME/v1` answers what `says` has for NAME, and 503 for any other name.
    async fn server(says: &'static [(&'static str, &'static str)]) -> String {
        let answer = move |Path(name): Path<String>, Json(_): Json<Value>| async move {
            let (_, text) = says
                .iter()
                .find(|(have, _)| *have == name)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            let message = json!({ "message": {"content": text} });
            Ok::<_, StatusCode>(Json(json!({ "choices": [message] })))
        };
        let routes = Router::new().route("/{name}/v1/chat/completions", post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        format!("http://{address}")
    }

    /// The refine lane is the server's `one`; the panel is `lanes`, given as (name, weight).
    fn app(base: &str, enable: bool, lanes: &[(&str, f64)]) -> Arc<App> {
        let mut text = format!(
            "[ports]\nagent_pipe = 8700\nllm_light = 8500\n[consensus]\nenable = {enable}\n"
        );
        for (name, weight) in lanes {
            text.push_str(&format!(
                "[[consensus.lanes]]\nname = \"{name}\"\nendpoint = \"{base}/{name}/v1\"\nweight = {weight}\n"
            ));
        }
        let one = format!("{base}/one/v1");
        let env = [
            ("MIOS_REFINE_ENDPOINT", &*one),
            ("MIOS_REFINE_MODEL", "m"),
            ("MIOS_REFINE_TIMEOUT_SECONDS", "5"),
        ];
        App::for_test(&text, &env)
    }

    #[tokio::test]
    #[ignore = "needs lanes_resolver and httpclient, not ported yet"]
    async fn one_judge_decides_unless_it_cannot() {
        assert!(!judge_answer_satisfied(&app("http://127.0.0.1:1", false, &[]), "q", " ").await);
        for (says, expected) in [
            (&[("one", "yes")][..], true),
            (&[("one", "no")][..], false),
            (&[][..], true),
        ] {
            let app = app(&server(says).await, false, &[("a", 1.0), ("b", 1.0)]);
            assert_eq!(judge_answer_satisfied(&app, "q", "a").await, expected);
        }
    }

    #[tokio::test]
    #[ignore = "needs lanes_resolver and httpclient, not ported yet"]
    async fn a_panel_overrides_the_single_judge() {
        let even = &[("a", 1.0), ("b", 1.0), ("c", 1.0)][..];
        let heavy = &[("a", 3.0), ("b", 0.5), ("c", 0.5)][..];
        for (says, lanes, expected) in [
            (
                &[("one", "yes"), ("a", "no"), ("b", "no"), ("c", "no")][..],
                even,
                false,
            ),
            (
                &[("one", "no"), ("a", "yes"), ("b", "no"), ("c", "no")][..],
                heavy,
                true,
            ),
            // A lane that is down abstains.
            (&[("one", "no"), ("a", "yes"), ("b", "yes")][..], even, true),
            // No quorum, and too few lanes: the single judge.
            (&[("one", "no"), ("a", "yes")][..], even, false),
            (&[("one", "no"), ("a", "yes")][..], &even[..1], false),
        ] {
            let app = app(&server(says).await, true, lanes);
            assert_eq!(judge_answer_satisfied(&app, "q", "a").await, expected);
        }
    }

    #[tokio::test]
    #[ignore = "needs lanes_resolver, httpclient, jsonsalvage, hitlflow and session_events, not ported yet"]
    async fn a_failed_step_is_corrected_or_given_up() {
        let node = json!({"tool": "broken", "args": {"x": 1}});
        let failed = json!({"stderr": "unknown verb", "exit_code": 2});
        let fixed = "```json\n{\"tool\": \"open_app\", \"args\": {}}\n```";
        for (says, expected) in [
            (vec![("one", fixed)], Some(json!("open_app"))),
            (vec![("one", "{\"tool\": \"\", \"rationale\": null}")], None),
            (vec![("one", " ")], None),
            (vec![], None),
        ] {
            let app = app(&server(says.leak()).await, false, &[]);
            let step = reflect_on_step_failure(&app, &node, &failed, &Value::Null, None).await;
            assert_eq!(step.map(|step| step["tool"].clone()), expected);
        }
        let off = App::for_test(
            "[ports]\nagent_pipe = 8700\n",
            &[("MIOS_REFINE_ENABLE", "no")],
        );
        let step = reflect_on_step_failure(&off, &node, &failed, &Value::Null, None).await;
        assert_eq!(step, None);
    }
}
