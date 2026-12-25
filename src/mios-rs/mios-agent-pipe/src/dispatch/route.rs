// AI-hint: Serves POST /v1/dispatch: checks the request, learns whom it is for, runs the tool and records the call.
// AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs, src/mios-rs/mios-agent-pipe/src/auth.rs
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{request::Parts, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json,
};
use mios_runtime::shared::mios_callers;
use serde_json::{json, Value};

use super::{dispatch_mios_verb, failed, has_inexact_number};
use crate::{
    app::App,
    argval::strip,
    auth::scope,
    context::grounding::{client_env, ClientEnv},
    ctx,
    dbwrite::{db_fire_post, tool_call_sql},
    py,
    schemas::wire::{declared_json, syntax_error},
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

/// The members of a request that count as text, whatever they are. Only `args` is read besides them.
const NAMES: [&str; 3] = ["tool", "session_id", "conversation"];

/// `json.loads` for a request, or why not. What a `Value` cannot hold (a number that is not finite, a lone surrogate)
/// may stand in a member nobody reads, and in a name as far as it has a text; None when it stands elsewhere.
/// A whole number beyond 64 bits is rounded in `args`, which `dispatch_mios_verb` refuses.
fn read_json(bytes: &[u8]) -> Result<Option<Value>, String> {
    let text = py::json_text(bytes)?;
    if let Ok(value) = serde_json::from_str::<Value>(&py::whole_zeros(&text)) {
        if !NAMES.iter().any(|name| has_inexact_number(&value[*name])) {
            return Ok(Some(value));
        }
    }
    // Read in two ways, it shows by the difference.
    let read = |lone, odd: fn(&str) -> Value| {
        py::loads_with(&text, lone, |number| match number.parse::<f64>() {
            Ok(rounded) if number.ends_with(|c: char| c.is_ascii_digit()) => {
                rounded.clamp(f64::MIN, f64::MAX).into()
            }
            _ => odd(number),
        })
    };
    let (mut value, other) = (read('\0', |odd| odd.into())?, read(' ', |_| 0.into())?);
    if !value.is_object() {
        return Ok((value == other).then_some(value));
    }
    // Whatever else stands there counts as no arguments.
    if value["args"].is_object() && value["args"] != other["args"] {
        return Ok(None);
    }
    let kept = py::Kept::whole(bytes)?;
    for name in NAMES {
        let Some(said) = kept.value.get(name) else {
            continue;
        };
        // No answer could name such a tool; a key with half a character is refused as a key.
        if name == "tool" && !kept.has_str(said) {
            return Ok(None);
        }
        value[name] = kept.named(said);
    }
    Ok(Some(value))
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
    let invalid = |why: &str, at: usize| {
        refuse(json!({
            "type": "json_invalid",
            "loc": ["body", at],
            "msg": "JSON decode error",
            "input": {},
            "ctx": {"error": why},
        }))
    };
    let bytes = axum::body::to_bytes(body, usize::MAX).await;
    let bytes = bytes.map_err(|_| unreadable())?;
    let value = if bytes.is_empty() {
        Value::Null
    } else if declared_json(&conn.headers) {
        match read_json(&bytes) {
            Ok(Some(value)) => value,
            Ok(None) => return Err(invalid("a value that cannot be passed on", 0)),
            Err(why) => {
                return Err(syntax_error(&why).map_or_else(unreadable, |(why, at)| invalid(why, at)))
            }
        }
    } else {
        std::str::from_utf8(&bytes)
            .map_err(|_| unreadable())?
            .into()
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
    let session = if session.is_empty() {
        conversation.clone()
    } else {
        session
    };
    if !conversation.is_empty() {
        ctx::set(ConvKey(conversation));
    }
    // A task of its own: a caller that hangs up must not keep what ran, and its taint, out of the record.
    // Only the end of its permission stops it.
    let done = ctx::spawn_held(async move {
        let named = Some(session.as_str()).filter(|session| !session.is_empty());
        let result = dispatch_mios_verb(&app, &tool, &args, named).await?;
        record_call(&app, &tool, &result, &session);
        Ok::<_, String>(result)
    });
    match done.await {
        Ok(Some(Ok(result))) => Json(result).into_response(),
        failure => {
            if let Ok(Some(Err(why))) = failure {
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

#[cfg(test)]
mod tests {
    use super::{super::dispatch_mios_verb_inner, *};
    use crate::{
        access::policy::DispatchAgent,
        auth::Scope,
        context::grounding::{principal_bind_mode, PrincipalBindMode},
        host_guard::host_guard_mw,
        routing::dispatch_cmd::tests::{app_with_every_field, shipped},
        server::settings::Settings,
    };
    use axum::{body::Body, http::Uri, middleware::from_fn_with_state, Router};
    use std::sync::Mutex;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, UnixListener},
    };
    use tower::ServiceExt;

    const TOML: &str = r#"
        [computer_use]
        require_approval = true
        approval_verbs = ["pc_type"]
        [agents]
        plain = {}
        [users."pat example"]
        denied_verbs = ["peek"]
        [users.boss]
        email = "sam@example.test"
        denied_verbs = ["peek"]
        [verbs]
        _defaults.section = "Test"
        look = {cmd = "look {code=0}", permission = "read"}
        peek = {cmd = "peek", permission = "read"}
        open_url = {cmd = "open {url!}", permission = "write"}
        pc_type = {cmd = "type {text!}", permission = "read"}
        restart = {cmd = "restart", tier = "destructive"}
        cu_window_list = {cmd = "windows {size!}", permission = "read"}
        shell = {cmd = "shell {command!}", permission = "interactive"}
    "#;
    const DOWN: &str = "http://127.0.0.1:1";

    /// An App with a launcher broker of its own, and one server that is its database and its arbiter.
    struct Rig {
        app: Arc<App>,
        /// "broker", "/sql" or "/arbiter", a space, and what it was sent.
        seen: Arc<Mutex<Vec<String>>>,
        _folder: tempfile::TempDir,
    }

    fn context() -> Value {
        json!({"id": "fixture", "platform": "linux", "session_id": "fixture", "backend": "hyprland"})
    }

    /// The broker ends `look N` with N and answers `windows N` with N letters. The arbiter answers what the call's
    /// `command` says. In the database the session "dirty" is tainted.
    async fn rig(more: &str, env: &[(&str, &str)]) -> Rig {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = UnixListener::bind(&socket).unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                let cmd = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                log.lock().unwrap().push(format!("broker {cmd}"));
                let number = |word: &str| cmd.strip_prefix(word).map(|n| n.parse().unwrap());
                let code: usize = number("look ").unwrap_or(0);
                let windows = number("windows ").map(|n| "x".repeat(n));
                let stdout = windows.unwrap_or_else(|| cmd.to_owned());
                let receipt = json!({"stdout": stdout, "stderr": "launcher diagnostic", "exit_code": code,
                    "operator_context": context()});
                let sent = stream.write_all(receipt.to_string().as_bytes()).await;
                sent.unwrap();
            }
        });
        let log = seen.clone();
        let routes = Router::new().fallback(move |uri: Uri, body: String| async move {
            let answer = if uri.path() == "/arbiter" {
                let asked: Value = serde_json::from_str(&body).unwrap();
                py::str(&asked["args"]["command"])
            } else if body.contains("FROM tool_call") && body.contains("session = dirty") {
                r#"[{"result": [{"tool": "crawl", "taint_reason": "crawl_external"}]}]"#.into()
            } else {
                r#"[{"result": []}]"#.into()
            };
            log.lock().unwrap().push(format!("{} {body}", uri.path()));
            answer
        });
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(server, routes).await });
        let arbiter = format!("{url}/arbiter");
        let mut all = vec![
            ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
            ("MIOS_DB_URL", &url),
            ("MIOS_PGVECTOR_ENABLE", "false"),
        ];
        all.extend(env);
        let toml = format!("{}\n{TOML}", more.replace("ARBITER", &arbiter));
        Rig {
            app: app_with_every_field(&toml, &all),
            seen,
            _folder: folder,
        }
    }

    impl Rig {
        /// Takes what this one of the three was sent since the last question.
        fn took(&self, by: &str) -> Vec<String> {
            let mut seen = self.seen.lock().unwrap();
            let took = seen.iter().filter_map(|sent| sent.strip_prefix(by));
            let took = took.map(str::to_owned).collect();
            seen.retain(|sent| !sent.starts_with(by));
            took
        }

        /// What the broker ran since the last question.
        fn ran(&self) -> Vec<String> {
            self.took("broker ")
        }

        /// Waits for a statement with this text and takes it.
        async fn wrote(&self, text: &str) -> String {
            for _ in 0..200 {
                {
                    let mut seen = self.seen.lock().unwrap();
                    if let Some(at) = seen.iter().position(|sent| sent.contains(text)) {
                        return seen.swap_remove(at);
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("{text:?} not in {:#?}", self.seen.lock().unwrap());
        }
    }

    /// Asks the route behind the host guard, as the server has it.
    async fn ask(
        app: &Arc<App>,
        headers: &[(&str, &str)],
        body: &str,
        scope: Scope,
    ) -> (u16, Value) {
        let routes = router()
            .with_state(app.clone())
            .layer(from_fn_with_state(app.clone(), host_guard_mw));
        let mut request = Request::post("/v1/dispatch").header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.extensions_mut().unwrap().insert(scope);
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let (parts, body) = routes.oneshot(request).await.unwrap().into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (
            parts.status.as_u16(),
            serde_json::from_slice(&body).unwrap(),
        )
    }

    #[tokio::test]
    async fn a_call_is_for_the_person_named_and_recorded_under_its_chat() {
        const CHAT: &str = "openwebui:chat-1";
        // Which accounts are front ends is read once in a process, so this runs in one that has its own settings.
        if std::env::var_os("ROUTE_TEST_ACCOUNTS").is_none() {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("usr/share/mios");
            std::fs::create_dir_all(&folder).unwrap();
            let toml = shipped("usr/share/mios/mios.toml");
            let (served, own) = (
                r#"front_ends = ["mios-open-webui"]"#,
                r#"front_ends = ["817"]"#,
            );
            assert!(toml.contains(served));
            std::fs::write(folder.join("mios.toml"), toml.replace(served, own)).unwrap();
            let name = concat!(
                module_path!(),
                "::a_call_is_for_the_person_named_and_recorded_under_its_chat"
            );
            let ended = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1])
                .env("MIOS_TOML_ROOT", root.path())
                .env("ROUTE_TEST_ACCOUNTS", "817")
                .output()
                .await
                .unwrap();
            let told = [ended.stdout, ended.stderr].concat();
            let told = String::from_utf8_lossy(&told);
            assert!(told.contains(" 1 passed"), "{told}");
            return;
        }
        let rig = rig("", &[]).await;
        // A program behind which people sign in, or the page of someone who signed in here.
        let front_end = Scope::default;
        let signed_in = || Scope {
            tailnet: true,
            ..Scope::default()
        };
        let account = |uid: u32| Scope {
            is_unix_socket: true,
            peercred: Some((1, uid, uid)),
            ..Scope::default()
        };
        let id = ("X-OpenWebUI-User-Id", "u1");
        let pat = ("X-OpenWebUI-User-Name", "Pat%20Example");
        let sam = ("X-OpenWebUI-User-Email", "sam@example.test");
        let ann = ("X-OpenWebUI-User-Name", "Ann%20Other");
        let ann_at = ("X-OpenWebUI-User-Email", "ann@example.test");
        let page = json!({"tool": "open_url", "args": {"url": "https://x.test"}});
        let look = json!({"tool": "look"});
        let peek = json!({"tool": "peek"});
        let typed = json!({"tool": "pc_type", "args": {"text": "hi"}});
        let within = |call: &Value, conversation: &str, session: &str| {
            let mut call = call.clone();
            call["conversation"] = conversation.into();
            call["session_id"] = session.into();
            call
        };
        let bad = "may hold only letters, digits and . _ : - (at most 200).";
        // What ran, and the session of the record. A refusal says why instead.
        for (case, headers, body, scope, status, said, ran, session) in [
            (
                "nobody",
                &[][..],
                within(&page, CHAT, ""),
                front_end(),
                403,
                "did not say who is signed in",
                "",
                "",
            ),
            (
                "a front end's account, nobody",
                &[],
                page.clone(),
                account(817),
                403,
                "did not say who is signed in",
                "",
                "",
            ),
            (
                "a front end's account, by name",
                &[id, pat],
                page.clone(),
                account(817),
                200,
                "",
                "open https://x.test",
                "",
            ),
            // One of MiOS's own programs asks for nobody.
            (
                "no front end",
                &[],
                peek.clone(),
                account(850),
                200,
                "",
                "peek",
                "",
            ),
            (
                "only an id",
                &[id],
                within(&page, CHAT, ""),
                front_end(),
                403,
                "did not say who is signed in",
                "",
                "",
            ),
            (
                "by name",
                &[id, pat],
                within(&page, CHAT, ""),
                front_end(),
                200,
                "",
                "open https://x.test",
                CHAT,
            ),
            (
                "by address",
                &[id, sam],
                within(&page, CHAT, ""),
                front_end(),
                200,
                "",
                "open https://x.test",
                CHAT,
            ),
            (
                "its own session",
                &[id, pat],
                within(&page, CHAT, "s9"),
                front_end(),
                200,
                "",
                "open https://x.test",
                "s9",
            ),
            (
                "signed in",
                &[],
                page.clone(),
                signed_in(),
                200,
                "",
                "open https://x.test",
                "",
            ),
            (
                "untainted",
                &[],
                look.clone(),
                signed_in(),
                200,
                "",
                "look 0",
                "",
            ),
            // The gates see that person.
            (
                "rules by name",
                &[id, pat],
                peek.clone(),
                front_end(),
                200,
                "not permitted for user 'pat example'",
                "",
                "",
            ),
            (
                "rules by address",
                &[id, sam],
                peek.clone(),
                front_end(),
                200,
                "not permitted for user 'sam@example.test'",
                "",
                "",
            ),
            // Of a name and an address together, neither is lost.
            (
                "rules by name, with an address",
                &[id, pat, ann_at],
                peek.clone(),
                front_end(),
                200,
                "not permitted for user 'pat example'",
                "",
                "",
            ),
            (
                "rules by address, with a name",
                &[id, ann, sam],
                peek.clone(),
                front_end(),
                200,
                "not permitted for user 'ann other'",
                "",
                "",
            ),
            (
                "no rules for either",
                &[id, ann, ann_at],
                peek.clone(),
                front_end(),
                200,
                "",
                "peek",
                "",
            ),
            (
                "no rules",
                &[],
                peek.clone(),
                signed_in(),
                200,
                "",
                "peek",
                "",
            ),
            (
                "bad chat",
                &[id, pat],
                within(&page, "openwebui:x; DROP", ""),
                front_end(),
                400,
                bad,
                "",
                "",
            ),
            (
                "bad session",
                &[id, pat],
                within(&page, CHAT, "s9; DROP"),
                front_end(),
                400,
                bad,
                "",
                "",
            ),
            (
                "waits for a yes",
                &[id, pat],
                within(&typed, CHAT, ""),
                front_end(),
                200,
                "approv",
                "",
                CHAT,
            ),
        ] {
            let mut all = vec![("host", "127.0.0.1")];
            all.extend(headers);
            let (got, answer) = ask(&rig.app, &all, &body.to_string(), scope).await;
            let stderr = py::str(&answer["stderr"]);
            assert_eq!(got, status, "{case}: {answer}");
            assert_eq!(answer["success"], !ran.is_empty(), "{case}: {answer}");
            assert!(stderr.contains(said), "{case}: {stderr}");
            assert_eq!(rig.ran().concat(), ran, "{case}");
            if status != 200 {
                assert!(rig.seen.lock().unwrap().is_empty(), "{case}");
                continue;
            }
            // One record for each call that got past the route.
            let tool = body["tool"].as_str().unwrap();
            let mut rows = vec![rig.wrote("CREATE tool_call").await];
            if case == "waits for a yes" {
                rows.push(rig.wrote("CREATE pending_action").await);
            }
            for row in rows {
                assert!(row.contains(tool), "{case}: {row}");
                let of = row.split_once("session = ").map_or("", |(_, rest)| rest);
                assert_eq!(of.trim_end_matches(';'), session, "{case}: {row}");
                if tool == "open_url" {
                    assert!(
                        row.contains("external_open_url:https://x.test"),
                        "{case}: {row}"
                    );
                }
                if row.contains("CREATE tool_call") {
                    let tainted = format!("tainted = {}", tool == "open_url");
                    assert!(row.contains(&tainted), "{case}: {row}");
                }
            }
            rig.seen.lock().unwrap().clear();
        }
        // A record that cannot be written does not cost the answer.
        let down = self::rig("", &[("MIOS_DB_URL", DOWN)]).await;
        let host = [("host", "127.0.0.1")];
        let (status, answer) = ask(&down.app, &host, &page.to_string(), signed_in()).await;
        assert_eq!(
            (status, &answer["output"]),
            (200, &json!("open https://x.test"))
        );

        // The gates get the session of the call, or else its chat.
        for (conversation, session, held) in [
            ("dirty", "", true),
            ("", "dirty", true),
            (CHAT, "dirty", true),
            (CHAT, "", false),
            ("", "", false),
        ] {
            let case = format!("{conversation:?} {session:?}");
            let guarded = self::rig(
                "[security]\nfirewall_high_privilege_verbs = [\"open_url\"]",
                &[],
            )
            .await;
            let body = within(&page, conversation, session).to_string();
            let (status, answer) = ask(&guarded.app, &host, &body, signed_in()).await;
            let stderr = py::str(&answer["stderr"]);
            assert_eq!(status, 200, "{case}: {answer}");
            assert_eq!(stderr.contains("firewall_block"), held, "{case}: {stderr}");
            assert_eq!(guarded.ran().is_empty(), held, "{case}");
        }

        // As the image ships it, a page cannot reach the route under another machine's name.
        let toml = shipped("usr/share/mios/mios.toml");
        let app = App::for_test(&toml, &[]);
        let off = App::for_test("[security]\nhost_guard = false", &[]);
        let unix = Scope {
            is_unix_socket: true,
            ..front_end()
        };
        let evil = Some("http://evil.example");
        for (app, host, origin, scope, refused) in [
            (
                &app,
                "localhost:8700",
                Some("http://localhost:8700"),
                front_end(),
                "",
            ),
            (&app, "localhost", None, front_end(), ""),
            (&app, "127.0.0.1:8700", None, front_end(), ""),
            (&app, "[::1]:8700", None, front_end(), ""),
            (
                &app,
                "node.tail1234.ts.net",
                Some("https://node.tail1234.ts.net"),
                front_end(),
                "",
            ),
            (&app, "evil.example", None, front_end(), "Host"),
            (&app, "evil.example", evil, front_end(), "Host"),
            (&app, "localhost", evil, front_end(), "Origin"),
            (&app, "localhost", Some("null"), front_end(), "Origin"),
            (&app, "localhost.evil.example", None, front_end(), "Host"),
            (&app, "x.ts.net.evil.example", None, front_end(), "Host"),
            (&app, "evil.example", None, unix, ""),
            (&off, "evil.example", None, front_end(), ""),
        ] {
            let headers: Vec<_> = [("host", host)]
                .into_iter()
                .chain(origin.map(|origin| ("origin", origin)))
                .collect();
            let (status, answer) = ask(app, &headers, "", scope).await;
            let passed = if refused.is_empty() { 422 } else { 403 };
            assert_eq!(status, passed, "{host} {origin:?}: {answer}");
            let why = answer["error"]["message"].as_str().unwrap_or_default();
            assert!(why.starts_with(refused), "{host} {origin:?}: {why}");
        }

        // The gates against injected instructions ship watching, and what verbs read counts.
        let settings = app.part::<Settings>();
        assert_eq!(
            (
                &*settings.rule_of_two_mode,
                &*settings.quarantine_mode,
                settings.provenance_taint_enable
            ),
            ("audit", "audit", true)
        );
        let table = &app.test_toml().unwrap();
        assert_eq!(principal_bind_mode(&app), PrincipalBindMode::Verify);
        // The socket unit opens the pipe's and the portal's port on the loopback address, and a unix socket.
        let mut unit = shipped("usr/lib/systemd/system/mios-agent-pipe.socket");
        for (name, value) in [
            (
                "MIOS_NETWORK_LOOPBACK:-127.0.0.1",
                &table["network"]["loopback"],
            ),
            ("MIOS_PORTS_AGENT_PIPE:-8700", &table["ports"]["agent_pipe"]),
            (
                "MIOS_PORTS_PORTAL_TAILNET:-8730",
                &table["ports"]["portal_tailnet"],
            ),
        ] {
            assert!(unit.contains(name), "{name}");
            unit = unit.replace(&format!("${{{name}}}"), &py::str(value));
        }
        assert!(!unit.contains("${"), "{unit}");
        let listens: Vec<_> = unit
            .lines()
            .filter_map(|line| line.strip_prefix("ListenStream="))
            .collect();
        let [pipe, path, portal] = listens[..] else {
            panic!("{listens:?}");
        };
        assert_eq!(path, "/run/mios-agent-pipe/agent-pipe.sock");
        for (at, port) in [(pipe, "agent_pipe"), (portal, "portal_tailnet")] {
            let at: std::net::SocketAddr = at.parse().unwrap();
            assert!(at.ip().is_loopback(), "{at}");
            assert_eq!(json!(at.port()), table["ports"][port]);
        }
    }

    #[tokio::test]
    async fn what_a_gate_stops_never_runs_and_what_runs_comes_back_whole() {
        let arbiter = "[ai]\nhitl_arbiter_url = \"ARBITER\"";
        let gone = "[ai]\nhitl_arbiter_url = \"http://127.0.0.1:1\"";
        let block = "[ai]\nhitl_mode = \"block\"\nhitl_arbiter_url = \"ARBITER\"";
        let injected = "[security]\nrule_of_two_mode = \"enforce\"\nquarantine_mode = \"enforce\"";
        let (yes, no) = (
            r#"{"allow":true}"#,
            r#"{"allow":false,"reason":"arbiter denied"}"#,
        );
        let guarded = "[security]\nfirewall_high_privilege_verbs = [\"open_url\"]";
        let says = |answer: &str| json!({"command": answer});
        let ends = |code: i64| json!({"code": code});
        // The refusal, or "" and the exit code. Only the outer entry looks at the agent's rank.
        for (toml, agent, tool, args, session, refusal, code, inner) in [
            (
                arbiter,
                "",
                "shell",
                says(no),
                "s1",
                "arbiter denied",
                126,
                true,
            ),
            (
                gone,
                "",
                "shell",
                says(yes),
                "s1",
                "arbiter unreachable",
                126,
                true,
            ),
            (
                arbiter,
                "",
                "shell",
                says("{}"),
                "s1",
                "malformed verdict",
                126,
                true,
            ),
            (arbiter, "", "shell", says(yes), "s1", "", 0, true),
            (
                block,
                "",
                "shell",
                says(yes),
                "s1",
                "needs explicit human approval",
                126,
                true,
            ),
            (block, "", "look", ends(0), "s1", "", 0, true),
            (
                "",
                "plain",
                "restart",
                json!({}),
                "",
                "lacks privilege to run destructive verb",
                126,
                false,
            ),
            ("", "plain", "look", ends(0), "", "", 0, true),
            (
                guarded,
                "",
                "open_url",
                json!({"url": "https://x.test"}),
                "dirty",
                "firewall_block",
                -1,
                true,
            ),
            // Neither sensitive nor a change, so the taint of the session is no reason to stop it.
            (injected, "", "look", ends(0), "dirty", "", 0, true),
            ("", "", "look", ends(1), "", "", 1, true),
            ("", "", "look", ends(126), "", "", 126, true),
        ] {
            let rig = rig(toml, &[]).await;
            let session = Some(session).filter(|session| !session.is_empty());
            for outer in [true, false] {
                if !outer && !inner {
                    continue;
                }
                let case = format!("{toml} {agent} {tool} {args} outer: {outer}");
                let result = ctx::scope(async {
                    ctx::set(DispatchAgent(agent.into()));
                    if outer {
                        dispatch_mios_verb(&rig.app, tool, &args, session).await
                    } else {
                        dispatch_mios_verb_inner(&rig.app, tool, &args, session).await
                    }
                });
                let result = result.await.unwrap();
                let held = !refusal.is_empty();
                assert_eq!(result["success"], !held && code == 0, "{case}: {result}");
                assert_eq!(result["exit_code"], code, "{case}: {result}");
                let tainted = refusal == "firewall_block";
                assert_eq!(result["tainted"] == true, tainted, "{case}: {result}");
                assert_eq!(
                    result["hitl_blocked"] == true,
                    held && !tainted,
                    "{case}: {result}"
                );
                // Each entry asks once, and a refusal ends it: the outer one hands an allowed call to the inner.
                let asked = rig.took("/arbiter ").len();
                let entries = if toml != arbiter {
                    0
                } else {
                    1 + usize::from(outer && !held)
                };
                assert_eq!(asked, entries, "{case}: asked the arbiter");
                let stderr = result["stderr"].as_str().unwrap();
                let ran = rig.ran();
                if held {
                    assert!(stderr.contains(refusal), "{case}: {stderr}");
                    assert!(ran.is_empty(), "{case}: {ran:?}");
                    continue;
                }
                assert_eq!(stderr, "launcher diagnostic", "{case}");
                assert_eq!(result["output"], ran.concat(), "{case}");
                assert!(!ran.is_empty(), "{case}");
                assert_eq!(result["operator_context"], context(), "{case}");
            }
        }
        // A list of windows comes whole or not at all.
        let rig = rig("", &[]).await;
        for (size, given, code, why) in [
            (7000, 7000, 0, "launcher diagnostic"),
            (
                1_048_577,
                0,
                1,
                "Window/session receipt exceeds its safety bound",
            ),
        ] {
            let args = json!({"size": size});
            let result = dispatch_mios_verb_inner(&rig.app, "cu_window_list", &args, None).await;
            let result = result.unwrap();
            assert_eq!(result["output"], "x".repeat(given), "{size}");
            if code == 0 {
                assert_eq!(result["operator_context"], context(), "{size}");
            }
            assert_eq!(
                (&result["exit_code"], &result["success"]),
                (&json!(code), &json!(code == 0)),
                "{size}"
            );
            assert_eq!(result["stderr"], why, "{size}");
        }
    }
}
