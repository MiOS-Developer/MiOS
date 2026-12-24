// AI-hint: Serves POST /v1/dispatch: checks the request, learns whom it is for, runs the tool and records the call.
// AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs, src/mios-rs/mios-agent-pipe/src/auth.rs
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header::CONTENT_TYPE, request::Parts, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json,
};
use mios_runtime::shared::mios_callers;
use serde_json::{json, Value};

use super::{dispatch_mios_verb, failed, Without};
use crate::{
    app::App,
    argval::strip,
    auth::scope,
    context::grounding::{client_env, ClientEnv},
    ctx,
    dbwrite::{db_fire_post, tool_call_sql},
    py,
    server::registries::ConvKey,
};

/// A header's text as the Python server reads it, one character for each byte.
fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().map(|byte| *byte as char).collect()
}

/// The first header of this name; "" when missing.
fn header(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).map_or_else(String::new, latin1)
}

/// `urllib.parse.unquote`
pub(super) fn unquote(text: &str) -> String {
    let (bytes, mut out, mut at) = (text.as_bytes(), Vec::new(), 0);
    while at < bytes.len() {
        let digit = |at: usize| Some((*bytes.get(at)? as char).to_digit(16)? as u8);
        match (bytes[at], digit(at + 1), digit(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(high << 4 | low);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The person a front end says a request is for, read as a chat turn of that front end is; None when it names nobody.
async fn named_person(app: &Arc<App>, headers: &HeaderMap) -> Option<Value> {
    let [id, name, email] =
        ["id", "name", "email"].map(|field| header(headers, &format!("x-openwebui-user-{field}")));
    if id.is_empty() && name.is_empty() && email.is_empty() {
        return None;
    }
    let name = unquote(&name);
    let said = json!({"variables": {"user_name": name.trim(), "user_email": email.trim()}});
    let env = client_env(app, &said, Some(headers)).await;
    let named = py::truthy(&env["user_name"]) || py::truthy(&env["user_email"]);
    named.then_some(env)
}

/// Whether the program behind this request serves people who sign in to it. An unproved caller, or settings that
/// cannot be read, count as one. False for a request a sign-in already admitted.
async fn acts_for_people(conn: &Parts) -> bool {
    let scope = scope(conn);
    if scope.tailnet {
        return false;
    }
    let (server, peer) = (scope.server, scope.peer);
    let credentials = scope.peercred;
    let asked = tokio::task::spawn_blocking(move || {
        let uid = match (peer, server) {
            (Some(peer), Some(here)) => mios_callers::owner(peer, here)?.0,
            _ => credentials?.1,
        };
        mios_callers::acts_for_people(uid)
    });
    !matches!(asked.await, Ok(Some(false)))
}

fn refused(tool: &str, args: &Value, why: &str, status: StatusCode) -> Response {
    let why = format!("{tool} did not run: {why}");
    (status, Json(failed(tool, args, &why, 126, 0))).into_response()
}

/// A conversation key names one chat of one front end ("openwebui:<chat id>"). It also becomes the session of the taint
/// and approval checks, so it carries no other characters.
pub(super) fn is_session_key(key: &str) -> bool {
    (1..=200).contains(&key.len())
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

/// The JSON object of a request, or the answer that says what is wrong with it.
async fn json_body(conn: &Parts, body: axum::body::Body) -> Result<Value, Response> {
    let unreadable = || {
        let detail = json!({"detail": "There was an error parsing the body"});
        (StatusCode::BAD_REQUEST, Json(detail)).into_response()
    };
    let refuse = |detail: Value| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": [detail]})),
        )
            .into_response()
    };
    let bytes = axum::body::to_bytes(body, usize::MAX).await;
    let bytes = bytes.map_err(|_| unreadable())?;
    let kind = header(&conn.headers, CONTENT_TYPE.as_str()).to_lowercase();
    let kind = kind.split(';').next().unwrap_or_default().trim();
    let is_json = kind
        .strip_prefix("application/")
        .is_some_and(|kind| kind == "json" || kind.ends_with("+json"));
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = if text.is_empty() {
        Value::Null
    } else if is_json {
        serde_json::from_str(&py::whole_zeros(text)).map_err(|why| {
            let lines = text
                .split_inclusive('\n')
                .take(why.line().saturating_sub(1));
            let at = lines.map(py::len).sum::<usize>() + why.column().saturating_sub(1);
            refuse(json!({
                "type": "json_invalid",
                "loc": ["body", at],
                "msg": "JSON decode error",
                "input": {},
                "ctx": {"error": why.to_string()},
            }))
        })?
    } else {
        text.into()
    };
    match value {
        Value::Object(_) => Ok(value),
        Value::Null => Err(refuse(json!({
            "type": "missing", "loc": ["body"], "msg": "Field required", "input": null,
        }))),
        _ => Err(refuse(json!({
            "type": "dict_type",
            "loc": ["body"],
            "msg": "Input should be a valid dictionary",
            "input": value,
        }))),
    }
}

/// `{tool, args, session_id?, conversation?}` to the tool's result. The tool servers and the web front end use it.
async fn dispatch_verb(app: Arc<App>, request: Request) -> Response {
    let (conn, body) = request.into_parts();
    let body = match json_body(&conn, body).await {
        Ok(body) => body,
        Err(answer) => return answer,
    };
    let tool = body.get("tool").map_or_else(String::new, py::str);
    let tool = strip(&tool).to_owned();
    let args = match &body["args"] {
        Value::Object(args) => args.clone().into(),
        _ => json!({}),
    };
    let key = |field: &str| strip(&py::str_or_empty(&body[field])).to_owned();
    // A front end that owns the conversation names it, so that a held call waits under the key the chat's "yes" is
    // matched with, and the taint of that chat counts as it does in the chat.
    let (conversation, session) = (key("conversation"), key("session_id"));
    let bad = |what: &str| {
        let why = format!("the {what} may hold only letters, digits and . _ : - (at most 200).");
        refused(&tool, &args, &why, StatusCode::BAD_REQUEST)
    };
    if !conversation.is_empty() && !is_session_key(&conversation) {
        return bad("conversation key");
    }
    match named_person(&app, &conn.headers).await {
        // The permission checks of [users.*] see this person.
        Some(person) => {
            ctx::set(ClientEnv(person));
        }
        None if acts_for_people(&conn).await => {
            let why = "the service that asked serves people who sign in to it, and it did not say who is signed in. \
                       MiOS runs no tool for nobody in particular.";
            return refused(&tool, &args, why, StatusCode::FORBIDDEN);
        }
        None => {}
    }
    if !session.is_empty() && !is_session_key(&session) {
        return bad("session id");
    }
    let without = conn.headers.get_all(mios_callers::WITHOUT);
    if let (false, Some(without)) = (scope(&conn).tailnet, without.iter().next_back()) {
        ctx::set(Without(latin1(without)));
    }
    let session = if session.is_empty() {
        conversation.clone()
    } else {
        session
    };
    if !conversation.is_empty() {
        ctx::set(ConvKey(conversation));
    }
    // A task of its own: a caller that hangs up must not keep what ran, and its taint, out of the record.
    let done = ctx::spawn(async move {
        let named = Some(session.as_str()).filter(|session| !session.is_empty());
        let result = dispatch_mios_verb(&app, &tool, &args, named).await?;
        record_call(&app, &tool, &result, &session);
        Ok::<_, String>(result)
    });
    match done.await {
        Ok(Ok(result)) => Json(result).into_response(),
        failure => {
            if let Ok(Err(why)) = failure {
                crate::error!("/v1/dispatch failed: {why}");
            }
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}

/// The run's row in `tool_call`, where the next call of the session finds a taint.
fn record_call(app: &Arc<App>, tool: &str, result: &Value, session: &str) {
    let named = py::str_or_empty(&result["tool"]);
    let reason = py::str_or_empty(&result["taint_reason"]);
    let row = json!({
        "tool": if named.is_empty() { tool } else { &named },
        "args": if result["args"].is_object() { result["args"].clone() } else { json!({}) },
        "result_preview": py::head(&py::str_or_empty(&result["output"]), 500),
        "success": py::truthy(&result["success"]),
        "latency_ms": py::int(&result["latency_ms"]).unwrap_or(0),
        "tainted": py::truthy(&result["tainted"]),
        "taint_reason": if reason.is_empty() { Value::Null } else { reason.into() },
    });
    db_fire_post(app, tool_call_sql(app, &row, session));
}

/// `dispatch_router`: POST /v1/dispatch.
pub fn router() -> axum::Router<Arc<App>> {
    let handler =
        |State(app): State<Arc<App>>, request: Request| ctx::scope(dispatch_verb(app, request));
    axum::Router::new().route("/v1/dispatch", post(handler))
}
