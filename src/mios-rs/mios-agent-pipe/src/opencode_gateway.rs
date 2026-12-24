// AI-hint: The opencode gateway, a service of its own: an OpenAI /v1 API that answers each chat completion by running the opencode CLI on the configured local model.
// AI-related: usr/lib/mios/agents/opencode-gateway/server.py, usr/lib/systemd/system/mios-opencode-gateway.service, tools/native/mios-agent-relay/src/main.rs
use crate::{
    app::{App, Part},
    argval::strip,
    py,
    routing::jsonsalvage::whole_characters,
};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    ffi::OsString, io::Write, net::SocketAddr, os::unix::process::ExitStatusExt, process::Stdio,
    sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    runtime::Handle,
};

/// A helper agent of MiOS AI only reads; opencode would allow itself everything.
const READ_ONLY: &str = r#"{"*": "deny", "edit": "deny", "bash": "deny", "task": "deny", "read": {"*": "allow", "*.env": "deny", "*.env.*": "deny"}, "glob": "allow", "grep": "allow", "webfetch": "allow"}"#;

const CATALOGUE_WAIT: Duration = Duration::from_millis(750);
const BOM: &[u8] = b"\xef\xbb\xbf";
const CATALOGUE_LIMIT: usize = 65536;

struct Setup {
    host: String,
    port: u16,
    bin: String,
    model: String,
    advertised: String,
    provider: String,
    config: String,
    timeout_s: u64,
    client: reqwest::Client,
}

struct Gateway(Result<Setup, String>);

impl Part for Gateway {
    fn build(app: &App) -> Self {
        Gateway(Setup::read(app))
    }
}

/// The CLI and everything it started. Dropped before the CLI has been waited for, it ends them all.
struct Running(Option<Child>);

impl Running {
    /// The group alone is not enough: opencode gives each shell command a session of its own.
    fn kill(&self) {
        // The number is there until the CLI is waited for, so it and its group cannot be anyone else's.
        let id = self.0.as_ref().and_then(Child::id);
        let Some(id) = id.and_then(|id| i32::try_from(id).ok()) else {
            return;
        };
        // SAFETY: kill takes two integers and touches no memory.
        let send = |to: i32, signal: i32| unsafe { libc::kill(to, signal) };
        let mut tree = vec![id];
        let mut next = 0;
        while let Some(pid) = tree.get(next).copied() {
            // Stopped, it neither starts another child nor lets the number of one go to a stranger.
            send(pid, libc::SIGSTOP);
            tree.extend(children(pid));
            next += 1;
        }
        send(-id, libc::SIGKILL);
        for pid in tree {
            send(pid, libc::SIGKILL);
        }
    }
}

/// The processes that any thread of `pid` started and that still belong to it.
fn children(pid: i32) -> Vec<i32> {
    let threads = std::fs::read_dir(format!("/proc/{pid}/task"));
    let lists = threads.into_iter().flatten().flatten();
    let lists =
        lists.filter_map(|thread| std::fs::read_to_string(thread.path().join("children")).ok());
    lists
        .flat_map(|list| {
            list.split_whitespace()
                .filter_map(|id| id.parse().ok())
                .filter(|id| *id > 1) // 0 and 1 would address far more than a child
                .collect::<Vec<_>>()
        })
        .collect()
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
        if let (Some(mut child), Ok(runtime)) = (self.0.take(), Handle::try_current()) {
            runtime.spawn(async move { child.wait().await });
        }
    }
}

/// `os.path.dirname(path)`
fn dirname(path: &str) -> &str {
    let head = &path[..path.rfind('/').map_or(0, |at| at + 1)];
    match head.trim_end_matches('/') {
        "" => head,
        folder => folder,
    }
}

/// A setting of this program. `App` leaves empty MIOS_ variables out, as agent-pipe does; here empty is a value.
fn given(app: &App, key: &str, process: Option<OsString>) -> Option<String> {
    let emptied = || {
        process
            .filter(|value| value.is_empty())
            .map(|_| String::new())
    };
    app.env().get(key).cloned().or_else(emptied)
}

impl Setup {
    fn read(app: &App) -> Result<Setup, String> {
        let text = |key: &str, default: &str| {
            given(app, key, std::env::var_os(key)).unwrap_or_else(|| default.to_owned())
        };
        let whole = |key: &str, value: String| {
            py::int(&Value::from(value.as_str())).ok_or(format!("{key} is not a number: {value:?}"))
        };
        let port = "MIOS_PORTS_OPENCODE_GATEWAY";
        let timeout = ["MIOS_OPENCODE_TIMEOUT_S", "MIOS_OPENCODE_TIMEOUT"]
            .into_iter()
            .map(|key| (key, text(key, "")))
            .find(|(_, value)| !value.is_empty());
        let timeout_s = match timeout {
            Some((key, value)) => whole(key, value)?,
            None => 90,
        };
        Ok(Setup {
            // An empty host stays on loopback: it must not open the service to every network.
            host: Some(text("MIOS_OPENCODE_HOST", ""))
                .filter(|host| !host.is_empty())
                .unwrap_or_else(|| "127.0.0.1".into()),
            port: u16::try_from(whole(port, text(port, "8780"))?)
                .map_err(|_| format!("{port} is not a port"))?,
            bin: text(
                "MIOS_OPENCODE_BIN",
                "/usr/lib/mios/agents/opencode/bin/opencode",
            ),
            model: text("MIOS_OPENCODE_MODEL", "mios-opencode:latest"),
            advertised: text("MIOS_AI_GATEWAY_MODEL", "MiOS AI"),
            provider: text("MIOS_OPENCODE_PROVIDER", "local"),
            config: text("MIOS_OPENCODE_CONFIG", "/etc/mios/opencode/opencode.json"),
            // A limit of zero or less has already passed.
            timeout_s: u64::try_from(timeout_s).unwrap_or(0),
            // Not crate::http: its client obeys the proxy variables, and this probe must stay on loopback.
            client: reqwest::Client::builder()
                .no_proxy()
                .no_gzip()
                .no_deflate()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(CATALOGUE_WAIT)
                .read_timeout(CATALOGUE_WAIT)
                .pool_max_idle_per_host(0)
                .build()
                .map_err(|e| e.to_string())?,
        })
    }

    /// The configured `provider/model`; a request cannot select anything else.
    fn selector(&self, model: &str) -> Result<String, String> {
        let full = |model: &str| {
            if model.contains('/') {
                model.to_owned()
            } else {
                format!("{}/{model}", self.provider)
            }
        };
        let (canonical, selected) = (full(&self.model), full(model));
        if [&canonical, &selected]
            .iter()
            .any(|value| value.starts_with('-') || value.contains(['\0', '\r', '\n']))
        {
            return Err("invalid opencode model selector".into());
        }
        if selected != canonical {
            return Err("opencode model selector is not configured".into());
        }
        Ok(canonical)
    }

    /// Whether the local lane named in opencode's own configuration lists the model. It does not try the model.
    async fn backend_ready(&self) -> bool {
        self.lists_model().await == Some(true)
    }

    async fn lists_model(&self) -> Option<bool> {
        let config: Value =
            serde_json::from_slice(&tokio::fs::read(&self.config).await.ok()?).ok()?;
        let base = config
            .get("provider")?
            .get(&self.provider)?
            .get("options")?;
        let url = self.catalogue_url(base.get("baseURL")?.as_str()?)?;
        let request = self.client.get(url).header("Accept", "application/json");
        let request = request.header("Accept-Encoding", "identity");
        let mut response = request.send().await.ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut body = Vec::new();
        while let Some(piece) = response.chunk().await.ok()? {
            body.extend_from_slice(&piece);
            if body.len() > CATALOGUE_LIMIT {
                return None;
            }
        }
        let body = body.strip_prefix(BOM).unwrap_or(&body);
        let catalogue: Value = serde_json::from_slice(body).ok()?;
        let selector = self.selector(&self.model).ok()?;
        let (_, id) = selector.split_once('/')?;
        let rows = catalogue.get("data")?.as_array()?;
        Some(rows.iter().any(|row| row["id"] == id))
    }

    /// The model list of a plain-http loopback endpoint that is not this gateway; None for any other address.
    fn catalogue_url(&self, base: &str) -> Option<String> {
        if base.contains('#') {
            return None;
        }
        let uri: Uri = base.parse().ok()?;
        let host = match uri.host()?.to_ascii_lowercase().as_str() {
            "localhost" | "127.0.0.1" => "127.0.0.1",
            "[::1]" => "[::1]",
            _ => return None,
        };
        // A number alone would let `+8500` pass.
        let digits = uri.port()?.as_str().bytes().all(|b| b.is_ascii_digit());
        let port = uri.port_u16().filter(|p| *p != 0 && *p != self.port)?;
        let usable = uri.scheme_str() == Some("http")
            && digits
            && !uri.authority()?.as_str().contains('@')
            && uri.query().unwrap_or("").is_empty()
            && uri.path().trim_end_matches('/') == "/v1";
        usable.then(|| format!("http://{host}:{port}/v1/models"))
    }

    /// Run `opencode run` once and return the assistant's text.
    async fn run(
        &self,
        app: &App,
        selector: &str,
        prompt: &str,
        read_only: bool,
    ) -> Result<String, String> {
        // The default format draws an interactive screen that pollutes the text and can hang; json is one event a line.
        let mut command = tokio::process::Command::new(&self.bin);
        command
            .args(["run", "--format", "json", "-m", selector])
            .envs(app.env())
            .env("OPENCODE_CONFIG", &self.config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if read_only {
            command.env("OPENCODE_PERMISSION", READ_ONLY);
        }
        let home = dirname(dirname(&self.config));
        if !home.is_empty() && !app.env().contains_key("XDG_CONFIG_HOME") {
            command.env("XDG_CONFIG_HOME", home);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.bin))?;
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut running = Running(Some(child));
        let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) = pipes else {
            return Err("opencode has no pipes".into());
        };
        // The prompt goes in on stdin, so it is never an argument, even one that looks like an option.
        let feed = async move {
            // A child that stops reading early may still have answered.
            let _ = stdin.write_all(prompt.as_bytes()).await;
        };
        let (mut out, mut warnings) = (Vec::new(), Vec::new());
        let work = async {
            let read = (
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut warnings),
            );
            let (_, out, warnings) = tokio::join!(feed, read.0, read.1);
            out.and(warnings)?;
            // Last: until then its number, and so its group's, is not given to another process.
            match &mut running.0 {
                Some(child) => child.wait().await,
                None => Err(std::io::ErrorKind::NotFound.into()),
            }
        };
        let done = tokio::time::timeout(Duration::from_secs(self.timeout_s), work).await;
        let Ok(done) = done else {
            running.kill();
            if let Some(child) = &mut running.0 {
                let _ = child.wait().await;
            }
            return Err(format!(
                "opencode timed out after {} seconds",
                self.timeout_s
            ));
        };
        let status = done.map_err(|e| e.to_string())?;
        let text = |bytes: Vec<u8>| {
            String::from_utf8(bytes)
                .map(|text| text.replace("\r\n", "\n").replace('\r', "\n"))
                .map_err(|e| format!("opencode output is not UTF-8: {}", e.utf8_error()))
        };
        let answer = answer(&text(out)?, &text(warnings)?);
        if answer.is_empty() && !status.success() {
            let code = status.code();
            let code = code.unwrap_or_else(|| -status.signal().unwrap_or(0));
            return Err(format!("opencode exited {code} with no output"));
        }
        Ok(answer)
    }
}

/// One event line. Text that opencode cut inside an emoji carries half a pair, which only a lenient parser takes:
/// that half becomes U+FFFD, so the rest of the answer is kept.
fn event(line: &str) -> Option<Value> {
    serde_json::from_str(line)
        .or_else(|_| serde_json::from_str(&whole_characters(line)))
        .ok()
}

/// The assistant text in opencode's event lines; output without any event is returned as it is.
fn answer(stdout: &str, stderr: &str) -> String {
    let (mut texts, mut parsed_any) = (String::new(), false);
    // Python's line ends, but for the three that JSON text may hold as they are (U+0085, U+2028, U+2029).
    let ends = |c| matches!(c, '\n' | '\x0b' | '\x0c' | '\x1c'..='\x1e');
    for line in stdout.split(ends).map(strip) {
        if !line.starts_with('{') {
            continue;
        }
        let Some(event) = event(line) else {
            continue;
        };
        parsed_any = true;
        let part = &event["part"];
        let said = part["text"].as_str().filter(|text| !text.is_empty());
        if let (Some("text"), Some(said)) = (part["type"].as_str(), said) {
            texts.push_str(said);
        } else if let Some(said) = ["output", "text", "result", "stdout"]
            .iter()
            .filter_map(|key| part["state"][key].as_str())
            .find(|text| !strip(text).is_empty())
        {
            texts.push_str(said);
        }
    }
    if parsed_any {
        return strip(&texts).to_owned();
    }
    match strip(stdout) {
        "" => strip(stderr).to_owned(),
        raw => raw.to_owned(),
    }
}

/// The whole conversation as one prompt, because `opencode run` takes only one.
fn flatten_messages(messages: &Value) -> Result<String, String> {
    let rows = match messages {
        Value::Array(rows) => rows.as_slice(),
        other if !py::truthy(other) => &[],
        _ => return Err("messages is not a list".into()),
    };
    let (mut system, mut turns) = (Vec::new(), Vec::new());
    for message in rows {
        let message = message.as_object().ok_or("a message is not an object")?;
        let role = match message.get("role") {
            Some(Value::String(role)) if !role.is_empty() => role.to_lowercase(),
            Some(role) if py::truthy(role) => return Err("a message role is not text".into()),
            _ => "user".into(),
        };
        let text = match message.get("content") {
            None => continue,
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|part| part.as_object()?.get("text"))
                .map(|text| text.as_str().ok_or("a content part's text is not text"))
                .collect::<Result<String, _>>()?,
            Some(content) => py::str(content),
        };
        if strip(&text).is_empty() {
            continue;
        }
        match role.as_str() {
            "system" => system.push(text),
            "assistant" => turns.push(format!("Assistant:\n{text}")),
            "tool" => turns.push(format!("Tool result:\n{text}")),
            _ => turns.push(format!("User:\n{text}")),
        }
    }
    let (system, turns) = (system.join("\n\n"), turns.join("\n\n"));
    let (system, turns) = (strip(&system), strip(&turns));
    if system.is_empty() {
        return Ok(turns.to_owned());
    }
    Ok(format!(
        "# System instructions\n{system}\n\n# Conversation\n{turns}\n\n\
         # Task\nRespond as the assistant to the latest user turn above."
    ))
}

fn reply(code: StatusCode, body: &Value) -> Response {
    let kind = [(header::CONTENT_TYPE, "application/json")];
    (code, kind, py::dumps(body)).into_response()
}

fn refusal(code: StatusCode, message: impl Into<String>) -> Response {
    reply(code, &json!({"error": {"message": message.into()}}))
}

async fn get(setup: &Setup, path: &str) -> Response {
    if matches!(path, "/readyz" | "/v1/models") && !setup.backend_ready().await {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "Configured local model is not ready",
        );
    }
    let body = match path {
        "/readyz" => json!({"status": "ready"}),
        "/v1/models" => json!({
            "object": "list",
            "data": [{"id": setup.advertised, "object": "model", "owned_by": "mios"}],
        }),
        "/health" | "/healthz" => json!({"status": "ok", "model": setup.advertised}),
        _ => return refusal(StatusCode::NOT_FOUND, "not found"),
    };
    reply(StatusCode::OK, &body)
}

async fn complete(app: &App, setup: &Setup, headers: &HeaderMap, body: Body) -> Response {
    let bad = |why: String| refusal(StatusCode::BAD_REQUEST, format!("bad request: {why}"));
    let raw = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(raw) if raw.is_empty() => "{}".into(),
        Ok(raw) => raw,
        Err(e) => return bad(e.to_string()),
    };
    let raw = raw.strip_prefix(BOM).unwrap_or(&raw);
    // Half an emoji in some field is no reason to refuse the request.
    let parsed = serde_json::from_slice(raw).or_else(|e| {
        let text = std::str::from_utf8(raw).map_err(|_| e)?;
        serde_json::from_str(&whole_characters(text))
    });
    let request: Value = match parsed {
        Ok(request @ Value::Object(_)) => request,
        Ok(_) => return bad("the body is not an object".into()),
        Err(e) => return bad(e.to_string()),
    };
    // A bare name stands for the configured model; only `provider/model` is held against it.
    let asked = py::str_or_empty(&request["model"]);
    let asked = if asked.contains('/') {
        &asked
    } else {
        &setup.model
    };
    let Ok(selector) = setup.selector(asked) else {
        let error = json!({"error": {
            "message": "Requested model is not configured",
            "type": "invalid_request_error", "code": "model_not_configured",
        }});
        return reply(StatusCode::BAD_REQUEST, &error);
    };
    let prompt = match flatten_messages(&request["messages"]) {
        Ok(prompt) => prompt,
        Err(why) => return bad(why),
    };
    let mut id = py::uuid_hex();
    id.truncate(24);
    let id = format!("chatcmpl-{id}");
    let created = py::now() as i64;
    let read_only = headers.contains_key("X-MiOS-Read-Only");
    let ran = setup.run(app, &selector, &prompt, read_only).await;
    let ran = ran.map_err(|why| format!("opencode failed: {why}"));
    if py::truthy(&request["stream"]) {
        return sse(&id, created, &setup.advertised, ran);
    }
    match ran {
        Ok(text) => reply(
            StatusCode::OK,
            &json!({
                "id": id,
                "object": "chat.completion",
                "created": created,
                "model": setup.advertised,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": text},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
            }),
        ),
        Err(why) => refusal(StatusCode::INTERNAL_SERVER_ERROR, why),
    }
}

/// The finished answer as chat.completion.chunk events: opencode has no stable token stream to pass on.
fn sse(id: &str, created: i64, model: &str, ran: Result<String, String>) -> Response {
    let event = |delta: Value, finish: Option<&str>| {
        let chunk = json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        format!("data: {}\n\n", py::dumps(&chunk))
    };
    let mut out = event(json!({"role": "assistant"}), None);
    match ran {
        Ok(text) => {
            let mut rest = text.as_str();
            while !rest.is_empty() {
                let piece = py::head(rest, 512);
                out.push_str(&event(json!({"content": piece}), None));
                rest = &rest[piece.len()..];
            }
        }
        Err(why) => out.push_str(&event(json!({"content": why}), None)),
    }
    out.push_str(&event(json!({}), Some("stop")));
    out.push_str("data: [DONE]\n\n");
    let headers = [
        (header::CONTENT_TYPE, "text/event-stream"),
        (header::CACHE_CONTROL, "no-cache"),
        (header::CONNECTION, "keep-alive"),
    ];
    (headers, out).into_response()
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    let gateway = app.part::<Gateway>();
    let setup = match &gateway.0 {
        Ok(setup) => setup,
        Err(why) => return refusal(StatusCode::INTERNAL_SERVER_ERROR, why),
    };
    // The whole target: a query makes the path an unknown one. Closing slashes do not count, nor do extra opening
    // ones, which a base address that ends in a slash leaves.
    let target = request.uri().to_string();
    let mut path = target.trim_end_matches('/');
    while path.starts_with("//") {
        path = &path[1..];
    }
    match *request.method() {
        Method::GET => get(setup, path).await,
        Method::POST if path == "/v1/chat/completions" => {
            let (parts, body) = request.into_parts();
            complete(&app, setup, &parts.headers, body).await
        }
        Method::POST => refusal(StatusCode::NOT_FOUND, "not found"),
        ref other => refusal(
            StatusCode::NOT_IMPLEMENTED,
            format!("Unsupported method ('{other}')"),
        ),
    }
}

/// `/healthz` (also `/health`), `/readyz`, `/v1/models` and `/v1/chat/completions`. Not part of agent-pipe's own router.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().fallback(handle)
}

/// Serve on MIOS_OPENCODE_HOST and MIOS_PORTS_OPENCODE_GATEWAY until the process ends; an error when a setting is
/// not usable or the address cannot be bound.
pub fn main<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move {
        let gateway = app.part::<Gateway>();
        let setup = gateway.0.as_ref().map_err(Clone::clone)?;
        let at = format!("{}:{}", setup.host, setup.port);
        let refused = |e: std::io::Error| format!("cannot listen on {at}: {e}");
        let found = tokio::net::lookup_host((setup.host.as_str(), setup.port));
        let mut places: Vec<_> = found.await.map_err(refused)?.collect();
        // Callers use 127.0.0.1, so a name such as localhost must not end up on ::1.
        if places.iter().any(SocketAddr::is_ipv4) {
            places.retain(SocketAddr::is_ipv4);
        }
        let listener = tokio::net::TcpListener::bind(places.as_slice())
            .await
            .map_err(refused)?;
        let _ = writeln!(
            std::io::stderr(),
            "[opencode-gateway] listening on http://{at}/v1 (model={}, bin={})",
            setup.model,
            setup.bin
        );
        axum::serve(listener, router().with_state(app.clone()))
            .await
            .map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http;
    use std::{sync::Mutex, time::Instant};

    async fn serve(router: axum::Router) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        port
    }

    /// A gateway whose opencode is this shell script; `$D` is the test's directory.
    struct Bench {
        dir: tempfile::TempDir,
        app: Arc<App>,
        at: String,
    }

    impl Bench {
        async fn new(script: &str, more: &[(&str, &str)]) -> Bench {
            let dir = tempfile::tempdir().unwrap();
            let path = |name: &str| dir.path().join(name).display().to_string();
            // Written by a child: a file this process had open for writing could be busy when another test forks.
            std::fs::write(path("script"), script).unwrap();
            let (bin, config, home) = (path("oc"), path("cfg/opencode/opencode.json"), path(""));
            std::fs::create_dir_all(dir.path().join("cfg/opencode")).unwrap();
            let made = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "{ echo '#!/bin/sh'; cat \"$1\"; } >\"$2\"; chmod 700 \"$2\"",
                    "sh",
                ])
                .args([path("script"), bin.clone()])
                .status()
                .unwrap();
            assert!(made.success());
            let mut env = vec![
                ("MIOS_OPENCODE_BIN", bin.as_str()),
                ("MIOS_OPENCODE_CONFIG", config.as_str()),
                ("D", home.as_str()),
            ];
            env.extend_from_slice(more);
            let app = App::for_test("", &env);
            let at = format!(
                "http://127.0.0.1:{}",
                serve(router().with_state(app.clone())).await
            );
            Bench { dir, app, at }
        }
        async fn get(&self, path: &str) -> (u16, Value) {
            let reply = http::get(format!("{}{path}", self.at))
                .send()
                .await
                .unwrap();
            (reply.status, reply.json().await.unwrap())
        }
        async fn post(&self, body: &str, read_only: bool) -> (u16, String) {
            let mut request =
                http::Request::new("POST", format!("{}/v1/chat/completions", self.at))
                    .body(body.to_owned())
                    .timeout(20.0);
            if read_only {
                request = request.header("x-mios-read-only", "0");
            }
            let reply = request.send().await.unwrap();
            (reply.status, reply.text().await.unwrap())
        }
        fn endpoint(&self, url: Value) {
            let config = json!({"provider": {"local": {"options": {"baseURL": url}}}});
            std::fs::write(
                self.dir.path().join("cfg/opencode/opencode.json"),
                config.to_string(),
            )
            .unwrap();
        }
        fn seen(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
        }
    }

    fn setup(env: &[(&str, &str)]) -> Result<Setup, String> {
        Setup::read(&App::for_test("", env))
    }

    #[test]
    fn settings_have_the_same_fallbacks_and_refusals() {
        let read = |env: &[(&str, &str)]| setup(env).map(|s| (s.host, s.port, s.timeout_s));
        assert_eq!(read(&[]), Ok(("127.0.0.1".into(), 8780, 90)));
        let old = ("MIOS_OPENCODE_TIMEOUT", "7");
        assert_eq!(read(&[old, ("MIOS_OPENCODE_TIMEOUT_S", "")]).unwrap().2, 7);
        assert_eq!(read(&[old, ("MIOS_OPENCODE_TIMEOUT_S", "8")]).unwrap().2, 8);
        assert!(read(&[("MIOS_OPENCODE_TIMEOUT_S", "soon")]).is_err());
        for port in ["", "x", "-1", "65536", "${P:-8780}"] {
            assert!(read(&[("MIOS_PORTS_OPENCODE_GATEWAY", port)]).is_err());
        }
    }

    #[test]
    fn an_emptied_variable_is_a_value_here() {
        let app = App::for_test("", &[("MIOS_A", "a")]);
        let read = |key, process: Option<&str>| given(&app, key, process.map(OsString::from));
        assert_eq!(read("MIOS_B", Some("")).as_deref(), Some(""));
        assert_eq!(read("MIOS_B", None), None);
        assert_eq!(read("MIOS_A", Some("")).as_deref(), Some("a"));
        let host = |value| setup(&[("MIOS_OPENCODE_HOST", value)]).unwrap().host;
        assert_eq!(
            (host("").as_str(), host("::").as_str()),
            ("127.0.0.1", "::")
        );
        assert_eq!(setup(&[("MIOS_OPENCODE_MODEL", "")]).unwrap().model, "");
    }

    #[test]
    fn folders_of_a_path_are_the_pythons() {
        for (path, folder, above) in [
            (
                "/etc/mios/opencode/opencode.json",
                "/etc/mios/opencode",
                "/etc/mios",
            ),
            ("/etc/mios/opencode/", "/etc/mios/opencode", "/etc/mios"),
            ("/a//b//c", "/a//b", "/a"),
            ("/opencode.json", "/", "/"),
            ("a/b", "a", ""),
            ("b", "", ""),
        ] {
            assert_eq!((dirname(path), dirname(folder)), (folder, above));
        }
    }

    #[test]
    fn only_the_configured_selector_passes() {
        let s = setup(&[("MIOS_OPENCODE_MODEL", "model")]).unwrap();
        for good in ["model", "local/model"] {
            assert_eq!(s.selector(good).unwrap(), "local/model");
        }
        for (model, why) in [
            ("-flag/model", "invalid"),
            ("local/line\nbreak", "invalid"),
            ("local/carriage\rreturn", "invalid"),
            ("local/nul\0value", "invalid"),
            ("remote/model", "not configured"),
            ("local/other-model", "not configured"),
            ("other-model", "not configured"),
        ] {
            assert!(s.selector(model).unwrap_err().contains(why), "{model:?}");
        }
        assert!(setup(&[("MIOS_OPENCODE_PROVIDER", "-x")])
            .unwrap()
            .selector("mios-opencode:latest")
            .is_err());
    }

    #[test]
    fn conversations_flatten_as_the_python_did() {
        let mut messages = json!([
            {"role": "system", "content": "be brief"},
            {"role": "SYSTEM", "content": [{"type": "text", "text": "a"}, "x", {"type": "image"}, {"text": "b"}]},
            {"content": "hé"},
            {"role": "assistant", "content": null},
            {"role": "tool", "content": {"k": [1, true]}},
            {"role": "user", "content": "  "},
            {"role": "critic", "content": "end\n"},
        ]);
        let turns = "User:\nhé\n\nAssistant:\nNone\n\nTool result:\n{'k': [1, True]}\n\nUser:\nend";
        assert_eq!(
            flatten_messages(&messages).unwrap(),
            format!("# System instructions\nbe brief\n\nab\n\n# Conversation\n{turns}\n\n# Task\nRespond as the assistant to the latest user turn above.")
        );
        messages.as_array_mut().unwrap().drain(..2);
        assert_eq!(flatten_messages(&messages).unwrap(), turns);
        assert_eq!(flatten_messages(&Value::Null).unwrap(), "");
        let controls = json!([{"content": "\u{1c}\u{1f}"}, {"content": "x\u{1d}"}]);
        assert_eq!(flatten_messages(&controls).unwrap(), "User:\nx");
        for bad in [
            json!("text"),
            json!(["text"]),
            json!([{"role": 1, "content": "x"}]),
            json!([{"content": [{"text": null}]}]),
        ] {
            assert!(flatten_messages(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers_come_from_the_events() {
        let event = |part: Value| json!({ "part": part }).to_string();
        let lines = [
            event(json!({"type": "step-start"})),
            "noise".into(),
            "{bad".into(),
            event(json!({"type": "tool", "state": {"output": " ", "text": "T1 "}})),
            event(json!({"type": "text", "text": " A\u{2028}"})),
            event(json!({"type": "text", "text": "", "state": {"stdout": "S"}})),
        ];
        assert_eq!(answer(&lines.join("\n"), "e"), "T1  A\u{2028}S");
        assert_eq!(answer(&lines[0], "e"), "");
        assert_eq!(answer("plain\n", "e"), "plain");
        assert_eq!(answer("", "e\n"), "e");
        assert_eq!(answer("{\"part\": null}", ""), "");
        let text = |said: &str| event(json!({"type": "text", "text": said}));
        for end in ["\u{b}", "\u{c}", "\u{1c}", "\u{1e}\u{1f}"] {
            let two = [text("\u{1c}a"), text("b\u{1f}")].join(end);
            assert_eq!(answer(&two, ""), "ab", "{end:?}");
        }
        assert_eq!(answer("\u{1c}", " e\u{1d}"), "e");
        let cut = r#"{"part":{"type":"text","text":"\\ud83d \ud83d\ude00 \ude00\ud83d end"}}"#;
        assert_eq!(answer(cut, ""), "\\ud83d \u{1f600} \u{fffd}\u{fffd} end");
    }

    #[tokio::test]
    async fn a_run_gets_the_prompt_on_stdin_and_a_helper_only_reads() {
        let script = r#"cat >"$D/in"; printf '%s\n' "$@" >"$D/argv"
printf '%s\n' "$OPENCODE_CONFIG" "$XDG_CONFIG_HOME" "$OPENCODE_PERMISSION" >"$D/env"
echo '{"part":{"type":"text","text":"answer \u00e9"}}'"#;
        let bench = Bench::new(script, &[]).await;
        let body = r#"{"model":"MiOS AI","messages":[{"role":"user","content":"--auto\n'q' é"}]}"#;
        let (status, text) = bench.post(body, true).await;
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(status, 200);
        assert!(text.contains(r#""content": "answer \u00e9""#), "{text}");
        assert_eq!(reply["model"], "MiOS AI");
        assert_eq!(reply["object"], "chat.completion");
        assert_eq!(reply["id"].as_str().unwrap().len(), 33);
        assert_eq!(bench.seen("in"), "User:\n--auto\n'q' é");
        assert_eq!(
            bench.seen("argv"),
            "run\n--format\njson\n-m\nlocal/mios-opencode:latest\n"
        );
        let cfg = bench.dir.path().join("cfg").display().to_string();
        let file = format!("{cfg}/opencode/opencode.json");
        assert_eq!(bench.seen("env"), format!("{file}\n{cfg}\n{READ_ONLY}\n"));
        let rules: Value = serde_json::from_str(READ_ONLY).unwrap();
        for tool in ["*", "edit", "bash", "task"] {
            assert_eq!(rules[tool], "deny");
        }
        // Without the header, and with no body at all, it still runs, unrestricted.
        assert_eq!(bench.post("", false).await.0, 200);
        assert_eq!(bench.seen("env"), format!("{file}\n{cfg}\n\n"));
        assert_eq!(bench.seen("in"), "");
    }

    #[tokio::test]
    async fn refused_requests_never_start_opencode() {
        let bench = Bench::new("touch \"$D/ran\"; echo x", &[]).await;
        for model in ["remote/model", "local/not-configured", "-x/y"] {
            let body = json!({"model": model, "messages": [{"content": "t"}]}).to_string();
            let (status, text) = bench.post(&body, false).await;
            assert_eq!(status, 400);
            assert!(text.contains(r#""code": "model_not_configured""#), "{text}");
        }
        for body in ["{", "[]", r#"{"messages": ["x"]}"#] {
            let (status, text) = bench.post(body, false).await;
            assert!(status == 400 && text.contains("bad request: "), "{text}");
        }
        assert!(!bench.dir.path().join("ran").exists());
        assert_eq!(bench.post("\u{feff}{}", false).await.0, 200);
        let half = r#"{"user":"cut \ud83d","messages":[{"content":"t"}]}"#;
        assert_eq!(bench.post(half, false).await.0, 200);
        assert!(bench.dir.path().join("ran").exists());
    }

    #[tokio::test]
    async fn a_stream_is_whole_and_ends_with_done() {
        let script = r#"[ -s "$D/cfg/fail" ] && exit 2
printf '{"part":{"type":"text","text":"'; printf 'é%.0s' $(seq 600); echo '"}}'"#;
        let bench = Bench::new(script, &[]).await;
        let body = r#"{"stream":1,"messages":[{"content":"t"}]}"#;
        let deltas = |text: String| {
            let mut events: Vec<_> = text.split_terminator("\n\n").collect();
            assert_eq!(events.pop(), Some("data: [DONE]"));
            let choice = |event: &&str| {
                let chunk: Value = serde_json::from_str(&event["data: ".len()..]).unwrap();
                assert_eq!(chunk["object"], "chat.completion.chunk");
                chunk["choices"][0].clone()
            };
            events.iter().map(choice).collect::<Vec<_>>()
        };
        let (status, text) = bench.post(body, false).await;
        let part = |delta: Value| json!({"index": 0, "delta": delta, "finish_reason": null});
        let end = json!({"index": 0, "delta": {}, "finish_reason": "stop"});
        assert_eq!(status, 200);
        assert_eq!(
            deltas(text),
            [
                part(json!({"role": "assistant"})),
                part(json!({"content": "é".repeat(512)})),
                part(json!({"content": "é".repeat(88)})),
                end.clone(),
            ]
        );
        std::fs::write(bench.dir.path().join("cfg/fail"), "1").unwrap();
        let (status, text) = bench.post(body, false).await;
        assert_eq!(status, 200);
        let why = "opencode failed: opencode exited 2 with no output";
        assert_eq!(
            deltas(text),
            [
                part(json!({"role": "assistant"})),
                part(json!({ "content": why })),
                end,
            ]
        );
    }

    #[tokio::test]
    async fn failed_runs_are_reported_and_partial_answers_kept() {
        for (script, want) in [
            ("kill -9 $$", Err("exited -9 with no output")),
            ("printf '\\377'", Err("not UTF-8")),
            (
                "echo '{\"part\":{}}'; echo e >&2; exit 4",
                Err("exited 4 with"),
            ),
            ("echo e >&2; exit 2", Ok("e")),
            ("printf 'a\\r\\nb\\rc'", Ok("a\nb\nc")),
        ] {
            let bench = Bench::new(script, &[]).await;
            // More than a pipe holds, to a child that never reads it.
            let body = json!({"messages": [{"content": "x".repeat(200_000)}]}).to_string();
            let (status, text) = bench.post(&body, false).await;
            let reply: Value = serde_json::from_str(&text).unwrap();
            match want {
                Ok(said) => {
                    assert_eq!(reply["choices"][0]["message"]["content"], said);
                    assert_eq!(status, 200);
                }
                Err(why) => {
                    let said = reply["error"]["message"].as_str().unwrap();
                    assert!(
                        said.starts_with("opencode failed: ") && said.contains(why),
                        "{said}"
                    );
                    assert_eq!(status, 500);
                }
            }
        }
        let bench = Bench::new("", &[("MIOS_OPENCODE_BIN", "/nonexistent/oc")]).await;
        assert_eq!(bench.post("{}", false).await.0, 500);
    }

    #[tokio::test]
    async fn a_run_dies_with_all_it_started_at_its_limit_and_with_its_caller() {
        // None once it is gone, else its state letter.
        let state = |pid: &str| {
            let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).ok()?;
            stat.rsplit(") ").next()?.chars().next()
        };
        for script in [
            "sleep 60 & echo $! >\"$D/child\"; echo $$ >\"$D/pid\"; wait",
            // Ends at once and leaves a child that holds its output open.
            "sleep 60 & echo $! >\"$D/child\"; echo $$ >\"$D/pid\"",
            // A grandchild in a session, and so a group, of its own.
            "(setsid sh -c 'echo $$ >\"$D/child\"; exec sleep 60'; :) & echo $$ >\"$D/pid\"; wait",
        ] {
            let bench = Bench::new(script, &[("MIOS_OPENCODE_TIMEOUT_S", "1")]).await;
            let (status, text) = bench.post("{}", false).await;
            assert_eq!(status, 500);
            assert!(
                text.contains("opencode timed out after 1 seconds"),
                "{text}"
            );
            assert_eq!(state(&bench.seen("pid")), None, "the CLI is waited for");
            let start = Instant::now();
            while !matches!(state(&bench.seen("child")), None | Some('Z')) {
                assert!(start.elapsed().as_secs() < 10, "the child is still there");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            let bench = Bench::new(script, &[]).await;
            let call = tokio::time::timeout(Duration::from_millis(1500), bench.post("{}", false));
            assert!(call.await.is_err());
            let start = Instant::now();
            while state(&bench.seen("pid")).is_some()
                || !matches!(state(&bench.seen("child")), None | Some('Z'))
            {
                assert!(start.elapsed().as_secs() < 10, "a process is still there");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    #[tokio::test]
    async fn readiness_is_the_local_catalogue_listing_the_model() {
        type Lane = Arc<Mutex<(Vec<(String, bool)>, u16, Value)>>;
        let listed = json!({"data": [7, {"id": "mios-opencode:latest"}]});
        let lane: Lane = Arc::new(Mutex::new((vec![], 200, listed.clone())));
        let held = lane.clone();
        let backend = serve(
            axum::Router::new().fallback(move |request: Request| async move {
                let mut lane = held.lock().unwrap();
                let auth = request.headers().contains_key("authorization");
                assert_eq!(request.headers()["accept-encoding"], "identity");
                lane.0.push((request.uri().to_string(), auth));
                let to = [("location", "http://127.0.0.1:9/no-redirect")];
                let status = StatusCode::from_u16(lane.1).unwrap();
                // Every second answer starts with a byte order mark, which is no fault.
                let mark = ["", "\u{feff}"][(lane.0.len() + 1) % 2];
                (status, to, format!("{mark}{}", lane.2)).into_response()
            }),
        )
        .await;
        let own = backend.wrapping_add(1).max(1).to_string();
        let bench = Bench::new("", &[("MIOS_PORTS_OPENCODE_GATEWAY", &own)]).await;
        assert_eq!(bench.get("/readyz").await.0, 503);
        bench.endpoint(json!(format!("http://LOCALHOST:{backend}/v1/")));
        assert_eq!(
            bench.get("/healthz").await,
            (200, json!({"status": "ok", "model": "MiOS AI"}))
        );
        assert!(lane.lock().unwrap().0.is_empty());

        assert_eq!(
            bench.get("/readyz").await,
            (200, json!({"status": "ready"}))
        );
        let models = json!({"object": "list", "data": [{"id": "MiOS AI", "object": "model", "owned_by": "mios"}]});
        assert_eq!(bench.get("/v1/models/").await, (200, models));
        assert_eq!(
            lane.lock().unwrap().0,
            vec![("/v1/models".to_owned(), false); 2]
        );

        for (status, body) in [
            (302, listed.clone()),
            (401, listed.clone()),
            (503, listed.clone()),
            (200, json!({"data": [{"id": "another-model"}]})),
            (200, json!({"data": {}})),
            (
                200,
                json!({"data": listed["data"], "pad": "x".repeat(65537)}),
            ),
        ] {
            *lane.lock().unwrap() = (vec![], status, body);
            assert_eq!(bench.get("/v1/models").await.0, 503);
        }
        assert_eq!(lane.lock().unwrap().0.len(), 1);

        *lane.lock().unwrap() = (vec![], 200, listed);
        for url in [
            json!(42),
            json!("http://example.com:8500/v1"),
            json!("http://localhost/v1"),
            json!(format!("http://localhost:+{backend}/v1")),
            json!(format!("https://127.0.0.1:{backend}/v1")),
            json!(format!("http://127.0.0.1:{own}/v1")),
            json!(format!("http://token@127.0.0.1:{backend}/v1")),
            json!(format!("http://127.0.0.1:{backend}/v1?token=private")),
            json!(format!("http://127.0.0.1:{backend}/v1#private")),
            json!(format!("http://127.0.0.1:{backend}/v2")),
        ] {
            bench.endpoint(url.clone());
            let (status, reply) = bench.get("/v1/models").await;
            assert_eq!(status, 503, "{url}");
            assert!(!reply.to_string().contains("private"));
        }
        assert!(lane.lock().unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn other_paths_and_methods_are_refused() {
        let bench = Bench::new("", &[]).await;
        for path in ["/", "/healthz?x=1", "/v1/chat/completions"] {
            let missing = json!({"error": {"message": "not found"}});
            assert_eq!(bench.get(path).await, (404, missing));
        }
        assert_eq!(bench.get("//healthz").await.0, 200);
        for (method, path, status) in [("POST", "/healthz", 404), ("PUT", "/healthz", 501)] {
            let request = http::Request::new(method, format!("{}{path}", bench.at));
            assert_eq!(request.send().await.unwrap().status, status);
        }
    }

    #[tokio::test]
    async fn main_serves_and_reports_a_taken_address() {
        // An address of its own, so no other test takes the port once it is free.
        let host = "127.7.7.7";
        let held = std::net::TcpListener::bind((host, 0)).unwrap();
        let port = held.local_addr().unwrap().port().to_string();
        let env = [
            ("MIOS_OPENCODE_HOST", host),
            ("MIOS_PORTS_OPENCODE_GATEWAY", port.as_str()),
        ];
        let bench = Bench::new("", &env).await;
        assert!(main(&bench.app)
            .await
            .unwrap_err()
            .contains("cannot listen"));
        drop(held);
        let start_server = || {
            let app = bench.app.clone();
            tokio::spawn(async move { main(&app).await })
        };
        let mut server = start_server();
        let url = format!("http://{host}:{port}/health");
        let start = Instant::now();
        while http::get(url.as_str()).send().await.is_err() {
            assert!(start.elapsed().as_secs() < 30, "{server:?}");
            // A child that another test has forked and not yet replaced holds the old listener for a moment.
            if server.is_finished() {
                server = start_server();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        server.abort();
    }
}
