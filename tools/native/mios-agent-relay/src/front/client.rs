// AI-hint: A small MCP stdio client for the upstream tmux server and caller-owned federation members.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_mcp_federation.py
use super::common::*;
use crate::obj;
use mios_runtime::support::Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        mpsc::{channel, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// The handshake revisions this client speaks; the last one is offered.
const VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// A server line longer than this ends the connection.
const LINE_MAX: u64 = 64 << 20;
/// tools/list pages read before a server that never stops is cut off.
const PAGES_MAX: usize = 100;
/// Answers to the server that may wait for its stdin before its output is no longer read.
const ANSWERS_MAX: usize = 16;
/// How long an unfinished write may hold stdin open at close.
const FLUSH: Duration = Duration::from_millis(500);
/// How long each step of the shutdown waits: stdin closed, SIGTERM, SIGKILL.
const GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);

/// One connected child server. Calls may run from several threads at once.
pub struct Client {
    child: Mutex<Child>,
    wire: Arc<Wire>,
    server_info: Json,
}

struct Wire {
    stdin: Mutex<Option<ChildStdin>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: bool,
    last_id: i64,
    /// Dropping a sender tells its caller that the connection closed.
    waiting: BTreeMap<i64, Sender<Res<Json>>>,
    /// Listed tools that promise structured content.
    structured: BTreeSet<String>,
}

impl Client {
    /// Spawn CMD (stdin and stdout are taken over; the caller sets env, cwd and stderr) and negotiate.
    pub fn connect(mut cmd: Command, timeout: Duration) -> Res<Client> {
        // Its own process group, so that the shutdown reaches every descendant.
        cmd.process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = cmd.spawn().map_err(|error| {
            Fail::Other(format!("{}: {error}", cmd.get_program().to_string_lossy()))
        })?;
        let stdout = child.stdout.take();
        let wire = Arc::new(Wire {
            stdin: Mutex::new(child.stdin.take()),
            state: Mutex::default(),
        });
        let mut client = Client {
            child: Mutex::new(child),
            wire,
            server_info: Json::Null,
        };
        let wire = client.wire.clone();
        thread::Builder::new()
            .name("mcp-client".into())
            .spawn(move || listen(&wire, stdout))?;
        let params = obj! {
            "protocolVersion" => VERSIONS[VERSIONS.len() - 1],
            "capabilities" => obj! {},
            "clientInfo" => obj! { "name" => "mios-mcp-server", "version" => "0.1.0" },
        };
        let mut hello = client.wire.request("initialize", params, Some(timeout))?;
        let version = hello.s("protocolVersion");
        if !VERSIONS.contains(&version) {
            return fail(format!(
                "Unsupported protocol version from the server: {version}"
            ));
        }
        client.server_info = hello.take("serverInfo").unwrap_or(Json::Null);
        trim(&mut client.server_info);
        client.wire.send(&obj! {
            "jsonrpc" => "2.0", "method" => "notifications/initialized",
        });
        Ok(client)
    }
    pub fn server_info(&self) -> Json {
        self.server_info.clone()
    }
    /// Every page's tools; TIMEOUT covers all of them.
    pub fn list_tools(&self, timeout: Duration) -> Res<Vec<Json>> {
        let end = Instant::now() + timeout;
        let (mut tools, mut params) = (Vec::new(), Json::Null);
        for _ in 0..PAGES_MAX {
            let left = end.saturating_duration_since(Instant::now());
            let mut page = self.wire.request("tools/list", params, Some(left))?;
            let Some(Json::List(rows)) = page.take("tools") else {
                return fail("the server's tools/list result has no tools");
            };
            tools.extend(rows);
            match page.s("nextCursor") {
                "" => break,
                cursor => params = obj! { "cursor" => cursor },
            }
        }
        for tool in &mut tools {
            if tool.s("name").is_empty() || !matches!(tool.get("inputSchema"), Some(Json::Dict(_)))
            {
                return fail("the server listed a tool without a name or input schema");
            }
            trim(tool);
            if let Some(mut hints) = tool.take("annotations") {
                trim(&mut hints);
                tool.put("annotations", hints);
            }
        }
        lock(&self.wire.state).structured = tools
            .iter()
            .filter(|tool| tool.has("outputSchema"))
            .map(|tool| tool.s("name").to_owned())
            .collect();
        Ok(tools)
    }
    /// A CallToolResult. Fail::Timeout when no answer came in time (the call is cancelled upstream).
    pub fn call_tool(&self, name: &str, arguments: &Json, timeout: Option<Duration>) -> Res<Json> {
        let mut params = obj! { "name" => name };
        if *arguments != Json::Null {
            params.put("arguments", arguments);
        }
        let mut result = self.wire.request("tools/call", params, timeout)?;
        trim(&mut result);
        let Some(Json::List(mut blocks)) = result.take("content") else {
            return fail(format!(
                "the server's result for tool {name} has no content"
            ));
        };
        blocks.iter_mut().for_each(trim);
        result.put("content", blocks);
        if !result.has("isError") {
            result.put("isError", false);
        }
        if !result.is_true("isError")
            && !result.has("structuredContent")
            && lock(&self.wire.state).structured.contains(name)
        {
            return fail(format!(
                "Tool {name} has an output schema but did not return structured content"
            ));
        }
        Ok(result)
    }
    pub fn alive(&self) -> bool {
        !lock(&self.wire.state).closed && matches!(lock(&self.child).try_wait(), Ok(None))
    }
    /// Close stdin, then escalate as the SDK does, and reap the child. Drop does the same.
    pub fn close(&self) {
        self.wire.hang_up();
        let mut child = lock(&self.child);
        let end = Instant::now() + FLUSH;
        while Instant::now() < end {
            // A server that stopped reading can hold a caller in its write; the kill below frees it.
            if let Ok(mut stdin) = self.wire.stdin.try_lock() {
                *stdin = None;
                break;
            }
            thread::sleep(POLL);
        }
        if exited(&mut child, GRACE) {
            return;
        }
        let group = format!("-{}", child.id());
        let signal = |name: &str| {
            let mut kill = Command::new("kill");
            kill.args([name, "--", &group]).stdin(Stdio::null());
            let sent = kill.stdout(Stdio::null()).stderr(Stdio::null()).status();
            sent.is_ok_and(|status| status.success())
        };
        signal("-TERM");
        let end = Instant::now() + GRACE;
        // An unreaped leader keeps its group alive, so it is reaped before the group is asked.
        while !exited(&mut child, Duration::ZERO) || signal("-0") {
            if Instant::now() >= end {
                signal("-KILL");
                let _ = child.kill();
                break;
            }
            thread::sleep(POLL * 5);
        }
        if !exited(&mut child, GRACE) {
            eprintln!(
                "MCP server process {} is still alive after the kill escalation; abandoning it",
                child.id()
            );
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

impl Wire {
    /// The result object of one request.
    fn request(&self, method: &str, params: Json, timeout: Option<Duration>) -> Res<Json> {
        let (sender, answer) = channel();
        let id = {
            let mut state = lock(&self.state);
            if state.closed {
                return fail("Connection closed");
            }
            state.last_id += 1;
            let id = state.last_id;
            state.waiting.insert(id, sender);
            id
        };
        let mut message = obj! { "jsonrpc" => "2.0", "id" => id, "method" => method };
        if params != Json::Null {
            message.put("params", params);
        }
        self.send(&message);
        // The clock starts once the request is written.
        let Some(limit) = timeout else {
            return answer.recv().unwrap_or_else(|_| fail("Connection closed"));
        };
        match answer.recv_timeout(limit) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Disconnected) => fail("Connection closed"),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.state).waiting.remove(&id);
                // The protocol forbids cancelling initialize.
                if method != "initialize" {
                    let reason = format!("timed out after {}s", limit.as_secs_f64());
                    self.send(&obj! {
                        "jsonrpc" => "2.0",
                        "method" => "notifications/cancelled",
                        "params" => obj! { "requestId" => id, "reason" => reason },
                    });
                }
                Err(Fail::Timeout(format!("Request '{method}' timed out")))
            }
        }
    }
    /// Write one message. A broken pipe closes the connection, so nobody waits for its answer.
    fn send(&self, message: &Json) {
        let line = message.compact(false, false) + "\n";
        let sent = match &mut *lock(&self.stdin) {
            Some(pipe) => pipe.write_all(line.as_bytes()).is_ok(),
            None => false,
        };
        if !sent {
            self.hang_up();
        }
    }
    fn hang_up(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.waiting.clear();
    }
    fn settle(&self, id: &Json, outcome: Res<Json>) {
        let id = match id {
            Json::Int(id) => Some(*id),
            Json::Str(id) => id.parse().ok(),
            _ => None,
        };
        if let Some(sender) = id.and_then(|id| lock(&self.state).waiting.remove(&id)) {
            let _ = sender.send(outcome);
        }
    }
    /// One line from the server; anything that is not JSON-RPC is skipped.
    fn receive(self: &Arc<Self>, line: &str) {
        let Ok(mut message) = Json::parse(line) else {
            // Broken text inside an answer still ends its request: without escapes the id is readable.
            let mut plain = String::new();
            let mut rest = line.chars();
            while let Some(c) = rest.next() {
                if c == '\\' {
                    rest.next();
                } else {
                    plain.push(c);
                }
            }
            if let Ok(message) = Json::parse(&plain) {
                if let (None, Some(id)) = (message.get("method"), message.get("id")) {
                    self.settle(id, fail("Server response contains undecodable text"));
                }
            }
            return;
        };
        let Some(id) = message.take("id") else {
            return;
        };
        if message.has("method") {
            return self.answer(id, message.s("method"));
        }
        match (message.take("result"), message.get("error")) {
            (Some(result @ Json::Dict(_)), None) => self.settle(&id, Ok(result)),
            (None, Some(error @ Json::Dict(_))) => self.settle(&id, fail(error.s("message"))),
            _ => {}
        }
    }
    /// Answer a request the server made: pings only.
    fn answer(self: &Arc<Self>, id: Json, method: &str) {
        let refuse = |code: i64, text: &str| obj! { "code" => code, "message" => text };
        let error = match method {
            "ping" => None,
            "sampling/createMessage" => Some(refuse(-32600, "Sampling not supported")),
            "elicitation/create" => Some(refuse(-32600, "Elicitation not supported")),
            "roots/list" => Some(refuse(-32600, "List roots not supported")),
            _ => Some(refuse(-32601, "Method not found").with(&obj! { "data" => method })),
        };
        let mut reply = obj! { "jsonrpc" => "2.0", "id" => id };
        match error {
            None => reply.put("result", obj! {}),
            Some(error) => reply.put("error", error),
        }
        // Written aside, because a server may read no input until its own output is read.
        // The client, the reader and each waiting answer hold one reference.
        let wire = self.clone();
        if Arc::strong_count(self) > ANSWERS_MAX + 2 {
            wire.send(&reply);
        } else {
            let _ = thread::Builder::new().spawn(move || wire.send(&reply));
        }
    }
}

fn listen(wire: &Arc<Wire>, stdout: Option<ChildStdout>) {
    let Some(stdout) = stdout else {
        return wire.hang_up();
    };
    let mut pipe = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = pipe.by_ref().take(LINE_MAX).read_until(b'\n', &mut line);
        if read.is_err() || line.last() != Some(&b'\n') {
            break;
        }
        wire.receive(&String::from_utf8_lossy(&line));
    }
    wire.hang_up();
    // A server still writing must not block on a full pipe and miss its chance to exit.
    let _ = io::copy(&mut pipe, &mut io::sink());
}

/// Whether the child ended (and is reaped) within LIMIT.
fn exited(child: &mut Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

/// `model_dump(exclude_none=True)` for one model: null fields are absent fields.
fn trim(row: &mut Json) {
    if let Json::Dict(rows) = row {
        rows.retain(|row| row.1 != Json::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    const SECOND: Duration = Duration::from_secs(1);
    const LIMIT: Duration = Duration::from_secs(20);

    /// A shell server: BODY handles each request line as $line with its id as $id, after a normal initialize.
    fn server(body: &str) -> Command {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(format!(
            r#"say() {{ printf '%s\n' "$1"; }}
ok() {{ say "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$1}}"; }}
while IFS= read -r line; do
  id=${{line#*\"id\":}}; id=${{id%%,*}}
  case $line in
  *'"method":"initialize"'*) ok '{{"protocolVersion":"2025-06-18","capabilities":{{}},"serverInfo":{{"name":"s","version":"1","title":null}}}}' ;;
  {body}
  esac
done"#
        ));
        cmd.stderr(Stdio::null());
        cmd
    }
    fn connect(body: &str) -> Client {
        Client::connect(server(body), LIMIT).unwrap()
    }
    fn call(client: &Client, name: &str) -> Res<Json> {
        client.call_tool(name, &obj! {}, Some(LIMIT))
    }
    fn gone(pid: u32) -> bool {
        !matches!(proc_stat(pid.into()), Ok((state, _, _)) if state != 'Z')
    }

    #[test]
    fn requests_and_answers_match_the_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let body = r#"
  *notifications/initialized*) say "$line" >> "$LOG"
    say 'not json'; say '[1]'; say ''; say '{"jsonrpc":"2.0","method":"notifications/message"}'
    say '{"jsonrpc":"2.0","id":"r0","method":"ping"}'
    IFS= read -r line; say "$line" >> "$LOG"
    say '{"jsonrpc":"2.0","id":"r1","method":"roots/list"}'
    IFS= read -r line; say "$line" >> "$LOG"
    say '{"jsonrpc":"2.0","id":"r4","method":"weird/x"}'
    IFS= read -r line; say "$line" >> "$LOG"; touch "$LOG.done" ;;
  *'"cursor":"c2"'*) say "$line" >> "$LOG"; ok '{"tools":[{"name":"b","inputSchema":{},"outputSchema":{"type":"object"}}]}' ;;
  *tools/list*) say "$line" >> "$LOG"; ok '{"tools":[{"name":"a","title":null,"inputSchema":{"default":null},"annotations":{"x":null,"readOnlyHint":true}}],"nextCursor":"c2"}' ;;
  *) say "$line" >> "$LOG"; id="\"$id\""; ok '{"content":[{"type":"text","text":"é","annotations":null}]}' ;;"#;
        let mut cmd = server(body);
        cmd.env("LOG", &log);
        let client = Client::connect(cmd, LIMIT).unwrap();
        assert_eq!(
            client.server_info(),
            obj! { "name" => "s", "version" => "1" }
        );
        let end = Instant::now() + LIMIT;
        while !dir.path().join("log.done").exists() && Instant::now() < end {
            thread::sleep(POLL);
        }
        let tools = client.list_tools(LIMIT).unwrap();
        assert_eq!(
            Json::List(tools).compact(false, false),
            r#"[{"name":"a","inputSchema":{"default":null},"annotations":{"readOnlyHint":true}},{"name":"b","inputSchema":{},"outputSchema":{"type":"object"}}]"#
        );
        let args = obj! { "x" => Json::Null, "y" => arr![1.0] };
        assert_eq!(
            client.call_tool("a", &args, None).unwrap(),
            obj! { "content" => arr![obj! { "type" => "text", "text" => "é" }], "isError" => false }
        );
        client.call_tool("a", &Json::Null, None).unwrap();
        assert_eq!(
            call(&client, "b").unwrap_err().to_string(),
            "Tool b has an output schema but did not return structured content"
        );
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":"r0","result":{}}
{"jsonrpc":"2.0","id":"r1","error":{"code":-32600,"message":"List roots not supported"}}
{"jsonrpc":"2.0","id":"r4","error":{"code":-32601,"message":"Method not found","data":"weird/x"}}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"c2"}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"a","arguments":{"x":null,"y":[1.0]}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"a"}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"b","arguments":{}}}
"#
        );
    }

    #[test]
    fn failed_calls_say_what_the_sdk_says() {
        let client = connect(
            r#"
  *cancelled*) seen=$line ;;
  *'"name":"err"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"bad\"}}" ;;
  *'"name":"broken"'*) ok '{"content":[{"type":"text","text":"\ud800"}]}' ;;
  *'"name":"empty"'*) ok '{}' ;;
  *'"name":"seen"'*) ok "{\"content\":[],\"structuredContent\":$seen}" ;;
  *'"name":"exit"'*) exit 3 ;;"#,
        );
        let said = |name| call(&client, name).unwrap_err().to_string();
        assert_eq!(said("err"), "bad");
        assert_eq!(said("broken"), "Server response contains undecodable text");
        assert_eq!(
            said("empty"),
            "the server's result for tool empty has no content"
        );
        thread::scope(|scope| {
            // A silent call holds up no other.
            let silent = scope.spawn(|| client.call_tool("silent", &obj! {}, Some(SECOND * 2)));
            assert_eq!(said("err"), "bad");
            assert_eq!(
                silent.join().unwrap(),
                Err(Fail::Timeout("Request 'tools/call' timed out".into()))
            );
        });
        let seen = call(&client, "seen").unwrap();
        assert_eq!(
            seen.at("structuredContent.params.reason")
                .and_then(Json::as_str),
            Some("timed out after 2s")
        );
        assert!(client.alive());
        assert_eq!(said("exit"), "Connection closed");
        assert_eq!(said("err"), "Connection closed");
        assert!(!client.alive());
    }

    #[test]
    fn a_connection_that_cannot_start_fails() {
        let error = Client::connect(Command::new("/nonexistent/server"), LIMIT).err();
        assert!(error
            .unwrap()
            .to_string()
            .starts_with("/nonexistent/server: "));
        assert_eq!(
            Client::connect(Command::new("true"), LIMIT)
                .err()
                .unwrap()
                .to_string(),
            "Connection closed"
        );
        let mut other = Command::new("bash");
        other.args(["-c", r#"read -r _; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"1999-01-01"}}'; cat"#]);
        assert_eq!(
            Client::connect(other, LIMIT).err().unwrap().to_string(),
            "Unsupported protocol version from the server: 1999-01-01"
        );
        let mut silent = Command::new("bash");
        silent.args(["-c", "cat >/dev/null"]);
        assert_eq!(
            Client::connect(silent, SECOND / 10).err(),
            Some(Fail::Timeout("Request 'initialize' timed out".into()))
        );
    }

    #[test]
    fn close_ends_a_quiet_server_and_kills_a_stubborn_tree() {
        let quiet = connect("x) ;;");
        let pid = lock(&quiet.child).id();
        let start = Instant::now();
        quiet.close();
        quiet.close();
        assert!(start.elapsed() < SECOND * 2 && gone(pid) && !quiet.alive());

        // Ignores its closed stdin and SIGTERM, floods stdout, and has a child in its group.
        let stubborn = connect(
            r#"
  *stay*) trap '' TERM; sleep 60 & ok "{\"content\":[],\"structuredContent\":{\"pid\":$!}}"
    while :; do echo noise; done ;;"#,
        );
        let answer = call(&stubborn, "stay").unwrap();
        let below = answer
            .at("structuredContent.pid")
            .and_then(JsonExt::number)
            .unwrap() as u32;
        let pid = lock(&stubborn.child).id();
        let start = Instant::now();
        drop(stubborn);
        let took = start.elapsed();
        assert!(took >= SECOND * 4 && took < SECOND * 8, "{took:?}");
        assert!(gone(pid) && gone(below));
    }

    #[test]
    fn a_server_that_stops_reading_cannot_hold_close() {
        let client = connect("*notifications/initialized*) exec sleep 60 ;;");
        let pid = lock(&client.child).id();
        let big = obj! { "text" => "x".repeat(1 << 20) };
        thread::scope(|scope| {
            let stuck = scope.spawn(|| client.call_tool("a", &big, None).unwrap_err());
            thread::sleep(SECOND / 5);
            client.close();
            assert_eq!(stuck.join().unwrap().to_string(), "Connection closed");
        });
        assert!(gone(pid));
    }

    #[test]
    fn an_endless_line_ends_the_connection() {
        let client = connect(
            r#"*tools/call*) head -c 70000000 /dev/zero | tr '\0' x; echo; ok '{"content":[]}' ;;"#,
        );
        assert_eq!(
            call(&client, "a").unwrap_err().to_string(),
            "Connection closed"
        );
    }
}
