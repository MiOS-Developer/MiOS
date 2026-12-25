// AI-hint: Runs an MCP server as a child process, behind the sandbox gatekeeper when that is on, and ends its whole process group.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs
use super::*;
use crate::{access::sandbox, dispatch::os_error, kernel::config};
use std::{path::Path, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const GATEKEEPER: &str = "/usr/libexec/mios/mcp-server-runner";
/// How long a server may take to read what was sent, to exit by itself, and to exit when told to.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);

/// The command to run, with an environment that holds secrets: never log it.
pub(super) struct Launch {
    pub(super) command: String,
    pub(super) args: Vec<String>,
    pub(super) env: HashMap<String, String>,
}

impl Launch {
    pub(super) fn plan(
        app: &Arc<App>,
        command: &str,
        args: &Value,
        env: &Value,
    ) -> Result<Launch, RpcError> {
        let args = match args {
            Value::Array(rows) => rows
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect(),
            // What Python's `list` makes of a text or an object where the list should be.
            Value::String(text) => Some(text.chars().map(String::from).collect()),
            Value::Object(rows) => Some(rows.keys().cloned().collect()),
            other => (!py::truthy(other)).then(Vec::new),
        };
        if env
            .as_object()
            .is_some_and(|env| env.keys().any(|name| name.contains('=')))
        {
            return Err(RpcError::fatal("illegal environment variable name"));
        }
        let mut env_of_child = sandbox::sanitize_child_env(app.env());
        env_of_child.extend(mcp_render_headers(app, env));
        // A server cannot do without these.
        for name in ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"] {
            if let Some(value) = app.env().get(name).filter(|text| !text.starts_with("()")) {
                env_of_child
                    .entry(name.to_owned())
                    .or_insert_with(|| value.clone());
            }
        }
        let launch = Launch {
            command: command.to_owned(),
            args: args
                .ok_or_else(|| RpcError::fatal("the server's args must be a list of strings"))?,
            env: env_of_child,
        };
        Ok(launch.confined(app, Path::new(GATEKEEPER)))
    }

    /// Behind the gatekeeper when `[security.mcp_sandbox]` is on and the gatekeeper is installed.
    pub(super) fn confined(mut self, app: &Arc<App>, gatekeeper: &Path) -> Launch {
        let security = config::toml_section(app, "security");
        let settings = &security["mcp_sandbox"];
        let on = app
            .env()
            .get("MIOS_MCP_SANDBOX")
            .filter(|text| !text.is_empty())
            .cloned()
            .or_else(|| settings.get("enable").map(py::str))
            .unwrap_or_default();
        let on = on.trim().to_lowercase();
        if ["false", "0", "no", "off", ""].contains(&on.as_str()) || !gatekeeper.is_file() {
            return self;
        }
        self.env.insert("MIOS_MCP_SANDBOX".into(), "true".into());
        let allowed = match &settings["write_allowed_paths"] {
            Value::Array(paths) => Some(paths.iter().map(py::str).collect::<Vec<_>>().join(":")),
            other => (!py::truthy(other)).then(String::new),
        };
        if let Some(allowed) = allowed {
            self.env.insert("MIOS_WRITE_ALLOWED_PATHS".into(), allowed);
        }
        self.args.insert(0, self.command);
        self.command = gatekeeper.to_string_lossy().into_owned();
        self
    }
}

/// An MCP server run as a child, one JSON message per line.
pub(super) struct Child {
    lines: Mutex<Option<mpsc::Sender<String>>>,
    running: Mutex<Option<Running>>,
}

struct Running {
    /// First, so that it is ended while the leader, not yet reaped, still holds its number.
    group: Group,
    process: tokio::process::Child,
    writer: Owned<()>,
    /// Keeps the child's output flowing until it is gone.
    _reader: Owned<()>,
}

/// The child's process group, killed when this is dropped unless it was let go.
struct Group(Option<i32>);

impl Group {
    /// False when no process of the group is left.
    fn signal(&self, signal: i32) -> bool {
        let Some(id) = self.0 else { return false };
        // SAFETY: kill takes two integers and touches no memory.
        let sent = unsafe { libc::kill(-id, signal) };
        sent == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

impl Session {
    pub(super) fn stdio(launch: Launch, cwd: Option<&str>) -> Result<Arc<Session>, RpcError> {
        let mut command = tokio::process::Command::new(&launch.command);
        command
            .args(&launch.args)
            .env_clear()
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let mut process = command.spawn().map_err(|why| {
            if why.raw_os_error().is_none() {
                return RpcError::fatal("embedded null byte");
            }
            // "/." asks whether it can be entered, not only whether it is there.
            let closed =
                |cwd: &&str| cwd.is_empty() || std::fs::metadata(format!("{cwd}/.")).is_err();
            let what = py::repr_str(cwd.filter(closed).unwrap_or(&launch.command));
            RpcError::fatal(format!("{}: {what}", os_error(&why)))
        })?;
        let group = Group(process.id().and_then(|id| i32::try_from(id).ok()));
        let (Some(mut stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
            return Err(RpcError::fatal("the MCP server has no pipes"));
        };
        let (lines, mut outgoing) = mpsc::channel::<String>(1);
        let peer = Peer::new();
        let writer = ctx::spawn_owned({
            let peer = peer.clone();
            async move {
                while let Some(line) = outgoing.recv().await {
                    let sent = async {
                        stdin.write_all(line.as_bytes()).await?;
                        stdin.flush().await
                    };
                    if sent.await.is_err() {
                        peer.close();
                        return;
                    }
                }
            }
        });
        let reader = ctx::spawn_owned({
            let (peer, lines) = (peer.clone(), lines.downgrade());
            async move {
                let mut stdout = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match stdout.read_until(b'\n', &mut line).await {
                        Ok(0) | Err(_) => break peer.close(),
                        Ok(_) if line.last() != Some(&b'\n') => break peer.close(),
                        Ok(_) => {}
                    }
                    let answer = child_message(&line).and_then(|message| peer.heard(message));
                    // Not waited for: a server that is busy writing does not read.
                    if let (Some(answer), Some(lines)) = (answer, lines.upgrade()) {
                        ctx::spawn(async move { lines.send(format!("{answer}\n")).await.is_ok() });
                    }
                }
            }
        });
        let child = Child {
            lines: Mutex::new(Some(lines)),
            running: Mutex::new(Some(Running {
                group,
                process,
                writer,
                _reader: reader,
            })),
        };
        Ok(Session::new(peer, Link::Stdio(Box::new(child))))
    }
}

/// One line of a child's output. A reply whose text cannot be decoded still fails its request.
pub(super) fn child_message(line: &[u8]) -> Option<Message> {
    static ESCAPE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\\.").ok());
    let text = String::from_utf8_lossy(line);
    if let Some(message) = Message::parse(text.as_bytes()) {
        return Some(message);
    }
    if !text.trim().is_empty() {
        crate::warning!("mcp: a server sent a line that is not a JSON-RPC message");
    }
    let bare = ESCAPE.as_ref()?.replace_all(&text, "");
    match Message::parse(bare.as_bytes())? {
        Message::Reply { id, .. } => Some(Message::Reply {
            id,
            outcome: Err(RpcError::new(
                PARSE_ERROR,
                "Server response contains undecodable text",
            )),
        }),
        _ => None,
    }
}

impl Child {
    /// False when the connection has ended.
    pub(super) async fn send(&self, message: &Value) -> bool {
        let lines = locked(&self.lines).clone();
        match lines {
            Some(lines) => lines.send(format!("{message}\n")).await.is_ok(),
            None => false,
        }
    }

    /// Sends if the server is keeping up; otherwise the message is dropped.
    pub(super) fn send_now(&self, message: &Value) {
        if let Some(lines) = &*locked(&self.lines) {
            let _ = lines.try_send(format!("{message}\n"));
        }
    }

    /// Closes the child's input, waits, then ends its whole process group.
    pub(super) async fn stop(&self) {
        drop(locked(&self.lines).take());
        let Some(mut running) = locked(&self.running).take() else {
            return;
        };
        if timeout(FLUSH_TIMEOUT, &mut running.writer).await.is_err() {
            running.writer.cancel();
        }
        if timeout(EXIT_TIMEOUT, running.process.wait()).await.is_err() {
            running.group.signal(libc::SIGTERM);
            let gone = async {
                loop {
                    // The leader stays in the group until it is reaped.
                    let _ = running.process.try_wait();
                    if !running.group.signal(0) {
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            };
            if timeout(EXIT_TIMEOUT, gone).await.is_err() {
                running.group.signal(libc::SIGKILL);
            }
            if timeout(EXIT_TIMEOUT, running.process.wait()).await.is_err() {
                crate::warning!("mcp: a server is still alive after it was killed");
            }
        }
        running.group.0 = None;
    }
}
