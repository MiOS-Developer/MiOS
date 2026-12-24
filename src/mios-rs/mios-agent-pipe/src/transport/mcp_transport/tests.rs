// AI-hint: Tests the MCP client against a stub child process and loopback HTTP servers, with results recorded from the Python client.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport/gold.json
use super::web::{Broken, Event, Events};
use super::*;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Router,
};

/// A stub MCP server: a call replies with its "reply" argument, a listing with its cursor.
const SERVER: &str = r#####"
import json, os, sys, time
modern = sys.argv[1] == "modern"
def out(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
seen, waits = [], 0
for line in sys.stdin:
    m = json.loads(line)
    seen.append(m)
    i, method, params = m.get("id"), m.get("method"), m.get("params") or {}
    if method == "server/discover":
        if modern:
            out({"id": i, "result": {"supportedVersions": ["2026-07-28"], "capabilities": {}, "ttlMs": -1}})
        else:
            out({"id": i, "error": {"code": -32601, "message": "what?"}})
    elif method == "initialize":
        out({"id": str(i), "result": {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
             "serverInfo": {"name": "old", "version": "0", "x": 1, "icons": [{"src": "a"}]}}})
    elif method == "tools/list":
        cursor = params.get("cursor")
        page = json.loads(cursor) if cursor else {"tools": [
            {"name": "typed", "inputSchema": {"type": "object"},
             "outputSchema": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}},
            {"name": "echo", "inputSchema": {"type": "object"}}]}
        if modern:
            page = {"resultType": "complete", "ttlMs": 60000, "cacheScope": "private", **page}
        out({"id": i, "result": page})
    elif method == "tools/call":
        reply = params["arguments"].get("reply")
        if reply == "seen":
            reply = {"content": [], "structuredContent": {"seen": seen}}
        elif reply == "env":
            reply = {"content": [], "structuredContent": {**os.environ}}
        elif reply == "ping":
            out({"id": "p", "method": "ping"})
            reply = {"content": [], "structuredContent": json.loads(sys.stdin.readline())}
        elif reply == "changed":
            out({"method": "notifications/tools/list_changed"})
            reply = {"content": []}
        elif reply == "later":
            waits += 1
            reply = {"resultType": "input_required", "requestState": "s%d" % waits}
            if waits == 3:
                reply = {"content": [{"type": "text", "text": params["requestState"]}]}
        elif reply == "garbled":
            print('{"jsonrpc":"2.0","id":%d,"result":{"a":"\\ud800"}}' % i, flush=True)
            continue
        elif reply == "silent":
            continue
        elif reply == "die":
            os._exit(1)
        if modern:
            reply = {"resultType": "complete", **reply}
        out({"id": i, "result": reply})
"#####;

fn child(mode: &str) -> Launch {
    let path = std::env::var("PATH").unwrap();
    Launch {
        command: "python3".into(),
        args: vec!["-c".into(), SERVER.into(), mode.into()],
        env: HashMap::from([("PATH".to_owned(), path)]),
    }
}

/// A client on the stub, past `Launch::plan`.
async fn stdio(mode: &str) -> McpClient {
    let client = McpClient::stdio("unused", &Value::Null, &Value::Null, None);
    let session = Session::stdio(child(mode), None).unwrap();
    let info = session.negotiate().await.unwrap();
    *client.session.lock().await = Some((session, info));
    client
}

fn app() -> Arc<App> {
    App::for_test("", &[("TOK", "sek")])
}

fn unknown_effect(reply: &Value) -> bool {
    reply["error"]
        == json!({"code": -32001, "outcome": "unknown_effect",
                  "message": "MCP call outcome unknown; reconcile before retrying"})
}

#[tokio::test]
async fn results_are_those_of_the_python_client() {
    let gold: Value = serde_json::from_str(include_str!("gold.json")).unwrap();
    let app = app();
    for mode in ["modern", "legacy"] {
        let client = stdio(mode).await;
        assert_eq!(client.initialize(&app).await, gold[format!("init_{mode}")]);
        client.list_tools(&app, None).await;
        let of_mode = |rows: &Value| {
            let rows = rows.as_array().unwrap().iter();
            rows.filter(|row| row[0] == mode)
                .cloned()
                .collect::<Vec<_>>()
        };
        for row in of_mode(&gold["calls"]) {
            let arguments = json!({"reply": row[2]});
            let name = row[1].as_str().unwrap();
            let reply = client.call_tool(&app, name, &arguments, 5.0).await;
            assert_eq!(reply["result"], row[3], "{row} {reply}");
            // The field order is what a model reads.
            assert_eq!(reply["result"].to_string(), row[3].to_string());
            assert_eq!(row[3].is_null(), unknown_effect(&reply), "{reply}");
        }
        for row in of_mode(&gold["lists"]) {
            let reply = client.list_tools(&app, Some(&row[1].to_string())).await;
            assert_eq!(reply["result"], row[2], "{row} {reply}");
            assert_eq!(row[2].is_null(), reply["error"]["code"] == -32000);
        }
        client.close().await;
    }
}

async fn seen(client: &McpClient, app: &Arc<App>) -> Vec<Value> {
    let reply = client
        .call_tool(app, "echo", &json!({"reply": "seen"}), 5.0)
        .await;
    let seen = &reply["result"]["structuredContent"]["seen"];
    seen.as_array().unwrap().clone()
}

#[tokio::test]
async fn a_listing_is_kept_until_the_server_says_it_changed() {
    let app = app();
    let client = stdio("modern").await;
    for _ in 0..2 {
        assert!(client.list_tools(&app, None).await["result"].is_object());
    }
    client
        .call_tool(&app, "echo", &json!({"reply": "changed"}), 5.0)
        .await;
    client.list_tools(&app, None).await;
    let sent = seen(&client, &app).await;
    let listings = sent.iter().filter(|m| m["method"] == "tools/list").count();
    assert_eq!(listings, 2);
    assert_eq!(
        sent[0]["params"]["_meta"],
        json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
               "io.modelcontextprotocol/clientInfo": {"name": "mios-agent-pipe", "version": "2"},
               "io.modelcontextprotocol/clientCapabilities": {}})
    );
    client.close().await;
}

#[tokio::test]
async fn a_call_nobody_waits_for_is_cancelled_and_others_go_on() {
    let app = app();
    let client = stdio("legacy").await;
    let silent = json!({"reply": "silent"});
    assert!(unknown_effect(
        &client.call_tool(&app, "echo", &silent, 0.2).await
    ));
    let dropped = client.call_tool(&app, "echo", &silent, 60.0);
    assert!(timeout(Duration::from_millis(200), dropped).await.is_err());
    let sent = seen(&client, &app).await;
    let notices: Vec<_> = sent
        .iter()
        .filter(|m| m["method"] == "notifications/cancelled")
        .map(|m| m["params"].clone())
        .collect();
    assert_eq!(
        notices,
        [
            json!({"requestId": 3, "reason": "timed out after 0.2s"}),
            json!({"requestId": 4, "reason": "caller cancelled"})
        ]
    );
    let (session, _) = client.session.lock().await.clone().unwrap();
    assert!(locked(&session.peer.pending).is_empty());
    client.close().await;
}

#[tokio::test]
async fn a_dead_child_fails_every_call_until_closed() {
    let app = app();
    let client = stdio("modern").await;
    let silent = json!({"reply": "silent"});
    let die = json!({"reply": "die"});
    let kept = client.list_tools(&app, None).await;
    let (waiting, dying) = tokio::join!(
        client.call_tool(&app, "echo", &silent, 30.0),
        client.call_tool(&app, "echo", &die, 30.0)
    );
    assert!(unknown_effect(&waiting) && unknown_effect(&dying));
    assert_eq!(client.initialize(&app).await["protocolVersion"], MODERN);
    assert_eq!(client.list_tools(&app, None).await, kept);
    assert_eq!(
        client.list_tools(&app, Some("{}")).await,
        json!({"error": {"code": -32000, "message": "Connection closed"}})
    );
    client.close().await;
    assert!(client.session.lock().await.is_none());
}

#[tokio::test]
async fn a_child_gets_its_own_settings_but_none_of_the_servers_secrets() {
    let path = std::env::var("PATH").unwrap();
    let app = App::for_test(
        "",
        &[
            ("PATH", &path),
            ("TOK", "sek"),
            ("PLAIN", "p"),
            ("OTHER_API_KEY", "hidden"),
        ],
    );
    let args = json!(["-c", SERVER, "modern"]);
    let env = json!({"MY_API_KEY": "Bearer ${TOK}"});
    let client = McpClient::stdio("python3", &args, &env, Some("/"));
    let reply = client
        .call_tool(&app, "echo", &json!({"reply": "env"}), 5.0)
        .await;
    let got = &reply["result"]["structuredContent"];
    assert_eq!(
        (&got["MY_API_KEY"], &got["PLAIN"]),
        (&json!("Bearer sek"), &json!("p"))
    );
    assert_eq!(got.get("OTHER_API_KEY"), None);
    client.close().await;

    for args in [json!([1]), json!(5)] {
        let client = McpClient::stdio("python3", &args, &env, None);
        let said = client.initialize(&app).await;
        assert_eq!(
            said["error"]["message"],
            "the server's args must be a list of strings"
        );
    }
    for (args, read) in [
        (json!("a é"), &["a", " ", "é"][..]),
        (json!({"-k": 1, "l": 2}), &["-k", "l"]),
        (json!(""), &[]),
    ] {
        let launch = Launch::plan(&app, "x", &args, &env).unwrap_or_else(|_| panic!("{args}"));
        assert_eq!(launch.args, read);
    }
}

fn shell(script: &str) -> Launch {
    let path = std::env::var("PATH").unwrap();
    Launch {
        command: "sh".into(),
        args: vec!["-c".into(), script.into()],
        env: HashMap::from([("PATH".to_owned(), path)]),
    }
}

async fn wait_for_pid(file: &std::path::Path) -> i32 {
    loop {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|t| t.trim().parse().ok())
        {
            return pid;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

/// Whether the process is still running (one that only waits to be reaped is not).
fn runs(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit(')')
            .next()
            .unwrap()
            .trim_start()
            .starts_with('Z')
    })
}

/// A killed grandchild is gone a moment after the signal, not with it.
async fn ended(pid: i32) {
    let gone = async {
        while runs(pid) {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(2), gone).await.unwrap();
}

#[tokio::test]
async fn ending_a_session_ends_the_whole_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pid");
    // The child ignores its closed input and SIGTERM, and so does its own child.
    let stubborn = format!(
        "trap '' TERM; sleep 300 & echo $! > {}; wait; wait",
        file.display()
    );
    let session = Session::stdio(shell(&stubborn), None).unwrap();
    let pid = wait_for_pid(&file).await;
    assert!(runs(pid));
    session.end().await;
    ended(pid).await;

    std::fs::remove_file(&file).unwrap();
    let session = Session::stdio(shell(&stubborn), None).unwrap();
    let pid = wait_for_pid(&file).await;
    drop(session);
    timeout(Duration::from_secs(5), async {
        while runs(pid) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dropping a session leaves its processes");
}

#[tokio::test]
async fn a_command_that_cannot_start_is_reported() {
    let why = |command: &str, cwd| {
        let mut launch = shell("");
        launch.command = command.into();
        Session::stdio(launch, cwd).err().unwrap().message
    };
    let missing = "[Errno 2] No such file or directory: ";
    assert_eq!(
        why("/nowhere/server", None),
        format!("{missing}'/nowhere/server'")
    );
    assert_eq!(why("sh", Some("/nowhere")), format!("{missing}'/nowhere'"));
    // Not blamed on the command: the byte may stand in a setting.
    let mut launch = shell("");
    launch.env.insert("A".into(), "x\0y".into());
    let said = Session::stdio(launch, None).err().unwrap().message;
    assert_eq!(said, "embedded null byte");
    assert_eq!(why("/a\0b", None), said);
    let file = tempfile::NamedTempFile::new().unwrap();
    let file = file.path().to_str().unwrap();
    assert_eq!(
        why("sh", Some(file)),
        format!("[Errno 20] Not a directory: '{file}'")
    );
    // The superuser may enter every folder, so this shows only for others.
    if unsafe { libc::geteuid() } != 0 {
        assert_eq!(
            why("sh", Some("/root")),
            "[Errno 13] Permission denied: '/root'"
        );
    }
}

#[tokio::test]
async fn settings_python_cannot_send_are_refused_before_a_server_starts() {
    let app = App::for_test("", &[("TOKEN", "sécret")]);
    let client = McpClient::stdio("sh", &json!([]), &json!({"A=B": "x"}), None);
    assert_eq!(
        client.initialize(&app).await["error"]["message"],
        "illegal environment variable name"
    );
    let (web, at) = web("modern").await;
    for (headers, transport) in [
        (json!({"X-A": "${TOKEN}"}), "http"),
        (json!({"X-A": "${TOKEN}"}), "sse"),
    ] {
        let client = McpClient::http(&at, &headers, transport);
        assert_eq!(
            client.initialize(&app).await["error"]["message"],
            "the header \"X-A\" holds text that is not ASCII"
        );
    }
    assert!(web.sent().is_empty());
}

#[test]
fn templates_expand_from_the_environment() {
    let app = App::for_test("", &[("TOKEN_A", "secret"), ("lower", "x")]);
    let source =
        json!({"Authorization": "Bearer ${TOKEN_A}", "B": "${GONE}-${lower}", "N": 3, "T": true});
    let expected = [
        ("Authorization", "Bearer secret"),
        ("B", "-${lower}"),
        ("N", "3"),
        ("T", "True"),
    ];
    assert_eq!(
        mcp_render_headers(&app, &source),
        expected.map(|(name, value)| (name.to_owned(), value.to_owned()))
    );
    assert!(mcp_render_headers(&app, &Value::Null).is_empty());
}

#[test]
fn the_gatekeeper_runs_the_server_when_the_sandbox_is_on() {
    let gate = tempfile::NamedTempFile::new().unwrap();
    let toml = "[security.mcp_sandbox]\nenable = true\nwrite_allowed_paths = ['/a', '/b']";
    let run = |toml: &str, env: &[(&str, &str)], gate: &std::path::Path| {
        shell("x").confined(&App::for_test(toml, env), gate)
    };
    let on = run(toml, &[], gate.path());
    assert_eq!(on.command, gate.path().to_str().unwrap());
    assert_eq!(on.args, ["sh", "-c", "x"]);
    assert_eq!(on.env["MIOS_MCP_SANDBOX"], "true");
    assert_eq!(on.env["MIOS_WRITE_ALLOWED_PATHS"], "/a:/b");
    assert_eq!(
        run("", &[("MIOS_MCP_SANDBOX", "1")], gate.path())
            .args
            .len(),
        3
    );
    for off in [
        run(toml, &[("MIOS_MCP_SANDBOX", "Off")], gate.path()),
        run("", &[], gate.path()),
        run(toml, &[], std::path::Path::new("/nowhere/gate")),
    ] {
        assert_eq!(off.command, "sh");
        assert!(!off.env.contains_key("MIOS_MCP_SANDBOX"));
    }
}

// ---- HTTP --------------------------------------------------------------------------------------

/// The compressed replies a client takes, as the Python names them.
const ENCODINGS: &str = "gzip, deflate";

/// Method, path, headers (without those every client sends) and body.
type Seen = (String, String, HashMap<String, String>, Value);

#[derive(Clone, Default)]
struct Web {
    mode: &'static str,
    log: Arc<Mutex<Vec<Seen>>>,
    /// The open stream of the SSE mode.
    stream: Arc<Mutex<Option<mpsc::Sender<String>>>>,
}

impl Web {
    fn sent(&self) -> Vec<Seen> {
        locked(&self.log).clone()
    }
}

fn reply(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn as_json(status: u16, body: String) -> Response {
    let kind = [("content-type", "application/json")];
    (StatusCode::from_u16(status).unwrap(), kind, body).into_response()
}

fn as_events(body: String) -> Response {
    ([("content-type", "text/event-stream; charset=utf-8")], body).into_response()
}

async fn serve(
    State(web): State<Web>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let shown = headers
        .iter()
        .filter(|(name, _)| {
            !["host", "content-length", "content-type", "user-agent"].contains(&name.as_str())
        })
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    let path = uri.path().to_owned();
    locked(&web.log).push((method.to_string(), path.clone(), shown, body.clone()));
    let (id, legacy) = (&body["id"], web.mode == "legacy");
    if web.mode == "moved" && path == "/mcp" {
        return (StatusCode::TEMPORARY_REDIRECT, [("location", "/mcp/")]).into_response();
    }
    if web.mode == "away" {
        let to = [("location", "http://u:pw@127.0.0.2:1/mcp?key=k")];
        return (StatusCode::TEMPORARY_REDIRECT, to).into_response();
    }
    if web.mode == "broken" {
        return (StatusCode::INTERNAL_SERVER_ERROR, "<h1>").into_response();
    }
    match (method.as_str(), body["method"].as_str().unwrap_or("")) {
        ("GET", _) if headers.contains_key("last-event-id") => {
            let id = locked(&web.log).iter().rev().find_map(|row| row.3["id"].as_i64());
            as_events(format!(
                "data: {}\n\n",
                reply(&json!(id), json!({"content": [], "resultType": "complete"}))
            ))
        }
        ("GET", _) => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        ("DELETE", _) => StatusCode::OK.into_response(),
        (_, "server/discover") if legacy => as_json(
            400,
            json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "no session"}}).to_string(),
        ),
        (_, "server/discover") => as_json(
            200,
            reply(id, json!({"supportedVersions": [MODERN], "capabilities": {},
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "s", "version": "1"}}})),
        ),
        (_, "initialize") => {
            let info = json!({"name": "old", "version": "0"});
            let result = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": info});
            let mut response = as_json(200, reply(id, result));
            response.headers_mut().insert("mcp-session-id", "abc".parse().unwrap());
            response
        }
        (_, "tools/list") => {
            let schema = json!({"type": "object", "properties": {"r": {"type": "string", "x-mcp-header": "Region"}}});
            let mut page = json!({"tools": [{"name": "q", "inputSchema": schema}]});
            if !legacy {
                page["resultType"] = json!("complete");
                page["ttlMs"] = json!(0);
                page["cacheScope"] = json!("private");
            }
            as_json(200, reply(id, page))
        }
        (_, "tools/call") => {
            let result = json!({"content": [], "resultType": "complete"});
            match body["params"]["name"].as_str().unwrap() {
                "stale" if locked(&web.log).len() == 2 => as_json(
                    400,
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32020, "message": "headers"}}).to_string(),
                ),
                "gone" => StatusCode::NOT_FOUND.into_response(),
                "cut" => as_events("id: 7\nretry: 10\ndata:\n\n".into()),
                "dies" => {
                    let pieces = [Ok("data: {".to_owned()), Err(std::io::Error::other("cut"))];
                    let kind = [("content-type", "text/event-stream")];
                    (kind, Body::from_stream(futures_util::stream::iter(pieces))).into_response()
                }
                "slow" => {
                    sleep(Duration::from_secs(30)).await;
                    as_json(200, reply(id, result))
                }
                "other" => as_json(200, reply(&json!(999), result)),
                _ => as_events(format!(
                    "event: message\ndata: {}\n\ndata: {}\n\n",
                    json!({"jsonrpc": "2.0", "id": "srv", "method": "ping"}),
                    reply(id, result)
                )),
            }
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn web(mode: &'static str) -> (Web, String) {
    let web = Web {
        mode,
        ..Web::default()
    };
    let router = Router::new().fallback(any(serve)).with_state(web.clone());
    (web, listen(router).await)
}

async fn listen(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    at
}

fn named(rows: &[(&str, &str)]) -> HashMap<String, String> {
    rows.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Requests the server saw, once there are at least `n`.
async fn sent(web: &Web, n: usize) -> Vec<Seen> {
    timeout(Duration::from_secs(5), async {
        while web.sent().len() < n {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{:?}", web.sent()));
    web.sent()
}

#[tokio::test]
async fn the_modern_wire_is_that_of_the_python_client() {
    let (web, at) = web("modern").await;
    let app = app();
    let headers = json!({"Authorization": "Bearer ${TOK}", "ACCEPT": "x"});
    let client = McpClient::http(&format!("{at}/mcp/"), &headers, "http");
    assert_eq!(
        client.list_tools(&app, None).await["result"]["tools"][0]["name"],
        "q"
    );
    let arguments = json!({"r": "é x"});
    let reply = client.call_tool(&app, "q", &arguments, 5.0).await;
    assert_eq!(
        reply["result"],
        json!({"content": [], "isError": false, "resultType": "complete"})
    );
    let sent = sent(&web, 4).await;
    let (method, path, headers, body) = &sent[2];
    assert_eq!((method.as_str(), path.as_str()), ("POST", "/mcp"));
    assert_eq!(
        *headers,
        named(&[
            ("authorization", "Bearer sek"),
            ("accept", "application/json, text/event-stream"),
            ("accept-encoding", ENCODINGS),
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "tools/call"),
            ("mcp-name", "q"),
            ("mcp-param-region", "=?base64?w6kgeA==?="),
        ])
    );
    assert_eq!(
        (&body["id"], &body["params"]["arguments"]),
        (&json!(3), &arguments)
    );
    assert_eq!(
        sent[3].3,
        json!({"jsonrpc": "2.0", "id": "srv",
               "error": {"code": -32601, "message": "Method not found", "data": "ping"}})
    );
    client.close().await;
    assert_eq!(web.sent().len(), 4, "no session, so nothing to end");
}

#[tokio::test]
async fn an_older_server_gets_a_session() {
    let (web, at) = web("legacy").await;
    let app = app();
    let client = McpClient::http(&format!("{at}/mcp"), &json!({}), "http");
    let info = client.initialize(&app).await;
    assert_eq!(info["protocolVersion"], "2025-06-18");
    assert_eq!(info["serverInfo"]["websiteUrl"], Value::Null);
    client.list_tools(&app, None).await;
    assert!(unknown_effect(
        &client.call_tool(&app, "slow", &json!({}), 0.2).await
    ));
    let requests = sent(&web, 7).await;
    client.close().await;
    let shown: Vec<_> = web
        .sent()
        .iter()
        .map(|row| format!("{} {}", row.0, row.3["method"].as_str().unwrap_or("-")))
        .collect();
    for (at, expected) in [
        (0, "POST server/discover"),
        (1, "POST initialize"),
        (6, "POST notifications/cancelled"),
        (7, "DELETE -"),
    ] {
        assert_eq!(shown[at], expected, "{shown:?}");
    }
    assert!(
        shown.contains(&"GET -".to_owned())
            && shown.contains(&"POST notifications/initialized".to_owned())
    );
    // The handshake must not carry the version the probe offered.
    assert_eq!(
        requests[1].2,
        named(&[
            ("accept", "application/json, text/event-stream"),
            ("accept-encoding", ENCODINGS),
        ])
    );
    let session = named(&[
        ("accept", "application/json, text/event-stream"),
        ("accept-encoding", ENCODINGS),
        ("mcp-session-id", "abc"),
        ("mcp-protocol-version", "2025-06-18"),
    ]);
    assert_eq!(requests[6].2, session);
    assert_eq!(
        requests[6].3["params"],
        json!({"requestId": 4, "reason": "timed out after 0.2s"})
    );
    let listed = requests
        .iter()
        .find(|row| row.3["method"] == "tools/list")
        .unwrap();
    assert_eq!((&listed.2, listed.3.get("params")), (&session, None));
}

#[tokio::test]
async fn a_failed_http_call_leaves_the_connection_usable() {
    let (_, at) = web("modern").await;
    let app = app();
    let client = McpClient::http(&format!("{at}/mcp"), &json!({}), "http");
    for (name, limit) in [("gone", 5.0), ("dies", 5.0), ("other", 0.3)] {
        let reply = client.call_tool(&app, name, &json!({}), limit).await;
        assert!(unknown_effect(&reply), "{name}: {reply}");
    }
    // Its stream broke off after an id, and was taken up again from there.
    for name in ["cut", "q"] {
        let reply = client.call_tool(&app, name, &json!({}), 5.0).await;
        assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    }
}

#[tokio::test]
async fn a_reply_to_another_request_leaves_the_call_waiting() {
    let (web, at) = web("legacy").await;
    let app = app();
    let client = McpClient::http(&format!("{at}/mcp"), &json!({}), "http");
    let asked = Instant::now();
    let reply = client.call_tool(&app, "other", &json!({}), 0.5).await;
    assert!(unknown_effect(&reply), "{reply}");
    assert!(asked.elapsed() >= Duration::from_millis(500));
    timeout(Duration::from_secs(5), async {
        let told = |row: &Seen| {
            row.3["method"] == "notifications/cancelled"
                && row.3["params"]["reason"] == "timed out after 0.5s"
        };
        while !web.sent().iter().any(told) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the server is told that nobody waits any more");
}

#[tokio::test]
async fn redirects_stay_on_the_server_and_errors_hold_no_secret() {
    let app = app();
    let (_, at) = web("moved").await;
    let headers = json!({"Authorization": "Bearer ${TOK}"});
    let client = McpClient::http(&format!("{at}/mcp"), &headers, "http");
    assert_eq!(client.initialize(&app).await["protocolVersion"], MODERN);

    let (away, at) = web("away").await;
    let client = McpClient::http(&format!("{at}/mcp"), &headers, "http");
    let said = client.initialize(&app).await["error"]["message"].to_string();
    assert!(
        said.contains("Redirect to http://127.0.0.2:1/mcp not followed"),
        "{said}"
    );
    assert_eq!(away.sent().len(), 2, "the probe and the handshake");

    let (_, at) = web("broken").await;
    let client = McpClient::http(&at, &headers, "http");
    assert_eq!(
        client.initialize(&app).await,
        json!({"error": {"code": -32000, "message": "Server returned an error response"}})
    );
    let client = McpClient::http("http://127.0.0.1:1/mcp?key=k", &headers, "http");
    assert_eq!(
        client.call_tool(&app, "q", &json!({}), 5.0).await,
        json!({"error": {"code": -32000, "message": "HTTP request failed: cannot connect"}})
    );
}

#[tokio::test]
async fn refused_headers_are_learned_again_once() {
    let (web, at) = web("modern").await;
    let app = app();
    let client = McpClient::http(&format!("{at}/mcp"), &json!({}), "http");
    let reply = client.call_tool(&app, "stale", &json!({}), 5.0).await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let methods: Vec<_> = web
        .sent()
        .iter()
        .map(|row| row.3["method"].clone())
        .collect();
    assert_eq!(methods[1..4], ["tools/call", "tools/list", "tools/call"]);
}

async fn serve_sse(
    State(web): State<Web>,
    method: Method,
    headers: HeaderMap,
    body: String,
) -> Response {
    if method == Method::GET {
        assert_eq!(headers["accept"], "text/event-stream");
        let (send, receive) = mpsc::channel(8);
        let endpoint = match web.mode {
            "stolen" => "http://127.0.0.2:1/post",
            _ => "post?sessionId=1",
        };
        send.try_send(format!("event: endpoint\ndata: {endpoint}\n\n"))
            .unwrap();
        *locked(&web.stream) = Some(send);
        let pieces = futures_util::stream::unfold(receive, |mut receive| async move {
            Some((Ok::<_, std::io::Error>(receive.recv().await?), receive))
        });
        let kind = [("content-type", "text/event-stream")];
        return (kind, Body::from_stream(pieces)).into_response();
    }
    assert_eq!(headers["authorization"], "Bearer sek");
    let body: Value = serde_json::from_str(&body).unwrap();
    let result = match body["method"].as_str().unwrap() {
        "server/discover" => json!({"error": {"code": -32601, "message": "no"}}),
        "initialize" => json!({"result": {"protocolVersion": "2024-11-05", "capabilities": {},
                                          "serverInfo": {"name": "e", "version": "0"}}}),
        "tools/list" => json!({"result": {"tools": []}}),
        "tools/call" if body["params"]["name"] == "end" => {
            *locked(&web.stream) = None;
            return StatusCode::ACCEPTED.into_response();
        }
        "tools/call" => return StatusCode::BAD_GATEWAY.into_response(),
        _ => return StatusCode::ACCEPTED.into_response(),
    };
    let mut message = json!({"jsonrpc": "2.0", "id": body["id"]});
    message
        .as_object_mut()
        .unwrap()
        .extend(result.as_object().unwrap().clone());
    let stream = locked(&web.stream).clone().unwrap();
    stream
        .send(format!("event: message\ndata: {message}\n\n"))
        .await
        .unwrap();
    StatusCode::ACCEPTED.into_response()
}

#[tokio::test]
async fn legacy_sse_replies_on_the_stream() {
    let app = app();
    let headers = json!({"Authorization": "Bearer ${TOK}"});
    let start = |mode| async move {
        let web = Web {
            mode,
            ..Web::default()
        };
        listen(Router::new().fallback(any(serve_sse)).with_state(web)).await
    };
    let at = start("sse").await;
    for name in ["end", "refused"] {
        let client = McpClient::http(&format!("{at}/sse"), &headers, "sse");
        assert_eq!(
            client.initialize(&app).await["protocolVersion"],
            "2024-11-05"
        );
        assert_eq!(
            client.list_tools(&app, None).await["result"]["tools"],
            json!([])
        );
        // The stream ends, or a message is refused: either way the call fails at once.
        assert!(unknown_effect(
            &client.call_tool(&app, name, &json!({}), 60.0).await
        ));
        assert_eq!(
            client.list_tools(&app, None).await["error"]["message"],
            "Connection closed"
        );
        client.close().await;
        assert!(client.initialize(&app).await["protocolVersion"].is_string());
    }
    let client = McpClient::http(&format!("{}/sse", start("stolen").await), &headers, "sse");
    assert_eq!(
        client.initialize(&app).await["error"]["message"],
        "Endpoint origin does not match connection origin"
    );
}

async fn events(pieces: &[&str]) -> Result<Vec<(String, String, String, Option<u64>)>, Broken> {
    let pieces: Vec<_> = pieces.iter().map(|p| Ok(p.as_bytes().to_vec())).collect();
    let mut events = Events::of(Box::pin(futures_util::stream::iter(pieces)));
    let mut all = Vec::new();
    while let Some(Event {
        name,
        data,
        id,
        retry_ms,
    }) = events.next().await?
    {
        all.push((name, data, id, retry_ms));
    }
    Ok(all)
}

#[tokio::test]
async fn events_are_split_as_the_standard_says() {
    let row = |name: &str, data: &str, id: &str, retry| {
        (name.to_owned(), data.to_owned(), id.to_owned(), retry)
    };
    assert_eq!(
        events(&[
            "\n: hi\r\nid: 1\r",
            "\ndata: a\rdata:b\r\r\nev",
            "ent: x\nretry: 5\ndata\n\ndata: lost\n"
        ])
        .await,
        Ok(vec![
            row("message", "a\nb", "1", None),
            row("x", "", "1", Some(5))
        ])
    );
    let long = "x".repeat(600_000);
    assert_eq!(events(&["data: ", &long, &long]).await, Err(Broken::TooBig));
    let two = format!("data: {long}\n\n");
    assert_eq!(events(&[&two, &two]).await.map(|all| all.len()), Ok(2));
}

#[test]
fn messages_are_told_apart_as_in_python() {
    let kind = |text: &str| match Message::parse(text.as_bytes()) {
        None => "none".to_owned(),
        Some(Message::Request { .. }) => "request".into(),
        Some(Message::Notice { .. }) => "notice".into(),
        Some(Message::Reply { id, outcome }) => match outcome {
            Ok(_) => format!("{id:?} result"),
            Err(why) => format!("{id:?} {}", why.code),
        },
    };
    let error = r#""error":{"code":"1","message":"m"}"#;
    for (rest, expected) in [
        (format!(r#""id":1,"result":{{}},{error}"#), "Some(1) 1"),
        (format!(r#""id":null,"method":"m",{error}"#), "None 1"),
        (error.to_owned(), "none"),
        (r#""id":" 1 ","result":{}"#.into(), "Some(1) result"),
        (r#""id":1.0,"result":{}"#.into(), "none"),
        (r#""id":1,"method":"m","result":{}"#.into(), "request"),
        (r#""id":true,"method":"m"}"#.replace('}', ""), "notice"),
        (
            r#""id":1,"result":{"a":[NaN,-Infinity]}"#.into(),
            "Some(1) result",
        ),
        (r#""id":1,"result":{"a":-NaN}"#.into(), "none"),
    ] {
        let text = format!(r#"{{"jsonrpc":"2.0",{rest}}}"#);
        assert_eq!(kind(&text), expected, "{text}");
    }
}

#[tokio::test]
async fn a_result_is_checked_by_the_newest_dialect_when_its_own_is_unknown() {
    let client = stdio("modern").await;
    let (session, _) = client.session.lock().await.clone().unwrap();
    let check = |schema: Value, content: Value| {
        let tool = Listed {
            output_schema: Some(schema),
            validator: OnceLock::new(),
            mirrored: Vec::new(),
        };
        locked(&session.tools).insert("t".into(), Arc::new(tool));
        let session = session.clone();
        async move {
            session
                .check_output("t", Some(&content), None)
                .await
                .is_ok()
        }
    };
    let odd = json!({"$schema": "https://example.invalid/own", "required": ["n"]});
    assert!(check(odd.clone(), json!({"n": 1})).await);
    assert!(!check(odd, json!({})).await);
    client.close().await;
}

#[tokio::test]
async fn a_user_in_the_url_replaces_the_configured_authorization() {
    let (web, at) = web("modern").await;
    let url = format!("{}/mcp", at.replace("//", "//us:pw@"));
    let client = McpClient::http(&url, &json!({"authorization": "Bearer ${TOK}"}), "http");
    client.initialize(&app()).await;
    let sent = web.sent();
    assert_eq!(sent[0].2["authorization"], "Basic dXM6cHc=");
}
