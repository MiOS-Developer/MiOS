// AI-hint: The signed-in way from the tailnet to this machine's MCP servers: it asks the Portal about every request, then relays it to the server its path names.
// AI-related: usr/lib/systemd/system/mios-mcp-gateway.service, usr/libexec/mios/mios-tailscale-sync, src/mios-rs/mios-runtime/src/shared/mios_callers.rs, usr/libexec/mios/test_mios_mcp_gateway.py
use crate::shared::mios_callers::{Seal, ANSWER, RECHECK, WITHOUT};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    io::{self, BufRead, BufReader, Error, ErrorKind, Read, Write},
    net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs},
    os::fd::AsRawFd,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-mcp-gateway", main)];

const NAME: &str = "mios-mcp-gateway";
const DOC: &str = "\
https://ai.<tailnet>/mcp, behind the Portal's sign-in.

`tailscale serve` forwards the shared name to this loopback service. Every request needs a bearer token that the Portal
made for exactly this address. A request without one gets the 401 from which an MCP client starts the sign-in. None of
a caller's identity headers reach the MCP servers.

The argument is the settings file that mios-tailscale-sync writes. Without that file everything is refused.";

/// RFC 9728: where an MCP client learns who signs people in.
const METADATA: &str = "/.well-known/oauth-protected-resource";
/// The Portal's answer, the connection to an MCP server, and the next piece of a request.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long open requests may still take after a stop signal.
const GRACE: Duration = Duration::from_secs(5);
/// The MCP SDK's own limit for a request, so MiOS-MCP takes no more either.
const BODY_MAX: usize = 4 << 20;
const HEAD_MAX: u64 = 64 << 10;
const AGENTS: &str = "/mcp/agents";
const SESSION: &str = "mcp-session-id";
const REQUEST_HEADERS: [&str; 3] = ["accept", "content-type", "last-event-id"];
const ANSWER_HEADERS: [&str; 3] = ["allow", "cache-control", "content-type"];

type Headers = Vec<(String, String)>;

struct Gateway {
    settings: String,
    seal: Seal,
}

/// Who the Portal says this is, for this address, and whether that is an administrator.
/// Err(401) when it refuses, Err(503) when it gives no usable answer.
pub fn person(
    settings: &Value,
    authorization: &str,
    path: &str,
    patience: Duration,
) -> Result<(String, bool), u16> {
    let text = |key: &str| settings[key].as_str().unwrap_or_default();
    let url = format!(
        "{}/portal/session?host={}{path}",
        text("portal"),
        text("host")
    );
    let token = [("authorization".into(), authorization.into())];
    let ask = || -> io::Result<(u16, Value)> {
        let until = Some(Instant::now() + patience);
        let (status, answer) = send("GET", &url, &token, b"", until, None)?;
        let mut body = Vec::new();
        answer.take(1 << 20).read_to_end(&mut body)?;
        Ok((status, serde_json::from_slice(&body)?))
    };
    match ask().map_err(|_| 503u16)? {
        (200, body) if body["signed_in"] == true => match body["user"].as_str() {
            Some(user) if !user.is_empty() => Ok((user.into(), body["admin"] == true)),
            _ => Err(503),
        },
        (401, _) => Err(401),
        _ => Err(503),
    }
}

fn remote_ok(settings: &Value, user: &str, path: &str) -> bool {
    let remote = &settings["remote"];
    let named = |users: &Vec<Value>| users.iter().any(|name| name == user);
    path != AGENTS || (remote["enabled"] == true && remote["users"].as_array().is_some_and(named))
}

/// Asks again and again, while a request is open, whether its person may still use this address.
struct Watch {
    gateway: Arc<Gateway>,
    authorization: String,
    user: String,
    path: String,
    due: Cell<Instant>,
}

impl Watch {
    fn still(&self) -> bool {
        let settings = self.gateway.settings(); // the sync says whether this machine still has the name
        let yes = settings["hosted"] == true
            && remote_ok(&settings, &self.user, &self.path)
            && person(&settings, &self.authorization, &self.path, ANSWER)
                .is_ok_and(|(user, admin)| admin && user == self.user);
        self.due.set(Instant::now() + RECHECK);
        yes
    }
}

/// A non-blocking socket whose reads and writes wait, and fail with TimedOut at `until`, with PermissionDenied when the
/// watch says no, and with ConnectionAborted when `caller` hangs up.
struct Wire {
    socket: Rc<TcpStream>,
    caller: Option<Rc<TcpStream>>,
    until: Option<Instant>,
    watch: Option<Rc<Watch>>,
}

impl Wire {
    fn new(socket: Rc<TcpStream>, until: Option<Instant>) -> Wire {
        Wire {
            socket,
            caller: None,
            until,
            watch: None,
        }
    }

    /// Only a deadline from now on.
    fn unwatched(&mut self, patience: Duration) {
        *self = Wire::new(self.socket.clone(), Some(Instant::now() + patience));
    }

    fn ready(&self, events: libc::c_short) -> io::Result<()> {
        loop {
            if let Some(watch) = &self.watch {
                if Instant::now() >= watch.due.get() && !watch.still() {
                    return Err(ErrorKind::PermissionDenied.into());
                }
            }
            let now = Instant::now();
            if self.until.is_some_and(|until| now >= until) {
                return Err(ErrorKind::TimedOut.into());
            }
            let due = self.watch.as_ref().map(|watch| watch.due.get());
            let next = self.until.into_iter().chain(due).min();
            let wait = next.map(|next| next.saturating_duration_since(now));
            let caller = self.caller.as_ref().map_or(-1, |caller| caller.as_raw_fd());
            let mut fds = [
                pollfd(self.socket.as_raw_fd(), events),
                pollfd(caller, libc::POLLRDHUP), // poll skips -1
            ];
            if !poll(&mut fds, wait)? {
                continue;
            }
            if fds[1].revents != 0 {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            return Ok(());
        }
    }

    fn attempt(
        &self,
        events: libc::c_short,
        mut act: impl FnMut(&TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            self.ready(events)?;
            match act(&self.socket) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                done => return done,
            }
        }
    }
}

impl Read for Wire {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.attempt(libc::POLLIN, |mut socket| socket.read(buffer))
    }
}

impl Write for Wire {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.attempt(libc::POLLOUT, |mut socket| socket.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn pollfd(fd: i32, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

/// Whether something happened before `wait` was over.
fn poll(fds: &mut [libc::pollfd], wait: Option<Duration>) -> io::Result<bool> {
    let wait = wait.map_or(-1, |wait| {
        wait.as_millis().saturating_add(1).min(3_600_000) as i32
    });
    // SAFETY: the pointer and length describe one live slice.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait) } {
        -1 => match Error::last_os_error() {
            error if error.kind() == ErrorKind::Interrupted => Ok(false),
            error => Err(error),
        },
        ready => Ok(ready > 0),
    }
}

/// What is left of a message body.
enum Left {
    Length(u64),
    Chunk(u64),
    /// The line end that closes a chunk.
    ChunkEnd,
    ToClose,
}

/// An HTTP/1 message whose head has been read; reading it gives the body.
struct Message {
    start: String,
    headers: Headers,
    left: Left,
    from: BufReader<Wire>,
}

fn line(from: &mut impl BufRead) -> io::Result<String> {
    let mut text = Vec::new();
    from.take(HEAD_MAX).read_until(b'\n', &mut text)?;
    match text.pop() {
        Some(b'\n') => {
            text.pop_if(|last| *last == b'\r');
            Ok(String::from_utf8_lossy(&text).into_owned())
        }
        Some(_) if text.len() as u64 + 1 == HEAD_MAX => Err(ErrorKind::InvalidData.into()),
        _ => Err(ErrorKind::UnexpectedEof.into()),
    }
}

/// An HTTP token: a method or a header name.
fn token(text: &str) -> bool {
    let named = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    !text.is_empty() && text.bytes().all(named)
}

/// A size in digits alone: `from_str_radix` would also take a sign.
fn size_of(text: &str, radix: u32) -> io::Result<u64> {
    let digits = text.chars().all(|c| c.is_digit(radix));
    let size = u64::from_str_radix(text, radix).ok().filter(|_| digits);
    size.ok_or(ErrorKind::InvalidData.into())
}

/// `left` is the framing when the head names none.
fn receive(mut from: BufReader<Wire>, mut left: Left) -> io::Result<Message> {
    let start = line(&mut from)?;
    let (mut headers, mut size) = (Headers::new(), start.len());
    loop {
        let row = line(&mut from)?;
        if row.is_empty() {
            break;
        }
        size += row.len();
        let (name, value) = row.split_once(':').ok_or(ErrorKind::InvalidData)?;
        let bad = |c: char| c.is_ascii_control() && c != '\t';
        if !token(name) || value.contains(bad) || size as u64 > HEAD_MAX {
            return Err(ErrorKind::InvalidData.into());
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut length = None;
    for (name, value) in &headers {
        match name.as_str() {
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => left = Left::Chunk(0),
            "transfer-encoding" => return Err(ErrorKind::InvalidData.into()),
            "content-length" => {
                let size = size_of(value, 10)?;
                if length.replace(size).is_some_and(|other| other != size) {
                    return Err(ErrorKind::InvalidData.into());
                }
                if !matches!(left, Left::Chunk(_)) {
                    left = Left::Length(size);
                }
            }
            _ => {}
        }
    }
    Ok(Message {
        start,
        headers,
        left,
        from,
    })
}

impl Message {
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.headers.iter().filter(move |row| row.0 == name);
        named.map(|row| row.1.as_str())
    }

    /// The headers MCP itself uses: the known ones and every mcp-* one (session, protocol version).
    fn mcp_headers(&self, known: &[&str]) -> Headers {
        let mut kept = Headers::new();
        for (name, value) in &self.headers {
            if known.contains(&name.as_str()) || name.starts_with("mcp-") {
                kept.retain(|row| row.0 != *name);
                kept.push((name.clone(), value.clone()));
            }
        }
        kept
    }
}

impl Read for Message {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Left::ChunkEnd = self.left {
            if !line(&mut self.from)?.is_empty() {
                return Err(ErrorKind::InvalidData.into());
            }
            self.left = Left::Chunk(0);
        }
        if let Left::Chunk(0) = self.left {
            let size = line(&mut self.from)?;
            let size = size.split(';').next().unwrap_or_default().trim();
            let size = size_of(size, 16)?;
            self.left = Left::Chunk(size);
            if size == 0 {
                while !line(&mut self.from)?.is_empty() {}
                self.left = Left::Length(0);
            }
        }
        let left = match &mut self.left {
            Left::ToClose => return self.from.read(buffer),
            Left::Length(0) | Left::ChunkEnd => return Ok(0),
            Left::Length(left) | Left::Chunk(left) => left,
        };
        let count = (&mut self.from).take(*left).read(buffer)?;
        *left -= count as u64;
        if count == 0 && !buffer.is_empty() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if let Left::Chunk(0) = self.left {
            self.left = Left::ChunkEnd;
        }
        Ok(count)
    }
}

/// Send one request and read the head of its answer. No proxy, no redirect, no cookie, and no header of its own that says
/// more than the framing.
fn send(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    until: Option<Instant>,
    watch: Option<Rc<Watch>>,
) -> io::Result<(u16, Message)> {
    let rest = url.strip_prefix("http://");
    let rest = rest.ok_or_else(|| Error::other("not an http address"))?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = if path.is_empty() { "/" } else { path };
    let patience = until.map_or(PATIENCE, |until| {
        until.saturating_duration_since(Instant::now())
    });
    let mut socket = Err(Error::other("the host has no address"));
    for address in host.to_socket_addrs()? {
        socket = TcpStream::connect_timeout(&address, patience);
        if socket.is_ok() {
            break;
        }
    }
    let socket = socket?;
    socket.set_nodelay(true)?;
    socket.set_nonblocking(true)?;
    let mut wire = Wire::new(Rc::new(socket), until);
    wire.watch = watch;
    let mut sent = format!("{method} {path} HTTP/1.1\r\nhost: {host}\r\n");
    for (name, value) in headers {
        sent.extend([name, ": ", value, "\r\n"]);
    }
    if !body.is_empty() || ["POST", "PUT", "PATCH"].contains(&method) {
        sent.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    sent.push_str("\r\n");
    wire.write_all(sent.as_bytes())?;
    wire.write_all(body)?;
    let mut from = BufReader::new(wire);
    loop {
        let mut message = receive(from, Left::ToClose)?;
        let status = message.start.split(' ').nth(1);
        let status = status.and_then(|code| code.parse().ok());
        let status: u16 = status.ok_or(ErrorKind::InvalidData)?;
        if (100..200).contains(&status) {
            from = message.from;
            continue;
        }
        if method == "HEAD" || bodiless(status) {
            message.left = Left::Length(0);
        }
        return Ok((status, message));
    }
}

fn bodiless(status: u16) -> bool {
    matches!(status, 204 | 304)
}

/// The way back to the caller.
struct Back {
    wire: Wire,
    head_only: bool,
    chunked: bool,
}

impl Back {
    fn head(&mut self, status: u16, headers: &[(String, String)]) -> io::Result<()> {
        let code = ureq::http::StatusCode::from_u16(status).ok();
        let reason = code.and_then(|code| code.canonical_reason());
        let now = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
        let reason = reason.unwrap_or_default();
        let mut head =
            format!("HTTP/1.1 {status} {reason}\r\ndate: {now}\r\nconnection: close\r\n");
        for (name, value) in headers {
            head.extend([name, ": ", value, "\r\n"]);
        }
        head.push_str("\r\n");
        self.wire.write_all(head.as_bytes())
    }

    fn json(&mut self, status: u16, value: &Value, extra: &[(&str, String)]) -> io::Result<()> {
        let body = value.to_string();
        let mut headers = vec![
            ("content-type".into(), "application/json".into()),
            ("content-length".into(), body.len().to_string()),
        ];
        headers.extend(
            extra
                .iter()
                .map(|(name, value)| ((*name).into(), value.clone())),
        );
        self.head(status, &headers)?;
        if self.head_only {
            return Ok(());
        }
        self.wire.write_all(body.as_bytes())
    }

    fn error(&mut self, status: u16, error: &str) -> io::Result<()> {
        self.json(status, &json!({ "error": error }), &[])
    }

    fn rpc_error(&mut self, status: u16, message: &str) -> io::Result<()> {
        let error = json!({"code": -32001, "message": message});
        self.json(
            status,
            &json!({"jsonrpc": "2.0", "id": null, "error": error}),
            &[],
        )
    }

    /// An empty piece ends the answer.
    fn piece(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !self.chunked {
            return self.wire.write_all(bytes);
        }
        let mut chunk = format!("{:x}\r\n", bytes.len()).into_bytes();
        chunk.extend_from_slice(bytes);
        chunk.extend_from_slice(b"\r\n");
        self.wire.write_all(&chunk)
    }

    /// Pass an answer on as it arrives.
    fn relay(&mut self, from: &mut Message) -> io::Result<()> {
        let mut buffer = vec![0; 16 << 10];
        loop {
            match from.read(&mut buffer)? {
                0 => return Ok(()),
                count => self.piece(&buffer[..count])?,
            }
        }
    }
}

/// The whole body, or one byte too many of it. Each piece has its own time to come.
fn read_body(request: &mut Message, back: &mut Back) -> io::Result<Vec<u8>> {
    if request
        .all("expect")
        .any(|value| value.eq_ignore_ascii_case("100-continue"))
    {
        back.wire.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let (mut body, mut buffer) = (Vec::new(), vec![0; 64 << 10]);
    while body.len() <= BODY_MAX {
        request.from.get_mut().until = Some(Instant::now() + PATIENCE);
        match request.read(&mut buffer)? {
            0 => break,
            count => body.extend_from_slice(&buffer[..count]),
        }
    }
    Ok(body)
}

/// Tell an MCP server to stop the call it works on. (Clients without a session cancel by closing the stream.)
fn cancel(url: &str, headers: &[(String, String)], body: &[u8]) {
    let call: Value = serde_json::from_slice(body).unwrap_or_default();
    let session = headers.iter().any(|row| row.0 == SESSION);
    if let Some(id) = call.get("id").filter(|_| session) {
        let params = json!({"requestId": id, "reason": "the person may no longer use this"});
        let note = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": params});
        let (note, until) = (note.to_string(), Some(Instant::now() + PATIENCE));
        let _ = send("POST", url, headers, note.as_bytes(), until, None);
    }
}

impl Gateway {
    /// Null, which refuses everything, when there is no usable file.
    fn settings(&self) -> Value {
        let text = std::fs::read(&self.settings).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    fn serve(self: &Arc<Self>, caller: TcpStream) -> io::Result<()> {
        caller.set_nodelay(true)?;
        caller.set_nonblocking(true)?;
        let caller = Rc::new(caller);
        let mut back = Back {
            wire: Wire::new(caller.clone(), None),
            head_only: false,
            chunked: true,
        };
        let wire = Wire::new(caller.clone(), Some(Instant::now() + PATIENCE));
        let mut request = match receive(BufReader::new(wire), Left::Length(0)) {
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                back.wire.unwatched(ANSWER);
                return back.error(400, "Invalid HTTP request received.");
            }
            request => request?,
        };
        let done = self.answer(&mut back, &mut request);
        // Closing with unread input would reset the connection, and the caller could lose the answer.
        caller.shutdown(Shutdown::Write)?;
        request.from.get_mut().unwatched(RECHECK);
        let _ = io::copy(&mut request.from, &mut io::sink());
        done
    }

    fn answer(self: &Arc<Self>, back: &mut Back, request: &mut Message) -> io::Result<()> {
        let start = request.start.clone();
        let mut words = start.split(' ');
        let (method, target) = (words.next(), words.next());
        let method = method.filter(|method| token(method));
        let version = words
            .next()
            .filter(|version| ["HTTP/1.0", "HTTP/1.1"].contains(version) && words.next().is_none());
        let (Some(method), Some(target), Some(version)) = (method, target, version) else {
            return back.error(400, "Invalid HTTP request received.");
        };
        back.head_only = method == "HEAD";
        back.chunked = version != "HTTP/1.0";
        let settings = self.settings();
        let text = |key: &str| settings[key].as_str().unwrap_or_default();
        let backend = |path: &str| settings["backends"][path].as_str();
        let host = text("host");
        let path = target.split('?').next().unwrap_or_default();
        let path = path.trim_end_matches('/');
        let resource = path.strip_suffix(METADATA);
        let metadata = resource.filter(|path| method == "GET" && backend(path).is_some());
        let sign_in = |back: &mut Back, refused: &str| {
            let of = resource.unwrap_or(path);
            let of = if backend(of).is_some() { of } else { "/mcp" };
            let login = match host {
                "" => String::new(),
                host => format!(r#" resource_metadata="https://{host}{of}{METADATA}""#),
            };
            let body = json!({"error": "sign in to the MiOS Portal first", "sign_in": settings["sign_in"].as_str().unwrap_or_default()});
            let ask = ("www-authenticate", format!("Bearer{login}{refused}"));
            back.json(401, &body, &[ask, ("cache-control", "no-store".into())])
        };

        let tokens: Vec<_> = request.all("authorization").collect();
        let bearer = |value: &&str| {
            let scheme = value.get(..7);
            scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer "))
        };
        let token = match tokens[..] {
            [token] => Some(token).filter(bearer),
            _ => None,
        };
        if token.is_none() && metadata.is_none() {
            return sign_in(back, "");
        }
        let own = |name: &str, scheme: &str| {
            let name = name.to_lowercase();
            let name = name.strip_prefix(scheme).unwrap_or_default();
            !host.is_empty() && name.strip_suffix(":443").unwrap_or(name) == host
        };
        let hosts: Vec<_> = request.all("host").collect();
        let right = matches!(hosts[..], [name] if own(name, ""));
        if settings["hosted"] != true || !right {
            return back.error(421, "this is not the name of this service");
        }
        if !request.all("origin").all(|name| own(name, "https://")) {
            return back.error(403, "this page may not use this service");
        }
        if let Some(resource) = metadata {
            let about = json!({"resource": format!("https://{host}{resource}"),
                "authorization_servers": [text("sign_in")], "bearer_methods_supported": ["header"]});
            return back.json(200, &about, &[]);
        }
        let (Some(url), Some(token)) = (backend(path), token) else {
            return back.error(404, "not found");
        };
        let user = match person(&settings, token, path, PATIENCE) {
            Err(401) => return sign_in(back, r#", error="invalid_token""#),
            Err(status) => {
                let why = "the MiOS Portal does not answer, so nobody can be signed in";
                return back.rpc_error(status, why);
            }
            // Every tool here runs with the operator's rights.
            Ok((_, false)) => {
                let why = "only an administrator of this machine may use its tools";
                return back.rpc_error(403, why);
            }
            Ok((user, true)) => user,
        };
        if !remote_ok(&settings, &user, path) {
            return back.rpc_error(403, "remote lane control is not permitted");
        }
        let watch = Watch {
            gateway: self.clone(),
            authorization: token.into(),
            user,
            path: path.into(),
            due: Cell::new(Instant::now() + RECHECK),
        };
        self.forward(back, request, method, url, Rc::new(watch))
    }

    fn forward(
        &self,
        back: &mut Back,
        request: &mut Message,
        method: &str,
        url: &str,
        watch: Rc<Watch>,
    ) -> io::Result<()> {
        let whose = [watch.user.as_str(), &watch.path];
        // A program allowed to use the tools has no say over the desktop: that is another service, with its own token.
        let mut headers = request.mcp_headers(&REQUEST_HEADERS);
        headers.push((WITHOUT.into(), "desktop".into()));
        if watch.path == AGENTS {
            headers.push(("authorization".into(), watch.authorization.clone()));
        }
        if let Some(session) = headers.iter_mut().find(|row| row.0 == SESSION) {
            match self.seal.open(&session.1, &whose) {
                Some(open) => session.1 = open,
                // 404 tells an MCP client to start a new session.
                None => return back.rpc_error(404, "Session not found: start a new one"),
            }
        }

        request.from.get_mut().watch = Some(watch.clone());
        let body = match read_body(request, back).map_err(|error| (error.kind(), error)) {
            Ok(body) if body.len() > BODY_MAX => {
                return back.rpc_error(413, "this request is too long")
            }
            // The upload took its time, so ask once more.
            Ok(body) if watch.still() => body,
            Ok(_) | Err((ErrorKind::PermissionDenied, _)) => {
                return back.rpc_error(401, "signed out")
            }
            Err((ErrorKind::TimedOut, _)) => {
                return back.rpc_error(408, "the rest of this request did not come")
            }
            Err((ErrorKind::InvalidData, _)) => {
                return back.error(400, "Invalid HTTP request received.")
            }
            Err((_, error)) => return Err(error),
        };
        let sent = send(method, url, &headers, &body, None, Some(watch.clone()));
        let (status, mut upstream) = match sent {
            Ok(answer) => answer,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                let done = back.rpc_error(401, "signed out");
                cancel(url, &headers, &body);
                return done;
            }
            Err(_) => return back.rpc_error(503, "this MCP server is not running on this machine"),
        };
        let mut kept = upstream.mcp_headers(&ANSWER_HEADERS);
        if let Some(session) = kept.iter_mut().find(|row| row.0 == SESSION) {
            session.1 = self.seal.close(&session.1, &whose);
        }
        if back.head_only || bodiless(status) {
            back.chunked = false;
        } else if back.chunked {
            kept.push(("transfer-encoding".into(), "chunked".into()));
        }
        upstream.from.get_mut().caller = Some(back.wire.socket.clone());
        back.wire.watch = Some(watch.clone());
        // A server's own 401 is about its own token. To the client it would mean: sign in to the Portal again.
        let ended = back
            .head(if status == 401 { 403 } else { status }, &kept)
            .and_then(|()| back.relay(&mut upstream));
        back.wire.unwatched(ANSWER);
        let done = back.piece(b"");
        if ended.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied) {
            cancel(url, &headers, &body); // once the person's answer has ended
        }
        done
    }
}

fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{NAME}: {line}");
}

fn run(settings: &str) -> Result<(), String> {
    let port = std::env::var("MIOS_PORTS_MCP_GATEWAY").unwrap_or_default();
    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| format!("MIOS_PORTS_MCP_GATEWAY is not a port: {port:?}"))?;
    let host = std::env::var("MIOS_NETWORK_LOOPBACK").unwrap_or_default();
    let host = Some(host)
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "127.0.0.1".into());
    let failed = |error: Error| format!("cannot listen on {host}:{port}: {error}");
    let gateway = Arc::new(Gateway {
        settings: settings.into(),
        seal: Seal::new().map_err(|error| error.to_string())?,
    });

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
    if stop < 0 {
        return Err(format!("no signalfd: {}", Error::last_os_error()));
    }
    let listener = TcpListener::bind((host.as_str(), port)).map_err(failed)?;
    listener.set_nonblocking(true).map_err(failed)?;
    loop {
        let mut fds = [listener.as_raw_fd(), stop].map(|fd| pollfd(fd, libc::POLLIN));
        poll(&mut fds, None).map_err(|error| error.to_string())?;
        if fds[1].revents != 0 {
            break;
        }
        match listener.accept() {
            Ok((caller, _)) => {
                let gateway = gateway.clone();
                let thread = std::thread::Builder::new().stack_size(512 << 10);
                let _ = thread.spawn(move || gateway.serve(caller));
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => {
                log(&format!("accept failed: {error}"));
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
    drop(listener);
    let end = Instant::now() + GRACE;
    while Arc::strong_count(&gateway) > 1 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = crate::support::standard_flags(NAME, DOC, args) {
        return code;
    }
    let settings = args.first().ok_or_else(|| "no settings file given".into());
    match settings.and_then(|settings| run(settings)) {
        Ok(()) => 0,
        Err(error) => {
            log(&error);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{channel, Receiver, Sender},
    };

    /// Every request that reached the stand-in MCP server: its start line, headers and body.
    type Seen = Receiver<(String, Headers, String)>;

    struct Bench {
        gateway: Arc<Gateway>,
        signed_in: Arc<AtomicBool>,
        seen: Seen,
        _settings: tempfile::NamedTempFile,
    }

    /// The Portal and the MCP servers on one port.
    fn stand_in(
        stream: TcpStream,
        signed_in: &AtomicBool,
        seen: &Sender<(String, Headers, String)>,
    ) {
        stream.set_nonblocking(true).unwrap();
        let mut back = Wire::new(Rc::new(stream), None);
        let from = BufReader::new(Wire::new(back.socket.clone(), None));
        let mut request = receive(from, Left::Length(0)).unwrap();
        let mut reply = |status: &str, headers: &str, body: &str| {
            let size = body.len();
            let text =
                format!("HTTP/1.1 {status} x\r\n{headers}content-length: {size}\r\n\r\n{body}");
            let _ = back.write_all(text.as_bytes());
        };
        let token = request.all("authorization").next().unwrap_or_default();
        if let Some(asked) = request.start.strip_prefix("GET /portal/session?host=ai.t") {
            assert!(asked.starts_with("/mcp"), "{asked}");
            let admin = token != "Bearer friend";
            let body = format!(r#"{{"signed_in": true, "user": "owner", "admin": {admin}}}"#);
            return match token {
                "Bearer broken" => reply("401", "", "<html>"),
                _ if token == "Bearer wrong" || !signed_in.load(Relaxed) => reply("401", "", "{}"),
                _ => reply("200", "", &body),
            };
        }
        let mut body = String::new();
        request.read_to_string(&mut body).unwrap();
        let streams = body.contains("stream");
        seen.send((request.start.clone(), request.headers.clone(), body))
            .unwrap();
        if streams {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: first\n\n";
            back.write_all(head.as_bytes()).unwrap();
            while back.write_all(b"data: more\n\n").is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        } else if request.start.contains("/own401") {
            reply("401", "www-authenticate: Bearer\r\n", "");
        } else {
            reply(
                "200",
                "set-cookie: planted=1\r\nmcp-session-id: s1\r\ncontent-type: text/x\r\n",
                "hello",
            );
        }
    }

    fn bench() -> Bench {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let (signed_in, (send, seen)) = (Arc::new(AtomicBool::new(true)), channel());
        let answer = signed_in.clone();
        std::thread::spawn(move || {
            for stream in server.incoming() {
                let (answer, send) = (answer.clone(), send.clone());
                std::thread::spawn(move || stand_in(stream.unwrap(), &answer, &send));
            }
        });
        let mut settings = tempfile::NamedTempFile::new().unwrap();
        let text = json!({"host": "ai.t", "sign_in": "https://portal.t", "portal": url, "hosted": true,
            "remote": {"enabled": true, "users": ["another"]},
            "backends": {"/mcp": format!("{url}/mcp"), "/mcp/agents": url, "/mcp/none": "http://127.0.0.1:1",
                "/mcp/own401": format!("{url}/own401")}});
        settings.write_all(text.to_string().as_bytes()).unwrap();
        let gateway = Gateway {
            settings: settings.path().to_str().unwrap().into(),
            seal: Seal::new().unwrap(),
        };
        Bench {
            gateway: Arc::new(gateway),
            signed_in,
            seen,
            _settings: settings,
        }
    }

    impl Bench {
        fn send(&self, request: &str) -> TcpStream {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut caller = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            let (accepted, _) = server.accept().unwrap();
            let gateway = self.gateway.clone();
            std::thread::spawn(move || gateway.serve(accepted));
            caller.write_all(request.as_bytes()).unwrap();
            caller
        }

        fn open(&self, head: &str, body: &str) -> TcpStream {
            let size = body.len();
            self.send(&format!("{head}\r\nContent-Length: {size}\r\n\r\n{body}"))
        }

        fn ask(&self, request: &str, headers: &str) -> String {
            let head = format!("{request} HTTP/1.1\r\nHost: ai.t{headers}");
            let mut answer = String::new();
            self.open(&head, r#"{"id": 7}"#)
                .read_to_string(&mut answer)
                .unwrap();
            answer
        }
    }

    #[test]
    fn refusals_never_reach_a_server() {
        let bench = bench();
        let owner = "\r\nAuthorization: Bearer owner";
        let anonymous = bench.ask("POST /mcp/none", "\r\nX-Forwarded-User: owner");
        assert!(anonymous.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(anonymous.contains("www-authenticate: Bearer resource_metadata=\"https://ai.t/mcp/none/.well-known/oauth-protected-resource\"\r\n"));
        assert!(anonymous.ends_with(
            r#"{"error":"sign in to the MiOS Portal first","sign_in":"https://portal.t"}"#
        ));
        for (request, headers, status, says) in [
            (
                "POST /mcp",
                "\r\nAuthorization: Basic b3duZXI6",
                401,
                "/mcp/.well-known",
            ),
            (
                "POST /mcp",
                "\r\nAuthorization: Bearer a\r\nAuthorization: Bearer a",
                401,
                "sign in",
            ),
            (
                "POST /mcp",
                "\r\nAuthorization: Bearer wrong",
                401,
                r#"-resource", error="invalid_token""#,
            ),
            (
                "POST /mcp",
                "\r\nAuthorization: Bearer broken",
                503,
                "Portal does not answer",
            ),
            (
                "POST /mcp",
                "\r\nAuthorization: Bearer friend",
                403,
                "only an administrator",
            ),
            (
                "POST /mcp",
                &format!("{owner}\r\nHost: ai.t"),
                421,
                "not the name",
            ),
            ("POST /mcp", &format!(".evil{owner}"), 421, "not the name"),
            (
                "POST /mcp",
                &format!("{owner}\r\nOrigin: null"),
                403,
                "this page",
            ),
            (
                "POST /mcp",
                &format!("{owner}\r\nOrigin: http://ai.t"),
                403,
                "this page",
            ),
            (
                "POST /mcp",
                &format!("{owner}\r\nMcp-Session-Id: s1.0"),
                404,
                "start a new one",
            ),
            ("POST /mcp/agents", owner, 403, "remote lane control"),
            ("POST /mcp/none", owner, 503, "not running"),
            ("POST /other", owner, 404, "not found"),
            (
                "GET /mcp/.well-known/oauth-protected-resource",
                "",
                200,
                r#""https://ai.t/mcp""#,
            ),
        ] {
            let answer = bench.ask(request, headers);
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status} ")),
                "{request} {headers}: {answer}"
            );
            assert!(answer.contains(says), "{request} {headers}: {answer}");
        }
        std::fs::remove_file(&bench.gateway.settings).unwrap();
        assert!(bench.ask("POST /mcp", owner).starts_with("HTTP/1.1 421 "));
        assert!(bench
            .ask("POST /mcp", "")
            .contains("www-authenticate: Bearer\r\n"));
        assert!(bench.seen.try_recv().is_err());
    }

    #[test]
    fn a_message_with_unclear_framing_is_refused() {
        let bench = bench();
        let head = "POST /mcp HTTP/1.1\r\nHost: ai.t\r\nAuthorization: Bearer owner\r\n";
        let chunked = format!("{head}Transfer-Encoding: chunked\r\n\r\n");
        for request in [
            format!("{head}Content-Length: +2\r\n\r\n{{}}"),
            format!("{head}Content-Length: 1\r\nContent-Length: 2\r\n\r\n{{}}"),
            format!("{head}Mcp-(: x\r\n\r\n"),
            format!("{chunked}+2\r\n{{}}\r\n0\r\n\r\n"),
            format!("{chunked}1\r\n{{}}\r\n0\r\n\r\n"),
            head.replace("POST", "PO\rST") + "\r\n",
            head.replace("1.1", "1.1 x") + "\r\n",
        ] {
            let mut answer = String::new();
            let mut caller = bench.send(&request);
            caller.read_to_string(&mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 400 "), "{request}: {answer}");
        }
        assert!(bench.seen.try_recv().is_err());
    }

    #[test]
    fn a_server_sees_only_what_mcp_needs_and_a_session_stays_with_its_address() {
        let bench = bench();
        let headers =
            ":443\r\nAuthorization: Bearer owner\r\nCookie: a=b\r\nX-Forwarded-User: owner\r\n\
            Mios-Without:\r\nMcp-A: 1\r\nMCP-A: 2\r\nOrigin: https://ai.t";
        let answer = bench.ask("POST /mcp/?token=x", headers);
        assert!(
            answer.starts_with("HTTP/1.1 200 OK\r\n")
                && answer.ends_with("\r\n\r\n5\r\nhello\r\n0\r\n\r\n")
        );
        assert!(!answer.contains("planted"));
        let (start, mut got, body) = bench.seen.recv().unwrap();
        got.retain(|row| row.0 != "host");
        let row = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let want = [
            row("mcp-a", "2"),
            row("mios-without", "desktop"),
            row("content-length", "9"),
        ];
        assert_eq!(
            (start.as_str(), &got[..], body.as_str()),
            ("POST /mcp HTTP/1.1", &want[..], r#"{"id": 7}"#)
        );

        let sealed = answer
            .lines()
            .find_map(|line| line.strip_prefix("mcp-session-id: "))
            .unwrap();
        let with = format!("\r\nAuthorization: Bearer owner\r\nMcp-Session-Id: {sealed}");
        assert!(bench
            .ask("POST /mcp/own401", &with)
            .starts_with("HTTP/1.1 404 "));
        assert!(bench.ask("DELETE /mcp", &with).starts_with("HTTP/1.1 200 "));
        assert!(bench
            .seen
            .recv()
            .unwrap()
            .1
            .contains(&row("mcp-session-id", "s1")));
        let own = bench.ask("POST /mcp/own401", "\r\nAuthorization: Bearer owner");
        assert!(own.starts_with("HTTP/1.1 403 ") && !own.contains("www-authenticate"));
    }

    #[test]
    fn an_open_stream_ends_soon_after_the_person_loses_access() {
        let bench = bench();
        let sealed = bench.gateway.seal.close("s1", &["owner", "/mcp"]);
        let head = format!("POST /mcp HTTP/1.1\r\nHost: ai.t\r\nAuthorization: Bearer owner\r\nMcp-Session-Id: {sealed}");
        let mut caller = BufReader::new(bench.open(&head, r#"{"id": 7, "method": "stream"}"#));
        while line(&mut caller).unwrap() != "data: first" {}
        bench.signed_in.store(false, Relaxed);
        let (began, mut rest) = (Instant::now(), String::new());
        caller.read_to_string(&mut rest).unwrap();
        assert!(began.elapsed() < RECHECK + ANSWER);
        assert!(rest.ends_with("\r\n0\r\n\r\n"));
        bench.seen.recv().unwrap();
        let (_, headers, note) = bench.seen.recv_timeout(PATIENCE).unwrap();
        assert!(headers.contains(&(SESSION.into(), "s1".into())));
        let note: Value = serde_json::from_str(&note).unwrap();
        assert_eq!(
            (&note["method"], &note["params"]["requestId"]),
            (&json!("notifications/cancelled"), &json!(7))
        );
    }
}
