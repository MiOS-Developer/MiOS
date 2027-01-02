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
                 WHERE session = {session}   AND ts > time::now() - 5m ORDER BY ts ASC;",
                session = dbwrite::session_literal(session)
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
            &format!(
                "{SELECT} WHERE session = {} ORDER BY ts DESC LIMIT 6;",
                dbwrite::session_literal(session)
            ),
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
    use crate::{
        ctx,
        dbwrite::db_fire_post,
        routing::{
            chat::{ReplayActive, ReplayQueue, ReplayToolQueue},
            dag_exec::execute_dag,
            dispatch_cmd::tests::app_with_every_field,
            secondary_loop::{v1_secondary_tool_loop, ToolLoop},
        },
    };
    use axum::http::{HeaderMap, StatusCode, Uri};
    use std::{sync::Mutex, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn cases(table: &Value) -> impl Iterator<Item = &Value> {
        table.as_array().unwrap().iter()
    }

    #[test]
    fn verdicts_prompts_and_votes_follow_what_is_given() {
        let unmet =
            json!({"hinted": ["write_file"], "reason": "plan_intended_write_action_none_invoked"});
        let hints = json!({"intent": " agent ", "hint_tools": ["write_file", "ls", "write_file"]});
        // Tool calls, refined request, satisfied, the rest of the verdict, summary.
        for case in cases(&json!([
            [[], {"intent": "chat"}, true, {"refine_intent": "chat", "reason": "chat_no_tools_expected"}, "chat ()"],
            [[], {"intended_outcome": "x".repeat(201)}, false,
                {"refine_intent": "", "intended_outcome": "x".repeat(200), "reason": "no_tools_seen"},
                format!("? ({})", "x".repeat(60))],
            [[{"tool": "ls", "success": true},
              {"tool": "write_file", "success": false, "exit_code": 2, "result_preview": "b".repeat(201)}],
                {"intent": "multi_task", "hint_tools": ["write_file"]}, false,
                {"refine_intent": "multi_task", "tools_checked": 2, "write_action_unmet": unmet, "failed_tools":
                    [{"tool": "write_file", "exit_code": 2, "stderr_preview": "b".repeat(200)}]}, "multi_task ()"],
            [[{"tool": "ls", "success": true}], hints, true, {"refine_intent": "agent", "tools_checked": 1,
                "all_succeeded": true, "write_action_unmet": unmet}, "agent ()"],
            [[{"tool": "write_file", "success": 1}], hints, true,
                {"refine_intent": "agent", "tools_checked": 1, "all_succeeded": true}, "agent ()"],
            [[{"tool": "open_app", "success": true, "exit_code": 0, "result_preview": ""}], {"intent": "agent"}, true,
                {"refine_intent": "agent", "tools_checked": 1, "all_succeeded": true}, "agent ()"],
            [[{"tool": "open_app", "success": false, "exit_code": 2, "result_preview": "boom"}], {"intent": "agent"},
                false, {"refine_intent": "agent", "tools_checked": 1, "failed_tools":
                    [{"tool": "open_app", "exit_code": 2, "stderr_preview": "boom"}]}, "agent ()"],
        ])) {
            let kind =
                ["user_query_unsatisfied", "user_query_satisfied"][usize::from(case[2] == true)];
            let mut expected =
                json!({"intended_outcome": "", "source": "mios-agent-pipe-inline", "kind": kind});
            let rest = case[3].as_object().unwrap().clone();
            expected.as_object_mut().unwrap().extend(rest);
            let calls = case[0].as_array().unwrap();
            let judged = judge_calls(calls, &case[1], |verb| verb == "write_file");
            let summary = format!("{kind}: {}", py::str(&case[4]));
            assert_eq!(judged, (expected, summary), "{case}");
        }

        // A failed read (null) differs from an empty one.
        for case in cases(&json!([
            [[], null], [[{"result": "text"}], null], [["refused"], null], [[{"result": null}], []], [[null], []],
            [[{"result": [1]}, {"result": [2]}], [2]],
        ])) {
            assert_eq!(json!(rows(Some(case[0].clone()))), case[1], "{case}");
        }
        assert_eq!(rows(None), None);

        // Node, result, plan, earlier fixes, prompt.
        for case in cases(&json!([
            [{"tool": "broken", "args": {"x": 1, "é": [true, null, "a b"]}},
             {"stderr": "", "error": "unknown verb", "exit_code": 2}, {"summary": "do a thing"},
             [{"summary": " a -> b "}, {"summary": null}, {"summary": "c -> d"}],
             "Plan summary: do a thing\nFailed step: tool=broken args={\"x\":1,\"\\u00e9\":[true,null,\"a b\"]}\n\
              Exit code: 2\nStderr/error: unknown verb\n\
              Prior fixes this session (reuse the pattern if it matches this failure):\n  - a -> b\n  - c -> d\n\
              /no_think"],
            [{"tool": "t", "args": {}}, {"stderr": "e".repeat(401), "error": "less said", "exit_code": null}, {}, [],
             format!("Plan summary: \nFailed step: tool=t args={{}}\nExit code: None\nStderr/error: {}\n/no_think",
                "e".repeat(400))],
            [{"tool": "t", "args": {"a": "x".repeat(400)}}, {}, {"summary": "p".repeat(201)}, [],
             format!("Plan summary: {}\nFailed step: tool=t args={{\"a\":\"{}\nExit code: ?\nStderr/error: (empty)\n/no_think",
                "p".repeat(200), "x".repeat(294))],
            [{}, {}, {}, [],
             "Plan summary: \nFailed step: tool=? args={}\nExit code: ?\nStderr/error: (empty)\n/no_think"],
        ])) {
            let prior = case[3].as_array().unwrap();
            let error = error_preview(&case[1]);
            let prompt = failure_prompt(&case[0], &case[1], &case[2], &error, prior);
            assert_eq!(prompt, case[4], "{case}");
        }

        for case in cases(&json!([
            [
                "<THINK>x\ny</think>\n```json\n{\"tool\": \"a\"}\n```\n",
                "{\"tool\": \"a\"}"
            ],
            ["{\"a\": \"```\"}", "{\"a\": \"```\"}"],
        ])) {
            assert_eq!(unwrapped(case[0].as_str().unwrap()), case[1], "{case}");
        }

        // A judge that says nothing abstains.
        for case in cases(&json!([
            [[{"message": {"content": " Yes."}}], true],
            [[{"message": {"content": "No"}}], false],
            [[{"message": {"content": "", "reasoning_content": "no, it is a punt"}}], false],
            [[{"message": {"content": " "}}], null],
            [[{"message": {"content": ["no"]}}], null],
            [[], null],
        ])) {
            assert_eq!(
                json!(said_yes(&json!({ "choices": case[0] }))),
                case[1],
                "{case}"
            );
        }
        for (examples, shown) in [
            ("", "a punt, refusal, 'I cannot', or 'where to look'"),
            ("a shrug", "a shrug"),
        ] {
            let system = format!(
                "Reply ONLY 'yes' or 'no'. Does the ANSWER substantively satisfy the QUERY with concrete \
                 specifics -- NOT {shown}?"
            );
            let body = judge_body("m", examples, &"é".repeat(401), &"a".repeat(2001));
            let asked = format!(
                "QUERY: {}\n\nANSWER:\n{} /no_think",
                "é".repeat(400),
                "a".repeat(2000)
            );
            let messages =
                json!([{"role": "system", "content": system}, {"role": "user", "content": asked}]);
            let expected = json!({"model": "m", "messages": messages, "temperature": 0.0, "max_tokens": 8, "stream": false});
            assert_eq!(body, expected, "the request, examples {examples:?}");
        }

        let lanes = json!([{"name": "a", "weight": 3}, {"weight": 0}, {"name": "a"}]);
        let said = [Some(true), None, Some(false)].into_iter();
        let votes = panel_votes(lanes.as_array().unwrap(), said, 0.1);
        let label = "lanes of one name vote once";
        assert_eq!(votes, [(Some(false), 3.0), (None, 0.1)], "{label}");
    }

    fn says(text: &str) -> Value {
        json!({"message": {"content": text}, "finish_reason": "stop"})
    }

    /// The model servers and the database.
    struct Outside {
        at: String,
        /// Who was asked, a model server's name or "sql", and what, with the credential a model server was shown.
        seen: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl Outside {
        /// `/NAME/v1` gives the choices of `replies[NAME]` in turn and then repeats the last, or 503 when there is
        /// none; `/sql` answers a statement that contains a key of `stored` with its rows.
        async fn new(replies: Value, stored: Value) -> Outside {
            let seen = Arc::<Mutex<Vec<(String, Value)>>>::default();
            let log = seen.clone();
            let answer = move |uri: Uri, headers: HeaderMap, body: String| async move {
                let name = uri.path().split('/').nth(1).unwrap().to_owned();
                if name == "sql" {
                    let rows = stored.as_object().unwrap().iter();
                    let rows = rows.clone().find(|(text, _)| body.contains(*text));
                    let rows = json!([{"result": rows.map_or(&json!([]), |(_, rows)| rows)}]);
                    log.lock().unwrap().push((name, body.into()));
                    return Ok::<_, StatusCode>(rows.to_string());
                }
                assert_eq!(uri.path(), format!("/{name}/v1/chat/completions"));
                let mut log = log.lock().unwrap();
                let asked = log.iter().filter(|(who, _)| *who == name).count();
                let choices = replies[&name].as_array();
                let choice = choices.and_then(|all| all.get(asked).or(all.last()));
                let mut body: Value = serde_json::from_str(&body).unwrap();
                if let Some(credential) = headers.get("authorization") {
                    body["authorization"] = credential.to_str().unwrap().into();
                }
                log.push((name, body));
                let choice = choice.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
                Ok(json!({ "choices": [choice] }).to_string())
            };
            let routes = axum::Router::new().fallback(answer);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, routes).await });
            Outside { at, seen }
        }

        /// An App whose refine lane is `one`, whose diagnoses come from `monitor`, and whose database is this one.
        fn app(&self, toml: &str, env: &[(&str, &str)]) -> Arc<App> {
            let [one, monitor] = ["one", "monitor"].map(|name| format!("{}/{name}/v1", self.at));
            let mut all = vec![
                ("MIOS_REFINE_ENDPOINT", &*one),
                ("MIOS_REFINE_MODEL", "m"),
                ("MIOS_REFINE_TIMEOUT_SECONDS", "5"),
                ("MIOS_DAEMON_ENDPOINT", &*monitor),
                ("MIOS_DAEMON_MODEL", "monitor-model"),
                ("MIOS_DB_URL", &*self.at),
                ("MIOS_PG_BACKEND", "none"),
                ("MIOS_PGVECTOR_ENABLE", "false"),
            ];
            all.extend(env);
            let ports = "[ports]\nagent_pipe = 8700\nllm_light = 8500\ncpu_node = 8530\n";
            let verbs = "[verbs]\n_defaults.section = \"Test\"\n\
                look = {cmd = \"look {path!}\", permission = \"read\"}\n\
                change = {cmd = \"change {path!}\", permission = \"write\"}\n";
            app_with_every_field(&format!("{ports}{verbs}{toml}"), &all)
        }

        /// What `name` was asked, in order.
        fn asked(&self, name: &str) -> Vec<Value> {
            let seen = self.seen.lock().unwrap();
            let asked = seen.iter().filter(|(who, _)| who == name);
            asked.map(|(_, what)| what.clone()).collect()
        }

        /// The statements sent to the database, once those under way have arrived.
        async fn statements(&self, app: &Arc<App>) -> Vec<String> {
            for _ in 0..500 {
                db_fire_post(app, "SELECT the_end".into());
                tokio::time::sleep(Duration::from_millis(10)).await;
                let all = self.asked("sql");
                let (end, all): (Vec<_>, Vec<_>) = all
                    .iter()
                    .map(py::str)
                    .partition(|sql| sql.contains("the_end"));
                if end.len() > 1 {
                    return all;
                }
            }
            panic!("the database was not asked")
        }
    }

    /// Whether one statement has all the texts that ` & ` separates in `texts`.
    fn wrote(statements: &[String], texts: &str) -> bool {
        let has_all = |sql: &String| texts.split(" & ").all(|text| sql.contains(text));
        statements.iter().any(has_all)
    }

    #[tokio::test]
    async fn judges_corrections_and_records_use_the_models_and_the_store() {
        // One judge decides, unless a panel with a quorum does; a lane without an answer abstains.
        // Panel on, weights of the lanes a, b and c, what each says, the answer judged, the verdict, more settings.
        for case in cases(&json!([
            [false, [], {"one": "yes"}, "", false],
            [false, [], {"one": "yes"}, " ", false],
            [false, [], {"one": "yes"}, "a", true],
            [false, [], {"one": "no"}, "a", false],
            [false, [], {}, "a", true],
            [false, [1, 1, 1], {"one": "no", "a": "yes", "b": "yes"}, "a", false],
            [true, [1, 1, 1], {"one": "yes", "a": "no", "b": "no", "c": "no"}, "a", false],
            [true, [1, 1, 1], {"one": "no", "a": "yes", "b": "yes", "c": "yes"}, "a", true],
            [true, [3, 0.5, 0.5], {"one": "no", "a": "yes", "b": "no", "c": "no"}, "a", true],
            [true, [1, 1, 1], {"one": "no", "a": "yes", "b": "yes"}, "a", true],
            [true, [1, 1, 1], {"one": "no", "a": "yes"}, "a", false],
            [true, [1, 1, 1], {"one": "no"}, "a", false],
            [true, [1], {"one": "no", "a": "yes"}, "a", false],
            [true, [1, 1, 3], {"one": "no", "a": "yes", "b": "yes"}, "a", true],
            [true, [1, 1, 3], {"one": "no", "a": "yes", "b": "yes", "c": "unreachable"}, "a", true],
            [true, [1, 1, 1], {"one": "yes", "a": "no", "b": "unreachable"}, "a", true],
            [true, [1, 1, 1], {"one": "no", "a": "yes", "b": "yes"}, "a", false, "min_lanes = 3"],
            [true, [1], {"one": "no", "a": "yes"}, "a", false, "min_lanes = 1"],
            [true, [1, 1, 1], {"one": "yes", "a": "yes", "b": "yes", "c": "no"}, "a", false, "threshold = 0.7"],
        ])) {
            let said = case[2].as_object().unwrap().iter();
            let replies = said.map(|(name, text)| (name.clone(), json!([says(&py::str(text))])));
            let outside = Outside::new(replies.collect(), json!({})).await;
            let mut toml = format!(
                "[consensus]\nenable = {}\n{}\n",
                case[0],
                py::str_or_empty(&case[5])
            );
            for (name, weight) in ["a", "b", "c"].iter().zip(cases(&case[1])) {
                let gone = case[2][name] == "unreachable";
                let at = if gone {
                    "http://127.0.0.1:1"
                } else {
                    &outside.at
                };
                let endpoint = format!("{at}/{name}/v1");
                let lane = json!({"name": name, "endpoint": endpoint, "weight": weight});
                let lane = toml::to_string(&lane).unwrap();
                toml.push_str(&format!("[[consensus.lanes]]\n{lane}"));
            }
            let app = outside.app(&toml, &[]);
            let answer = case[3].as_str().unwrap();
            assert_eq!(
                judge_answer_satisfied(&app, "q", answer).await,
                case[4],
                "{case}"
            );
            let polled = case[0] == true && case[1] != json!([1]);
            assert_eq!(outside.asked("a").len(), usize::from(polled), "{case}");
        }

        // A failed step is corrected or given up, and the session's record says which.
        let node = json!({"tool": "broken_verb", "args": {"x": 1}});
        let failed = json!({"stderr": "unknown verb", "exit_code": 2});
        let plan = json!({"summary": "do a thing"});
        let fix = json!({"tool": "open_app", "args": {"name": "x"}, "rationale": "swap verb"});
        // The reader of a model's JSON also lifts the arguments to the top.
        let step = json!({"tool": "open_app", "args": {"name": "x"}, "rationale": "swap verb", "name": "x"});
        // Refinement on, the session, the model's reply, the corrected step, the event.
        for case in cases(&json!([
            ["yes", "123", [says(&format!("```json\n{fix}\n```"))], step, "\"reflect_corrected\" & \"broken_verb -> open_app\""],
            ["yes", "123", [says(r#"{"tool": "", "args": {}, "rationale": "unfixable"}"#)], null,
                "\"reflect_unfixable\" & \"reflection declined: broken_verb\" & \"rationale\": \"unfixable\""],
            ["yes", "123", [says(r#"{"tool": "", "rationale": null}"#)], null, "\"reflect_unfixable\""],
            ["yes", "123", [says(&json!({"tool": "", "rationale": "r".repeat(201)}).to_string())], null,
                format!("\"reflect_unfixable\" & \"rationale\": \"{}\"", "r".repeat(200))],
            ["yes", null, [says(&fix.to_string())], step, "\"reflect_corrected\" & \"broken_verb -> open_app\""],
            ["yes", "123", [says(" ")], null, null],
            ["yes", "123", [], null, null],
            ["no", "123", [says(&fix.to_string())], null, null],
        ])) {
            let stored = json!({"SELECT summary": [{"summary": "a -> b"}]});
            let outside = Outside::new(json!({ "one": case[2] }), stored).await;
            let app = outside.app("", &[("MIOS_REFINE_ENABLE", case[0].as_str().unwrap())]);
            let host = outside.at.replace("http://", "");
            let keys = &app.part::<Config>().agent_auth_by_hostport;
            keys.lock().unwrap().insert(host, "Authorization: Bearer key".into());
            let session = case[1].as_str();
            let step = reflect_on_step_failure(&app, &node, &failed, &plan, session).await;
            assert_eq!(json!(step), case[3], "{case}");
            let asked = outside.asked("one");
            assert_eq!(asked.len(), usize::from(case[0] == "yes"), "{case}");
            for body in asked {
                let prompt = py::str(&body["messages"][1]["content"]);
                let messages = json!([{"role": "system", "content": REFLECT_SYSTEM}, {"role": "user", "content": prompt}]);
                let expected = json!({"model": "m", "messages": messages, "stream": false, "temperature": 0.0,
                    "max_tokens": 400, "response_format": {"type": "json_object"}, "authorization": "Bearer key"});
                assert_eq!(body, expected, "{case}");
                assert!(prompt.contains("do a thing\n"), "{case}: {prompt}");
                let recalled = prompt.contains("\n  - a -> b\n");
                assert_eq!(recalled, session.is_some(), "{case}: {prompt}");
            }
            let statements = outside.statements(&app).await;
            match case[4].as_str() {
                None => assert!(!wrote(&statements, "CREATE"), "{case}"),
                Some(event) => {
                    let event = format!("CREATE event & {event}");
                    assert!(wrote(&statements, &event), "{event} in {statements:?}");
                    let linked = wrote(&statements, &format!("{event} & session = 123"));
                    assert_eq!(linked, session.is_some(), "{case}: {statements:?}");
                }
            }
        }

        // A turn's verdict goes on record; without a session, a plan or a readable store there is none.
        for case in cases(&json!([
            [null, {"intent": "chat"}, [], null],
            ["123", null, [], null],
            ["123", {"intent": "chat"}, "no list", null],
            ["1 OR true", {"intent": "chat"}, [], "user_query_satisfied & severity = \"info\" & chat_no_tools_expected"],
            ["123", {"intent": "chat"}, [], "user_query_satisfied & severity = \"info\" & chat_no_tools_expected"],
            ["123", {"intent": "agent"}, [{"tool": "look", "success": false}],
                "user_query_unsatisfied & severity = \"warn\" & failed_tools"],
            ["123", {"intent": "agent", "hint_tools": ["change", "look"]}, [{"tool": "look", "success": true}],
                "user_query_satisfied & severity = \"info\" & {\"hinted\": [\"change\"]"],
        ])) {
            let outside = Outside::new(json!({}), json!({"FROM tool_call": case[2]})).await;
            let app = outside.app("", &[]);
            let verdict = inline_satisfaction_check(&app, case[0].as_str(), &case[1]).await;
            let statements = outside.statements(&app).await;
            assert_eq!(verdict.is_some(), case[3].is_string(), "{case}");
            assert_eq!(wrote(&statements, "CREATE"), case[3].is_string(), "{case}");
            if let Some(verdict) = verdict {
                let calls = case[2].as_array().unwrap();
                let (payload, _) = judge_calls(calls, &case[1], |verb| verb == "change");
                assert_eq!(
                    verdict,
                    json!({"kind": payload["kind"], "payload": payload}),
                    "{case}"
                );
                let event = format!("CREATE event & {}", py::str(&case[3]));
                assert!(wrote(&statements, &event), "{event} in {statements:?}");
                let linked = match case[0].as_str() {
                    Some("123") => "123",
                    _ => "\"1 OR true\"",
                };
                let read = format!("session = {linked} & ts > time::now() - 5m ORDER BY ts ASC;");
                assert!(wrote(&statements, &read), "{read} in {statements:?}");
            }
        }
        let stored = json!({"FROM event": [{"kind": "user_query_unsatisfied"}],
            "FROM tool_call": [{"tool": "a"}, {"tool": "b"}]});
        let outside = Outside::new(json!({}), stored.clone()).await;
        let app = outside.app("", &[]);
        let verdicts = recent_satisfaction_verdicts(&app, 3).await;
        assert_eq!(json!(verdicts), stored["FROM event"], "stored verdicts");
        let calls = recent_tool_history(&app, None).await;
        assert!(calls.is_empty(), "no session: {calls:?}");
        for session in ["123", "1 OR true"] {
            let calls = recent_tool_history(&app, Some(session)).await;
            let oldest_first = json!([{"tool": "b"}, {"tool": "a"}]);
            assert_eq!(json!(calls), oldest_first, "oldest call first");
            recent_reflections(&app, Some(session)).await;
        }
        let statements = outside.statements(&app).await;
        assert_eq!(statements.len(), 5, "{statements:?}");
        for read in [
            "FROM event & ORDER BY ts DESC LIMIT 3;",
            "session = \"1 OR true\" & ORDER BY ts DESC LIMIT 6;",
            "session = 123 & ORDER BY ts DESC LIMIT 4;",
            "session = \"1 OR true\" & ORDER BY ts DESC LIMIT 4;",
            "session = 123 & ORDER BY ts DESC LIMIT 6;",
        ] {
            assert!(wrote(&statements, read), "{read} in {statements:?}");
        }
        let dead = outside.app("", &[("MIOS_DB_URL", "http://127.0.0.1:1")]);
        let verdicts = recent_satisfaction_verdicts(&dead, 3).await;
        assert!(verdicts.is_empty(), "no database: {verdicts:?}");

        // A tool loop whose first call fails: corrected, tried again, diagnosed and recorded, without the write it may
        // not make. A reply that was cut off runs and records nothing.
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = tokio::net::UnixListener::bind(&socket).unwrap();
        let commands = Arc::<Mutex<Vec<String>>>::default();
        let log = commands.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                let code = i32::from(line.contains("missing"));
                log.lock().unwrap().push(line);
                let reply = json!({"stdout": "", "stderr": "", "exit_code": code}).to_string();
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let calls = |calls: &[(&str, &str)], finish: Value| {
            let calls = calls.iter().map(|(name, path)| {
                let args = json!({ "path": path }).to_string();
                json!({"id": path, "type": "function", "function": {"name": name, "arguments": args}})
            });
            json!({"message": {"tool_calls": calls.collect::<Vec<_>>()}, "finish_reason": finish})
        };
        let tools = [
            json!({"type": "function", "function": {"name": "look", "description": "Read a file"}}),
        ];
        let present = [("look", "present")];
        for (label, selected) in [
            (
                "a failure is repaired",
                vec![
                    calls(
                        &[("look", "missing"), ("change", "kept")],
                        json!("tool_calls"),
                    ),
                    calls(&present, json!("tool_calls")),
                    says("Read the file."),
                ],
            ),
            ("no finish reason", vec![calls(&present, Value::Null)]),
            ("cut off", vec![calls(&present, json!("length"))]),
        ] {
            commands.lock().unwrap().clear();
            let fix = json!({"tool": "look", "args": {"path": "present"}, "rationale": "use verified fixture"});
            let replies = json!({"selected": selected, "one": [says(&fix.to_string())],
                "monitor": [says("Retry the corrected path.")]});
            let outside = Outside::new(replies, json!({})).await;
            let env = [("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap())];
            let app = outside.app("[agent_pipe]\ntool_max_iters = 4\nreplan_max = 1\n", &env);
            let turn = ToolLoop {
                endpoint: &format!("{}/selected/v1", outside.at),
                model: "selected-model",
                headers: &[],
                messages: &[],
                tools: &tools,
                timeout: 10.0.into(),
                push: &|_| (),
                allow_write: false,
                tool_choice: None,
                session_id: Some("wire"),
                max_tokens: Some(json!(41)),
                action_steps: 0,
                on_delta: None,
                chat_template_kwargs: None,
                keep_thinking: false,
            };
            let end = v1_secondary_tool_loop(&app, turn).await.unwrap();
            let asked = outside.asked("selected");
            for body in &asked {
                let bound = json!([body["model"], body["max_tokens"], body["tools"]]);
                assert_eq!(bound, json!(["selected-model", 41, tools]), "{label}");
            }
            let statements = outside.statements(&app).await;
            let ran = commands.lock().unwrap().clone();
            if selected.len() == 1 {
                assert!(
                    end.backend_failed && end.answer.is_none() && end.messages.is_empty(),
                    "{label}"
                );
                assert_eq!(
                    (asked.len(), ran.len(), statements.len()),
                    (1, 0, 0),
                    "{label}: {ran:?} {statements:?}"
                );
                continue;
            }
            assert_eq!(end.answer.unwrap()["content"], "Read the file.", "{label}");
            assert_eq!((asked.len(), ran.len()), (4, 2), "{label}: {ran:?}");
            assert!(ran[0].contains("look missing"), "{ran:?}");
            assert!(ran[1].contains("look present"), "{ran:?}");
            let texts = py::dumps(&json!(end.messages));
            assert!(
                texts.contains("(skipped change: not a read-only tool)"),
                "{texts}"
            );
            assert!(texts.contains("SYSTEM REFLEXION"), "{texts}");
            let monitor = outside.asked("monitor");
            assert_eq!(monitor.len(), 1, "one diagnosis");
            assert_eq!(monitor[0]["model"], "monitor-model", "the diagnosis");
            let repair = outside.asked("one");
            assert_eq!(repair.len(), 1, "one correction");
            let prompt = py::str(&repair[0]["messages"][1]["content"]);
            assert!(
                prompt.contains(r#"tool=look args={"path":"missing"}"#),
                "{prompt}"
            );
            for row in [
                r#"FROM event WHERE kind = 'reflect_corrected' & session = wire "#,
                r#"CREATE event & "reflexion_retry" & session_id = "wire""#,
                r#"CREATE session & "wire:superstep_0" & "checkpoint" & "superstep_idx": 0 & "messages": [{"#,
                r#"CREATE session & "wire:superstep_1" & "checkpoint" & "superstep_idx": 1 & "messages": [{"#,
            ] {
                assert!(wrote(&statements, row), "{row} in {statements:?}");
            }
        }

        // A graph keeps a checkpoint of each round but never starts from one: every node runs.
        let kept = json!({"superstep_1": [{"meta": {"level_res": [{"success": true, "node_id": "t1", "output": "old"}]}}]});
        let outside = Outside::new(json!({}), kept).await;
        let toml = "[run_template]\nenable = false\n[dispatch]\nswarm_saturate = false\n";
        let app = outside.app(toml, &[]);
        let mut dag = json!({"nodes": [{"id": "t1", "tool": "look"}, {"id": "t2", "tool": "change", "deps": ["t1"]}]});
        let run = ctx::scope(async {
            ctx::set(ReplayActive(true));
            let outputs = ["first", "second"].map(|output| json!({"meta": { "output": output }}));
            ctx::set(ReplayToolQueue(ReplayQueue::new(outputs.to_vec())));
            execute_dag(&app, &mut dag, Some("graph")).await
        });
        let result = run.await;
        assert_eq!(result["success"], true, "the graph: {result}");
        let statements = outside.statements(&app).await;
        for (at, output) in ["first", "second"].into_iter().enumerate() {
            assert_eq!(result["node_results"][at]["output"], output, "{result}");
            let run = result["run_id"].as_str().unwrap();
            let key = format!("graph:{run}:superstep_{}", at + 1);
            let row =
                format!("CREATE session & \"{key}\" & \"checkpoint\" & \"level_res\" & {output}");
            assert!(wrote(&statements, &row), "{row} in {statements:?}");
        }
    }
}
