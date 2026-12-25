// AI-hint: Tests of the MCP gateway and the all-in-one start: the built programs, spoken to over HTTP, stdio and tmux as their callers do.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-runtime/src/port/mios_mcp_gateway.rs, tools/native/mios-agent-relay/src/front/mod.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering::SeqCst},
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

mod desk;
mod door;
mod terminal;

type Res<T> = Result<T, Box<dyn Error>>;
type Rows<'a> = &'a [(&'a str, &'a str)];

#[test]
fn gateway() {
    table(door::CASES);
}

#[test]
fn stdio_and_http_tools() {
    table(terminal::CASES);
}

#[test]
fn desktop_workspace() {
    table(desk::CASES);
}

fn ms(count: u64) {
    thread::sleep(Duration::from_millis(count));
}

/// Waits until the check holds.
fn until(what: &str, seconds: u64, mut holds: impl FnMut() -> bool) -> Check {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !holds() {
        if Instant::now() > end {
            return Err(format!("not within {seconds} s: {what}").into());
        }
        ms(50);
    }
    Ok(())
}

fn free_port() -> u16 {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    taken.local_addr().unwrap().port()
}

/// A program that is ended with the case.
struct Program(Child);
impl Program {
    /// Starts it with only this environment, and waits until it listens on the port.
    fn listening(mut command: Command, port: u16, log: &Path) -> Res<Program> {
        let to = fs::File::create(log)?;
        command.stdin(Stdio::null()).stdout(to.try_clone()?);
        let mut program = Program(command.stderr(to).spawn()?);
        let mut ended = false;
        until("the program listens", 30, || {
            ended = program.0.try_wait().is_ok_and(|status| status.is_some());
            ended || TcpStream::connect(("127.0.0.1", port)).is_ok()
        })?;
        if ended {
            return Err(format!("did not start: {}", fs::read_to_string(log)?).into());
        }
        Ok(program)
    }
    /// Asks it to stop, as systemd does.
    fn stop(&mut self) -> Check {
        run("kill").args([self.0.id().to_string()]).ok()?;
        until("the program stops", 20, || {
            self.0.try_wait().is_ok_and(|status| status.is_some())
        })
    }
}
impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `tools/lib/SCRIPT WORDS` with nothing of the caller's settings.
fn tool(script: &str, words: &[&str]) -> Command {
    let mut command = Command::new("bash");
    let script = repo()
        .canonicalize()
        .unwrap()
        .join("tools/lib")
        .join(script);
    command.arg(script).args(words).env_clear();
    for keep in ["PATH", "MIOS_NATIVE_BIN_DIR", "MIOS_MIOSD_BIN"] {
        if let Some(value) = std::env::var_os(keep) {
            command.env(keep, value);
        }
    }
    command
}

/// A request as a server saw it. Header names are in lower case.
#[derive(Clone, Debug)]
struct Asked {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

fn head(from: &mut impl BufRead) -> io::Result<(String, Vec<(String, String)>)> {
    let mut line = || -> io::Result<String> {
        let mut text = String::new();
        match from.read_line(&mut text)? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            _ => Ok(text.trim_end().to_owned()),
        }
    };
    let (start, mut headers) = (line()?, Vec::new());
    loop {
        let row = line()?;
        let Some((name, value)) = row.split_once(':') else {
            return Ok((start, headers));
        };
        headers.push((name.to_lowercase(), value.trim().to_owned()));
    }
}

/// A stand-in web server on loopback, until it is dropped.
struct Web {
    port: u16,
    stop: Arc<AtomicBool>,
    listens: Option<thread::JoinHandle<()>>,
}
impl Web {
    fn start(answer: impl Fn(Asked, &mut TcpStream) + Send + Sync + 'static) -> Web {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop, answer) = (Arc::new(AtomicBool::new(false)), Arc::new(answer));
        let stopped = stop.clone();
        let listens = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(SeqCst) {
                    return;
                }
                let (mut stream, answer) = (stream.unwrap(), answer.clone());
                thread::spawn(move || {
                    let mut from = BufReader::new(stream.try_clone().unwrap());
                    let Ok((start, headers)) = head(&mut from) else {
                        return;
                    };
                    let headers: HashMap<_, _> = headers.into_iter().collect();
                    let size = headers.get("content-length");
                    let mut body = vec![0; size.map_or(0, |size| size.parse().unwrap())];
                    if from.read_exact(&mut body).is_err() {
                        return;
                    }
                    let mut words = start.split(' ').map(str::to_owned);
                    let asked = Asked {
                        method: words.next().unwrap(),
                        path: words.next().unwrap(),
                        headers,
                        body: String::from_utf8_lossy(&body).into_owned(),
                    };
                    answer(asked, &mut stream);
                });
            }
        });
        Web {
            port,
            stop,
            listens: Some(listens),
        }
    }
}
impl Drop for Web {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let _ = self.listens.take().unwrap().join();
    }
}

fn reply(to: &mut TcpStream, status: u16, headers: &str, body: &str) {
    let size = body.len();
    let _ = write!(
        to,
        "HTTP/1.1 {status} x\r\n{headers}content-length: {size}\r\nconnection: close\r\n\r\n{body}"
    );
}

#[derive(Debug)]
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}
impl Answer {
    fn header(&self, name: &str) -> &str {
        let found = self.headers.iter().find(|row| row.0 == name);
        found.map_or("", |row| &row.1)
    }
    fn json(&self) -> Value {
        // One event of a stream is an answer too.
        let text = self.body.lines().find_map(|row| row.strip_prefix("data: "));
        serde_json::from_str(text.unwrap_or(&self.body)).unwrap_or(Value::Null)
    }
}

/// Sends a request; a Host among the headers replaces the usual one.
fn open(port: u16, method: &str, path: &str, headers: Rows, body: &str) -> Res<TcpStream> {
    let mut to = TcpStream::connect(("127.0.0.1", port))?;
    to.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut text = format!("{method} {path} HTTP/1.1\r\nconnection: close\r\n");
    if !headers.iter().any(|row| row.0 == "Host") {
        text += &format!("Host: 127.0.0.1:{port}\r\n");
    }
    for (name, value) in headers {
        text += &format!("{name}: {value}\r\n");
    }
    write!(to, "{text}content-length: {}\r\n\r\n{body}", body.len())?;
    Ok(to)
}

fn read_answer(from: impl Read, method: &str) -> Res<Answer> {
    let mut from = BufReader::new(from);
    let (start, headers) = head(&mut from)?;
    let mut answer = Answer {
        status: start.split(' ').nth(1).ok_or("no status")?.parse()?,
        headers,
        body: String::new(),
    };
    let mut body = Vec::new();
    if method == "HEAD" {
        return Ok(answer);
    }
    if answer.header("transfer-encoding") == "chunked" {
        loop {
            let mut size = String::new();
            from.read_line(&mut size)?;
            let size = u64::from_str_radix(size.trim(), 16)?;
            (&mut from).take(size).read_to_end(&mut body)?;
            from.read_line(&mut String::new())?;
            if size == 0 {
                break;
            }
        }
    } else if let Ok(size) = answer.header("content-length").parse() {
        (&mut from).take(size).read_to_end(&mut body)?;
    } else {
        from.read_to_end(&mut body)?;
    }
    answer.body = String::from_utf8(body)?;
    Ok(answer)
}

fn ask(port: u16, method: &str, path: &str, headers: Rows, body: &str) -> Res<Answer> {
    read_answer(open(port, method, path, headers, body)?, method)
}

/// What a tool call gave.
#[derive(Debug)]
struct Given {
    error: bool,
    /// The structured content, else the text read as JSON.
    data: Value,
    text: String,
    whole: Value,
}
impl Given {
    fn new(answer: Value) -> Given {
        let whole = answer["result"].clone();
        let text = whole["content"][0]["text"].as_str();
        let text = text.or(answer["error"]["message"].as_str());
        let text = text.unwrap_or_default().to_owned();
        let data = match &whole["structuredContent"] {
            Value::Null => serde_json::from_str(&text).unwrap_or(Value::Null),
            data => data.clone(),
        };
        let error = answer.get("error").is_some() || whole["isError"] == true;
        Given {
            error,
            data,
            text,
            whole,
        }
    }
    fn good(self) -> Res<Value> {
        match self.error {
            true => Err(format!("the call failed: {}", self.text).into()),
            false => Ok(self.data),
        }
    }
    fn refused(self, why: &str) -> Check {
        match self.error && self.text.contains(why) {
            true => Ok(()),
            false => Err(format!("not refused for {why}: {self:?}").into()),
        }
    }
    /// What a shell command printed; it must end well.
    fn output(self) -> Res<String> {
        let data = self.good()?;
        if data["exitCode"] != 0 {
            return Err(data.to_string().into());
        }
        Ok(data["output"].as_str().ok_or("no output")?.to_owned())
    }
}

const RUN: &str = "mios_tmux_execute_command";
const FLOW: &str = "mios_tmux_nested_workflow";

fn initialize() -> Value {
    json!({"protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "t", "version": "1"}})
}

/// A client's session with an MCP server over HTTP.
struct Session {
    port: u16,
    path: &'static str,
    headers: Vec<(String, String)>,
}
impl Session {
    fn open(port: u16, path: &'static str, headers: Rows) -> Res<Session> {
        let own = headers.iter().map(|row| (row.0.into(), row.1.into()));
        let mut session = Session {
            port,
            path,
            headers: own.collect(),
        };
        let accept = "application/json, text/event-stream";
        session.headers.push(("Accept".into(), accept.into()));
        let json = "application/json";
        session.headers.push(("Content-Type".into(), json.into()));
        let first = session.send("POST", "initialize", initialize())?;
        let id = first.header("mcp-session-id").to_owned();
        let version = first.json()["result"]["protocolVersion"].clone();
        let version = version
            .as_str()
            .ok_or_else(|| format!("no session: {first:?}"))?;
        if !id.is_empty() {
            session.headers.push(("Mcp-Session-Id".into(), id));
        }
        let header = ("Mcp-Protocol-Version".into(), version.into());
        session.headers.push(header);
        Ok(session)
    }
    fn send(&self, method: &str, what: &str, params: Value) -> Res<Answer> {
        let rows = self.headers.iter().map(|row| (&*row.0, &*row.1));
        let rows: Vec<_> = rows.collect();
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": what, "params": params});
        ask(self.port, method, self.path, &rows, &body.to_string())
    }
    fn call(&self, name: &str, arguments: Value) -> Res<Given> {
        let params = json!({"name": name, "arguments": arguments});
        Ok(Given::new(self.send("POST", "tools/call", params)?.json()))
    }
    fn tools(&self) -> Res<Vec<String>> {
        Ok(names(&self.send("POST", "tools/list", json!({}))?.json()))
    }
}

/// One request of the newest protocol, which has no handshake and no session.
fn modern(port: u16, path: &str, headers: Rows, method: &str, params: Value) -> Res<Answer> {
    let version = setting(&["mcp", "protocol_version"]).as_str().unwrap();
    let mut params = params;
    params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientCapabilities": {}});
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let own = [
        ("Accept", "application/json, text/event-stream"),
        ("Content-Type", "application/json"),
        ("Mcp-Protocol-Version", version),
        ("Mcp-Method", method),
        ("Mcp-Name", &name),
    ];
    let own = &own[..own.len() - usize::from(name.is_empty())];
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    ask(
        port,
        "POST",
        path,
        &[headers, own].concat(),
        &body.to_string(),
    )
}

fn names(list: &Value) -> Vec<String> {
    let rows = list["result"]["tools"].as_array();
    let rows = rows.unwrap_or_else(|| panic!("no tools: {list}"));
    let names = rows.iter().map(|row| row["name"].as_str().unwrap().into());
    names.collect()
}

/// The built relay, which holds the MCP server: the path that tools/lib/native.sh would start.
fn relay() -> Res<PathBuf> {
    let script = r#"exec() { printf %s "$1"; exit; }; . tools/lib/native.sh mios-agent-relay"#;
    Ok(run("bash").args(["-c", script]).ok()?.into())
}

/// The shipped terminal helper of this machine's processor, unpacked once.
fn terminal_helper() -> Res<&'static Path> {
    static HELPER: OnceLock<Result<tempfile::TempDir, String>> = OnceLock::new();
    let unpacked = HELPER.get_or_init(|| {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let asset = setting(&["mcp", "tmux", "assets", std::env::consts::ARCH, "path"]);
        let script = r#"tar xOf "$1/bin.tar" "${2#"$1/"}" | tar xzC "$3" tmux-mcp"#;
        let vendored = "usr/share/mios/vendored";
        let words = ["-ec", script, "-", vendored, asset.as_str().unwrap()];
        let run = run("bash").args(words).args([dir.path()]);
        run.ok().map_err(|e| e.to_string())?;
        Ok(dir)
    });
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    let dir = unpacked.as_ref().map_err(String::clone)?;
    Ok(PATH.get_or_init(|| dir.path().join("tmux-mcp")))
}

/// A private home for one MCP server, with settings that lead it to the programs of this checkout.
struct Home {
    dir: tempfile::TempDir,
    env: Vec<(String, String)>,
}
impl Home {
    /// None: this machine lacks tmux or the theme renderer.
    fn new() -> Res<Option<Home>> {
        let missing = native("mios-gen").args(["--help"]).done()?.code == 127;
        if missing || !installed("tmux") {
            return Ok(None);
        }
        let dir = tempfile::Builder::new().prefix("mios-aio-").tempdir()?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        let host = format!("[mcp.agents]\nbinary = {:?}\n", relay()?);
        fs::write(at("host.toml"), host)?;
        let script = repo().canonicalize()?.join("tools/lib/native.sh");
        let script = format!("#!/bin/sh\nexec {} mios-gen \"$@\"\n", script.display());
        stand_in(dir.path(), "mios-gen", &script);
        fs::create_dir(at("home"))?;
        let vendor = repo().canonicalize()?.join("usr/share/mios/mios.toml");
        let mut env: Vec<(String, String)> = [
            ("HOME", at("home")),
            // Only the character type, as an interpreter that changed the C locale leaves it.
            ("LC_CTYPE", "C.UTF-8".into()),
            ("MIOS_TOML", vendor.display().to_string()),
            ("MIOS_HOST_TOML", at("host.toml")),
            ("MIOS_HOST_TOML_D", at("none")),
            ("MIOS_USER_TOML", at("user.toml")),
            ("MIOS_USER_TOML_D", at("none")),
            ("MIOS_GEN", at("mios-gen")),
            ("MIOS_AGENT_RELAY_STATE", at("relay")),
            ("MIOS_AGENT_PIPE_URL", "http://127.0.0.1:1".into()),
            ("MIOS_MCP_LIST_TIMEOUT", "1".into()),
            ("MIOS_MCP_TOOLS_CACHE", "/dev/null".into()),
        ]
        .map(|(name, value)| (name.into(), value))
        .into();
        let helper = terminal_helper()?.display().to_string();
        env.push(("MIOS_TMUX_MCP_BINARY".into(), helper));
        Ok(Some(Home { dir, env }))
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    /// A later value of the same name wins.
    fn set(&mut self, name: &str, value: impl AsRef<Path>) {
        let value = value.as_ref().display().to_string();
        self.env.push((name.into(), value));
    }
    /// The program with this home's environment.
    fn dress(&self, run: Run) -> Run {
        let set = |run: Run, row: &(String, String)| run.env(&row.0, &row.1);
        self.env.iter().fold(run, set)
    }
    /// `mios-mcp-server WORDS`.
    fn command(&self, words: &[&str]) -> Command {
        let own = ["mios-agent-relay", "run", "mios-mcp-server"];
        let mut command = tool("native.sh", &[&own, words].concat());
        command.envs(self.env.iter().cloned());
        command
    }
    /// The same, run to its end.
    fn run(&self, words: &[&str]) -> Run {
        let own = native("mios-agent-relay").args(["run", "mios-mcp-server"]);
        self.dress(own.args(words))
    }
    fn client(&self, words: &[&str]) -> Res<Client> {
        Client::start(self.command(words))
    }
    /// The terminal tools alone.
    fn terminal(&self) -> Res<Client> {
        self.client(&["--tmux-only"])
    }
    fn http(&self, words: &[&str]) -> Res<(Program, u16)> {
        let port = free_port();
        let mut command = match words {
            [] => self.command(&["--http", "--port", &port.to_string()]),
            _ => self.command(&[&["--http"], words].concat()),
        };
        command.env("MIOS_PORTS_MCP", port.to_string()); // as its unit names it
        command.env("RUNTIME_DIRECTORY", self.at("run"));
        fs::create_dir_all(self.at("run"))?;
        let program = Program::listening(command, port, &self.at("log"))?;
        Ok((program, port))
    }
}

/// `let home = home!();` ends the case where the machine lacks the programs.
macro_rules! home {
    () => {
        match super::Home::new()? {
            Some(home) => home,
            None => return skip("needs tmux and mios-gen"),
        }
    };
}
use home;

type Waiting = Arc<Mutex<HashMap<i64, Sender<Value>>>>;

/// A client of an MCP server over stdio.
struct Client {
    child: Child,
    to: Mutex<Option<ChildStdin>>,
    waiting: Waiting,
    last: AtomicI64,
}
/// A request that is still open.
struct Open(i64, Receiver<Value>);
impl Open {
    fn answer(self) -> Res<Value> {
        let answer = self.1.recv_timeout(Duration::from_secs(90));
        Ok(answer.map_err(|_| "the server did not answer")?)
    }
    fn given(self) -> Res<Given> {
        Ok(Given::new(self.answer()?))
    }
}
impl Client {
    fn start(mut command: Command) -> Res<Client> {
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::null()).spawn()?;
        let out = BufReader::new(child.stdout.take().unwrap());
        let waiting = Waiting::default();
        let told = waiting.clone();
        thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let answer: Value = serde_json::from_str(&line).unwrap();
                let id = answer["id"].as_i64().unwrap_or_default();
                if let Some(to) = told.lock().unwrap().remove(&id) {
                    let _ = to.send(answer);
                }
            }
            told.lock().unwrap().clear(); // nobody waits for a server that ended
        });
        let client = Client {
            to: Mutex::new(child.stdin.take()),
            child,
            waiting,
            last: AtomicI64::new(0),
        };
        client.ask("initialize", initialize())?;
        client.tell("notifications/initialized", json!({}))?;
        Ok(client)
    }
    fn write(&self, message: Value) -> Check {
        let mut to = self.to.lock().unwrap();
        Ok(writeln!(to.as_mut().unwrap(), "{message}")?)
    }
    fn tell(&self, method: &str, params: Value) -> Check {
        self.write(json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }
    fn open(&self, method: &str, params: Value) -> Res<Open> {
        let (id, (send, receive)) = (self.last.fetch_add(1, SeqCst) + 1, channel());
        self.waiting.lock().unwrap().insert(id, send);
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(Open(id, receive))
    }
    fn ask(&self, method: &str, params: Value) -> Res<Value> {
        self.open(method, params)?.answer()
    }
    fn begin(&self, name: &str, arguments: Value) -> Res<Open> {
        self.open("tools/call", json!({"name": name, "arguments": arguments}))
    }
    fn call(&self, name: &str, arguments: Value) -> Res<Given> {
        self.begin(name, arguments)?.given()
    }
    /// Runs a shell command in the usual slot.
    fn shell(&self, command: &str) -> Res<Given> {
        self.call(RUN, json!({"command": command}))
    }
    fn in_slot(&self, slot: usize, command: &str) -> Res<Given> {
        self.call(RUN, json!({"command": command, "slot": slot}))
    }
    fn tools(&self) -> Res<Vec<String>> {
        Ok(names(&self.ask("tools/list", json!({}))?))
    }
    /// The slot rows.
    fn slots(&self) -> Res<Vec<Value>> {
        let rows = self.call("mios_tmux_list_slots", json!({}))?.good()?;
        Ok(rows.as_array().ok_or("no slot rows")?.clone())
    }
    /// Ends the connection, and waits for the server to clean up.
    fn close(&mut self) -> Check {
        self.to.lock().unwrap().take();
        let child = &mut self.child;
        until("the server ends with its client", 30, || {
            child.try_wait().is_ok_and(|status| status.is_some())
        })
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        if self.close().is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
