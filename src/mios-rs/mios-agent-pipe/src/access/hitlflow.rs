// AI-hint: Asking a person before an action runs: the by-name approval gate, the stored proposals, the reply that approves one, and /v1/hitl.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/hitlflow.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use crate::{
    access::{
        hitl::{self, Gates, Verdict},
        policy::HitlApproved,
    },
    app::App,
    context::tokenize::usage_estimate,
    ctx, db,
    dbwrite::{db_create, db_fire_post, pg_mirror, session_literal, Create},
    dispatch::{approved_now, dispatch_mios_verb},
    http,
    kernel::{config::Config, httpclient},
    memory::pg::{rid_to_pg_id, row_age_seconds},
    observability::session_events::emit_session_event,
    py,
    routing::jsonsalvage::loads_lenient,
    server::settings::Settings,
};
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

/// Identity of a call for loop and repeat checks. Holds a NUL, so it cannot be stored in Postgres; see `pending_hash`.
pub fn action_hash(tool: &str, args: &Value) -> String {
    let args = if py::truthy(args) {
        py::json(args).compact(true, false)
    } else {
        "{}".into()
    };
    format!("{tool}\0{args}")
}

/// SHA-256 of `action_hash`: what `pending_action` stores and `policy::HitlApproved` carries.
pub fn pending_hash(tool: &str, args: &Value) -> String {
    let digest = Sha256::digest(action_hash(tool, args));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The rows of the first answer that has any, from what `db::read` gives.
fn rows(answer: Option<Value>) -> Vec<Value> {
    let Some(Value::Array(answers)) = answer else {
        return Vec::new();
    };
    let mut lists =
        answers
            .into_iter()
            .filter_map(|mut answer| match answer.get_mut("result")?.take() {
                Value::Array(rows) if !rows.is_empty() => Some(rows),
                _ => None,
            });
    lists.next().unwrap_or_default()
}

/// Whether this action was approved out of band; false when the store cannot answer.
pub fn hitl_is_approved<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
    action_hash: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let hash = py::dumps(&action_hash.into());
        let mut sql = format!(
            "SELECT id FROM pending_action WHERE action_hash = {hash} AND status = 'approved'"
        );
        let mut pg_sql = "SELECT id FROM pending_action WHERE action_hash = %(ah)s \
                          AND status = 'approved'"
            .to_string();
        let mut params = json!({"ah": action_hash});
        if let Some(session) = session_id.filter(|id| !id.is_empty()) {
            sql.push_str(&format!(" AND session = {}", session_literal(session)));
            pg_sql.push_str(" AND session_id = %(sid)s");
            params["sid"] = session.into();
        }
        sql.push_str(" LIMIT 1;");
        pg_sql.push_str(" LIMIT 1");
        !rows(db::read(app, &sql, Some(&pg_sql), &params).await).is_empty()
    })
}

/// Stores a proposal in the background.
pub fn hitl_record_pending(
    app: &Arc<App>,
    tool: &str,
    args: &Value,
    action_hash: &str,
    session_id: Option<&str>,
) {
    let mut row = json!({
        "tool": tool, "args": args, "action_hash": action_hash, "status": "pending",
    });
    let config = app.part::<Config>();
    if !config.pg_primary {
        let options = Create {
            now_fields: &["ts"],
            mirror: false,
            ..Create::default()
        };
        let mut sql = db_create(app, "pending_action", &row, options);
        if let Some(session) = session_id.filter(|id| !id.is_empty()) {
            sql.truncate(sql.trim_end().trim_end_matches(';').len());
            sql.push_str(&format!(", session = {};", session_literal(session)));
        }
        db_fire_post(app, sql);
    }
    row["session_id"] = session_id.into();
    pg_mirror(app, "pending_action", &row, None);
}

/// The `[hitl]` by-name gate: the blocked tool result, or None to proceed.
pub fn hitl_gate<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        if !hitl::requires_approval(tool, settings.hitl_enable, &settings.hitl_scope) {
            return None;
        }
        let mode = &settings.hitl_mode;
        let hash = pending_hash(tool, args);
        let approved = mode == "gate"
            && (approved_now(&hash) || hitl_is_approved(app, session_id, &hash).await);
        let verdict = hitl::decide(Gates {
            in_name_scope: true,
            hitl_enable: settings.hitl_enable,
            hitl_mode: mode,
            approved,
            ..Gates::default()
        });
        let blocked = verdict == Verdict::Block;
        let (outcome, severity) = if blocked {
            (Verdict::Block.as_str(), "high")
        } else {
            (Verdict::Proceed.as_str(), "info")
        };
        let event = json!({
            "source": "agent-pipe", "kind": "hitl_request", "severity": severity,
            "summary": format!("hitl {mode}: {tool} -> {outcome}"),
            "payload": {"tool": tool, "args": args, "mode": mode, "outcome": outcome,
                        "approved": approved},
        });
        emit_session_event(app, event, session_id);
        blocked.then(|| {
            hitl_record_pending(app, tool, args, &hash, session_id);
            hitl::block_result(tool, args, &hash)
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Reply {
    Approve,
    Reject,
    Unrelated,
}

const APPROVAL_JUDGE: &str =
    "The assistant PROPOSED an action and asked the user to approve it. Read the user's reply and \
     classify it PURELY by what it MEANS relative to that proposal -- never by matching specific \
     words. 'approve' = the reply AGREES to run the proposed action now. 'reject' = the reply \
     DECLINES or cancels it. 'unrelated' = the reply is a NEW request or a different question, not \
     an answer to the proposal. If the reply is ambiguous between approve and unrelated, choose \
     'unrelated' -- NEVER auto-run on ambiguity.";

/// What the user's message means for the proposal, by the planner model. Any failure is `Unrelated`, so nothing runs.
async fn classify_approval_reply(app: &Arc<App>, user_text: &str, proposal: &str) -> Reply {
    if user_text.trim().is_empty() {
        return Reply::Unrelated;
    }
    let config = app.part::<Config>();
    let asked = format!(
        "PROPOSED ACTION: {}\n\nUSER REPLY: {}",
        py::head(proposal, 400),
        py::head(user_text, 600)
    );
    let payload = json!({
        "model": config.router_model,
        "messages": [{"role": "system", "content": APPROVAL_JUDGE},
                     {"role": "user", "content": asked}],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "approval", "strict": true, "schema": {
                "type": "object",
                "properties": {"decision": {"type": "string",
                                            "enum": ["approve", "reject", "unrelated"]}},
                "required": ["decision"], "additionalProperties": false}}},
        "chat_template_kwargs": {"enable_thinking": false},
        "temperature": 0.0, "max_tokens": 20, "stream": false,
    });
    let url = format!("{}/v1/chat/completions", config.planner_endpoint);
    let request = http::post(url, &payload).timeout(config.planner_timeout_s as f64);
    // `http` waits the connect and the read limit together for the headers; a late yes must not count.
    let limit = Duration::from_secs(config.planner_timeout_s.max(0) as u64);
    let answer = match tokio::time::timeout(limit, httpclient::post(app, request)).await {
        Ok(Ok(reply)) if reply.status == 200 => reply.json().await.unwrap_or_default(),
        _ => Value::Null,
    };
    let content = answer["choices"][0]["message"]["content"].as_str();
    let decision = content
        .and_then(loads_lenient)
        .map(|said| said["decision"].clone());
    match decision.as_ref().and_then(Value::as_str) {
        Some("approve") => Reply::Approve,
        Some("reject") => Reply::Reject,
        _ => Reply::Unrelated,
    }
}

/// The chat's newest undecided proposal, unless it is older than the time to live.
async fn read_recent_pending(app: &Arc<App>, session: &str) -> Option<Value> {
    let sql = format!(
        "SELECT id, tool, args, action_hash, ts FROM pending_action \
         WHERE status = 'pending' AND session = {session} ORDER BY ts DESC LIMIT 1;",
        session = session_literal(session)
    );
    let pg_sql = "SELECT id, tool, args, action_hash, ts FROM pending_action \
                  WHERE status = 'pending' AND session_id = %(sid)s ORDER BY ts DESC LIMIT 1";
    let answer = db::read(app, &sql, Some(pg_sql), &json!({"sid": session})).await;
    // Only the first statement's answer counts, as in Python: over HTTP that is the one of `USE`, so nothing is offered.
    let row = answer?[0]["result"].get(0)?.clone();
    let ttl = app.part::<Settings>().ask_to_run_ttl_s;
    let expired = ttl > 0 && row_age_seconds(&row["ts"]).is_some_and(|age| age > ttl as f64);
    (!expired).then_some(row)
}

/// Decides a proposal so that it is not offered again.
async fn mark_pending_decided(app: &Arc<App>, id: &Value, status: &str) {
    let sql = format!(
        "UPDATE {} SET status = {}, decided_at = time::now();",
        py::str(id),
        py::dumps(&status.into())
    );
    let pg_sql = "UPDATE pending_action SET status = %(s)s, decided_at = now() WHERE id = %(id)s";
    let params = json!({"s": status, "id": rid_to_pg_id(id)});
    db::update(app, &sql, Some(pg_sql), &params).await;
}

fn ask_to_run_completion(app: &Arc<App>, chat_id: &str, model: &str, content: &str) -> Response {
    Json(json!({
        "id": chat_id, "object": "chat.completion", "created": py::now() as i64,
        "model": model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                     "finish_reason": "stop"}],
        "usage": usage_estimate(app, "", content), "mios_mode": "ask-to-run",
    }))
    .into_response()
}

/// Runs or drops the chat's pending proposal when `user_text` answers it; None lets the turn go on.
/// The reply is a JSON completion for a streaming caller too: `sse::deferred_chat_response` turns it into events.
pub fn maybe_run_pending_approval<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    session_id: Option<&'a str>,
    chat_id: &'a str,
    model: &'a str,
    _streaming: bool,
) -> BoxFuture<'a, Option<Response>> {
    Box::pin(async move {
        if !app.part::<Settings>().ask_to_run_enable {
            return None;
        }
        let session = session_id.filter(|id| !id.is_empty())?;
        let pending = read_recent_pending(app, session).await?;
        let args = match &pending["args"] {
            Value::String(text) => loads_lenient(text),
            args => Some(args.clone()).filter(Value::is_object),
        }
        .unwrap_or_else(|| json!({}));
        let tool = py::str_or_empty(&pending["tool"]);
        let hash = py::str_or_empty(&pending["action_hash"]);
        if tool.is_empty() || hash.is_empty() {
            return None;
        }
        let summary = format!("{tool}({})", py::head(&py::dumps(&args), 200));
        let said = match classify_approval_reply(app, user_text, &summary).await {
            Reply::Unrelated => return None,
            Reply::Reject => {
                mark_pending_decided(app, &pending["id"], "denied").await;
                crate::info!("ask-to-run: user DECLINED {tool}");
                format!("Okay — I won't run `{tool}`. Skipped.")
            }
            Reply::Approve => {
                ctx::set(HitlApproved(hash));
                crate::info!("ask-to-run: user APPROVED {tool} -> executing");
                let (app, id) = (app.clone(), pending["id"].clone());
                let (name, session) = (tool.clone(), session.to_string());
                // A task of its own: a client that leaves must not stop the approved action halfway, nor leave the
                // proposal open to run again. One who may no longer ask does stop it.
                let run = ctx::spawn_held(async move {
                    let result = dispatch_mios_verb(&app, &name, &args, Some(&session)).await;
                    mark_pending_decided(&app, &id, "approved").await;
                    result
                });
                let result = run
                    .await
                    .unwrap_or_else(|why| Some(Err(why.to_string())))
                    .unwrap_or_else(|| Err("the sign-in ended".into()))
                    .unwrap_or_else(|why| json!({"success": false, "stderr": why}));
                let mut output = py::str_or_empty(&result["output"]);
                if output.is_empty() {
                    output = py::str_or_empty(&result["stderr"]);
                }
                let output = output.trim();
                if py::truthy(&result["success"]) {
                    format!("✅ Ran `{tool}`.\n\n{}", py::head(output, 3000))
                } else {
                    format!(
                        "⚠️ I tried to run `{tool}` but it did not succeed:\n\n{}",
                        py::head(output, 1500)
                    )
                }
            }
        };
        Some(ask_to_run_completion(app, chat_id, model, &said))
    })
}

/// The session's last four `reflect_corrected` events (`summary`, `ts`), newest first.
pub fn recent_reflections<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        let Some(session) = session_id.filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        let sql = format!(
            "SELECT summary, ts FROM event WHERE kind = 'reflect_corrected' \
             AND session = {session} ORDER BY ts DESC LIMIT 4;",
            session = session_literal(session)
        );
        let pg_sql = "SELECT summary, ts FROM event WHERE kind = 'reflect_corrected' \
                      AND session_id = %(sid)s ORDER BY ts DESC LIMIT 4";
        rows(db::read(app, &sql, Some(pg_sql), &json!({"sid": session})).await)
    })
}

/// GET /v1/hitl/pending and POST /v1/hitl/approve
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/v1/hitl/pending", get(hitl_pending))
        .route("/v1/hitl/approve", post(hitl_approve))
}

/// `isoformat` of a time that a row holds in UTC, in a zone so many seconds east; None when it is no such time.
fn isoformat(ts: &str, zone: i64) -> Option<String> {
    let at = chrono::DateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S%.f%:z").ok()?;
    let zoned = chrono::TimeDelta::try_seconds(zone)?;
    let at = at.naive_utc().checked_add_signed(zoned)?;
    let time = at.format("%Y-%m-%dT%H:%M:%S%.6f").to_string();
    let time = time.trim_end_matches(".000000");
    let (sign, zone) = (if zone < 0 { '-' } else { '+' }, zone.abs());
    let (hours, minutes, seconds) = (zone / 3600, zone / 60 % 60, zone % 60);
    let mut text = format!("{time}{sign}{hours:02}:{minutes:02}");
    if seconds > 0 {
        text += &format!(":{seconds:02}");
    }
    Some(text)
}

async fn hitl_pending(State(app): State<Arc<App>>) -> Json<Value> {
    let sql = |more: &str| {
        format!(
            "SELECT id, tool, args, action_hash, status, ts{more} FROM pending_action \
             WHERE status = 'pending' ORDER BY ts DESC LIMIT 100"
        )
    };
    // The driver gives every time in UTC; Python's gives it in the time zone of the database.
    let zoned = sql(", extract(timezone FROM ts)::int AS zone");
    let mut pending = rows(db::read(&app, &(sql("") + ";"), Some(&zoned), &Value::Null).await);
    for row in pending.iter_mut().filter_map(Value::as_object_mut) {
        let zone = row.shift_remove("zone").and_then(|zone| zone.as_i64());
        if let Some(Value::String(ts)) = row.get_mut("ts") {
            *ts = isoformat(ts, zone.unwrap_or(0)).unwrap_or_else(|| ts.replacen(' ', "T", 1));
        }
    }
    let settings = app.part::<Settings>();
    Json(json!({
        "object": "mios.hitl.pending", "enabled": settings.hitl_enable,
        "mode": settings.hitl_mode, "scope": settings.hitl_scope,
        "count": pending.len(), "pending": pending,
    }))
}

/// Refuses every request, as the Python server does: its parser takes text and is given bytes, so it never sees an id.
/// Making it work is an owner's decision, because a stored approval releases the call for good (`hitl_is_approved`).
async fn hitl_approve() -> Json<Value> {
    let error = "missing/invalid 'id' (a pending_action id from /v1/hitl/pending)";
    Json(json!({"success": false, "error": error}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::policy::stub::{self, Seen},
        memory::pg::testing::Database,
    };
    use std::task::Poll;

    /// An App whose database and planner are one stub: `rows` are every pending_action, `decision` the model's.
    /// "down" is a planner that is not there.
    async fn app(more: &str, rows: Value, decision: &'static str) -> (Arc<App>, Seen) {
        let (at, seen) = stub::serve(move |path, body| {
            let answer = if path == "/sql" {
                let rows = match body.contains("SELECT") {
                    true => rows.clone(),
                    false => json!([]),
                };
                json!([{"result": rows}, {"result": null}])
            } else {
                let content = json!({"decision": decision}).to_string();
                json!({"choices": [{"message": {"content": content}}]})
            };
            (200, answer.to_string())
        })
        .await;
        let planner = match decision {
            "down" => "http://127.0.0.1:1",
            _ => &at,
        };
        let env = [
            ("MIOS_PG_BACKEND", "none"),
            ("MIOS_DB_URL", at.as_str()),
            ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", planner),
        ];
        (App::for_test(more, &env), seen)
    }

    #[test]
    fn hashes_are_the_ones_already_stored_and_times_those_of_the_database() {
        let args = json!({"n": 3, "q": "é\"\n", "z": {"b": [1, 2.5, null, true], "a": 1e20}});
        let turned = json!({"z": {"a": 1e20, "b": [1, 2.5, null, true]}, "q": "é\"\n", "n": 3});
        let hashed = "45a656aa706cb3316c156bcc88c721de32d858499171f130f906194a4cc65cfa";
        let empty = "14898c661a3ba1eb11bafc3529d78170ca289828f5a644b14eb41aef09412722";
        let action =
            "web_search\0{\"n\":3,\"q\":\"é\\\"\\n\",\"z\":{\"a\":1e+20,\"b\":[1,2.5,null,true]}}";
        for (tool, args, text, stored) in [
            ("web_search", &args, action, hashed),
            ("web_search", &turned, action, hashed),
            ("v", &Value::Null, "v\0{}", empty),
            ("v", &json!({}), "v\0{}", empty),
        ] {
            assert_eq!(action_hash(tool, args), text, "{tool} {args}");
            assert_eq!(pending_hash(tool, args), stored, "{tool} {args}");
        }
        for (tool, args) in [("web_search", json!({"q": "é\"\n"})), ("other_verb", args)] {
            assert_ne!(action_hash(tool, &args), action, "{tool} {args}");
            assert_ne!(pending_hash(tool, &args), hashed, "{tool} {args}");
        }

        for (ts, zone, told) in [
            (
                "2026-07-02 03:04:05.5+00:00",
                19800,
                "2026-07-02T08:34:05.500000+05:30",
            ),
            (
                "2026-12-24 02:00:12.345678+00:00",
                -18000,
                "2026-12-23T21:00:12.345678-05:00",
            ),
            (
                "1950-01-02 03:04:05+00:00",
                -12600,
                "1950-01-01T23:34:05-03:30",
            ),
            (
                "1950-01-02 03:04:05+00:00",
                -2670,
                "1950-01-02T02:19:35-00:44:30",
            ),
            (
                "2026-01-02 03:04:05.12+00:00",
                0,
                "2026-01-02T03:04:05.120000+00:00",
            ),
            ("soon", 0, ""),
        ] {
            assert_eq!(isoformat(ts, zone).unwrap_or_default(), told, "{ts}");
        }
    }

    #[tokio::test]
    async fn nothing_in_scope_runs_without_a_persons_yes() {
        let gate = "[hitl]\nmode = \"gate\"\nverbs = \"v,w\"";
        let log = "[hitl]\nmode = \"log\"\nverbs = \"v\"";
        let (a1, a2) = (json!({"a": 1}), json!({"a": 2}));
        // A yes in the chat (`chat`) releases that action and no other. Rows in the store are approvals.
        // A key that is no plain name is a string in the statements, never a part of them.
        let (plain, odd) = (("s1", "s1"), ("1; DROP", "\"1; DROP\""));
        for (toml, rows, tool, args, chat, reference) in [
            (gate, json!([]), "v", &a1, false, "e74b1cebd107"),
            (gate, json!([]), "v", &a1, true, ""),
            (gate, json!([]), "v", &a2, true, "fdb498a81516"),
            (gate, json!([]), "w", &a1, true, "41edcd3985ae"),
            (gate, json!([]), "other", &a1, false, ""),
            (gate, json!([{"id": 1}]), "v", &a1, false, ""),
            (log, json!([]), "v", &a1, false, ""),
        ] {
            for (session, linked) in [plain, odd] {
                let (app, seen) = app(toml, rows.clone(), "").await;
                let label = format!("{toml} {tool} {args} {chat} {session}");
                let answer = ctx::scope(async {
                    if chat {
                        ctx::set(HitlApproved(pending_hash("v", &a1)));
                    }
                    hitl_gate(&app, tool, args, Some(session)).await
                })
                .await;
                let held = (!reference.is_empty()).then(|| {
                json!({"success": false, "tool": tool, "args": args, "output": "",
                    "stderr": format!("hitl_pending: '{tool}' awaiting human approval (ref {reference}); \
                                       approve via POST /v1/hitl/approve"),
                    "exit_code": -1, "latency_ms": 0, "hitl_pending": true, "action_ref": reference})
            });
                assert_eq!(answer, held, "{label}");
                if tool != "other" {
                    let mode = if toml == gate { "gate" } else { "log" };
                    let outcome = if held.is_some() { "block" } else { "proceed" };
                    let event = format!("hitl {mode}: {tool} -> {outcome}");
                    stub::sent(&seen, &["hitl_request", &event]).await;
                }
                if held.is_some() {
                    let hash = pending_hash(tool, args);
                    stub::sent(
                        &seen,
                        &[
                            "CREATE pending_action",
                            &hash,
                            &format!(", session = {linked};"),
                        ],
                    )
                    .await;
                }
                if toml == gate && tool == "v" && !chat {
                    let read = format!("status = 'approved' AND session = {linked} LIMIT 1;");
                    stub::sent(&seen, &[&read]).await;
                }
            }
        }
        // A database that is down is no approval either.
        let env = [
            ("MIOS_PG_BACKEND", "none"),
            ("MIOS_DB_URL", "http://127.0.0.1:1"),
        ];
        let down = App::for_test(gate, &env);
        assert!(hitl_gate(&down, "v", &a1, None).await.is_some());

        let row = json!([{"id": 7, "tool": "no_such_verb", "args": "{\"cmd\": \"ls\"}",
                          "action_hash": "h1", "ts": py::now() - 100.0}]);
        let declined = "Okay — I won't run `no_such_verb`. Skipped.";
        let ran = "⚠️ I tried to run `no_such_verb`";
        for (toml, decision, text, session, said, status) in [
            ("", "reject", "no thanks", Some("s1"), declined, "denied"),
            ("", "approve", "yes", Some("s1"), ran, "approved"),
            ("", "approve", "yes", Some("1; DROP"), ran, "approved"),
            // Blank text, no conversation, an unclear judge or none, an expired proposal and the switch.
            ("", "approve", "  ", Some("s1"), "", ""),
            ("", "approve", "yes", None, "", ""),
            ("", "unrelated", "yes", Some("s1"), "", ""),
            ("", "sure", "yes", Some("s1"), "", ""),
            ("", "down", "yes", Some("s1"), "", ""),
            (
                "[ai]\nask_to_run_ttl_s = 50",
                "approve",
                "yes",
                Some("s1"),
                "",
                "",
            ),
            (
                "[ai]\nask_to_run = false",
                "approve",
                "yes",
                Some("s1"),
                "",
                "",
            ),
        ] {
            let (app, seen) = app(toml, row.clone(), decision).await;
            let (reply, approved) = ctx::scope(async {
                let reply = maybe_run_pending_approval(&app, text, session, "c1", "m", true).await;
                (reply, ctx::get::<HitlApproved>())
            })
            .await;
            let label = format!("{toml} {decision} {text:?}");
            if session == Some("1; DROP") {
                stub::sent(&seen, &["status = 'pending' AND session = \"1; DROP\" "]).await;
            }
            let released = (status == "approved").then(|| HitlApproved("h1".into()));
            assert_eq!(approved, released, "{label}");
            let Some(reply) = reply else {
                assert_eq!(said, "", "{label}");
                assert!(
                    !seen
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|sql| sql.contains("UPDATE")),
                    "{label}"
                );
                continue;
            };
            let body = axum::body::to_bytes(reply.into_body(), 1 << 20)
                .await
                .unwrap();
            let mut reply: Value = serde_json::from_slice(&body).unwrap();
            let content = reply["choices"][0]["message"]["content"].take();
            if status == "approved" {
                // What the dispatcher adds is its own.
                let content = content.as_str().unwrap();
                assert!(content.starts_with(said), "{label}: {content}");
            } else {
                assert_eq!(content, said, "{label}");
            }
            assert!(
                reply["created"].take().is_i64() && reply["usage"].take().is_object(),
                "{label}"
            );
            assert_eq!(
                reply,
                json!({"id": "c1", "object": "chat.completion", "created": null, "model": "m",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": null},
                        "finish_reason": "stop"}],
                    "usage": null, "mios_mode": "ask-to-run"}),
                "{label}"
            );
            let asked = format!(
                r#"PROPOSED ACTION: no_such_verb({{\"cmd\": \"ls\"}})\n\nUSER REPLY: {text}"#
            );
            stub::sent(&seen, &[&asked]).await;
            stub::sent(&seen, &[&format!("UPDATE 7 SET status = \"{status}\"")]).await;
        }

        // A client that leaves does not leave the approved proposal open.
        let (gone, seen) = app("", row, "approve").await;
        ctx::scope(async {
            let mut turn = maybe_run_pending_approval(&gone, "yes", Some("s1"), "c1", "m", false);
            // The turn is dropped at its first wait after the approval, as when the connection closes.
            std::future::poll_fn(|cx| {
                let answer = turn.as_mut().poll(cx);
                if ctx::get::<HitlApproved>().is_none() {
                    assert!(answer.is_pending());
                    return Poll::Pending;
                }
                Poll::Ready(())
            })
            .await;
        })
        .await;
        stub::sent(&seen, &["UPDATE 7 SET status = \"approved\""]).await;

        // A yes after the planner's time limit runs nothing.
        let yes = json!({"choices": [{"message": {"content": "{\"decision\": \"approve\"}"}}]});
        let at = stub::late(1.5, yes.to_string()).await;
        let judge = |limit: &str| {
            let env = [
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", at.as_str()),
                ("MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S", limit),
            ];
            let app = App::for_test("", &env);
            async move { classify_approval_reply(&app, "yes", "v({})").await }
        };
        let answers = tokio::join!(judge("1"), judge("5"));
        assert_eq!(answers, (Reply::Unrelated, Reply::Approve));

        // The list tells each action exactly as it is stored, and changes nothing.
        let args = json!({"target": "fixture", "nested": {"name": "test", "count": 1, "values": [true, null]}});
        let row = |id: i64, ts: Value| {
            json!({"id": id, "tool": "f", "args": args, "action_hash": pending_hash("f", &args),
                   "status": "pending", "ts": ts})
        };
        let old = json!("2026-12-24T02:00:12Z");
        let stored = json!([
            row(42, json!("2026-01-02 03:04:05+00:00")),
            row(43, old.clone()),
            row(44, Value::Null)
        ]);
        let told = json!([
            row(42, json!("2026-01-02T03:04:05+00:00")),
            row(43, old),
            row(44, Value::Null)
        ]);
        for (stored, told, count) in [(stored, told, 3), (json!([]), json!([]), 0)] {
            let toml = "[hitl]\nmode = \"gate\"\nverbs = \"b,a\"";
            let (app, seen) = app(toml, stored, "").await;
            let at = stub::listen(router().with_state(app)).await + "/v1/hitl";
            let listed = http::get(format!("{at}/pending")).send().await.unwrap();
            assert_eq!(listed.status, 200, "{count} stored");
            assert_eq!(
                listed.json().await.unwrap(),
                json!({"object": "mios.hitl.pending", "enabled": true, "mode": "gate",
                    "scope": ["a", "b"], "count": count, "pending": told}),
                "{count} stored"
            );
            // No approval can be stored from outside, whatever the body says.
            for body in [
                json!({"id": "42", "approved": true}),
                json!({"id": "pending_action:7", "approved": false}),
                json!({}),
            ] {
                let request = http::post(format!("{at}/approve"), &body);
                assert_eq!(
                    request.send().await.unwrap().json().await.unwrap(),
                    json!({"success": false,
                        "error": "missing/invalid 'id' (a pending_action id from /v1/hitl/pending)"}),
                    "{count} stored: {body}"
                );
            }
            assert_eq!(seen.lock().unwrap().len(), 1, "one read of {count} stored");
        }
    }

    // Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn an_approval_in_postgres_releases_that_call_only() {
        let database = Database::with_schema("hitl_gate").await;
        let app = database.app("[hitl]\nmode = \"gate\"\nverbs = \"v,w\"", &[]);
        let call = |tool: &'static str, args: Value, session: &'static str| {
            let app = app.clone();
            async move {
                let result = dispatch_mios_verb(&app, tool, &args, Some(session)).await;
                let result = result.unwrap();
                // Behind the gate the call only fails because there is no such verb.
                let held = result["hitl_pending"] == true;
                let stderr = result["stderr"].as_str().unwrap();
                assert!(held || stderr.starts_with("unknown verb"), "{result}");
                held
            }
        };
        let count = "SELECT count(*) FROM pending_action";
        assert!(call("v", json!({"a": 1}), "s1").await);
        database.until(count, 1).await;
        assert!(call("v", json!({"a": 1}), "s1").await);
        database.until(count, 2).await;

        let pending = read_recent_pending(&app, "s1").await.unwrap();
        assert_eq!(
            (&pending["tool"], &pending["args"], &pending["action_hash"]),
            (
                &json!("v"),
                &json!({"a": 1}),
                &json!(pending_hash("v", &json!({"a": 1})))
            )
        );
        mark_pending_decided(&app, &pending["id"], "approved").await;
        assert!(!call("v", json!({"a": 1}), "s1").await);
        assert!(call("w", json!({"a": 1}), "s1").await);
        assert!(call("v", json!({"a": 2}), "s1").await);
        assert!(call("v", json!({"a": 1}), "s2").await);
        database.until(count, 5).await;
    }
}
