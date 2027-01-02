// AI-hint: Tests the MCP client against a stub child process and loopback HTTP servers, with results recorded from the Python client.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport/gold.json
use super::web::{Broken, Event, Events};
use super::*;
use crate::{
    dispatch::Without, kernel::config::toml_section,
    transport::mcp_schema::convert_mcp_to_openai_schema,
};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Router,
};
use mios_runtime::shared::mios_callers::{Refusal, Seal};
use std::path::Path;

/// A stub MCP server: a call replies with its "reply" argument, a listing with its cursor.
pub(in crate::transport) const SERVER: &str = r#####"
import json, os, sys, time
modern = sys.argv[1] == "modern"
def out(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
seen, waits, given = [], 0, []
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
        elif isinstance(reply, dict) and "ask" in reply:
            out({"id": "a", "method": "elicitation/create", "params": reply["ask"]})
            reply = {"content": [], "structuredContent": json.loads(sys.stdin.readline())}
        elif isinstance(reply, dict) and "rounds" in reply:
            back = {k: params[k] for k in ("inputResponses", "requestState") if k in params}
            given = given + [back] if back else []
            rounds = reply["rounds"]
            if rounds[0] == "ask":
                url = {"mode": "url", "message": "m", "url": "u"}
                rounds = [{"inputRequests": {"b": {"method": "elicitation/create", "params": url}}}] * rounds[1]
            reply = {"content": [], "structuredContent": {"given": given}}
            if len(given) < len(rounds):
                reply = {"resultType": "input_required", **rounds[len(given)]}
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
        elif reply == "stray byte":
            sys.stdout.buffer.write(b'{"jsonrpc":"2.0","id":%d,"result":{"content":[],"resultType":"complete","structuredContent":{"a":"\xff"}}}\n' % i)
            sys.stdout.buffer.flush()
            continue
        elif reply == "beyond":
            print('{"jsonrpc":"2.0","id":%d,"result":{"content":[],"resultType":"complete","structuredContent":{"a":1e999}}}' % i, flush=True)
            continue
        elif reply == "silent":
            continue
        elif reply == "die":
            os._exit(1)
        if modern:
            reply = {"resultType": "complete", **reply}
        out({"id": i, "result": reply})
"#####;

/// Its own environment is that of the app, less the app's secrets, and these settings.
fn stdio(mode: &str) -> McpClient {
    let env = json!({"MY_API_KEY": "Bearer ${TOK}"});
    McpClient::stdio("python3", &json!(["-c", SERVER, mode]), &env, Some("/"))
}

fn app() -> Arc<App> {
    let path = std::env::var("PATH").unwrap();
    let env = [
        ("PATH", &*path),
        ("TOK", "sek"),
        ("TOKEN_2", "secret"),
        ("ODD", "sécret"),
        ("PLAIN", "p"),
        ("OTHER_API_KEY", "hidden"),
        ("lower", "x"),
        ("QUOTED", "'q'"),
        ("NESTED", "${TOK}"),
    ];
    App::for_test("", &env)
}

/// A table with one row a line and ` | ` between its columns.
#[track_caller]
pub(in crate::transport) fn rows<const N: usize>(table: &str) -> Vec<[&str; N]> {
    let lines = table.lines().map(str::trim).filter(|line| !line.is_empty());
    lines
        .map(|line| line.split(" | ").collect::<Vec<_>>().try_into().unwrap())
        .collect()
}

#[track_caller]
pub(in crate::transport) fn data(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|why| panic!("{text}: {why}"))
}

fn unknown_effect() -> Value {
    json!({"error": {"code": -32001, "outcome": "unknown_effect",
                     "message": "MCP call outcome unknown; reconcile before retrying"}})
}

/// Requests in the order they came, their sorted lines, and the last one of each method.
fn told(rows: Vec<Value>) -> Value {
    let method = |row: &Value| row["body"]["method"].as_str().unwrap_or("-").to_owned();
    let line = |row: &Value| format!("{} {}", row["line"].as_str().unwrap_or(""), method(row));
    let lines: Vec<_> = rows.iter().map(|row| line(row).trim().to_owned()).collect();
    let mut sorted = lines.clone();
    sorted.sort();
    let last: Map<_, _> = rows.iter().map(|row| (method(row), row.clone())).collect();
    json!({"lines": lines, "sorted": sorted, "sent": rows, "last": last})
}

/// Asks `client` line by line: what to ask, where to look in the reply (a JSON pointer), what is there.
async fn play(label: &str, client: &McpClient, web: &Web, script: &str) {
    let app = &app();
    for [ask, at, expected] in rows(script) {
        let echo = |reply: &str| json!({ "reply": reply });
        let reply = match ask.splitn(4, ' ').collect::<Vec<_>>()[..] {
            ["init"] => client.initialize(app).await,
            ["list"] => client.list_tools(app, None).await,
            ["list", cursor] => client.list_tools(app, Some(cursor)).await,
            ["call", name, limit, arguments] => {
                let limit = limit.parse().unwrap();
                client.call_tool(app, name, &data(arguments), limit).await
            }
            ["drop", what] => {
                let arguments = echo(what);
                let call = client.call_tool(app, "echo", &arguments, 60.0);
                timeout(Duration::from_millis(200), call)
                    .await
                    .is_err()
                    .into()
            }
            ["both", one, other] => {
                let (one, other) = (echo(one), echo(other));
                let one = client.call_tool(app, "echo", &one, 60.0);
                let (one, other) = tokio::join!(one, client.call_tool(app, "echo", &other, 60.0));
                json!([one, other])
            }
            ["waiting"] => {
                let (session, _) = client.session.lock().await.clone().unwrap();
                let waiting = locked(&session.peer.pending).len();
                waiting.into()
            }
            // What the child read.
            ["read"] => {
                let reply = client.call_tool(app, "echo", &echo("seen"), 5.0).await;
                let rows = reply["result"]["structuredContent"]["seen"]
                    .as_array()
                    .unwrap();
                told(rows.iter().map(|body| json!({ "body": body })).collect())
            }
            // What the web server got, once that are so many requests.
            ["sent", count] => {
                let count = count.parse().unwrap();
                while locked(&web.log).len() < count {
                    sleep(Duration::from_millis(5)).await;
                }
                told(locked(&web.log).clone())
            }
            // From here on the caller may not do this.
            ["without", what] => ctx::set(Without(what.to_owned())).is_none().into(),
            ["close"] => {
                client.close().await;
                client.session.lock().await.is_none().into()
            }
            _ => panic!("{ask}"),
        };
        let expected = match expected {
            "UNKNOWN" => unknown_effect(),
            "BOTH UNKNOWN" => json!([unknown_effect(), unknown_effect()]),
            "CLOSED" => json!({"error": {"code": -32000, "message": "Connection closed"}}),
            "LISTING" => {
                json!({"result": {"ttlMs": 60000, "cacheScope": "private", "resultType": "complete", "tools": [
                    {"name": "typed", "inputSchema": {"type": "object"},
                     "outputSchema": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}},
                    {"name": "echo", "inputSchema": {"type": "object"}}]}})
            }
            text => data(text),
        };
        let found = reply.pointer(at).unwrap_or(&Value::Null);
        assert_eq!(*found, expected, "{label}: {ask} {at}\n{reply}");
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

/// Waits until the process is gone; one that only waits to be reaped is.
async fn ended(pid: i32) {
    let state = || {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit(')').next()?.trim_start().chars().next()
    };
    while state().is_some_and(|state| state != 'Z') {
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_child_process_is_started_asked_and_ended() {
    let app = app();
    // Results and field order, which is what a model reads, are those of the Python client.
    let gold = data(include_str!("gold.json"));
    for mode in ["modern", "legacy"] {
        let client = stdio(mode);
        assert_eq!(client.initialize(&app).await, gold[format!("init_{mode}")]);
        client.list_tools(&app, None).await;
        let of_mode = |rows: &Value| {
            let rows = rows.as_array().unwrap().iter();
            rows.filter(|row| row[0] == mode)
                .cloned()
                .collect::<Vec<_>>()
        };
        for row in of_mode(&gold["calls"]) {
            let (name, arguments) = (row[1].as_str().unwrap(), json!({"reply": row[2]}));
            let reply = client.call_tool(&app, name, &arguments, 5.0).await;
            let expected = match &row[3] {
                Value::Null => unknown_effect(),
                result => json!({ "result": result }),
            };
            assert_eq!(reply.to_string(), expected.to_string(), "{row}");
        }
        for row in of_mode(&gold["lists"]) {
            let reply = client.list_tools(&app, Some(&row[1].to_string())).await;
            assert_eq!(reply["result"], row[2], "{row} {reply}");
            assert_eq!(row[2].is_null(), reply["error"]["code"] == -32000, "{row}");
        }
        client.close().await;
    }

    for (label, mode, script) in [
        (
            "one session, and a listing kept until the server says it changed",
            "modern",
            r#"init | /protocolVersion | "2026-07-28"
            init | /protocolVersion | "2026-07-28"
            list | /result/tools/1/name | "echo"
            list | /result/tools/1/name | "echo"
            call echo 5 {"reply": "changed"} | /result/isError | false
            list | /result/tools/1/name | "echo"
            read | /lines | ["server/discover", "tools/list", "tools/call", "tools/list", "tools/call"]
            read | /sent/0/body/params/_meta | {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": {"name": "mios-agent-pipe", "version": "2"}, "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}, "url": {}}}}
            close |  | true"#,
        ),
        (
            "a call nobody waits for is cancelled, not repeated, and others go on",
            "legacy",
            r#"call echo 0.2 {"reply": "silent"} |  | UNKNOWN
            drop silent |  | true
            read | /lines | ["server/discover", "initialize", "notifications/initialized", "tools/call", "notifications/cancelled", "tools/call", "notifications/cancelled", "tools/call"]
            read | /sent/4/body/params | {"requestId": 3, "reason": "timed out after 0.2s"}
            read | /sent/6/body/params | {"requestId": 4, "reason": "caller cancelled"}
            waiting |  | 0
            close |  | true"#,
        ),
        (
            "a dead child fails every call until closed",
            "modern",
            r#"list |  | LISTING
            call echo 60 {"reply": "beyond"} | /result/structuredContent | {"a": null}
            call echo 5 {"reply": "stray byte"} | /result/structuredContent | {"a": "\ufffd"}
            both silent die |  | BOTH UNKNOWN
            init | /protocolVersion | "2026-07-28"
            list |  | LISTING
            list {} |  | CLOSED
            close |  | true
            list | /result/tools/1/name | "echo""#,
        ),
        (
            "a server that asks for input is told that there is none",
            "legacy",
            r#"call echo 5 {"reply": {"ask": {"message": "m", "requestedSchema": {"type": "object", "properties": {}}}}} | /result/structuredContent | {"jsonrpc": "2.0", "id": "a", "result": {"action": "decline"}}
            call echo 5 {"reply": {"ask": {"mode": "url", "message": "m", "url": "u", "elicitationId": "1"}}} | /result/structuredContent/result | {"action": "decline"}
            call echo 5 {"reply": {"ask": {"mode": "url", "message": "m", "url": "u"}}} | /result/structuredContent/error | {"code": -32602, "message": "Invalid request parameters", "data": ""}
            call echo 5 {"reply": {"ask": {"mode": null, "message": "m", "requestedSchema": {"type": "object", "properties": {}}}}} | /result/structuredContent/error/code | -32602
            call echo 5 {"reply": {"ask": {"message": "m", "requestedSchema": {"type": "object", "properties": {}}, "_meta": {"progressToken": null}}}} | /result/structuredContent/error/code | -32602
            read | /sent/1/body/params/capabilities | {"elicitation": {"form": {}, "url": {}}}
            close |  | true"#,
        ),
        (
            "so is one that holds its result back until it has an answer",
            "modern",
            r#"call echo 5 {"reply": {"ask": {"message": "m", "requestedSchema": {"type": "object", "properties": {}}}}} | /result/structuredContent/error/code | -32601
            call echo 5 {"reply": {"rounds": [{"requestState": "s", "inputRequests": {"b": {"method": "elicitation/create", "params": {"mode": "url", "message": "m", "url": "u"}}}}, {"requestState": "t"}]}} | /result/structuredContent/given | [{"inputResponses": {"b": {"action": "decline"}}, "requestState": "s"}, {"requestState": "t"}]
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "elicitation/create", "params": {"mode": "url", "message": "m"}}}}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "roots/list"}}}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"inputRequests": {}}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"requestState": 5}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "roots/list", "params": {"mode": "url", "message": "m", "url": "u"}}}, "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "a"}]}]}} | /result/isError | false
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "roots/list"}}, "content": []}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": ["ask", 10]}} | /result/structuredContent/given/9/inputResponses | {"b": {"action": "decline"}}
            call echo 5 {"reply": {"rounds": ["ask", 11]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"requestState": 5, "content": [{"text": "a"}]}]}} |  | UNKNOWN
            call echo 5 {"reply": {"rounds": [{"requestState": 5, "content": [{"type": "text", "text": "a"}]}]}} | /result/content | [{"type": "text", "text": "a"}]
            call echo 5 {"reply": {"rounds": [{"requestState": "s", "content": [], "isError": true}]}} | /result | {"content": [], "isError": true, "resultType": "input_required"}
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "elicitation/create", "params": {"mode": "url", "message": "m", "url": "u"}}}, "content": [], "isError": true}]}} | /result/structuredContent/given | [{"inputResponses": {"b": {"action": "decline"}}}]
            call echo 5 {"reply": {"rounds": [{"inputRequests": {"b": {"method": "elicitation/create", "params": {"mode": "url", "message": "m", "url": "u"}}}, "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}, {"type": "text", "text": "c"}]}]}} | /result/resultType | "input_required"
            close |  | true"#,
        ),
        (
            "its own settings, but none of the app's secrets",
            "modern",
            r#"call echo 5 {"reply": "env"} | /result/structuredContent/MY_API_KEY | "Bearer sek"
            call echo 5 {"reply": "env"} | /result/structuredContent/PLAIN | "p"
            call echo 5 {"reply": "env"} | /result/structuredContent/OTHER_API_KEY | null
            close |  | true"#,
        ),
    ] {
        let client = stdio(mode);
        let web = Web::default();
        let play = play(label, &client, &web, script);
        timeout(Duration::from_secs(30), play).await.expect(label);
    }

    for [configured, switch, server, protocol, lines] in rows(
        r#"- | - | modern | 2026-07-28 | ["server/discover", "tools/call"]
        2026-07-28 | - | modern | 2026-07-28 | ["tools/call"]
        2026-07-28 | 'auto' | legacy | 2025-11-25 | ["server/discover", "initialize", "notifications/initialized", "tools/call"]
        2026-07-28 | legacy | legacy | 2025-11-25 | ["initialize", "notifications/initialized", "tools/call"]
        2025-11-25 | - | legacy | mode must be 'legacy', 'auto', or one of ['2026-07-28']; got '2025-11-25' ('2025-11-25' is a handshake-era version; use mode='legacy') | null
        - | new | legacy | mode must be 'legacy', 'auto', or one of ['2026-07-28']; got 'new' | null"#,
    ) {
        let label = format!("{configured} {switch}");
        let env = |name: &str| std::env::var(name).unwrap();
        let switch = [
            ("PATH", &*env("PATH")),
            ("MIOS_MCP_PROTOCOL_VERSION", switch),
        ]
        .into_iter()
        .filter(|(_, value)| *value != "-")
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect::<Vec<_>>();
        let switch: Vec<_> = switch.iter().map(|(n, v)| (&**n, &**v)).collect();
        let toml = match configured {
            "-" => String::new(),
            version => format!("[mcp]\nprotocol_version = {version:?}"),
        };
        let app = App::for_test(&toml, &switch);
        let client = stdio(server);
        let opened = client.initialize(&app).await;
        let said = [&opened["protocolVersion"], &opened["error"]["message"]];
        let said = said.into_iter().find(|said| said.is_string());
        assert_eq!(said, Some(&json!(protocol)), "{label}: {opened}");
        let seen = client
            .call_tool(&app, "echo", &json!({"reply": "seen"}), 5.0)
            .await;
        let seen = seen["result"]["structuredContent"]["seen"]
            .as_array()
            .cloned();
        let seen = seen.map(|rows| rows.iter().map(|row| row["method"].clone()).collect());
        assert_eq!(seen.unwrap_or(Value::Null), data(lines), "{label}");
        client.close().await;
    }

    for [args, env, said] in rows(
        r#"[1] | {} | the server's args must be a list of strings
        5 | {} | the server's args must be a list of strings
        [] | {"A=B": "x"} | illegal environment variable name"#,
    ) {
        let client = McpClient::stdio("sh", &data(args), &data(env), None);
        let error = json!({"error": {"code": -32000, "message": said}});
        let started = timeout(Duration::from_secs(30), client.initialize(&app)).await;
        assert_eq!(started.ok(), Some(error), "{args} {env}");
    }
    for [args, read] in rows(
        r#""a é" | ["a", " ", "é"]
        {"-k": 1, "l": 2} | ["-k", "l"]
        "" | []"#,
    ) {
        let launch = Launch::plan(&app, "x", &data(args), &Value::Null);
        assert_eq!(json!(launch.ok().unwrap().args), data(read), "{args}");
    }

    for (label, script, said) in [
        ("ends at once", "exit 1", Some("Connection closed")),
        (
            "says what is no JSON",
            "echo NON JSON STDOUT; sleep 0.5",
            Some("Connection closed"),
        ),
        ("never answers", "sleep 100", None),
    ] {
        let client = McpClient::stdio("sh", &json!(["-c", script]), &json!({}), None);
        let limit = Duration::from_millis(if said.is_some() { 30_000 } else { 500 });
        let opened = timeout(limit, client.initialize(&app)).await.ok();
        let wanted = said.map(|said| json!({"error": {"code": -32000, "message": said}}));
        assert_eq!(opened, wanted, "{label}");
        client.close().await;
        assert!(client.session.lock().await.is_none(), "{label}");
    }

    let file = tempfile::NamedTempFile::new().unwrap();
    let file = file.path().to_str().unwrap();
    let not_a_folder = format!("[Errno 20] Not a directory: '{file}'");
    let null = Some("embedded null byte");
    // The superuser may enter every folder.
    let root = unsafe { libc::geteuid() } == 0;
    let closed = (!root).then_some("[Errno 13] Permission denied: '/root'");
    for (command, cwd, setting, said) in [
        (
            "/nowhere/server",
            None,
            "",
            Some("[Errno 2] No such file or directory: '/nowhere/server'"),
        ),
        (
            "sh",
            Some("/nowhere"),
            "",
            Some("[Errno 2] No such file or directory: '/nowhere'"),
        ),
        ("sh", Some(file), "", Some(&*not_a_folder)),
        ("sh", Some("/root"), "", closed),
        // Not blamed on the command: the byte may stand in a setting.
        ("sh", None, "x\0y", null),
        ("/a\0b", None, "", null),
        ("sh", Some("/"), "x", None),
    ] {
        let mut launch = shell("");
        launch.command = command.into();
        launch.env.insert("A".into(), setting.into());
        let error = Session::stdio(launch, cwd).err().map(|why| why.message);
        assert_eq!(error.as_deref(), said, "{command:?} {cwd:?} {setting:?}");
    }

    // A wrong path would leave every server outside the sandbox without a word.
    assert_eq!(child::GATEKEEPER, "/usr/libexec/mios/mcp-server-runner");
    let gate = Path::new(file);
    let nowhere = Path::new("/nowhere/gate");
    let on = "[security.mcp_sandbox]\nenable = true\nwrite_allowed_paths = ['/a', '/b']";
    for (toml, switch, gate, allowed) in [
        (on, "", gate, Some("/a:/b")),
        ("", "1", gate, Some("")),
        (on, "Off", gate, None),
        (on, "'off'", gate, None),
        ("", "", gate, None),
        (on, "", nowhere, None),
    ] {
        let label = format!("{toml:?} {switch:?} {gate:?}");
        let switch = [("MIOS_MCP_SANDBOX", switch)];
        let env = &switch[usize::from(switch[0].1.is_empty())..];
        let launch = shell("x").confined(&App::for_test(toml, env), gate);
        let mut command = vec![launch.command.as_str()];
        command.extend(launch.args.iter().map(String::as_str));
        let expected = [file, "sh", "-c", "x"];
        assert_eq!(
            command,
            expected[usize::from(allowed.is_none())..],
            "{label}"
        );
        let set = ["MIOS_MCP_SANDBOX", "MIOS_WRITE_ALLOWED_PATHS"];
        let set = set.map(|name| launch.env.get(name).map(String::as_str));
        assert_eq!(set, [allowed.map(|_| "true"), allowed], "{label}");
    }

    // The child ignores its closed input and SIGTERM, and so does its own child.
    for dropped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let at = file.display();
        let stubborn = format!("trap '' TERM; sleep 300 & echo $! > {at}; wait; wait");
        let session = Session::stdio(shell(&stubborn), None).unwrap();
        let read = || {
            std::fs::read_to_string(&file)
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
        };
        while read().is_none() {
            sleep(Duration::from_millis(10)).await;
        }
        let pid = read().unwrap();
        let soon = timeout(Duration::from_millis(100), ended(pid)).await;
        assert!(soon.is_err(), "it runs");
        if dropped {
            drop(session);
        } else {
            session.end().await;
        }
        let limit = Duration::from_secs(if dropped { 5 } else { 2 });
        let gone = timeout(limit, ended(pid)).await;
        assert!(gone.is_ok(), "its processes stay; dropped: {dropped}");
    }

    let client = stdio("modern");
    client.initialize(&app).await;
    let (session, _) = client.session.lock().await.clone().unwrap();
    // A dialect nobody knows is read as the newest one, and a schema without an end fits nothing.
    for [schema, content, fits] in rows(
        r##"{"$schema": "https://example.invalid/own", "required": ["n"]} | {"n": 1} | true
        {"$schema": "https://example.invalid/own", "required": ["n"]} | {} | false
        {"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"n": ["m"]}} | {"n": 1} | false
        {"dependencies": {"n": ["m"]}} | {"n": 1} | true
        {"$ref": "#"} | {} | false"##,
    ) {
        let tool = Listed {
            output_schema: Some(data(schema)),
            mirrored: Vec::new(),
        };
        locked(&session.tools).insert("t".into(), Arc::new(tool));
        let checked = session.check_output("t", Some(&data(content)), None).await;
        assert_eq!(checked.is_ok().to_string(), fits, "{schema} {content}");
    }
    client.close().await;
}

// ---- HTTP --------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Web {
    mode: &'static str,
    /// Line, headers (without those every client sends) and body of each request.
    log: Arc<Mutex<Vec<Value>>>,
    /// The open stream of the SSE mode.
    stream: Arc<Mutex<Option<mpsc::Sender<String>>>>,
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
    let mut shown = json!({});
    for (name, value) in &headers {
        if !["host", "content-length", "content-type", "user-agent"].contains(&name.as_str()) {
            shown[name.as_str()] = json!(value.to_str().unwrap());
        }
    }
    let line = format!("{method} {}", uri.path());
    locked(&web.log).push(json!({"line": line, "headers": shown, "body": body}));
    let (id, legacy) = (&body["id"], web.mode == "legacy");
    if web.mode == "moved" && uri.path() == "/mcp" {
        return (StatusCode::TEMPORARY_REDIRECT, [("location", "/mcp/")]).into_response();
    }
    if let Some(to) = match web.mode {
        "away" => Some("http://u:pw@127.0.0.2:1/mcp?key=k"),
        "elsewhere" => Some("http://127.0.0.2:1/mcp"),
        _ => None,
    } {
        return (StatusCode::TEMPORARY_REDIRECT, [("location", to)]).into_response();
    }
    if web.mode == "broken" {
        return (StatusCode::INTERNAL_SERVER_ERROR, "<h1>").into_response();
    }
    match (method.as_str(), body["method"].as_str().unwrap_or("")) {
        ("GET", _) if headers.contains_key("last-event-id") => {
            let id = locked(&web.log).iter().rev().find_map(|row| row["body"]["id"].as_i64());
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
        "tools/call" if body["params"]["name"] == "beyond" => {
            let id = &body["id"];
            let stream = locked(&web.stream).clone().unwrap();
            let event =
                format!("data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"a\":1e999}}}}\n\n");
            stream.send(event).await.unwrap();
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
async fn a_web_server_is_asked_as_by_the_python_client() {
    for (label, mode, url, headers, script) in [
        (
            "the modern wire",
            "modern",
            "http://AT/mcp/",
            r#"{"Authorization": "Bearer ${TOK}", "ACCEPT": "x"}"#,
            r#"list | /result/tools/0/name | "q"
            call q 5 {"r": "é x"} |  | {"result": {"content": [], "isError": false, "resultType": "complete"}}
            sent 4 | /lines | ["POST /mcp server/discover", "POST /mcp tools/list", "POST /mcp tools/call", "POST /mcp -"]
            sent 4 | /sent/2/headers | {"authorization": "Bearer sek", "accept": "application/json, text/event-stream", "accept-encoding": "gzip, deflate", "mcp-protocol-version": "2026-07-28", "mcp-method": "tools/call", "mcp-name": "q", "mcp-param-region": "=?base64?w6kgeA==?="}
            sent 4 | /sent/2/body/id | 3
            sent 4 | /sent/2/body/params/arguments | {"r": "é x"}
            sent 4 | /sent/3/body | {"jsonrpc": "2.0", "id": "srv", "error": {"code": -32601, "message": "Method not found", "data": "ping"}}
            close |  | true
            sent 4 | /lines/4 | null"#,
        ),
        (
            // The handshake must not carry the version the probe offered.
            "an older server gets a session",
            "legacy",
            "http://AT/mcp",
            "{}",
            r#"init | /protocolVersion | "2025-06-18"
            init | /serverInfo | {"name": "old", "version": "0", "title": null, "description": null, "websiteUrl": null, "icons": null}
            list | /result/tools/0/name | "q"
            call slow 0.2 {} |  | UNKNOWN
            sent 7 | /sorted | ["GET /mcp -", "POST /mcp initialize", "POST /mcp notifications/cancelled", "POST /mcp notifications/initialized", "POST /mcp server/discover", "POST /mcp tools/call", "POST /mcp tools/list"]
            sent 7 | /lines/0 | "POST /mcp server/discover"
            sent 7 | /lines/1 | "POST /mcp initialize"
            sent 7 | /lines/6 | "POST /mcp notifications/cancelled"
            sent 7 | /sent/1/headers | {"accept": "application/json, text/event-stream", "accept-encoding": "gzip, deflate"}
            sent 7 | /sent/6/headers | {"accept": "application/json, text/event-stream", "accept-encoding": "gzip, deflate", "mcp-session-id": "abc", "mcp-protocol-version": "2025-06-18"}
            sent 7 | /sent/6/body/params | {"requestId": 4, "reason": "timed out after 0.2s"}
            sent 7 | /last/tools~1list/headers | {"accept": "application/json, text/event-stream", "accept-encoding": "gzip, deflate", "mcp-session-id": "abc", "mcp-protocol-version": "2025-06-18"}
            sent 7 | /last/tools~1list/body | {"jsonrpc": "2.0", "id": 3, "method": "tools/list"}
            close |  | true
            sent 8 | /lines/7 | "DELETE /mcp -""#,
        ),
        (
            // "cut" breaks off after an id, and is taken up again from there.
            "a failed call leaves the connection usable",
            "modern",
            "http://AT/mcp",
            "{}",
            r#"call gone 5 {} |  | UNKNOWN
            call dies 5 {} |  | UNKNOWN
            call other 0.3 {} |  | UNKNOWN
            call cut 5 {} | /result/isError | false
            call q 5 {} | /result/isError | false"#,
        ),
        (
            "a reply to another request leaves the call waiting",
            "legacy",
            "http://AT/mcp",
            "{}",
            r#"call other 0.5 {} |  | UNKNOWN
            sent 6 | /last/notifications~1cancelled/body/params | {"requestId": 3, "reason": "timed out after 0.5s"}"#,
        ),
        (
            "refused headers are learned again once",
            "modern",
            "http://AT/mcp",
            "{}",
            r#"call stale 5 {} | /result/isError | false
            sent 4 | /lines/0 | "POST /mcp server/discover"
            sent 4 | /lines/1 | "POST /mcp tools/call"
            sent 4 | /lines/2 | "POST /mcp tools/list"
            sent 4 | /lines/3 | "POST /mcp tools/call""#,
        ),
        (
            "what the caller may not do goes along",
            "modern",
            "http://AT/mcp",
            "{}",
            r#"call q 5 {} | /result/isError | false
            sent 1 | /last/tools~1call/headers/mios-without | null
            without desktop |  | true
            call q 5 {} | /result/isError | false
            sent 1 | /last/tools~1call/headers/mios-without | "desktop""#,
        ),
        (
            "a redirect on the server is followed",
            "moved",
            "http://AT/mcp",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init | /protocolVersion | "2026-07-28"
            sent 2 | /sent/1/headers/authorization | "Bearer sek""#,
        ),
        (
            "a redirect to elsewhere is not, and no secret is told",
            "away",
            "http://AT/mcp",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "Redirect to http://127.0.0.2:1/mcp not followed; use that URL as the endpoint if it is the intended server"}}
            sent 2 | /lines | ["POST /mcp server/discover", "POST /mcp initialize"]"#,
        ),
        (
            "nor is one that names no user",
            "elsewhere",
            "http://AT/mcp",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "Redirect to http://127.0.0.2:1/mcp not followed; use that URL as the endpoint if it is the intended server"}}
            sent 2 | /lines | ["POST /mcp server/discover", "POST /mcp initialize"]"#,
        ),
        (
            "a broken server",
            "broken",
            "http://AT",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "Server returned an error response"}}"#,
        ),
        (
            "no server",
            "modern",
            "http://127.0.0.1:1/mcp?key=k",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"call q 5 {} |  | {"error": {"code": -32000, "message": "HTTP request failed: cannot connect"}}
            sent 0 | /lines | []"#,
        ),
        (
            "a user in the URL replaces the configured authorization",
            "modern",
            "http://us:pw@AT/mcp",
            r#"{"authorization": "Bearer ${TOK}"}"#,
            r#"init | /protocolVersion | "2026-07-28"
            sent 1 | /sent/0/headers/authorization | "Basic dXM6cHc=""#,
        ),
        (
            "a header no client can send",
            "modern",
            "http://AT/mcp",
            r#"{"X-A": "${ODD}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "the header \"X-A\" holds text that is not ASCII"}}
            sent 0 | /lines | []"#,
        ),
        (
            "the same over SSE",
            "sse",
            "http://AT/sse",
            r#"{"X-A": "${ODD}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "the header \"X-A\" holds text that is not ASCII"}}
            sent 0 | /lines | []"#,
        ),
        (
            "an SSE stream that ends fails the call at once",
            "sse",
            "http://AT/sse",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init | /protocolVersion | "2024-11-05"
            list | /result/tools | []
            call beyond 60 {} |  | UNKNOWN
            call end 60 {} |  | UNKNOWN
            list |  | CLOSED
            close |  | true
            init | /protocolVersion | "2024-11-05""#,
        ),
        (
            "so does a message the SSE server refuses",
            "sse",
            "http://AT/sse",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init | /protocolVersion | "2024-11-05"
            list | /result/tools | []
            call refused 60 {} |  | UNKNOWN
            list |  | CLOSED
            close |  | true
            init | /protocolVersion | "2024-11-05""#,
        ),
        (
            "SSE messages go to no other server",
            "stolen",
            "http://AT/sse",
            r#"{"Authorization": "Bearer ${TOK}"}"#,
            r#"init |  | {"error": {"code": -32000, "message": "Endpoint origin does not match connection origin"}}"#,
        ),
    ] {
        let web = Web {
            mode,
            ..Web::default()
        };
        let sse = url.ends_with("/sse");
        let router = match sse {
            true => Router::new().fallback(any(serve_sse)),
            false => Router::new().fallback(any(serve)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = url.replace("AT", &listener.local_addr().unwrap().to_string());
        let router = router.with_state(web.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let kind = if sse { "sse" } else { "http" };
        let client = McpClient::http(&url, &data(headers), kind);
        let play = ctx::scope(play(label, &client, &web, script));
        timeout(Duration::from_secs(30), play).await.expect(label);
    }

    let source = data(
        r#"{"Authorization": "Bearer ${TOK}", "B": "${GONE}-${lower}", "C": "${GONE}", "D": "Bearer ${TOKEN_2}", "X-Plain": "v", "N": 3, "T": true, "E": "${QUOTED}${NESTED}"}"#,
    );
    let sent = json!([
        ["Authorization", "Bearer sek"],
        ["B", "-${lower}"],
        ["C", ""],
        ["D", "Bearer secret"],
        ["X-Plain", "v"],
        ["N", "3"],
        ["T", "True"],
        ["E", "q${TOK}"]
    ]);
    for (values, expected) in [(source, sent), (Value::Null, json!([]))] {
        assert_eq!(
            json!(mcp_render_headers(&app(), &values)),
            expected,
            "{values}"
        );
    }

    let long = "x".repeat(600_000);
    let two = format!("data: {long}\n\n");
    let row = |name: &str, data: &str, id: &str, retry| {
        (name.to_owned(), data.to_owned(), id.to_owned(), retry)
    };
    for (label, pieces, expected) in [
        (
            "split anywhere",
            &[
                "\n: hi\r\nid: 1\r",
                "\ndata: a\rdata:b\r\r\nev",
                "ent: x\nretry: 5\ndata\n\ndata: lost\n",
            ][..],
            Ok(vec![
                row("message", "a\nb", "1", None),
                row("x", "", "1", Some(5)),
            ]),
        ),
        (
            "one too long",
            &["data: ", &long, &long],
            Err(Broken::TooBig),
        ),
        (
            "two that are not",
            &[&two, &two],
            Ok(vec![
                row("message", &long, "", None),
                row("message", &long, "", None),
            ]),
        ),
    ] {
        assert!(events(pieces).await == expected, "{label}");
    }

    let kind = |text: &str| match Message::parse(text.as_bytes()) {
        None => "none".to_owned(),
        Some(Message::Request { .. }) => "request".into(),
        Some(Message::Notice { .. }) => "notice".into(),
        Some(Message::Reply { id, outcome }) => match outcome {
            Ok(_) => format!("{id:?} result"),
            Err(why) => format!("{id:?} {}", why.code),
        },
    };
    let deeper = Regex::new(r"DEEP(\d+)").unwrap();
    for [rest, expected] in rows(
        r#""id":1,"result":{},"error":{"code":"1","message":"m"} | Some(1) 1
        "id":null,"method":"m","error":{"code":"1","message":"m"} | None 1
        "error":{"code":"1","message":"m"} | none
        "id":" 1 ","result":{} | Some(1) result
        "id":1.0,"result":{} | none
        "id":1,"method":"m","result":{} | request
        "id":true,"method":"m" | notice
        "id":1,"result":{"a":[NaN,-Infinity]} | Some(1) result
        "id":1,"result":{"a":[1e999,-1e999]} | Some(1) result
        "id":1,"result":{"a":-NaN} | none
        "id":1,"result":{"a":DEEP198} | Some(1) result
        "id":1,"result":{"a":DEEP199} | none
        "id":1,"result":{"a":DEEP100000} | none"#,
    ) {
        let deep = |found: &regex::Captures| {
            let levels = found[1].parse().unwrap();
            format!("{}1{}", "[".repeat(levels), "]".repeat(levels))
        };
        let rest = deeper.replace(rest, deep);
        let text = format!(r#"{{"jsonrpc":"2.0",{rest}}}"#);
        assert_eq!(kind(&text), expected, "{text}");
    }

    // The shipped inventory of MCP endpoints agrees with the code it names.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let read = |file: &Value| std::fs::read_to_string(root.join(file.as_str().unwrap()));
    let shipped = App::for_test(&read(&json!("usr/share/mios/mios.toml")).unwrap(), &[]);
    let shipped = toml_section(&shipped, "mcp")["conformance"].take();
    let true_to_code = |row: &Value| {
        let [markers, callers] =
            ["markers", "legacy_sse_callers"].map(|name| row[name].as_array().unwrap());
        read(&row["file"]).is_ok_and(|text| {
            markers
                .iter()
                .all(|marker| text.contains(marker.as_str().unwrap()))
        }) && row["legacy_sse"] == !callers.is_empty()
            && callers.iter().all(|caller| read(caller).is_ok())
    };
    let endpoints = shipped["endpoints"].as_array().unwrap();
    assert!(endpoints.len() >= 4);
    for row in endpoints {
        assert!(true_to_code(row), "{row}");
        for (field, wrong) in [
            ("markers", json!(["no such text"])),
            ("legacy_sse", json!(row["legacy_sse"] == false)),
            ("legacy_sse_callers", json!(["no/such/file"])),
            ("file", json!("no/such/file")),
        ] {
            let mut bad = row.clone();
            bad[field] = wrong;
            assert!(!true_to_code(&bad), "{bad}");
        }
    }
    assert!(read(&shipped["schema_boundary"]).is_ok());
    assert_eq!(shipped["unknown_session_status"], Refusal::Session.status());

    let charset = shipped["session_id_charset"].as_str().unwrap();
    let charset = Regex::new(&format!("^(?:{charset})$")).unwrap();
    let seal = Seal::new().unwrap();
    let sealed = seal.close("abc123", &["1000", "/mcp"]);
    let zeros = format!("x.{}", "0".repeat(64));
    for (id, uid, visible, session) in [
        (&*sealed, "1000", true, Some("abc123")),
        (&sealed, "1001", true, None),
        ("", "1000", false, None),
        ("nodot", "1000", true, None),
        (".", "1000", true, None),
        ("a b.c", "1000", false, None),
        ("a\0.b", "1000", false, None),
        ("a\r\nX: y.b", "1000", false, None),
        ("é.deadbeef", "1000", false, None),
        (&zeros, "1000", true, None),
        ("a b", "1000", false, None),
        ("a\0", "1000", false, None),
        ("a\r\n", "1000", false, None),
        ("é", "1000", false, None),
    ] {
        assert_eq!(charset.is_match(id), visible, "{id:?}");
        assert_eq!(
            seal.open(id, &[uid, "/mcp"]).as_deref(),
            session,
            "{id:?} {uid}"
        );
    }

    let tool = json!({"name": "t", "inputSchema": {"type": "object", "required": ["a"],
                      "properties": {"a": {"type": "string"}, "b": {"type": "integer"}}}});
    let strict = &convert_mcp_to_openai_schema(&tool, "")["function"]["parameters"];
    assert_eq!(strict["additionalProperties"], false);
    assert_eq!(strict["required"], json!(["a", "b"]));
}
