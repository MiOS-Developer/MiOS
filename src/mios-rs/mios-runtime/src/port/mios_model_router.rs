// AI-hint: Serves one OpenAI-compatible /v1 on loopback and relays each request to the first healthy inference lane, failing over in preference order.
// AI-related: usr/lib/systemd/system/mios-model-router.service, usr/share/mios/mios.toml, src/mios-rs/mios-runtime/src/lib.rs
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    io::{self, BufRead, BufReader, Error, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    os::fd::AsRawFd,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-model-router", main)];

const NAME: &str = "mios-model-router";
const LANE_IDLE: Duration = Duration::from_secs(600);
const CALLER_IDLE: Duration = Duration::from_secs(10);
const HEAD_MAX: u64 = 64 << 10;
const REQUEST_MAX: u64 = 64 << 20;
const REPLY_MAX: u64 = 256 << 20;
const LOGICALS: [&str; 4] = ["mios-orchestrator", "mios-fanout", "mios-heavy", "mios-cpu"];

struct Lane {
    name: String,
    base: String,
    model: String,
    healthy: AtomicBool,
    cooled_until: Mutex<Option<Instant>>,
}

impl Lane {
    fn cooled_until(&self) -> MutexGuard<'_, Option<Instant>> {
        let until = self.cooled_until.lock();
        until.unwrap_or_else(PoisonError::into_inner)
    }

    fn cooling(&self) -> bool {
        self.cooled_until().is_some_and(|end| end > Instant::now())
    }
}

struct Router {
    lanes: Vec<Lane>,
    context: u64,
    cooldown: Duration,
    gaming: AtomicBool,
}

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn setting(env: Env, names: &[&str], default: &str) -> String {
    let mut set = names.iter().filter_map(|name| env(name));
    set.find(|value| !value.is_empty())
        .unwrap_or_else(|| default.into())
}

fn seconds(env: Env, name: &str, default: &str) -> Result<Duration, String> {
    let text = setting(env, &[name], default);
    let value = text.trim().parse().ok();
    value
        .and_then(|value| Duration::try_from_secs_f64(value).ok())
        .ok_or_else(|| format!("{name} is not a number of seconds: {text}"))
}

fn lanes(env: Env) -> Result<Vec<Lane>, String> {
    let local = |name: &str, host: &str, port: &str, default: &str, model: &str| {
        let port = setting(env, &[port], default);
        json!({"name": name, "base": format!("http://{host}:{port}/v1"), "model": model})
    };
    let given = env("MIOS_ROUTER_DEPLOYMENTS").and_then(|text| serde_json::from_str(&text).ok());
    let rows = given.filter(truthy).unwrap_or_else(|| {
        json!([
            local(
                "cpu",
                "localhost",
                "MIOS_PORTS_CPU_NODE",
                "8510",
                "mios-cpu"
            ),
            local(
                "light",
                "localhost",
                "MIOS_PORTS_LLM_LIGHT",
                "8500",
                "qwen3:1.7b"
            ),
            local(
                "igpu",
                "127.0.0.1",
                "MIOS_PORTS_LLM_IGPU",
                "8540",
                "mios-igpu"
            ),
            local(
                "heavy",
                "localhost",
                "MIOS_PORTS_LLM_HEAVY",
                "8520",
                "mios-heavy"
            ),
        ])
    });
    let lane = |row: &Value| {
        let text = |key: &str| row[key].as_str().map(str::to_owned);
        Some(Lane {
            name: text("name")?,
            base: text("base")?,
            model: text("model")?,
            healthy: AtomicBool::new(false),
            cooled_until: Mutex::new(None),
        })
    };
    let rows = rows
        .as_array()
        .and_then(|rows| rows.iter().map(lane).collect());
    rows.ok_or_else(|| "MIOS_ROUTER_DEPLOYMENTS needs a list of {name, base, model}".into())
}

fn preference(model: &str, gaming: bool) -> [&'static str; 3] {
    match model {
        "mios-orchestrator" | "mios-fanout" if gaming => ["cpu", "igpu", "light"],
        "mios-cpu" => ["cpu", "light", "igpu"],
        _ => ["light", "igpu", "cpu"],
    }
}

impl Router {
    fn new(env: Env) -> Result<Router, String> {
        let context = ["MIOS_ROUTING_ROUTER_CTX", "MIOS_ROUTER_CTX"]
            .iter()
            .filter_map(|name| env(name)?.trim().parse().ok())
            .find(|tokens| *tokens > 0);
        Ok(Router {
            lanes: lanes(env)?,
            context: context.unwrap_or(16384),
            cooldown: seconds(env, "MIOS_ROUTER_COOLDOWN_S", "30")?,
            gaming: AtomicBool::new(false),
        })
    }

    /// The lanes to try, in order: the healthy ones, or every one when none is.
    fn candidates(&self, model: &str) -> Vec<&Lane> {
        let route = preference(model, self.gaming.load(Relaxed));
        let named = |name: &&str| self.lanes.iter().rev().find(|lane| lane.name == *name);
        let all: Vec<_> = route.iter().filter_map(named).collect();
        let ready = |lane: &&Lane| lane.healthy.load(Relaxed) && !lane.cooling();
        let healthy: Vec<_> = all.iter().copied().filter(ready).collect();
        if healthy.is_empty() {
            all
        } else {
            healthy
        }
    }

    fn probe(&self) {
        for lane in &self.lanes {
            let reply = ask(lane, "GET", "/models", b"", None, Duration::from_secs(3));
            lane.healthy
                .store(reply.is_ok_and(|(status, _)| status == 200), Relaxed);
        }
    }

    fn health(&self) -> Value {
        let route = |model: &str| json!({"mode": "failover", "lanes": preference(model, false)});
        let routes = LOGICALS.map(|model| (model.to_owned(), route(model)));
        let node = |lane: &Lane| {
            let healthy = lane.healthy.load(Relaxed);
            let row = json!({"healthy": healthy, "cooling": lane.cooling(), "base": lane.base, "model": lane.model});
            (lane.name.clone(), row)
        };
        let nodes: serde_json::Map<_, _> = self.lanes.iter().map(node).collect();
        json!({"ok": true, "routes": serde_json::Map::from_iter(routes), "nodes": nodes})
    }

    fn models(&self) -> Value {
        let context = self.context;
        let rows = LOGICALS.map(|id| {
            json!({"id": id, "object": "model", "owned_by": "mios-router", "max_model_len": context,
                "context_length": context, "max_context_length": context, "context_window": context})
        });
        json!({"object": "list", "data": rows})
    }

    fn serve(&self, caller: &TcpStream, peer: SocketAddr) -> io::Result<()> {
        caller.set_nodelay(true)?;
        caller.set_read_timeout(Some(CALLER_IDLE))?;
        caller.set_write_timeout(Some(LANE_IDLE))?;
        let mut request = match receive(BufReader::new(caller), Left::Length(0)) {
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                return reply(caller, 400, "text/plain; charset=utf-8", "", b"");
            }
            request => request?,
        };
        if request.expects {
            (&*caller).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut body = Vec::new();
        (&mut request)
            .take(REQUEST_MAX + 1)
            .read_to_end(&mut body)?;
        let mut words = request.start.split(' ');
        let method = words.next().unwrap_or_default();
        let path = words.next().unwrap_or_default().split('?').next();
        let ok = |value| (200, "", value);
        let not = |allow| (405, allow, json!({"detail": "Method Not Allowed"}));
        let (status, extra, value) = match (method, path.unwrap_or_default()) {
            _ if body.len() as u64 > REQUEST_MAX => (413, "", json!({"detail": "Too Large"})),
            ("GET", "/health") => ok(self.health()),
            ("GET", "/v1/models") => ok(self.models()),
            ("GET" | "POST", "/gaming") => {
                let text = decode(&body).unwrap_or_default();
                let asked: Value = serde_json::from_str(&text).unwrap_or_default();
                if let Some(on) = asked.get("on").filter(|_| method == "POST") {
                    self.gaming.store(truthy(on), Relaxed);
                }
                let gaming = self.gaming.load(Relaxed);
                ok(json!({"gaming": gaming, "front_door": preference(LOGICALS[0], gaming)}))
            }
            ("POST", "/v1/chat/completions" | "/v1/completions") => {
                let path = path.unwrap_or_default().trim_start_matches("/v1");
                let chunked = !request.start.ends_with(" HTTP/1.0");
                return self.relay(caller, peer, path, &body, chunked);
            }
            (_, "/health" | "/v1/models") => not("allow: GET\r\n"),
            (_, "/gaming") => not("allow: GET, POST\r\n"),
            (_, "/v1/chat/completions" | "/v1/completions") => not("allow: POST\r\n"),
            _ => (404, "", json!({"detail": "Not Found"})),
        };
        answer(caller, status, extra, &value)
    }

    fn relay(
        &self,
        caller: &TcpStream,
        peer: SocketAddr,
        path: &str,
        body: &[u8],
        chunked: bool,
    ) -> io::Result<()> {
        let text = decode(body).unwrap_or_default();
        let rows = members(&text).unwrap_or_default();
        let field = |name: &str| rows.iter().rev().find(|row| row.0 == name).map(|row| row.2);
        let set = |text: &&str| serde_json::from_str::<Value>(text).is_ok_and(|v| truthy(&v));
        let model = field("model")
            .filter(set)
            .unwrap_or(r#""mios-orchestrator""#);
        let model = serde_json::from_str::<String>(model).unwrap_or_else(|_| model.into());
        let stream = field("stream").is_some_and(|text| set(&text));
        log(&format!(
            "router request peer={peer} path={path} stream={stream}"
        ));

        let mut kept = String::from("{");
        for (_, key, value) in rows.iter().filter(|row| row.0 != "model") {
            kept.extend([*key, ":", *value, ","]);
        }
        let mut last = String::new();
        let lanes = self.candidates(&model);
        for lane in &lanes {
            if gone(caller) {
                return Ok(()); // no lane starts work for a caller that has left
            }
            let sent = format!("{kept}\"model\":{}}}", json!(lane.model));
            let mut whole = Vec::new();
            let mut result = ask(lane, "POST", path, sent.as_bytes(), Some(caller), LANE_IDLE);
            if let (Ok((200, from)), false) = (&mut result, stream) {
                match from.take(REPLY_MAX + 1).read_to_end(&mut whole) {
                    Ok(size) if size as u64 > REPLY_MAX => {
                        result = Err(Error::other("reply too large"))
                    }
                    Ok(_) => {}
                    Err(error) => result = Err(error),
                }
            }
            // A caller that left ends the request even when the lane finished or failed at the same moment.
            if gone(caller) {
                log(&format!(
                    "router client disconnected peer={peer} lane={}; upstream canceled",
                    lane.name
                ));
                return Ok(());
            }
            let marks = format!(
                "x-mios-lane: {}\r\nx-mios-model: {}\r\n",
                lane.name, lane.model
            );
            match result {
                Ok((200, from)) if stream => {
                    let ended = copy_stream(caller, &marks, from, chunked).err();
                    let ended = ended.map(|error| format!(": {error}")).unwrap_or_default();
                    log(&format!("router stream closed peer={peer}{ended}"));
                    return Ok(());
                }
                Ok((200, _)) => return reply(caller, 200, "application/json", &marks, &whole),
                Ok((status, _)) => last = format!("{} HTTP {status}", lane.name),
                Err(error) => {
                    log(&format!("model lane {} failed: {error}", lane.name));
                    last = format!("{}: backend unavailable", lane.name);
                }
            }
            *lane.cooled_until() = Instant::now().checked_add(self.cooldown);
        }
        let message = if lanes.is_empty() {
            "no MiOS lanes configured".into()
        } else {
            format!("all lanes for {model} unavailable ({last})")
        };
        let error = json!({"message": message, "type": "service_unavailable"});
        answer(caller, 503, "", &json!({ "error": error }))
    }
}

/// Python's bool() of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(rows) => !rows.is_empty(),
    }
}

/// A JSON body as text: UTF-8 or UTF-16, with or without a byte order mark, as Python's json reads it.
fn decode(body: &[u8]) -> Option<Cow<'_, str>> {
    let wide = |order: fn([u8; 2]) -> u16, body: &[u8]| {
        let (pairs, odd) = body.as_chunks();
        let units: Vec<_> = pairs.iter().map(|pair| order(*pair)).collect();
        let text = String::from_utf16(&units).ok();
        text.filter(|_| odd.is_empty()).map(Cow::from)
    };
    match body {
        [0xFF, 0xFE, rest @ ..] | rest @ [_, 0, ..] => wide(u16::from_le_bytes, rest),
        [0xFE, 0xFF, rest @ ..] | rest @ [0, _, ..] => wide(u16::from_be_bytes, rest),
        [0xEF, 0xBB, 0xBF, rest @ ..] | rest => std::str::from_utf8(rest).ok().map(Cow::from),
    }
}

/// Each member of a JSON object: its decoded key, then key and value as the caller wrote them,
/// so numbers and escapes a parser would refuse or round still reach the lane.
fn members(body: &str) -> Option<Vec<(String, &str, &str)>> {
    fn value<'a>(rest: &mut &'a str) -> Option<&'a str> {
        let text = rest.trim_start();
        let mut values =
            serde_json::Deserializer::from_str(text).into_iter::<serde::de::IgnoredAny>();
        values.next()?.ok()?;
        let (value, tail) = text.split_at(values.byte_offset());
        *rest = tail.trim_start();
        Some(value)
    }
    let mut rest = body.trim().strip_prefix('{')?.trim_start();
    let mut rows = Vec::new();
    if rest == "}" {
        return Some(rows);
    }
    loop {
        let key = value(&mut rest).filter(|key| key.starts_with('"'))?;
        rest = rest.strip_prefix(':')?;
        let text = value(&mut rest)?;
        rows.push((serde_json::from_str(key).unwrap_or_default(), key, text));
        match rest.strip_prefix(',') {
            Some(next) => rest = next,
            None => return (rest == "}").then_some(rows),
        }
    }
}

fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{NAME}: {line}");
}

fn poll(fds: &mut [libc::pollfd], wait: Duration) -> io::Result<bool> {
    // SAFETY: the pointer and length describe one live slice.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as _) } {
        -1 => Err(Error::last_os_error()),
        ready => Ok(ready > 0),
    }
}

fn watch(fd: &impl AsRawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}

fn gone(caller: &TcpStream) -> bool {
    poll(&mut [watch(caller, libc::POLLRDHUP)], Duration::ZERO).unwrap_or(true)
}

/// A lane's socket whose reads fail as soon as the caller hangs up.
struct Wire<'a> {
    lane: TcpStream,
    caller: Option<&'a TcpStream>,
    idle: Duration,
}

impl Read for Wire<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut fds = [watch(&self.lane, libc::POLLIN); 2];
        if let Some(caller) = self.caller {
            fds[1] = watch(caller, libc::POLLRDHUP);
        }
        if !poll(&mut fds, self.idle)? {
            return Err(ErrorKind::TimedOut.into());
        }
        if self.caller.is_some() && fds[1].revents != 0 {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        self.lane.read(buffer)
    }
}

/// What is left of a message body.
enum Left {
    Length(u64),
    Chunk(u64),
    ToClose,
}

struct Message<R> {
    start: String,
    expects: bool,
    left: Left,
    from: R,
}

fn line(from: &mut impl BufRead) -> io::Result<String> {
    let mut text = Vec::new();
    from.take(HEAD_MAX).read_until(b'\n', &mut text)?;
    match text.pop() {
        Some(b'\n') => Ok(String::from_utf8_lossy(&text).trim_end().to_owned()),
        Some(_) if text.len() as u64 + 1 == HEAD_MAX => Err(ErrorKind::InvalidData.into()),
        _ => Err(ErrorKind::UnexpectedEof.into()),
    }
}

/// Read one HTTP/1 head; `unsized_body` is the framing when the head names none.
fn receive<R: BufRead>(mut from: R, unsized_body: Left) -> io::Result<Message<R>> {
    let start = line(&mut from)?;
    if !start.starts_with("HTTP/1.") && !start.contains(" HTTP/1.") {
        return Err(ErrorKind::InvalidData.into());
    }
    let (mut left, mut expects, mut size) = (unsized_body, false, start.len());
    loop {
        let row = line(&mut from)?;
        size += row.len();
        if row.is_empty() {
            return Ok(Message {
                start,
                expects,
                left,
                from,
            });
        }
        let pair = row.split_once(':').filter(|_| size as u64 <= HEAD_MAX);
        let (name, value) = pair.ok_or(ErrorKind::InvalidData)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => left = Left::Chunk(0),
            "transfer-encoding" => return Err(ErrorKind::InvalidData.into()),
            "content-length" if !matches!(left, Left::Chunk(_)) => {
                left = Left::Length(value.parse().map_err(|_| ErrorKind::InvalidData)?);
            }
            "expect" => expects = value.eq_ignore_ascii_case("100-continue"),
            _ => {}
        }
    }
}

impl<R: BufRead> Read for Message<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Left::Chunk(0) = self.left {
            let mut size = line(&mut self.from)?;
            if size.is_empty() {
                size = line(&mut self.from)?; // the line end that closes the previous chunk
            }
            let size = size.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| ErrorKind::InvalidData)?;
            self.left = Left::Chunk(size);
            if size == 0 {
                while !line(&mut self.from)?.is_empty() {}
                self.left = Left::Length(0);
            }
        }
        let left = match &mut self.left {
            Left::ToClose => return self.from.read(buffer),
            Left::Length(0) => return Ok(0),
            Left::Length(left) | Left::Chunk(left) => left,
        };
        let count = (&mut self.from).take(*left).read(buffer)?;
        *left -= count as u64;
        if count == 0 && !buffer.is_empty() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(count)
    }
}

/// Send one request to a lane and read the head of its reply.
fn ask<'a>(
    lane: &Lane,
    method: &str,
    path: &str,
    body: &[u8],
    caller: Option<&'a TcpStream>,
    idle: Duration,
) -> io::Result<(u16, Message<BufReader<Wire<'a>>>)> {
    let rest = lane.base.strip_prefix("http://");
    let rest = rest.ok_or_else(|| Error::other("a lane base must start with http://"))?;
    let (host, prefix) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let addresses = host
        .to_socket_addrs()
        .or_else(|_| (host, 80).to_socket_addrs())?;
    let mut socket = Err(Error::other("the lane host has no address"));
    for address in addresses {
        socket = TcpStream::connect_timeout(&address, Duration::from_secs(5).min(idle));
        if socket.is_ok() {
            break;
        }
    }
    let mut socket = socket?;
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(idle))?;
    let mut sent = format!(
        "{method} {prefix}{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: */*\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    sent.extend_from_slice(body);
    socket.write_all(&sent)?;
    let mut from = BufReader::new(Wire {
        lane: socket,
        caller,
        idle,
    });
    loop {
        let message = receive(from, Left::ToClose)?;
        let status = message
            .start
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok());
        match status.ok_or(ErrorKind::InvalidData)? {
            100..=199 => from = message.from,
            status => return Ok((status, message)),
        }
    }
}

fn reply(
    mut caller: &TcpStream,
    status: u16,
    kind: &str,
    extra: &str,
    body: &[u8],
) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Request Entity Too Large",
        _ => "Service Unavailable",
    };
    let mut sent = format!(
        "HTTP/1.1 {status} {reason}\r\n{extra}content-length: {}\r\ncontent-type: {kind}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    sent.extend_from_slice(body);
    caller.write_all(&sent)
}

fn answer(caller: &TcpStream, status: u16, extra: &str, value: &Value) -> io::Result<()> {
    reply(
        caller,
        status,
        "application/json",
        extra,
        value.to_string().as_bytes(),
    )
}

/// Pass a stream on as it arrives; a lane that breaks off leaves the caller without the final chunk.
/// An HTTP/1.0 caller cannot read chunks: it gets the bare bytes, ended by the close.
fn copy_stream(
    mut caller: &TcpStream,
    marks: &str,
    mut from: impl Read,
    chunked: bool,
) -> io::Result<()> {
    let framing = if chunked {
        "transfer-encoding: chunked\r\n"
    } else {
        ""
    };
    let head =
        format!("content-type: text/event-stream; charset=utf-8\r\n{framing}connection: close");
    caller.write_all(format!("HTTP/1.1 200 OK\r\n{marks}{head}\r\n\r\n").as_bytes())?;
    let mut buffer = vec![0; 16 << 10];
    loop {
        let count = from.read(&mut buffer)?;
        if chunked {
            let mut chunk = format!("{count:x}\r\n").into_bytes();
            chunk.extend_from_slice(&buffer[..count]);
            chunk.extend_from_slice(b"\r\n");
            caller.write_all(&chunk)?;
        } else {
            caller.write_all(&buffer[..count])?;
        }
        if count == 0 {
            return Ok(());
        }
    }
}

fn run() -> Result<i32, String> {
    let env = |name: &str| std::env::var(name).ok();
    let router = Arc::new(Router::new(&env)?);
    let pause = seconds(&env, "MIOS_ROUTER_PROBE_S", "8")?;
    let port = setting(
        &env,
        &["MIOS_PORTS_MODEL_ROUTER", "MIOS_ROUTER_PORT"],
        "8750",
    );
    let bind = setting(
        &env,
        &["MIOS_ROUTER_BIND", "MIOS_NETWORK_LOOPBACK"],
        "127.0.0.1",
    );
    let number: u16 = port
        .trim()
        .parse()
        .map_err(|_| format!("not a port: {port}"))?;
    let failed = |error: Error| format!("cannot listen on {bind}:{number}: {error}");

    // Every thread inherits the mask, so a stop signal is only ever read here.
    let mut stops = std::mem::MaybeUninit::uninit();
    // SAFETY: sigemptyset initialises the set before the other calls read it.
    let stop = unsafe {
        libc::sigemptyset(stops.as_mut_ptr());
        libc::sigaddset(stops.as_mut_ptr(), libc::SIGTERM);
        libc::sigaddset(stops.as_mut_ptr(), libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, stops.as_ptr(), std::ptr::null_mut());
        libc::signalfd(-1, stops.as_ptr(), libc::SFD_CLOEXEC)
    };

    router.probe();
    let listener = TcpListener::bind((bind.as_str(), number)).map_err(failed)?;
    listener.set_nonblocking(true).map_err(failed)?;
    let prober = router.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(pause);
        prober.probe();
    });
    std::thread::scope(|calls| -> io::Result<()> {
        loop {
            let mut fds = [watch(&listener, libc::POLLIN), watch(&stop, libc::POLLIN)];
            poll(&mut fds, Duration::from_secs(3600))?;
            if fds[1].revents != 0 {
                break;
            }
            match listener.accept() {
                Ok((caller, peer)) => {
                    let router = &router;
                    let call = move || {
                        let _ = router.serve(&caller, peer);
                    };
                    let _ = std::thread::Builder::new().spawn_scoped(calls, call);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => {
                    log(&format!("accept failed: {error}"));
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        drop(listener);
        // Requests under way finish when the scope ends; a second signal ends the process at once.
        // SAFETY: signalfd_siginfo is plain data, the length is its size, and the set is initialised.
        unsafe {
            let mut taken: libc::signalfd_siginfo = std::mem::zeroed();
            libc::read(stop, (&raw mut taken).cast(), size_of_val(&taken));
            libc::pthread_sigmask(libc::SIG_UNBLOCK, stops.as_ptr(), std::ptr::null_mut());
        }
        Ok(())
    })
    .map_err(|error| error.to_string())?;
    Ok(0)
}

fn main(_args: &[String]) -> i32 {
    run().unwrap_or_else(|error| {
        log(&error);
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(set: &[(&str, &str)]) -> Result<Router, String> {
        Router::new(&|name: &str| {
            let row = set.iter().find(|row| row.0 == name);
            row.map(|row| row.1.to_owned())
        })
    }

    fn router_to(lanes: &[(&str, u16)]) -> Router {
        let row = |(name, port): &(&str, u16)| json!({"name": name, "base": format!("http://127.0.0.1:{port}/v1"), "model": format!("m-{name}")});
        let rows = Value::from_iter(lanes.iter().map(row)).to_string();
        with(&[("MIOS_ROUTER_DEPLOYMENTS", rows.as_str())]).unwrap()
    }

    fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// A caller that has sent `request`, and the router's end of its connection.
    fn caller(request: &str) -> (TcpStream, TcpStream, SocketAddr) {
        let (front, port) = listen();
        let mut caller = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (served, peer) = front.accept().unwrap();
        caller.write_all(request.as_bytes()).unwrap();
        (caller, served, peer)
    }

    /// Send `request` through the router and return its raw reply.
    fn call(router: &Router, request: &str) -> String {
        let (mut caller, served, peer) = caller(request);
        let _ = router.serve(&served, peer);
        drop(served);
        let mut text = String::new();
        caller.read_to_string(&mut text).unwrap();
        text
    }

    fn post(body: &str) -> String {
        let size = body.len();
        format!("POST /v1/chat/completions HTTP/1.1\r\nContent-Length: {size}\r\n\r\n{body}")
    }

    /// A lane that answers one request per reply and returns the bodies it was sent.
    fn lane(replies: Vec<&'static str>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let (listener, port) = listen();
        let answer = move |reply: &str| {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = receive(BufReader::new(&socket), Left::Length(0)).unwrap();
            assert_eq!(request.start, "POST /v1/chat/completions HTTP/1.1");
            let mut body = String::new();
            request.read_to_string(&mut body).unwrap();
            socket.write_all(reply.as_bytes()).unwrap();
            body
        };
        let seen = move || replies.into_iter().map(answer).collect();
        (port, std::thread::spawn(seen))
    }

    #[test]
    fn each_request_goes_to_the_first_lane_that_answers() {
        const STREAM: &str = r#"{"stream":true}"#;
        const FAILED: &str = "HTTP/1.1 500 no\r\nContent-Length: 0\r\n\r\n";
        let ok = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"i\r\n5\r\nd\":1}\r\n0\r\n\r\n";
        let cut = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\ndata: 0\n\r\n";
        let bare = "HTTP/1.1 200 OK\r\n\r\nok";
        let framed = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";
        let whole = "content-length: 8\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"id\":1}";
        let events = |framing: &str, body: &str| {
            format!("content-type: text/event-stream; charset=utf-8\r\n{framing}connection: close\r\n\r\n{body}")
        };
        let chunked = "transfer-encoding: chunked\r\n";
        let odd = r#"{"model": "mios-heavy", "seed": 18446744073709551616, "s": "\ud83d", "n": {"model": 1}}"#;
        let (cut_short, stream) = (post(STREAM), post(r#"{"stream":1}"#));
        let old = stream.replacen("HTTP/1.1", "HTTP/1.0", 1);
        // Request, the lane's reply, the caller's reply after the lane's marks.
        let rows = [
            (post(odd), ok, whole.to_owned()),
            (post("[1]"), ok, whole.to_owned()),
            // A stream the lane breaks off has no final chunk.
            (cut_short, cut, events(chunked, "8\r\ndata: 0\n\r\n")),
            (stream, bare, events(chunked, "2\r\nok\r\n0\r\n\r\n")),
            // An HTTP/1.0 caller cannot read chunks.
            (old, framed, events("", "ok")),
        ];
        let sent = [
            r#"{"seed":18446744073709551616,"s":"\ud83d","n":{"model": 1},"model":"m-igpu"}"#,
            r#"{"model":"m-igpu"}"#,
            r#"{"stream":true,"model":"m-igpu"}"#,
            r#"{"stream":1,"model":"m-igpu"}"#,
            r#"{"stream":1,"model":"m-igpu"}"#,
        ];
        let (light, light_saw) = lane(vec![FAILED]);
        let (igpu, igpu_saw) = lane(rows.iter().map(|row| row.1).collect());
        let router = router_to(&[("light", light), ("igpu", igpu)]);
        for lane in &router.lanes {
            lane.healthy.store(true, Relaxed);
        }
        for (request, reply, want) in &rows {
            let marks = "HTTP/1.1 200 OK\r\nx-mios-lane: igpu\r\nx-mios-model: m-igpu\r\n";
            let text = call(&router, request);
            assert_eq!(text, format!("{marks}{want}"), "{request} {reply}");
        }
        assert!(router.lanes[0].cooling() && !router.lanes[1].cooling());
        assert_eq!(light_saw.join().unwrap().len(), 1);
        assert_eq!(igpu_saw.join().unwrap(), sent);

        // A caller that hangs up closes the lane, and no other lane is tried.
        let timed_out = |error: Error| error.kind() == ErrorKind::WouldBlock;
        // What the caller asks, and what the lane has sent before and sends just after the hang-up.
        for (body, before, after) in [
            ("{}", "", ""),
            ("{}", "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{", ""),
            ("{}", "", FAILED),
            (STREAM, "", ""),
            (STREAM, "HTTP/1.1 200 OK\r\n\r\n", ""),
            (STREAM, "HTTP/1.1 200 OK\r\n\r\ndata: 0\n", ""),
        ] {
            let label = format!("{body}, before {before:?}, after {after:?}");
            let ((light, light_port), (igpu, igpu_port)) = (listen(), listen());
            igpu.set_nonblocking(true).unwrap();
            let router = router_to(&[("light", light_port), ("igpu", igpu_port)]);
            let (mut caller, served, peer) = caller(&post(body));
            std::thread::scope(|threads| {
                let serving = threads.spawn(|| router.serve(&served, peer));
                let (mut upstream, _) = light.accept().unwrap();
                upstream.write_all(before.as_bytes()).unwrap();
                if body == STREAM && !before.is_empty() {
                    assert!(caller.read(&mut [0; 512]).unwrap() > 0, "{label}");
                } else if !before.is_empty() {
                    // Nothing reaches the caller yet, so give the router time to read the part.
                    std::thread::sleep(Duration::from_millis(100));
                }
                drop(caller);
                // On a busy machine the hang-up arrives a little later.
                while !gone(&served) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let _ = upstream.write_all(after.as_bytes());
                let wait = Some(Duration::from_secs(5));
                upstream.set_read_timeout(wait).unwrap();
                let closed = upstream.read_to_end(&mut Vec::new());
                assert!(!closed.is_err_and(timed_out), "{label}");
                serving.join().unwrap().unwrap();
            });
            assert!(igpu.accept().is_err(), "{label}");
            assert!(!router.lanes[0].cooling(), "{label}");
        }

        // A caller that has already left starts no lane.
        let (light, port) = listen();
        light.set_nonblocking(true).unwrap();
        let router = router_to(&[("light", port)]);
        let (caller, served, peer) = caller(&post("{}"));
        drop(caller);
        router.serve(&served, peer).unwrap();
        assert!(light.accept().is_err() && !router.lanes[0].cooling());

        let closed = listen().1;
        let router = router_to(&[("light", closed), ("cpu", closed)]);
        let failed = |last: &str| {
            format!(
                r#"{{"error":{{"message":"all lanes for mios-orchestrator unavailable ({last}: backend unavailable)","type":"service_unavailable"}}}}"#
            )
        };
        let gaming = json!({"gaming": true, "front_door": ["cpu", "igpu", "light"]}).to_string();
        let on = "POST /gaming HTTP/1.1\r\nContent-Length: 8\r\n\r\n{\"on\":1}";
        let refused = "405 Method Not Allowed\r\nallow: GET, POST\r\n";
        let detail = r#"{"detail":"Method Not Allowed"}"#;
        for (request, head, tail) in [
            (&*post("{nope"), "503 ", failed("cpu")),
            (on, "200 ", gaming),
            (&post(""), "503 ", failed("light")),
            ("PUT /gaming HTTP/1.1\r\n\r\n", refused, detail.into()),
            ("garbage\r\n\r\n", "400 ", "\r\n\r\n".into()),
        ] {
            let text = call(&router, request);
            let head = format!("HTTP/1.1 {head}");
            let as_wanted = text.starts_with(&head) && text.ends_with(&tail);
            assert!(as_wanted, "{request}: {text}");
        }
    }

    #[test]
    fn settings_default_to_the_vendor_file_and_bodies_come_in_any_unicode_encoding() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let vendor: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let router = Router::new(&|_| None).unwrap();
        assert_eq!(
            vendor["routing"]["router_ctx"].as_integer(),
            Some(router.context as i64)
        );
        for (lane, (name, host, key)) in router.lanes.iter().zip([
            ("cpu", "localhost", "cpu_node"),
            ("light", "localhost", "llm_light"),
            ("igpu", "127.0.0.1", "llm_igpu"),
            ("heavy", "localhost", "llm_heavy"),
        ]) {
            let base = format!("http://{host}:{}/v1", vendor["ports"][key]);
            assert_eq!((&*lane.name, &lane.base), (name, &base));
        }
        let vendor_context = router.context;
        let exported = mios_resolver::emit::build_exports_map(&vendor, 0);
        for name in ["MIOS_ROUTING_ROUTER_CTX", "MIOS_ROUTER_CTX"] {
            let shipped = vendor_context.to_string();
            assert_eq!(exported.get(name), Some(&shipped), "{name}");
        }
        for (canonical, old, want) in [
            (Some("65536"), "8192", 65536),
            (Some(""), "32768", 32768),
            (None, "32768", 32768),
            (Some(""), "", vendor_context),
            (Some("0"), "", vendor_context),
            (Some("-5"), "", vendor_context),
            (Some("many"), "", vendor_context),
            (Some("1.5"), "", vendor_context),
            (Some(" "), "", vendor_context),
        ] {
            let mut set = vec![("MIOS_ROUTER_CTX", old)];
            set.extend(canonical.map(|value| ("MIOS_ROUTING_ROUTER_CTX", value)));
            let context = with(&set).unwrap().context;
            assert_eq!(context, want, "{canonical:?} {old:?}");
        }
        let cooldown = with(&[("MIOS_ROUTER_COOLDOWN_S", "0")]).unwrap().cooldown;
        assert_eq!(cooldown, Duration::ZERO);
        assert_eq!(
            with(&[("MIOS_ROUTER_DEPLOYMENTS", r#"[{"name":"x"}]"#)]).err(),
            Some("MIOS_ROUTER_DEPLOYMENTS needs a list of {name, base, model}".into())
        );

        let text = "{\"a\":\"\u{e9}\u{1f600}\"}";
        let wide = |mark: &[u8], order: fn(u16) -> [u8; 2]| {
            let units = text.encode_utf16().flat_map(order);
            mark.iter().copied().chain(units).collect::<Vec<u8>>()
        };
        let (le, be) = (u16::to_le_bytes, u16::to_be_bytes);
        for (label, body, want) in [
            ("UTF-8", text.into(), Some(text)),
            (
                "UTF-8, marked",
                format!("\u{feff}{text}").into(),
                Some(text),
            ),
            ("UTF-16LE", wide(b"", le), Some(text)),
            ("UTF-16LE, marked", wide(b"\xFF\xFE", le), Some(text)),
            ("UTF-16BE", wide(b"", be), Some(text)),
            ("UTF-16BE, marked", wide(b"\xFE\xFF", be), Some(text)),
            ("half a UTF-16 unit", b"{\0}".to_vec(), None),
            ("broken UTF-8", b"\"\xff\"".to_vec(), None),
            ("empty", Vec::new(), Some("")),
        ] {
            assert_eq!(decode(&body).as_deref(), want, "{label}");
        }
    }
}
