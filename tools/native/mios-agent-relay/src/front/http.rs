// AI-hint: Streamable HTTP for the MCP server on loopback, with server card, registry, health and signed-in remote agent control.
// AI-related: usr/libexec/mios/mios-mcp-server
//! Each connection has a thread of its own, which reads it and answers its requests in order. There are only so many:
//! a new connection then takes the place of the one that has waited longest without a request. A session keeps no
//! thread: it ends by DELETE or, once idle for IDLE, when the next session request comes.
use super::{
    catalog,
    common::*,
    proto::{self, Ctx, Era, Handler, HttpInfo, Message, Request, Session},
};
use crate::obj;
use mios_runtime::{
    shared::mios_callers::{
        self as callers, Caller, Refusal, Seal, WhileAllowed, RECHECK, WITHOUT,
    },
    support::Json,
};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    ops::Range,
    os::fd::AsRawFd,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{channel, Receiver, RecvTimeoutError, Sender},
        Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
    },
    time::{Duration, Instant},
};
use ureq::http::{Method, StatusCode};

const BODY_LIMIT: usize = 4 << 20;
/// The most that is kept of a request before its body, of the size of a chunk, or of a trailer.
const HEAD_LIMIT: usize = 64 << 10;
const READ: usize = 16 << 10;
/// As many connections at once; fewer where this process may open few files, as one needs several at times.
const MAX_OPEN: usize = 512;
const KEEP_ALIVE: Duration = Duration::from_secs(5);
/// So long a new client has to send its first request before others go first.
const FIRST: Duration = Duration::from_secs(2);
const OUT_OF_FILES: Duration = Duration::from_millis(50);
const MAX_SESSIONS: usize = 10_000;
const IDLE: Duration = Duration::from_secs(30 * 60);
const PING: Duration = Duration::from_secs(15);
const PORTAL_ANSWER: Duration = Duration::from_secs(10);
const AGENTS: &str = "/mcp/agents";
const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const PARAM: &str = "Mcp-Param-";
const LOCAL: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
const HEADER_MISMATCH: i64 = -32020;
const CANCELLED: i64 = -32800;
/// Some clients write this before UTF-8. The initialize era refuses it.
const MARK: &[u8] = b"\xef\xbb\xbf";
const UNREADABLE: &str = "Invalid HTTP request received.";

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}
impl Reply {
    fn new(status: u16, body: impl Into<String>) -> Reply {
        let (headers, body) = (Vec::new(), body.into());
        Reply {
            status,
            headers,
            body,
        }
    }
    fn text(status: u16, body: &str) -> Reply {
        Reply::new(status, body).with("content-type", "text/plain; charset=utf-8")
    }
    fn json(status: u16, body: impl Into<String>) -> Reply {
        Reply::new(status, body).with("content-type", "application/json")
    }
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Reply {
        self.headers.push((name, value.into()));
        self
    }
    /// A refusal by `callers::admit`.
    fn refused(refusal: Refusal) -> Reply {
        let reply = Reply::json(refusal.status(), refusal.body());
        match refusal {
            Refusal::Account => reply.with("www-authenticate", "Bearer"),
            _ => reply,
        }
    }
}
fn rpc_refusal(status: u16, id: &Json, code: i64, message: &str) -> Reply {
    let body = proto::reply(id, Err(rpc_error(code, message)));
    Reply::json(status, body.compact(false, false))
}
fn invalid(status: u16, message: &str) -> Reply {
    rpc_refusal(status, &Json::Null, proto::INVALID_REQUEST, message)
}

#[derive(Default)]
struct Headers(Vec<(String, String)>);
impl Headers {
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.0.iter().filter(move |row| row.0 == name);
        named.map(|row| row.1.as_str())
    }
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|row| row.0 == name)?;
        Some(&found.1)
    }
    /// What the caller may not do. Each header counts, so a second one takes nothing back.
    fn held(&self) -> String {
        self.all(WITHOUT).collect::<Vec<_>>().join(",")
    }
    /// Whether the client takes JSON, and whether it takes an event stream.
    fn accepts(&self) -> (bool, bool) {
        let given = self.get("accept").unwrap_or_default().to_lowercase();
        let takes = |kinds: [&str; 3]| {
            let mut asked = given.split(',').filter_map(|kind| kind.split(';').next());
            asked.any(|kind| kinds.contains(&kind.trim()))
        };
        (
            takes(["*/*", "application/json", "application/*"]),
            takes(["*/*", "text/event-stream", "text/*"]),
        )
    }
}

/// Bytes that are no HTTP request.
#[derive(Debug, PartialEq)]
struct Bad;

/// What a client sends before the body.
struct Head {
    method: Method,
    target: String,
    headers: Headers,
    /// From before HTTP/1.1: chunks mean nothing to this client, and one answer ends the connection.
    old: bool,
    close: bool,
    /// The body only comes once the client is told to go on.
    waits: bool,
}
impl Head {
    /// The same requests are good, and the same are not, as for h11, which read them for the Python server.
    fn parse(lines: &[Vec<u8>]) -> Option<(Head, Left)> {
        let (first, lines) = lines.split_first()?;
        let mut words = first.split(|b| *b == b' ');
        let (method, target) = (words.next()?, words.next()?);
        let &[major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9'] =
            words.next()?.strip_prefix(b"HTTP/")?
        else {
            return None;
        };
        let good = !target.is_empty() && target.iter().all(u8::is_ascii_graphic);
        if !good || words.next().is_some() {
            return None;
        }
        let mut whole: Vec<Vec<u8>> = Vec::new();
        for line in lines {
            if line.starts_with(b" ") || line.starts_with(b"\t") {
                let folded = whole.last_mut()?;
                folded.push(b' ');
                folded.extend(unpadded(line));
            } else {
                whole.push(line.clone());
            }
        }
        let mut headers = Headers::default();
        for line in &whole {
            let (name, value) = header(line)?;
            let value = match name.as_str() {
                "content-length" => {
                    let mut sizes = value.split(',').map(str::trim);
                    let size = sizes.next()?;
                    let number = !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit());
                    let before = headers.get(&name);
                    if !number
                        || size.len() > 20
                        || sizes.any(|other| other != size)
                        || before.is_some_and(|before| before != size)
                    {
                        return None;
                    }
                    if before.is_some() {
                        continue;
                    }
                    size.to_owned()
                }
                "transfer-encoding" => {
                    let again = headers.get(&name).is_some();
                    if again || !value.eq_ignore_ascii_case("chunked") {
                        return None;
                    }
                    value
                }
                _ => value,
            };
            headers.0.push((name, value));
        }
        let hosts = headers.all("host").count();
        if hosts > 1 || hosts == 0 && (major, minor) == (b'1', b'1') {
            return None;
        }
        let left = if headers.get("transfer-encoding").is_some() {
            Left::Size
        } else {
            let size = headers.get("content-length").unwrap_or("0");
            Left::Bytes(size.parse().unwrap_or(u64::MAX))
        };
        let says = |name: &str, word: &str| {
            let mut words = headers.all(name).flat_map(|value| value.split(','));
            words.any(|given| given.trim().eq_ignore_ascii_case(word))
        };
        let old = (major, minor) < (b'1', b'1');
        let (close, waits) = (says("connection", "close"), says("expect", "100-continue"));
        let head = Head {
            method: Method::from_bytes(method).ok()?,
            target: latin(target),
            old,
            close: old || close,
            waits: waits && !old,
            headers,
        };
        Some((head, left))
    }
}
/// PATH with each %XX as the character it stands for.
fn unescaped(path: &str) -> String {
    let mut parts = path.split('%');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let hex = |digits: &&str| digits.bytes().all(|b| b.is_ascii_hexdigit());
        let digits = part.get(..2).filter(hex);
        match digits.and_then(|digits| u8::from_str_radix(digits, 16).ok()) {
            Some(byte) => plain.extend([&*latin(&[byte]), &part[2..]]),
            None => plain.extend(["%", part]),
        }
    }
    plain
}
/// QUERY, which is printable ASCII, without what an address must not hold.
fn escaped(query: &str) -> String {
    let odd = |c: char| r#""<>\^`{|}"#.contains(c);
    let one = |c: char| match odd(c) {
        true => format!("%{:02X}", u32::from(c)),
        false => c.into(),
    };
    query.chars().map(one).collect()
}
/// Whether a Host header is a name or an address, with a port or without, so that it cannot change the rest of an address.
fn is_host(host: &str) -> bool {
    const HOST: &str = r"([A-Za-z0-9._~%!$&'()*+,;=-]+|\[([A-Fa-f0-9]*:[A-Fa-f0-9.:]+|v[A-Fa-f0-9]+\.[A-Za-z0-9._~!$&'()*+,;=:-]+)\])(:[0-9]+)?";
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => (name, port),
        _ => (host, "0"),
    };
    let six = name
        .strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'));
    matches(HOST, host)
        && port.parse::<u16>().is_ok()
        && six.is_none_or(|name| name.starts_with('v') || name.parse::<Ipv6Addr>().is_ok())
}
fn latin(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}
/// LINE without the spaces and tabs around it.
fn unpadded(mut line: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] | [rest @ .., b' ' | b'\t'] = line {
        line = rest;
    }
    line
}
/// The name in lower case and the value of one header.
fn header(line: &[u8]) -> Option<(String, String)> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    let (name, value) = (&line[..colon], unpadded(&line[colon + 1..]));
    let token = |b: &u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b);
    let good = !name.is_empty() && name.iter().all(token);
    let good = good && !value.iter().any(|b| b"\0\n\r\x0b\x0c".contains(b));
    good.then(|| (latin(name).to_ascii_lowercase(), latin(value)))
}

/// What is still to come of a body.
#[derive(Clone, Copy)]
enum Left {
    Bytes(u64),
    /// The line with the size of the next chunk.
    Size,
    Chunk(u64),
    /// The end of the line after a chunk.
    Foot,
    Trailer,
}
#[derive(Debug, PartialEq)]
enum Step {
    Data(Range<usize>),
    /// Nothing without more input.
    More,
    End,
}

/// What a client has sent and nobody has used yet.
struct Input {
    data: Vec<u8>,
    at: usize,
    /// How much of the rest holds no end of what is looked for.
    seen: usize,
    left: Left,
}
impl Input {
    fn new() -> Input {
        Input {
            data: Vec::new(),
            at: 0,
            seen: 0,
            left: Left::Bytes(0),
        }
    }
    fn rest(&self) -> &[u8] {
        &self.data[self.at..]
    }
    fn take(&mut self, count: usize) -> Range<usize> {
        let taken = self.at..self.at + count;
        (self.at, self.seen) = (taken.end, 0);
        taken
    }
    fn fill(&mut self, mut from: impl Read) -> std::io::Result<usize> {
        self.data.drain(..self.at);
        self.at = 0;
        let held = self.data.len();
        self.data.resize(held + READ, 0);
        let read = from.read(&mut self.data[held..]);
        self.data.truncate(held + read.as_ref().unwrap_or(&0));
        read
    }
    /// The rest holds no end up to SEEN.
    fn unfinished(&mut self, seen: usize) -> Result<(), Bad> {
        self.seen = seen;
        if self.rest().len() > HEAD_LIMIT {
            return Err(Bad);
        }
        Ok(())
    }
    /// The lines before the next empty one.
    fn lines(&mut self) -> Result<Option<Vec<Vec<u8>>>, Bad> {
        let rest = self.rest();
        for empty in [&b"\n"[..], b"\r\n"] {
            if rest.starts_with(empty) {
                self.take(empty.len());
                return Ok(Some(Vec::new()));
            }
        }
        let end = (self.seen..rest.len()).find_map(|at| match rest[at..] {
            [b'\n', b'\n', ..] => Some(at + 2),
            [b'\n', b'\r', b'\n', ..] => Some(at + 3),
            _ => None,
        });
        let Some(end) = end else {
            self.unfinished(rest.len().saturating_sub(2))?;
            return Ok(None);
        };
        let taken = self.take(end);
        let lines = self.data[taken].split(|b| *b == b'\n');
        let lines = lines.map(|line| line.strip_suffix(b"\r").unwrap_or(line).to_vec());
        let mut lines: Vec<_> = lines.collect();
        lines.truncate(lines.len() - 2);
        Ok(Some(lines))
    }
    /// The next request, once all of it before its body is here.
    fn head(&mut self) -> Result<Option<Head>, Bad> {
        let Some(lines) = self.lines()? else {
            // No request starts like this, so there is nothing to wait for.
            let odd = self.rest().first().is_some_and(|byte| *byte < b'!');
            return if odd { Err(Bad) } else { Ok(None) };
        };
        let (head, left) = Head::parse(&lines).ok_or(Bad)?;
        self.left = left;
        Ok(Some(head))
    }
    /// The next piece of the body.
    fn step(&mut self) -> Result<Step, Bad> {
        loop {
            let rest = self.rest();
            match self.left {
                Left::Bytes(0) => return Ok(Step::End),
                Left::Bytes(_) | Left::Chunk(_) if rest.is_empty() => return Ok(Step::More),
                Left::Bytes(left) | Left::Chunk(left) => {
                    let size = rest.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    let more = left - size as u64;
                    self.left = match self.left {
                        Left::Bytes(_) => Left::Bytes(more),
                        _ if more > 0 => Left::Chunk(more),
                        _ => Left::Foot,
                    };
                    return Ok(Step::Data(self.take(size)));
                }
                Left::Foot => {
                    if !b"\r\n".starts_with(&rest[..rest.len().min(2)]) {
                        return Err(Bad);
                    }
                    if rest.len() < 2 {
                        return Ok(Step::More);
                    }
                    self.take(2);
                    self.left = Left::Size;
                }
                Left::Size => {
                    let end = (self.seen..rest.len()).find(|at| rest[*at..].starts_with(b"\r\n"));
                    let Some(end) = end else {
                        self.unfinished(rest.len().saturating_sub(1))?;
                        return Ok(Step::More);
                    };
                    let digits = rest.iter().take_while(|b| b.is_ascii_hexdigit()).count();
                    let (size, more) = (latin(&rest[..digits]), &rest[digits..end]);
                    // What follows a semicolon means nothing here.
                    let good = more.starts_with(b";") && !more.contains(&b'\n');
                    if !(1..=20).contains(&digits) || !(good || unpadded(more).is_empty()) {
                        return Err(Bad);
                    }
                    self.take(end + 2);
                    self.left = match size.trim_start_matches('0') {
                        "" => Left::Trailer,
                        size => Left::Chunk(u64::from_str_radix(size, 16).unwrap_or(u64::MAX)),
                    };
                }
                Left::Trailer => {
                    let Some(lines) = self.lines()? else {
                        return Ok(Step::More);
                    };
                    let folded = |line: &[u8]| line.starts_with(b" ") || line.starts_with(b"\t");
                    let good = |(at, line): (usize, &Vec<u8>)| {
                        header(line).is_some() || at > 0 && folded(line)
                    };
                    if !lines.iter().enumerate().all(good) {
                        return Err(Bad);
                    }
                    self.left = Left::Bytes(0);
                }
            }
        }
    }
}

/// Whether the caller may still wait, asked again after every RECHECK.
struct Watch<'a> {
    since: Instant,
    allowed: &'a dyn Fn() -> bool,
}
impl Watch<'_> {
    fn new(allowed: &dyn Fn() -> bool) -> Watch<'_> {
        Watch {
            since: Instant::now(),
            allowed,
        }
    }
    fn goes_on(&mut self) -> bool {
        if self.since.elapsed() < RECHECK {
            return true;
        }
        let allowed = (self.allowed)();
        self.since = Instant::now();
        allowed
    }
}

/// The server's end of a connection.
struct Conn<'a> {
    stream: &'a TcpStream,
    peer: SocketAddr,
    input: Input,
    /// The next answer is the last one.
    last: bool,
    /// The client is from before HTTP/1.1.
    old: bool,
    /// The answer to HEAD has no body.
    bare: bool,
}
impl<'a> Conn<'a> {
    fn new(stream: &'a TcpStream, peer: SocketAddr) -> Conn<'a> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(RECHECK));
        Conn {
            stream,
            peer,
            input: Input::new(),
            last: false,
            old: false,
            bare: false,
        }
    }
    /// Wait for more input: false when none comes any more, or none in TIME.
    fn fill(&mut self, time: Option<Duration>) -> bool {
        let _ = self.stream.set_read_timeout(time);
        loop {
            match self.input.fill(self.stream) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                read => return read.is_ok_and(|size| size > 0),
            }
        }
    }
    fn write(&self, mut bytes: &[u8], watch: &mut Watch) -> bool {
        while !bytes.is_empty() {
            let mut stream = self.stream;
            match stream.write(bytes) {
                Ok(size) => bytes = &bytes[size..],
                Err(error) if stalled(&error) => {}
                Err(_) => return false,
            }
            if !bytes.is_empty() && !watch.goes_on() {
                return false;
            }
        }
        true
    }
    /// Send REPLY; whether the connection goes on.
    fn send(&self, reply: Reply, watch: &mut Watch) -> bool {
        let status = StatusCode::from_u16(reply.status).ok();
        let reason = match reply.status {
            413 => Some("Content Too Large"), // its name since RFC 9110
            _ => status.and_then(|status| status.canonical_reason()),
        };
        let mut text = format!(
            "HTTP/1.1 {} {}\r\n",
            reply.status,
            reason.unwrap_or_default()
        );
        for (name, value) in &reply.headers {
            text += &format!("{name}: {value}\r\n");
        }
        if self.last {
            text += "connection: close\r\n";
        }
        text += &format!(
            "date: {}\r\ncontent-length: {}\r\n\r\n",
            http_date(now() as i64),
            reply.body.len()
        );
        // A header holds one byte for each character, as it came in.
        let mut bytes: Vec<u8> = text
            .chars()
            .map(|c| u8::try_from(c).unwrap_or(b'?'))
            .collect();
        if !self.bare {
            bytes.extend(reply.body.as_bytes());
        }
        self.write(&bytes, watch) && !self.last
    }
    /// The body. None instead of a refusal when the client is gone.
    fn body(&mut self, waits: bool, watch: &mut Watch) -> Result<Vec<u8>, Option<Reply>> {
        let too_large = || Err(Some(Reply::new(413, "Request body too large")));
        match self.input.left {
            Left::Bytes(0) => return Ok(Vec::new()),
            Left::Bytes(size) if size > BODY_LIMIT as u64 => return too_large(),
            _ if waits && !self.write(b"HTTP/1.1 100 Continue\r\n\r\n", watch) => {
                return Err(None);
            }
            _ => {}
        }
        let _ = self.stream.set_read_timeout(Some(RECHECK));
        let mut body = Vec::new();
        loop {
            match self.input.step() {
                Ok(Step::End) => return Ok(body),
                Ok(Step::Data(piece)) if body.len() + piece.len() > BODY_LIMIT => {
                    return too_large();
                }
                Ok(Step::Data(piece)) => body.extend(&self.input.data[piece]),
                Ok(Step::More) => match self.input.fill(self.stream) {
                    Ok(0) => return Err(None),
                    Err(error) if !stalled(&error) => return Err(None),
                    _ => {}
                },
                Err(Bad) => {
                    self.last = true;
                    return Err(Some(Reply::text(400, UNREADABLE)));
                }
            }
            if !watch.goes_on() {
                return Err(Some(Reply::refused(Refusal::Account)));
            }
        }
    }
    /// Pass over what nobody has read of the body; whether another request can follow.
    fn skip(&mut self) -> bool {
        loop {
            match self.input.step() {
                Ok(Step::End) => return true,
                Ok(Step::Data(_)) => {}
                Ok(Step::More) if self.fill(Some(KEEP_ALIVE)) => {}
                _ => return false,
            }
        }
    }
}
fn stalled(error: &std::io::Error) -> bool {
    use ErrorKind::{Interrupted, TimedOut, WouldBlock};
    [Interrupted, TimedOut, WouldBlock].contains(&error.kind())
}
fn http_date(seconds: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (mut day, second) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    let name = DAYS[day.rem_euclid(7) as usize];
    let leap = |year: i64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let (mut year, mut month) = (1970, 0);
    while day >= 365 + i64::from(leap(year)) {
        day -= 365 + i64::from(leap(year));
        year += 1;
    }
    loop {
        let days = match month {
            1 => 28 + i64::from(leap(year)),
            3 | 5 | 8 | 10 => 30,
            _ => 31,
        };
        if day < days || month == 11 {
            break;
        }
        day -= days;
        month += 1;
    }
    format!(
        "{name}, {:02} {} {year} {:02}:{:02}:{:02} GMT",
        day + 1,
        MONTHS[month],
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

/// One admitted request.
struct Call<'a> {
    method: &'a Method,
    headers: Headers,
    http: HttpInfo,
    peer: SocketAddr,
    caller: Caller,
}
impl Call<'_> {
    fn still_allowed(&self) -> bool {
        callers::may_use_tools(self.caller) == Some(true)
    }
}

/// The open GET stream of a session.
struct Stream {
    peer: SocketAddr,
    caller: Caller,
    send: Sender<Json>,
}
/// The answer to a request, or None when its session ended first.
type Answer = Option<Json>;
struct Live {
    wire: Arc<Session>,
    stream: Arc<Mutex<Option<Stream>>>,
    waiting: Mutex<Vec<(Json, Sender<Answer>)>>,
    idle_since: Mutex<Instant>,
}
impl Live {
    fn new() -> Live {
        let stream = Arc::new(Mutex::new(None::<Stream>));
        let own = Arc::new(OnceLock::<Weak<Session>>::new());
        let (reader, asker) = (stream.clone(), own.clone());
        let out = move |message: &Json| {
            if let Some(stream) = &*lock(&reader) {
                let _ = stream.send.send(message.clone());
                return;
            }
            // Nobody will see this question, so nobody can answer it.
            if let (Some(id), Some(wire)) = (message.get("id"), asker.get().and_then(Weak::upgrade))
            {
                let id = id.clone();
                let outcome = Err(rpc_error(proto::INTERNAL_ERROR, "no event stream is open"));
                wire.notice(Message::Response { id, outcome });
            }
        };
        let wire = Session::new(Era::Handshake, Box::new(out));
        let _ = own.set(Arc::downgrade(&wire));
        Live {
            wire,
            stream,
            waiting: Mutex::default(),
            idle_since: Mutex::new(Instant::now()),
        }
    }
    fn end(&self) {
        for (_, caller) in lock(&self.waiting).drain(..) {
            let _ = caller.send(None);
        }
        *lock(&self.stream) = None;
        self.wire.close();
    }
}
/// "7" and 7 are one id.
fn id_key(id: &Json) -> String {
    match id {
        Json::Str(text) => text.trim().to_owned(),
        id => id.compact(false, false),
    }
}
fn cancelled(id: &Json) -> Json {
    proto::reply(id, Err(rpc_error(CANCELLED, "Request cancelled")))
}
/// A session that lives for one POST and cannot ask its client anything.
fn single(era: Era) -> Arc<Session> {
    Session::new(era, Box::new(|_| {}))
}

#[derive(PartialEq)]
enum State {
    Waiting,
    Busy,
    Ended,
}
/// An open connection.
struct Line {
    stream: Arc<TcpStream>,
    state: State,
    since: Instant,
    /// Whether no request has come yet.
    new: bool,
    /// Whether the last request came from an account that may use the tools.
    admitted: bool,
}
#[derive(Default)]
struct Lines {
    open: HashMap<u64, Line>,
    next: u64,
    hurry: bool,
}
impl Lines {
    /// End a connection that waits for a request: one that never sent a good one, else the one that has waited longest
    /// for its next, else one that is about to send its first.
    fn make_room(&mut self) {
        if self.open.values().any(|line| line.state == State::Ended) {
            return; // its place is free in a moment
        }
        let waiting = self.open.values_mut();
        let waiting = waiting.filter(|line| line.state == State::Waiting);
        if let Some(line) = waiting.min_by_key(|line| (line.worth(), line.since)) {
            line.end();
        }
    }
}
impl Line {
    fn worth(&self) -> u8 {
        match self {
            line if line.admitted => 1,
            line if line.new && line.since.elapsed() < FIRST => 2,
            _ => 0,
        }
    }
    fn end(&mut self) {
        self.state = State::Ended;
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

struct Front {
    handler: Arc<dyn Handler>,
    control: Arc<dyn Handler>,
    /// host:port as the operator named it.
    name: String,
    here: SocketAddr,
    /// How many connections may be open at once.
    limit: usize,
    /// On loopback a page of another site must not reach the server by a name of its own.
    guarded: bool,
    /// The file that says which Portal signs people in for this machine.
    settings: String,
    seal: Seal,
    sessions: Mutex<HashMap<String, Arc<Live>>>,
    lines: Mutex<Lines>,
    changed: Condvar,
    stopping: AtomicBool,
}

/// Serve HANDLER at /mcp and CONTROL at /mcp/agents until SIGTERM.
pub fn serve_http(
    handler: Arc<dyn Handler>,
    control: Arc<dyn Handler>,
    host: &str,
    port: u16,
) -> Res<()> {
    eprintln!(
        "[mios-mcp] SDK Streamable HTTP on {host}:{port}/mcp (verb relay -> {})",
        catalog::agent_pipe_url()
    );
    let settings = need(&*config()?, "mcp.gateway")?.s("settings").to_owned();
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    let closer = signals.handle();
    let listener = Arc::new(TcpListener::bind((host, port))?);
    let front = Arc::new(Front {
        handler,
        control,
        name: format!("{host}:{port}"),
        here: listener.local_addr()?,
        limit: (open_files() / 4).clamp(16, MAX_OPEN),
        guarded: ["127.0.0.1", "localhost", "::1"].contains(&host),
        settings,
        seal: Seal::new()?,
        sessions: Mutex::default(),
        lines: Mutex::default(),
        changed: Condvar::new(),
        stopping: AtomicBool::new(false),
    });
    let (waker, stopped) = (listener.clone(), front.clone());
    std::thread::Builder::new().spawn(move || {
        for signal in signals.forever() {
            // A second Ctrl-C does not wait for running calls.
            let again = stopped.stopping.swap(true, SeqCst);
            lock(&stopped.lines).hurry |= again && signal == SIGINT;
            stopped.changed.notify_all();
            // SAFETY: the descriptor belongs to `waker`. Nothing else ends an accept that waits.
            unsafe { libc::shutdown(waker.as_raw_fd(), libc::SHUT_RDWR) };
        }
    })?;
    front.accept(&listener);
    for live in lock(&front.sessions).values() {
        *lock(&live.stream) = None;
    }
    for line in lock(&front.lines).open.values_mut() {
        if line.state == State::Waiting {
            line.end();
        }
    }
    // Leaving with the signal thread's handle closes the listener.
    closer.close();
    drop(listener);
    let open = |lines: &mut Lines| !lines.open.is_empty() && !lines.hurry;
    drop(front.changed.wait_while(lock(&front.lines), open));
    Ok(())
}

fn open_files() -> usize {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit fills the structure and keeps no pointer to it.
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    limit.rlim_cur.try_into().unwrap_or(usize::MAX)
}

impl Front {
    /// Take new connections until this server stops. Whatever goes wrong with one, the next may be good.
    fn accept(self: &Arc<Self>, listener: &TcpListener) {
        let mut told = false;
        while self.room() {
            match listener.accept() {
                Ok((stream, peer)) => {
                    told = false;
                    self.start(stream, peer);
                }
                Err(_) if self.stopping.load(SeqCst) => return,
                Err(error) if error.kind() == ErrorKind::ConnectionAborted => {}
                Err(error) => {
                    if !told {
                        eprintln!("[mios-mcp] cannot take a connection now: {error}");
                    }
                    told = true;
                    lock(&self.lines).make_room();
                    std::thread::sleep(OUT_OF_FILES);
                }
            }
        }
    }

    /// Wait until another connection may be open; false once the server stops.
    fn room(&self) -> bool {
        let mut lines = lock(&self.lines);
        while !self.stopping.load(SeqCst) {
            if lines.open.len() < self.limit {
                return true;
            }
            lines.make_room();
            let woken = self.changed.wait(lines);
            lines = woken.unwrap_or_else(PoisonError::into_inner);
        }
        false
    }

    fn start(self: &Arc<Self>, stream: TcpStream, peer: SocketAddr) {
        let stream = Arc::new(stream);
        let mut lines = lock(&self.lines);
        lines.next += 1;
        let id = lines.next;
        let line = Line {
            stream: stream.clone(),
            state: State::Waiting,
            since: Instant::now(),
            new: true,
            admitted: false,
        };
        lines.open.insert(id, line);
        drop(lines);
        let front = self.clone();
        let work = move || {
            let served = catch_unwind(AssertUnwindSafe(|| front.work(id, &stream, peer)));
            if served.is_err() {
                let mut conn = Conn::new(&stream, peer);
                conn.last = true;
                let reply = Reply::text(500, "Internal Server Error");
                conn.send(reply, &mut Watch::new(&|| false));
            }
            drop(stream);
            lock(&front.lines).open.remove(&id);
            front.changed.notify_all();
        };
        if std::thread::Builder::new().spawn(work).is_err() {
            let mut lines = lock(&self.lines);
            lines.open.remove(&id);
            lines.make_room();
        }
    }

    /// Say what connection ID does now; false when it must end.
    fn becomes(&self, id: u64, state: State) -> bool {
        let mut lines = lock(&self.lines);
        let Some(line) = lines.open.get_mut(&id) else {
            return false;
        };
        let ended = line.state == State::Ended;
        if ended || state == State::Waiting && self.stopping.load(SeqCst) {
            return false;
        }
        (line.state, line.since) = (state, Instant::now());
        drop(lines);
        self.changed.notify_all();
        true
    }

    /// Answer the requests of one connection until it ends.
    fn work(&self, id: u64, stream: &TcpStream, peer: SocketAddr) {
        let mut conn = Conn::new(stream, peer);
        let mut patience = None; // a new client may take its time, and until then it is the first to go
        loop {
            let head = loop {
                match conn.input.head() {
                    Ok(Some(head)) => break head,
                    Ok(None) => {}
                    Err(Bad) => {
                        conn.last = true;
                        conn.send(Reply::text(400, UNREADABLE), &mut Watch::new(&|| false));
                        return;
                    }
                }
                let begun = !conn.input.rest().is_empty();
                if !conn.fill(patience.filter(|_| !begun)) {
                    return;
                }
            };
            (conn.last, conn.old) = (head.close, head.old);
            conn.bare = head.method == Method::HEAD;
            if !(self.becomes(id, State::Busy)
                && self.serve(id, &mut conn, head)
                && self.becomes(id, State::Waiting)
                && conn.skip())
            {
                return;
            }
            patience = Some(KEEP_ALIVE);
        }
    }

    /// Answer one request; whether the connection goes on.
    fn serve(&self, id: u64, conn: &mut Conn, mut head: Head) -> bool {
        let headers = std::mem::take(&mut head.headers);
        let caller = self.owner(conn.peer);
        let mut admitted = callers::admit(&self.seal, caller, headers.get(SESSION));
        let foreign = |(uid, _): Caller| {
            let mut more = headers.all(SESSION).skip(1);
            more.any(|id| self.seal.open(id, &[&uid.to_string()]).is_none())
        };
        if admitted.is_ok() && caller.is_some_and(foreign) {
            admitted = Err(Refusal::Session);
        }
        if let Some(line) = lock(&self.lines).open.get_mut(&id) {
            line.new = false;
            line.admitted = matches!(admitted, Ok(_) | Err(Refusal::Session));
        }
        let (caller, session) = match (caller, admitted) {
            (Some(caller), Ok(session)) => (caller, session),
            (_, refused) => {
                let reply = Reply::refused(refused.err().unwrap_or(Refusal::Account));
                let sent = conn.send(reply, &mut Watch::new(&|| false));
                // Without an owner the client is gone, and more of its requests would only be looked up in vain.
                return sent && caller.is_some();
            }
        };
        let http = HttpInfo {
            without: headers.held(),
            control_user: None,
            methods: headers.all("mcp-method").map(unwrapped).collect(),
            names: headers.all("mcp-name").map(unwrapped).collect(),
        };
        let mut call = Call {
            method: &head.method,
            headers,
            http,
            peer: conn.peer,
            caller,
        };
        let url = &head.target;
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let path = &*unescaped(path);
        let allowed = || callers::may_use_tools(caller) == Some(true);
        let mut watch = Watch::new(&allowed);
        if path.trim_end_matches('/') == AGENTS {
            match self.signed_in(&call.headers) {
                Ok(user) => call.http.control_user = Some(user),
                Err(refused) => return conn.send(refused, &mut watch),
            }
        }
        if path != "/mcp" && path != AGENTS {
            let reply = self.page(&call, path, query);
            return conn.send(reply, &mut watch);
        }
        let body = match conn.body(head.waits, &mut watch) {
            Ok(body) => body,
            Err(Some(refused)) => return conn.send(refused, &mut watch),
            Err(None) => return false, // the client is gone
        };
        let modern = |version: &str| !proto::HANDSHAKE.contains(&version);
        let version = call.headers.get(VERSION);
        let reply = if version.is_some_and(modern) {
            let handler = [&self.handler, &self.control][usize::from(path == AGENTS)];
            self.modern(&call, handler, &body)
        } else if path == AGENTS {
            self.guard(&call).unwrap_or_else(|| match *call.method {
                Method::POST => {
                    self.post(&call, &self.control, &single(Era::Stateless), None, &body)
                }
                _ => invalid(405, "Method Not Allowed").with("allow", "POST"),
            })
        } else {
            match self.session(&call, session, &body) {
                Ok(reply) => reply,
                Err((id, live)) => {
                    let goes_on = self.stream(&call, conn, &id, &live);
                    *lock(&live.idle_since) = Instant::now();
                    return goes_on;
                }
            }
        };
        conn.send(reply, &mut watch)
    }

    /// Everything that is not an MCP endpoint.
    fn page(&self, call: &Call, path: &str, query: &str) -> Reply {
        const PAGES: [&str; 4] = [
            "/health",
            "/healthz",
            "/.well-known/mcp/server-card.json",
            "/.well-known/mcp/registry.json",
        ];
        let Some(page) = PAGES.iter().position(|page| *page == path) else {
            let plain = path.trim_end_matches('/');
            if plain != path && (["/mcp", AGENTS].contains(&plain) || PAGES.contains(&plain)) {
                let here = self.reached(call.peer).to_string();
                let here = here.strip_suffix(":80").unwrap_or(&here);
                let named = call.headers.get("host").filter(|host| is_host(host));
                let mark = if query.is_empty() { "" } else { "?" };
                let query = escaped(query);
                let target = format!("http://{}{plain}{mark}{query}", named.unwrap_or(here));
                return Reply::new(307, "").with("location", target);
            }
            return Reply::text(404, "Not Found");
        };
        if !matches!(*call.method, Method::GET | Method::HEAD) {
            return Reply::text(405, "Method Not Allowed").with("allow", "GET, HEAD");
        }
        let body = if page < 2 {
            obj! {
                "status" => "ok",
                "server" => obj! { "name" => catalog::SERVER_NAME, "version" => catalog::SERVER_VERSION },
                "protocolVersion" => catalog::protocol_version(),
            }
        } else {
            let tools = catalog::tools_cache_load().map_or_else(Vec::new, |tools| tools.to_vec());
            let tools = catalog::with_output_schema(tools);
            let card = catalog::server_card(&format!("http://{}", self.name), &tools);
            if page == 2 {
                card
            } else {
                catalog::registry(&[card])
            }
        };
        Reply::json(200, body.compact(false, false))
    }

    /// The person the Portal signed in for remote control. Nothing a header says about them is believed.
    fn signed_in(&self, headers: &Headers) -> Result<String, Reply> {
        let refuse = |status| {
            let body = r#"{"error":"remote control authorization required"}"#;
            let reply = Reply::json(status, body).with("cache-control", "no-store");
            if status == 401 {
                return Err(reply.with("www-authenticate", "Bearer"));
            }
            Err(reply)
        };
        let given: Vec<&str> = headers.all("authorization").collect();
        let bearer = |given: &str| given.to_lowercase().starts_with("bearer ");
        let [authorization] = given[..] else {
            return refuse(401);
        };
        if !bearer(authorization) {
            return refuse(401);
        }
        let person = match ask_portal(&self.settings, authorization) {
            Some(Some(person)) => person,
            Some(None) => return refuse(401),
            None => return refuse(503),
        };
        let user = person.s("user");
        let allowed = config().is_ok_and(|config| {
            config.at("mcp.agents.remote").is_some_and(|remote| {
                let named = |name: &Json| !user.is_empty() && name.as_str() == Some(user);
                remote.is_true("enabled") && remote.list("users").iter().any(named)
            })
        });
        if !(person.is_true("admin") && allowed) {
            return refuse(403);
        }
        Ok(user.to_owned())
    }

    /// The checks before every MCP request: a page in a browser must not reach this server.
    fn guard(&self, call: &Call) -> Option<Reply> {
        let headers = &call.headers;
        let kind = headers.get("content-type").unwrap_or_default();
        if *call.method == Method::POST && !kind.to_lowercase().starts_with("application/json") {
            return Some(Reply::new(400, "Invalid Content-Type header"));
        }
        if !self.guarded {
            return None;
        }
        let local = |value: &str, scheme: &str| {
            let value = value.to_lowercase();
            let parts = value.strip_prefix(scheme).and_then(|v| v.rsplit_once(':'));
            parts.is_some_and(|(name, port)| {
                let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
                digits && LOCAL.contains(&name)
            })
        };
        let host = headers.get("host").unwrap_or_default();
        if !local(host, "") {
            return Some(Reply::new(421, "Invalid Host header"));
        }
        let origins: Vec<&str> = headers.all("origin").collect();
        let good = match origins[..] {
            [] | [""] => true,
            [origin] => local(origin, "http://"),
            _ => false,
        };
        (!good).then(|| Reply::new(403, "Invalid Origin header"))
    }

    /// A request of the initialize era at /mcp. Err hands back the session whose stream the client opens.
    fn session(
        &self,
        call: &Call,
        id: Option<String>,
        body: &[u8],
    ) -> Result<Reply, (String, Arc<Live>)> {
        let mut sessions = lock(&self.sessions);
        // Whoever serves a request of a session holds it too.
        sessions.retain(|_, live| {
            Arc::strong_count(live) > 1 || lock(&live.idle_since).elapsed() < IDLE
        });
        let known = id.is_some();
        let (id, live) = match id {
            Some(id) => match sessions.get(&id) {
                Some(live) => (id, live.clone()),
                None => return Ok(invalid(404, "Session not found")),
            },
            None if sessions.len() >= MAX_SESSIONS => {
                let (code, message) = (proto::INTERNAL_ERROR, "Too many open sessions");
                return Ok(rpc_refusal(503, &Json::Null, code, message));
            }
            None => match token_hex(16) {
                Ok(id) => (id, Arc::new(Live::new())),
                Err(_) => return Ok(Reply::text(500, "Internal Server Error")),
            },
        };
        drop(sessions);
        if let Some(refused) = self.guard(call) {
            return Ok(refused);
        }
        let missing = || invalid(400, "Bad Request: Missing session ID");
        let reply = match *call.method {
            Method::POST => self.post(call, &self.handler, &live.wire, Some((&live, known)), body),
            Method::GET if !call.headers.accepts().1 => {
                invalid(406, "Not Acceptable: Client must accept text/event-stream")
            }
            Method::GET | Method::DELETE if !known => missing(),
            Method::GET => {
                // No event has an id, so nothing can be sent again.
                if call
                    .headers
                    .get("last-event-id")
                    .is_some_and(|id| !id.is_empty())
                {
                    return Ok(Reply::text(500, "Internal Server Error"));
                }
                let open = |stream: &Stream| self.owner(stream.peer) == Some(stream.caller);
                if !lock(&live.stream).as_ref().is_some_and(open) {
                    let sessions = lock(&self.sessions);
                    let streams = sessions.values().filter(|l| lock(&l.stream).is_some());
                    // A stream keeps its connection, and requests must still find a place.
                    if streams.count() >= self.limit / 2 {
                        return Ok(Reply::text(503, "Too many open event streams"));
                    }
                    return Err((id, live));
                }
                invalid(409, "Conflict: Only one SSE stream is allowed per session")
            }
            Method::DELETE => {
                lock(&self.sessions).remove(&id);
                live.end();
                Reply::json(200, "")
            }
            _ => invalid(405, "Method Not Allowed").with("allow", "GET, POST, DELETE"),
        };
        *lock(&live.idle_since) = Instant::now();
        if reply.status == 401 {
            return Ok(reply); // the account lost its right meanwhile
        }
        if !known && reply.status < 400 {
            lock(&self.sessions).insert(id.clone(), live);
        }
        Ok(reply.with(SESSION, self.sealed(call, &id)))
    }
    fn sealed(&self, call: &Call, id: &str) -> String {
        self.seal.close(id, &[&call.caller.0.to_string()])
    }
    /// The address at which PEER reached this server.
    fn reached(&self, peer: SocketAddr) -> SocketAddr {
        let mut here = self.here;
        if here.ip().is_unspecified() {
            here.set_ip(peer.ip()); // a local client calls such a server at the address it calls from
        }
        here
    }
    /// The account that holds the client's end, or None once the client has closed it.
    fn owner(&self, peer: SocketAddr) -> Option<Caller> {
        callers::owner(peer, self.reached(peer))
    }

    /// One message of the initialize era. LIVE is its session and whether the client named it.
    fn post(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        wire: &Arc<Session>,
        live: Option<(&Live, bool)>,
        body: &[u8],
    ) -> Reply {
        if !call.headers.accepts().0 {
            return invalid(406, "Not Acceptable: Client must accept application/json");
        }
        let kind = call.headers.get("content-type").unwrap_or_default();
        let mut kinds = kind.split(';').next().unwrap_or_default().split(',');
        if !kinds.any(|kind| kind.trim() == "application/json") {
            return invalid(
                415,
                "Unsupported Media Type: Content-Type must be application/json",
            );
        }
        let message = match std::str::from_utf8(body).map(proto::decode) {
            Ok(Ok(message)) => message,
            Ok(Err(bad)) if bad.error.code == proto::INVALID_REQUEST => {
                let message = "Body must be a single JSON-RPC message";
                return rpc_refusal(400, &bad.id, proto::INVALID_REQUEST, message);
            }
            bad => {
                let id = match body.strip_prefix(MARK).map(std::str::from_utf8) {
                    Some(Ok(text)) => match proto::decode(text) {
                        Ok(Message::Request(request)) => Some(request.id),
                        read => read.err().map(|bad| bad.id),
                    },
                    _ => bad.ok().and_then(Result::err).map(|bad| bad.id),
                };
                let id = id.unwrap_or(Json::Null);
                return rpc_refusal(400, &id, proto::PARSE_ERROR, "Parse error");
            }
        };
        let first = matches!(&message, Message::Request(asked) if asked.method == "initialize");
        if !first && live.is_some_and(|(_, known)| !known) {
            return invalid(400, "Bad Request: Missing session ID");
        }
        let request = match message {
            Message::Request(request) => request,
            message => {
                if let (Some((live, _)), Message::Notification { method, params }) =
                    (live, &message)
                {
                    let id = params.get("requestId");
                    if let Some(id) = id.filter(|_| method == "notifications/cancelled") {
                        let key = id_key(id);
                        let waiting = lock(&live.waiting);
                        // The client knows its request by the id that it gave, not by another spelling here.
                        for (id, caller) in waiting.iter().filter(|row| id_key(&row.0) == key) {
                            let _ = caller.send(Some(cancelled(id)));
                        }
                    }
                }
                wire.notice(message);
                return Reply::json(202, "");
            }
        };
        let (send, receive) = channel();
        let id = request.id.clone();
        if let Some((live, _)) = live {
            lock(&live.waiting).push((id.clone(), send.clone()));
        }
        let answer = self.run(call, handler, wire, request, send, &receive);
        if let Some((live, _)) = live {
            let mut waiting = lock(&live.waiting);
            if let Some(at) = waiting.iter().position(|row| row.0 == id) {
                waiting.swap_remove(at);
            }
        }
        match answer {
            Ok(Some(answer)) => Reply::json(200, answer.compact(false, false)),
            Err(RecvTimeoutError::Timeout) => {
                if live.is_none() {
                    wire.close();
                }
                Reply::refused(Refusal::Account)
            }
            _ => {
                let message = "Session terminated before the request completed";
                rpc_refusal(500, &Json::Null, proto::INTERNAL_ERROR, message)
            }
        }
    }

    /// Answer REQUEST on a thread of its own: the caller stops waiting when it loses its right or cancels, while a
    /// command that a tool has started runs to its end.
    fn run(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        wire: &Arc<Session>,
        request: Request,
        send: Sender<Answer>,
        receive: &Receiver<Answer>,
    ) -> Result<Answer, RecvTimeoutError> {
        let (handler, wire, http) = (handler.clone(), wire.clone(), call.http.clone());
        let work = move || {
            let answer = wire.answer(&*handler, &request, Some(http));
            let _ = send.send(Some(answer.unwrap_or_else(|| cancelled(&request.id))));
        };
        let started = std::thread::Builder::new().spawn(work);
        started.map_err(|_| RecvTimeoutError::Disconnected)?;
        WhileAllowed::new(|| call.still_allowed()).next(receive)
    }

    /// Send a session's own messages to its client until either ends; whether the connection goes on.
    fn stream(&self, call: &Call, conn: &Conn, id: &str, live: &Live) -> bool {
        let (send, messages) = channel();
        *lock(&live.stream) = Some(Stream {
            peer: call.peer,
            caller: call.caller,
            send,
        });
        let allowed = || self.owner(call.peer) == Some(call.caller) && call.still_allowed();
        let mut watch = Watch::new(&allowed);
        let end = if conn.last { "close" } else { "keep-alive" };
        let head = format!(
            "HTTP/1.1 200 OK\r\ncache-control: no-cache, no-transform\r\nconnection: {end}\r\n\
             content-type: text/event-stream\r\n{SESSION}: {}\r\nx-accel-buffering: no\r\n\
             date: {}\r\n",
            self.sealed(call, id),
            http_date(now() as i64)
        );
        let chunk = |event: &str| match conn.old {
            true => event.to_owned(),
            false => format!("{:x}\r\n{event}\r\n", event.len()),
        };
        let coding = ["transfer-encoding: chunked\r\n", ""][usize::from(conn.old)];
        let mut good = conn.write(format!("{head}{coding}\r\n").as_bytes(), &mut watch);
        let mut pinged = Instant::now();
        while good && !self.stopping.load(SeqCst) {
            let event = match messages.recv_timeout(RECHECK) {
                Ok(message) => {
                    let data = message.compact(false, false);
                    format!("event: message\r\ndata: {data}\r\n\r\n")
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if pinged.elapsed() >= PING => {
                    pinged = Instant::now();
                    ": ping\r\n\r\n".to_owned()
                }
                Err(RecvTimeoutError::Timeout) => String::new(),
            };
            let sent = event.is_empty() || conn.write(chunk(&event).as_bytes(), &mut watch);
            good = sent && watch.goes_on();
        }
        let ended = conn.old || good && conn.write(b"0\r\n\r\n", &mut watch);
        let mut stream = lock(&live.stream);
        if stream.as_ref().is_some_and(|open| open.peer == call.peer) {
            *stream = None;
        }
        ended && !conn.last
    }

    /// A request that brings its whole context: no session, and the headers must repeat what the body says.
    fn modern(&self, call: &Call, handler: &Arc<dyn Handler>, body: &[u8]) -> Reply {
        if let Some(refused) = self.guard(call) {
            return refused;
        }
        if *call.method != Method::POST {
            return Reply::new(405, "").with("allow", "POST");
        }
        let (json, stream) = call.headers.accepts();
        if !json {
            return Reply::new(406, "");
        }
        let refuse = |id: &Json, error: RpcError| {
            let status = match error.code {
                proto::METHOD_NOT_FOUND => 404,
                _ => 400,
            };
            let body = proto::reply(id, Err(error));
            Reply::json(status, body.compact(false, true))
        };
        let unread = |id: &Json| {
            let message = "Body must be a single JSON-RPC request or notification object";
            refuse(id, rpc_error(proto::INVALID_REQUEST, message))
        };
        let text = std::str::from_utf8(body.strip_prefix(MARK).unwrap_or(body)).unwrap_or_default();
        let version = call.headers.get(VERSION).unwrap_or_default();
        let request = match proto::decode(text) {
            Ok(Message::Request(request)) => request,
            Ok(Message::Notification { .. }) => {
                if strict_json(text).is_ok_and(|row| row.has("id")) {
                    return unread(&Json::Null);
                }
                return match proto::served(version) {
                    Ok(()) => Reply::new(202, ""),
                    Err(error) => refuse(&Json::Null, error),
                };
            }
            Ok(Message::Response { .. }) => return unread(&Json::Null),
            Err(bad) if bad.error.code == proto::PARSE_ERROR => {
                return refuse(&Json::Null, bad.error);
            }
            Err(bad) => return unread(&bad.id),
        };
        if request.method == "subscriptions/listen" && !stream {
            return Reply::new(406, "");
        }
        let checked = routing(&call.headers, &request)
            .and_then(|()| self.parameter_headers(call, handler, &request));
        if let Err(error) = checked {
            return refuse(&request.id, error);
        }
        if request.method == "initialize" {
            // Every other session answers that it has another era; here this is just no method.
            let mut error = rpc_error(proto::METHOD_NOT_FOUND, "Method not found");
            error.data = Some(Json::Str("initialize".into()));
            return refuse(&request.id, error);
        }
        let own = proto::valid_envelope(&request.params);
        let (send, receive) = channel();
        let wire = single(Era::Modern);
        match self.run(call, handler, &wire, request, send, &receive) {
            Ok(Some(answer)) => {
                let status = match answer.at("error.code") {
                    Some(Json::Int(proto::METHOD_NOT_FOUND)) => 404,
                    Some(Json::Int(proto::UNSUPPORTED_VERSION)) => 400,
                    // A handler's own complaint is an answer; one about the envelope is not.
                    Some(Json::Int(
                        proto::PARSE_ERROR | proto::INVALID_REQUEST | proto::INVALID_PARAMS,
                    )) if !own => 400,
                    _ => 200,
                };
                Reply::json(status, answer.compact(false, true))
            }
            Err(RecvTimeoutError::Timeout) => {
                wire.close();
                Reply::refused(Refusal::Account)
            }
            _ => Reply::text(500, "Internal Server Error"),
        }
    }

    /// Compare the Mcp-Param-* headers of a call with the arguments that the tool's schema mirrors in them.
    fn parameter_headers(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        request: &Request,
    ) -> Result<(), RpcError> {
        let empty = obj! {};
        let arguments = match request.params.get("arguments") {
            None | Some(Json::Null) => &empty,
            Some(given @ Json::Dict(_)) => given,
            Some(_) => return Ok(()),
        };
        let named = |row: &(String, String)| row.0.starts_with("mcp-param-");
        let nothing = arguments.rows().is_empty() && !call.headers.0.iter().any(named);
        if request.method != "tools/call" || nothing || !proto::valid_envelope(&request.params) {
            return Ok(());
        }
        let ctx = Ctx {
            http: Some(call.http.clone()),
            elicit: None,
            cancelled: Arc::default(),
        };
        let listed = handler.list_tools(&ctx).unwrap_or_else(|error| {
            eprintln!(
                "[mios-mcp] Mcp-Param header validation skipped: {}",
                error.message
            );
            obj! {}
        });
        let name = request.params.s("name");
        let tool = listed
            .list("tools")
            .iter()
            .find(|tool| tool.s("name") == name);
        match tool.and_then(|tool| tool.get("inputSchema")) {
            Some(schema) => mirrored(schema, arguments, &call.headers),
            None => Ok(()),
        }
    }
}

/// Who the Portal says holds this token, for the address of remote control on this machine: Some(None) when it
/// refuses, None when it gives no usable answer.
fn ask_portal(settings: &str, authorization: &str) -> Option<Option<Json>> {
    let settings = strict_json(&std::fs::read_to_string(settings).ok()?).ok()?;
    if !settings.get("hosted")?.truthy() {
        return None;
    }
    let (portal, host) = (settings.get("portal")?, settings.get("host")?);
    let url = format!(
        "{}/portal/session?host={}{AGENTS}",
        portal.as_str()?,
        host.as_str()?
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(PORTAL_ANSWER))
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None) // a proxy from the environment must not see the token
        .build()
        .into();
    let asked = agent.get(url).header("authorization", authorization);
    let mut answer = asked.call().ok()?;
    let status = answer.status().as_u16();
    let body = strict_json(&answer.body_mut().read_to_string().ok()?).ok()?;
    match status {
        200 if body.is_true("signed_in") && body.get("user").is_some_and(Json::truthy) => {
            Some(Some(body))
        }
        401 => Some(None),
        _ => None,
    }
}

fn mismatch<T>(message: String) -> Result<T, RpcError> {
    Err(rpc_error(HEADER_MISMATCH, message))
}

/// The routing headers appear once and say what the body says, for whoever reads only the headers.
fn routing(headers: &Headers, request: &Request) -> Result<(), RpcError> {
    let routes = [VERSION, "mcp-method", "mcp-name"];
    let mut seen = Vec::new();
    for (name, _) in headers.0.iter().filter(|row| routes.contains(&&*row.0)) {
        if seen.contains(&name) {
            return mismatch(format!("{name} header appears more than once"));
        }
        seen.push(name);
    }
    proto::envelope(&request.params, |version| {
        if headers.get(VERSION) != version.as_str() {
            return mismatch(format!(
                "{VERSION} header does not match the request envelope's protocol version"
            ));
        }
        if headers.get("mcp-method") != Some(&request.method) {
            return mismatch("mcp-method header does not match the request body's method".into());
        }
        let key = match request.method.as_str() {
            "tools/call" | "prompts/get" => "name",
            "resources/read" => "uri",
            _ => return Ok(()),
        };
        let given = headers.get("mcp-name").and_then(unwrapped);
        match request.params.get(key) {
            None | Some(Json::Null) => Ok(()),
            Some(Json::Str(name)) if given.as_ref() == Some(name) => Ok(()),
            _ => mismatch(format!(
                "mcp-name header does not match the request body's '{key}' parameter"
            )),
        }
    })
}

/// A header value, decoded when it is `=?base64?…?=`; None when that is malformed.
fn unwrapped(value: &str) -> Option<String> {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let packed = |value: &str| {
        let inner = value.strip_prefix("=?base64?")?.strip_suffix("?=")?;
        Some(inner.to_owned())
    };
    let Some(packed) = packed(value) else {
        return Some(value.to_owned());
    };
    let digits = packed.trim_end_matches('=');
    if packed.len() % 4 != 0 || packed.len() - digits.len() > 2 {
        return None;
    }
    let (mut bytes, mut held, mut bits) = (Vec::new(), 0u32, 0);
    for digit in digits.bytes() {
        let value = DIGITS.iter().position(|known| *known == digit)?;
        held = held << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    if held != 0 {
        return None; // two spellings of one value
    }
    String::from_utf8(bytes).ok()
}

/// The header's token and the property's type, by the path to the property.
type Mirrors<'a> = Vec<(Vec<&'a str>, &'a str, &'a str)>;
/// The properties a schema mirrors in headers; None when it says so wrongly anywhere, and then nothing is compared.
fn mirrors(schema: &Json) -> Option<Mirrors<'_>> {
    const ONE: [&str; 11] = [
        "items",
        "contains",
        "unevaluatedItems",
        "additionalProperties",
        "propertyNames",
        "unevaluatedProperties",
        "not",
        "if",
        "then",
        "else",
        "contentSchema",
    ];
    const LISTS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
    const MAPS: [&str; 4] = [
        "patternProperties",
        "dependentSchemas",
        "$defs",
        "definitions",
    ];
    let token = |text: &&str| {
        let good = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        !text.is_empty() && text.bytes().all(good)
    };
    let mut found: Mirrors = Vec::new();
    let mut left = vec![(Some(Vec::new()), schema)];
    while let Some((path, schema)) = left.pop() {
        if let Some(name) = schema.get("x-mcp-header") {
            let path = path.clone().filter(|path| !path.is_empty())?;
            let name = name.as_str().filter(token)?;
            let kind = schema.s("type");
            let known = |row: &(_, &str, _)| row.1.eq_ignore_ascii_case(name);
            if !["string", "integer", "boolean"].contains(&kind) || found.iter().any(known) {
                return None;
            }
            found.push((path, name, kind));
        }
        for (key, value) in schema.rows() {
            match value {
                Json::Dict(rows) if key == "properties" => {
                    for (name, below) in rows {
                        let path = path.as_ref().map(|path| [&path[..], &[name]].concat());
                        left.push((path, below));
                    }
                }
                Json::Dict(rows) if MAPS.contains(&&**key) => {
                    left.extend(rows.iter().map(|row| (None, &row.1)));
                }
                Json::List(rows) if LISTS.contains(&&**key) => {
                    left.extend(rows.iter().map(|row| (None, row)));
                }
                value if ONE.contains(&&**key) => left.push((None, value)),
                _ => {}
            }
        }
    }
    Some(found)
}

fn mirrored(schema: &Json, arguments: &Json, headers: &Headers) -> Result<(), RpcError> {
    for (path, token, kind) in mirrors(schema).unwrap_or_default() {
        let key = format!("{PARAM}{token}").to_lowercase();
        let given: Vec<&str> = headers.all(&key).collect();
        let argument = path.join(".");
        let refuse = |what: &str| mismatch(format!("{PARAM}{token} header {what}"));
        let differs = format!("does not match the request body's '{argument}' argument");
        if given.len() > 1 {
            return refuse("appears more than once");
        }
        let value = path.iter().try_fold(arguments, |node, key| node.get(key));
        let shown = match value {
            None | Some(Json::Null) if given.is_empty() => continue,
            None | Some(Json::Null) => {
                return refuse(&format!(
                    "is present but the request body's '{argument}' argument is absent"
                ));
            }
            Some(Json::List(_) | Json::Dict(_)) if given.is_empty() => continue,
            Some(Json::List(_) | Json::Dict(_)) => return refuse(&differs),
            Some(Json::Str(text)) => text.clone(),
            Some(value) => value.compact(false, false),
        };
        let Some(given) = given.first() else {
            return refuse(&format!(
                "is missing but the request body's '{argument}' argument is present"
            ));
        };
        let Some(given) = unwrapped(given) else {
            return refuse("carries a malformed base64 sentinel value");
        };
        let number = value.and_then(Json::number).filter(|n| n.fract() == 0.0);
        let same =
            match number.filter(|_| kind == "integer" && matches(r"-?[0-9]+(\.[0-9]+)?", &given)) {
                // 42 and 42.0 are one integer.
                Some(number) => {
                    let (whole, rest) = given.split_once('.').unwrap_or((&given, ""));
                    let exact = match value {
                        Some(Json::Int(value)) => whole.parse() == Ok(*value),
                        _ => whole.parse() == Ok(number),
                    };
                    exact && rest.bytes().all(|digit| digit == b'0')
                }
                None => given == shown,
            };
        if !same {
            return refuse(&differs);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;
    use tiny_http::{Response, Server};

    struct Echo(&'static str);
    impl Handler for Echo {
        fn list_tools(&self, _: &Ctx) -> Result<Json, RpcError> {
            let x = obj! { "type" => "string", "x-mcp-header" => "X" };
            let schema = obj! { "type" => "object", "properties" => obj! { "x" => x } };
            Ok(
                obj! { "tools" => arr![obj! { "name" => self.0, "inputSchema" => schema }], "ttlMs" => 0, "cacheScope" => "private" },
            )
        }
        fn call_tool(&self, ctx: &Ctx, name: &str, arguments: Json) -> Result<Json, RpcError> {
            let mut text = "None".to_owned();
            if name == "gate" {
                let gated = ["gate".to_owned()];
                if let Some(refused) = catalog::elicit_gate(ctx.elicit.as_deref(), name, &gated) {
                    text = refused;
                }
            } else {
                if let Some(seconds) = arguments.get("sleep").and_then(Json::number) {
                    std::thread::sleep(Duration::from_secs_f64(seconds));
                }
                let http = ctx.http.clone().unwrap();
                text = obj! { "name" => name, "args" => arguments, "without" => http.without, "user" => http.control_user }.dumps(false, true);
            }
            Ok(obj! { "content" => arr![obj! { "type" => "text", "text" => text }] })
        }
        fn has_resources(&self) -> bool {
            false
        }
        fn list_resources(&self, _: &Ctx) -> Result<Json, RpcError> {
            unreachable!()
        }
        fn read_resource(&self, _: &Ctx, _: &str) -> Result<Json, RpcError> {
            unreachable!()
        }
    }

    const HOME: &str = "host=127.0.0.1:9|content-type=application/json|accept=application/json";
    const DISCOVER: &str = r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;
    const PINGED: &str = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
    const GET: &str = "GET / HTTP/1.1\r\nHost: x\r\n\r\n";

    fn front() -> Front {
        Front {
            handler: Arc::new(Echo("echo")),
            control: Arc::new(Echo("agent")),
            name: "127.0.0.1:9".into(),
            here: "127.0.0.1:9".parse().unwrap(),
            limit: 16,
            guarded: true,
            settings: String::new(),
            seal: Seal::new().unwrap(),
            sessions: Mutex::default(),
            lines: Mutex::default(),
            changed: Condvar::new(),
            stopping: AtomicBool::new(false),
        }
    }
    /// The headers of "name=value|name=value".
    fn rows(text: &str) -> Vec<(String, String)> {
        let rows = text.split('|').filter_map(|row| row.split_once('='));
        rows.map(|row| (row.0.into(), row.1.into())).collect()
    }
    /// HOME with MORE; a value of MORE replaces the one there.
    fn call<'a>(method: &'a Method, more: &str) -> Call<'a> {
        let (mut headers, more) = (rows(HOME), rows(more));
        headers.retain(|row| more.iter().all(|new| new.0 != row.0));
        headers.extend(more);
        Call {
            method,
            headers: Headers(headers),
            http: HttpInfo::default(),
            peer: "127.0.0.1:8".parse().unwrap(),
            caller: (7, 0),
        }
    }
    fn ask(front: &Front, method: &Method, id: &str, more: &str, body: &str) -> (u16, String) {
        let id = Some(id.to_owned()).filter(|id| !id.is_empty());
        match front.session(&call(method, more), id, body.as_bytes()) {
            Ok(reply) => (reply.status, reply.body),
            Err(_) => (0, "stream".into()),
        }
    }
    fn open(front: &Front, capabilities: &str) -> String {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{capabilities},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
        );
        let reply = front.session(&call(&Method::POST, ""), None, body.as_bytes());
        let reply = reply.ok().unwrap();
        assert_eq!(reply.status, 200, "{}", reply.body);
        let sealed = &reply.headers.iter().find(|row| row.0 == SESSION).unwrap().1;
        let other = front.seal.open(sealed, &["8"]);
        assert_eq!(other, None, "it is another account's");
        front.seal.open(sealed, &["7"]).unwrap()
    }
    fn error(id: &str, code: i64, message: &str) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":"{message}"}}}}"#)
    }
    fn input(bytes: &[u8]) -> Input {
        let mut input = Input::new();
        input.data = bytes.to_vec();
        input
    }

    #[test]
    fn requests_are_read_and_judged_by_the_rules() {
        let front = front();
        let to = |host: &str, query: &str| {
            let reply = front.page(
                &call(&Method::GET, &format!("host={host}")),
                "/health/",
                query,
            );
            assert_eq!(reply.status, 307, "{host}");
            reply.headers[0].1.clone()
        };
        for host in "a|A_b.:0080|[::1]|[::1]:5|[v1.a]:1|a%zz|a:65535".split('|') {
            assert_eq!(to(host, ""), format!("http://{host}/health"));
        }
        // A redirect leads to this server only.
        let foreign = "|a:|a:x|a:+1|a:65536|a b|evil/x|u@evil|a?b|a#b|::1|[::1|[zz]:1|[1.2.3.4]:1|[fe80::1%25e]:1|\u{e9}";
        for host in foreign.split('|') {
            assert_eq!(to(host, ""), "http://127.0.0.1:9/health", "{host}");
        }
        assert_eq!(to("a", "x='<\"%20#?"), "http://a/health?x='%3C%22%20#?");

        for (path, plain) in [
            ("/%68ealth", "/health"),
            ("/mcp%2Fagents%2f", "/mcp/agents/"),
            ("/%+5/%zz%4", "/%+5/%zz%4"),
            ("/%%2541%", "/%%41%"),
            ("/%c3%A9", "/\u{c3}\u{a9}"),
        ] {
            assert_eq!(unescaped(path), plain, "{path}");
        }
        for (seconds, text) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
            (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
            (1_798_761_599, "Thu, 31 Dec 2026 23:59:59 GMT"),
        ] {
            assert_eq!(http_date(seconds), text, "{seconds}");
        }

        // A page of another site is refused.
        for (more, refusal) in [
            ("host=LOCALHOST:99", None),
            ("host=[::1]:1|origin=HTTP://127.0.0.1:5", None),
            ("origin=", None),
            ("host=localhost", Some(421)),
            ("host=evil.test:80", Some(421)),
            ("host=evil.test:80|content-type=text/plain", Some(400)),
            ("origin=null", Some(403)),
            ("origin=http://localhost", Some(403)),
            ("origin=https://localhost:3", Some(403)),
            ("origin=http://localhost:x", Some(403)),
            (
                "origin=http://localhost:3|origin=http://localhost:3",
                Some(403),
            ),
        ] {
            let refused = front.guard(&call(&Method::POST, more));
            assert_eq!(refused.map(|reply| reply.status), refusal, "{more}");
        }

        // A modern request repeats itself in its headers.
        let now = "2026-07-28";
        let (discover, calls) = ("mcp-method=server/discover", "mcp-method=tools/call");
        let twice = format!("{discover}|{discover}");
        let marked = format!("\u{feff}{DISCOVER}");
        let method = |name: &str| DISCOVER.replace("server/discover", name);
        let (nope, first, tool) = (method("nope"), method("initialize"), method("tools/call"));
        let old = DISCOVER.replace(now, "2030-01-01");
        let note = r#"{"jsonrpc":"2.0","method":"notifications/x"}"#;
        let null = note.replace('}', r#","id":null}"#);
        let full = r#""params":{"name":"echo","arguments":{"x":"a"},"#;
        let full = tool.replace(r#""params":{"#, full);
        let named = format!("{calls}|mcp-name==?base64?ZWNobw==?=");
        let mirroring = format!("{named}|mcp-param-x=a");
        let plain = format!("{calls}|mcp-name=echo|mcp-param-x=a");
        let [listing, renamed] = [("tools/call", "tools/list"), ("=echo", "=y")]
            .map(|(from, to)| plain.replace(from, to));
        for (version, more, body, status, code) in [
            (now, discover, DISCOVER, 200, None),
            (now, discover, &marked, 200, None),
            (now, "", DISCOVER, 400, Some(-32020)),
            (now, &twice, DISCOVER, 400, Some(-32020)),
            (now, "accept=text/html", DISCOVER, 406, None),
            (now, "mcp-method=nope", &nope, 404, Some(-32601)),
            // This era has no such method. That is no quarrel about versions, which a client answers by another attempt.
            (now, "mcp-method=initialize", &first, 404, Some(-32601)),
            ("2030-01-01", discover, &old, 400, Some(-32022)),
            (now, "", "{", 400, Some(-32700)),
            (now, "", note, 202, None),
            (now, "", &null, 400, Some(-32600)),
            // The envelope is good, so the complaint about the call is an answer.
            (now, calls, &tool, 200, Some(-32602)),
            (now, calls, &full, 400, Some(-32020)),
            (now, &mirroring, &full, 200, None),
            (now, &named, &full, 400, Some(-32020)),
            (now, &plain, &full, 200, None),
            (now, &listing, &full, 400, Some(-32020)),
            (now, &renamed, &full, 400, Some(-32020)),
        ] {
            let call = call(&Method::POST, &format!("{VERSION}={version}|{more}"));
            let reply = front.modern(&call, &front.handler, body.as_bytes());
            let answer = strict_json(&reply.body).unwrap_or(Json::Null);
            let given = answer.at("error.code").and_then(Json::number);
            let given = (reply.status, given.map(|code| code as i64));
            assert_eq!(given, (status, code), "{version} {more} {body}");
        }

        // Mirrored arguments are compared like the SDK does.
        let schema = r#"{"properties":{"x":{"type":"string","x-mcp-header":"X"},"n":{"type":"integer","x-mcp-header":"N"},"b":{"type":"boolean","x-mcp-header":"B"},"o":{"properties":{"y":{"type":"string","x-mcp-header":"Y"}}}}}"#;
        let schema = strict_json(schema).unwrap();
        let differs = "does not match the request body's 'n' argument";
        let list = "does not match the request body's 'x' argument";
        let malformed = "carries a malformed base64 sentinel value";
        let absent = "is present but the request body's 'o.y' argument is absent";
        let missing = "is missing but the request body's 'x' argument is present";
        for (arguments, given, refusal) in [
            (r#"{"n":42}"#, "n=42.0", ""),
            (r#"{"n":42}"#, "n=42.5", differs),
            (r#"{"n":42.0}"#, "n=042", ""),
            (r#"{"n":true}"#, "n=1", differs),
            (r#"{"n":"7"}"#, "n=7.0", differs),
            (r#"{"n":1.5}"#, "n=1.5", ""),
            (r#"{"b":true}"#, "b=true", ""),
            (r#"{"o":{"y":"é"}}"#, "y==?base64?w6k=?=", ""),
            (r#"{"o":{"y":"é"}}"#, "y==?base64?w6l=?=", malformed),
            (r#"{"o":{"y":"é"}}"#, "y==?base64?w6k?=", malformed),
            (r#"{"o":3}"#, "y=3", absent),
            (r#"{"x":[1]}"#, "", ""),
            (r#"{"x":[1]}"#, "x=1", list),
            (r#"{"x":"a"}"#, "", missing),
            (r#"{"x":"a"}"#, "x=a|x=a", "appears more than once"),
        ] {
            let headers = rows(given).into_iter();
            let headers = Headers(
                headers
                    .map(|r| (format!("mcp-param-{}", r.0), r.1))
                    .collect(),
            );
            let refused = mirrored(&schema, &strict_json(arguments).unwrap(), &headers).err();
            let refused = refused.map(|error| error.message).unwrap_or_default();
            let what = refused.split_once(" header ").map_or("", |parts| parts.1);
            assert_eq!(what, refusal, "{arguments} {given}");
        }
        // A schema that mirrors wrongly mirrors nothing.
        for schema in [
            r#"{"properties":{"x":{"type":"string","x-mcp-header":"X"},"y":{"type":"string","x-mcp-header":"x"}}}"#,
            r#"{"properties":{"x":{"type":"number","x-mcp-header":"X"}}}"#,
            r#"{"allOf":[{"properties":{"x":{"type":"string","x-mcp-header":"X"}}}]}"#,
            r#"{"properties":{"x":{"type":"string","x-mcp-header":"a b"}}}"#,
        ] {
            assert!(mirrors(&strict_json(schema).unwrap()).is_none(), "{schema}");
        }

        // The same requests are good as for the Python server.
        for (text, good) in [
            ("GET / HTTP/1.1\nHost: x", true),
            ("GET / HTTP/1.1", false),
            ("GET / HTTP/1.0\nX: y", true),
            ("GET / HTTP/1.1\nHost: x\nHost: x", false),
            ("GET  / HTTP/1.1\nHost: x", false),
            ("GET / HTTP/1.1 \nHost: x", false),
            ("GET / http/1.1\nHost: x", false),
            ("GET / HTTP/1.10\nHost: x", false),
            ("GET /\u{e9} HTTP/1.1\nHost: x", false),
            ("G(T / HTTP/1.1\nHost: x", false),
            ("GET / HTTP/1.1\nHost : x", false),
            ("GET / HTTP/1.1\nHost: x\nnothing", false),
            ("GET / HTTP/1.1\nHost: x\nX: a\0b", false),
            ("GET / HTTP/1.1\n Host: x", false),
            ("GET / HTTP/1.1\nHost: x\nExpect: foo", true),
            ("GET / HTTP/1.1\nHost: x\nTransfer-Encoding: gzip", false),
            (
                "GET / HTTP/1.1\nHost: x\nTransfer-Encoding: chunked\nTransfer-Encoding: chunked",
                false,
            ),
            ("GET / HTTP/1.0\nContent-Length: 7\nContent-Length: 7", true),
            ("GET / HTTP/1.0\nContent-Length: 7, 7", true),
            ("GET / HTTP/1.0\nContent-Length: 7, 8", false),
            ("GET / HTTP/1.0\nContent-Length: +7", false),
            ("GET / HTTP/1.0\nContent-Length:", false),
            ("GET / HTTP/1.0\nContent-Length: 99999999999999999999", true),
            (
                "GET / HTTP/1.0\nContent-Length: 999999999999999999999",
                false,
            ),
        ] {
            let text = format!("{text}\n\n");
            for text in [text.replace('\n', "\r\n"), text] {
                let head = input(text.as_bytes()).head();
                assert_eq!(head.is_ok_and(|head| head.is_some()), good, "{text:?}");
            }
        }
        let folded = b"POST /a HTTP/1.1\nHost: x\nX: a\n \t b \nY: \xe9\nConnection: x, Close\nExpect: 100-Continue\n\n";
        let head = input(folded).head().unwrap().unwrap();
        assert_eq!(head.headers.get("x"), Some("a b"));
        assert_eq!(head.headers.get("y"), Some("\u{e9}"));
        assert!(head.close && head.waits && !head.old);
        for (bytes, waits) in [
            (&b"\x16\x03\x01"[..], false),
            (b"\r\nGET / HTTP/1.1\r\n", false),
            (&[b'a'; HEAD_LIMIT], true),
            (&[b'a'; HEAD_LIMIT + 1], false),
        ] {
            let start = &bytes[..bytes.len().min(20)];
            match input(bytes).head() {
                Ok(head) => assert!(waits && head.is_none(), "{start:?}"),
                Err(_) => assert!(!waits, "{start:?}"),
            }
        }

        for (given, held) in [
            ("x=1", ""),
            ("mios-without=desktop", "desktop"),
            ("mios-without=desktop|mios-without=", "desktop,"),
            ("mios-without=|mios-without=desktop", ",desktop"),
        ] {
            assert_eq!(Headers(rows(given)).held(), held, "{given}");
        }

        // A body ends where it says.
        let chunked = "Transfer-Encoding: chunked";
        let trailed = "5;a=b\r\nhello\r\n03 \r\nyou\r\n0\r\nT: x\r\n\r\n";
        // An offer to upgrade changes nothing.
        let upgrade = "Connection: Upgrade\r\nContent-Length: 5";
        for (headers, sent, body) in [
            ("X: y", "", Some("")),
            ("Content-Length: 5", "hello", Some("hello")),
            (upgrade, "hello", Some("hello")),
            (chunked, trailed, Some("helloyou")),
            (chunked, "0\r\n\r\n", Some("")),
            (chunked, "5\r\nhelloX\r\n", None),
            (chunked, "\r\n", None),
            (chunked, "-1\r\n", None),
            (chunked, "000000000000000000001\r\n", None),
            (chunked, "0\r\nno header\r\n\r\n", None),
        ] {
            let text = format!("POST / HTTP/1.1\r\nHost: x\r\n{headers}\r\n\r\n{sent}NEXT");
            // It may come in one piece or byte by byte.
            for size in [text.len(), 1] {
                let mut input = Input::new();
                let mut left = text.as_bytes();
                let mut read = |input: &mut Input| {
                    assert!(input.fill(left.by_ref().take(size as u64)).unwrap() > 0)
                };
                while input.head().unwrap().is_none() {
                    read(&mut input);
                }
                let mut got = Vec::new();
                let whole = loop {
                    match input.step() {
                        Ok(Step::More) => read(&mut input),
                        Ok(Step::Data(piece)) => got.extend(&input.data[piece]),
                        Ok(Step::End) => break Some(String::from_utf8(got).unwrap()),
                        Err(Bad) => break None,
                    }
                };
                assert_eq!(whole.as_deref(), body, "{headers} {sent:?}");
                if whole.is_some() {
                    let rest = [input.rest(), left].concat();
                    assert_eq!(rest, b"NEXT", "{headers} {sent:?}");
                }
            }
        }
    }

    #[test]
    fn sessions_connections_and_sign_in_work_live() {
        sessions();
        least_worth();
        connections();
        strangers();
        sign_in();
    }

    fn sessions() {
        let front = front();
        let (get, post, put, delete) = (Method::GET, Method::POST, Method::PUT, Method::DELETE);
        let bad = |message: &str| error("null", -32600, message);
        let missing = bad("Bad Request: Missing session ID");
        let single = "Body must be a single JSON-RPC message";
        let no_events = bad("Not Acceptable: Client must accept text/event-stream");
        let no_json = bad("Not Acceptable: Client must accept application/json");
        let no_type = bad("Unsupported Media Type: Content-Type must be application/json");
        let capital = "content-type=Application/JSON";
        let marked = "\u{feff}{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"initialize\"}";
        let ancient = r#"{"jsonrpc":"1.0","id":9,"method":"initialize"}"#;
        let unread = |id| error(id, -32700, "Parse error");
        let check = |id: &str, table: &[(&Method, &str, &str, u16, String)]| {
            for (method, more, text, status, answer) in table {
                let given = ask(&front, method, id, more, text);
                assert_eq!(given, (*status, answer.clone()), "{method} {more} {text}");
            }
        };
        check(
            "",
            &[
                (&post, "", PINGED, 400, missing.clone()),
                (&get, "accept=text/*", "", 400, missing.clone()),
                (&delete, "", "", 400, missing),
                (&put, "", "", 405, bad("Method Not Allowed")),
                (&get, "", "", 406, no_events),
                (&post, "accept=text/html", "{", 406, no_json),
                (&post, capital, "{", 415, no_type),
                (&post, "", "{", 400, unread("null")),
                (&post, "", marked, 400, unread("9")),
                (&post, "", "[]", 400, bad(single)),
                (&post, "", ancient, 400, error("9", -32600, single)),
            ],
        );
        let none = lock(&front.sessions).is_empty();
        assert!(none, "a refused request leaves no session");
        let pong = r#"{"jsonrpc":"2.0","id":2,"result":{}}"#;
        let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        check(
            &open(&front, "{}"),
            &[
                (&post, "", PINGED, 200, pong.into()),
                (&post, "", note, 202, String::new()),
                (&get, "accept=text/*", "", 0, "stream".into()),
                (&delete, "", "", 200, String::new()),
                (&post, "", PINGED, 404, bad("Session not found")),
            ],
        );

        // A cancelled or ended call is answered at once.
        let id = open(&front, r#"{"elicitation":{}}"#);
        let slow = r#"{"jsonrpc":"2.0","id":"5","method":"tools/call","params":{"name":"echo","arguments":{"sleep":3}}}"#;
        let run = |method: &Method, body: &str| {
            std::thread::scope(|scope| {
                let start = Instant::now();
                let asked = scope.spawn(|| ask(&front, &post, &id, "", slow));
                let waits = || !lock(&lock(&front.sessions)[&id].waiting).is_empty();
                while !waits() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                ask(&front, method, &id, "", body);
                let answer = asked.join().unwrap();
                assert!(start.elapsed() < Duration::from_secs(2), "{method}");
                answer
            })
        };
        let cancel =
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}"#;
        let (status, body) = run(&post, cancel);
        let cancelled = r#""id":"5","error":{"code":-32800,"message":"Request cancelled""#;
        assert!(status == 200 && body.contains(cancelled), "{status} {body}");
        // A question nobody can see is not waited for, and the tool does not run.
        let refused = ask(&front, &post, &id, "", &slow.replace("echo", "gate")).1;
        let unseen = "elicitation failed: no event stream is open";
        assert!(refused.contains(unseen), "{refused}");
        let ended = "Session terminated before the request completed";
        assert_eq!(run(&delete, ""), (500, error("null", -32603, ended)));

        // An idle session ends and one in use does not.
        let (idle, used) = (open(&front, "{}"), open(&front, "{}"));
        let held = lock(&front.sessions)[&used].clone();
        // None: this machine has not been up that long.
        if let Some(long_ago) = Instant::now().checked_sub(IDLE) {
            for live in lock(&front.sessions).values() {
                *lock(&live.idle_since) = long_ago;
            }
            for (id, status) in [(&idle, 404), (&used, 200)] {
                assert_eq!(ask(&front, &post, id, "", PINGED).0, status);
            }
        }
        drop(held);

        // Streams leave places for requests.
        let id = open(&front, "{}");
        for at in 0..=front.limit / 2 {
            let asked = ask(&front, &get, &id, "accept=*/*", "").0;
            assert_eq!(asked, [0, 503][usize::from(at == front.limit / 2)], "{at}");
            let other = open(&front, "{}");
            *lock(&lock(&front.sessions)[&other].stream) = Some(Stream {
                peer: front.here,
                caller: (7, 0),
                send: channel().0,
            });
        }
    }

    /// The connection of least worth makes room.
    fn least_worth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut lines = Lines::default();
        let now = Instant::now();
        let old = now.checked_sub(Duration::from_millis(500)).unwrap();
        let table = [
            (State::Busy, old, false, true),
            (State::Waiting, now, true, false),
            (State::Waiting, old, true, false),
            (State::Waiting, now, false, true),
            (State::Waiting, old, false, true),
            (State::Waiting, now, false, false),
        ];
        for (id, (state, since, new, admitted)) in (0..).zip(table) {
            let line = Line {
                stream: Arc::new(TcpStream::connect(listener.local_addr().unwrap()).unwrap()),
                state,
                since,
                new,
                admitted,
            };
            lines.open.insert(id, line);
        }
        for gone in [5, 4, 3, 2, 1] {
            lines.make_room();
            lines.make_room(); // no second one while the first is on its way
            let ended = lines.open.iter().filter(|row| row.1.state == State::Ended);
            assert_eq!(ended.map(|row| *row.0).collect::<Vec<_>>(), [gone]);
            lines.open.remove(&gone);
        }
        lines.make_room();
        assert!(lines.open[&0].state == State::Busy, "work is not ended");
    }

    /// A server at work with room for 16 connections. Whom it admits depends on this machine, but it answers.
    fn connections() {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        let mut front = front();
        front.here = listener.local_addr().unwrap();
        let front = Arc::new(front);
        let (server, taken) = (front.clone(), listener.clone());
        std::thread::spawn(move || server.accept(&taken));
        let client = |text: &str| {
            let mut client = TcpStream::connect(front.here).unwrap();
            let limit = Some(Duration::from_secs(10));
            client.set_read_timeout(limit).unwrap();
            client.write_all(text.as_bytes()).unwrap();
            client
        };
        let answered = |text: &str| {
            let mut start = [0; 9];
            client(text).read_exact(&mut start).is_ok() && &start == b"HTTP/1.1 "
        };

        // A claimed body that never comes keeps nothing.
        for size in ["5000000000", "99999999999999999999"] {
            let text = GET.replace("\r\n\r\n", &format!("\r\nContent-Length: {size}\r\n\r\nab"));
            for at in 0..20 {
                assert!(answered(&text), "{size} {at}");
            }
        }
        let start = Instant::now();
        while !lock(&front.lines).open.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }

        // A client that reads no answer is not read either.
        let mut deaf = client("");
        let limit = Some(Duration::from_millis(500));
        deaf.set_write_timeout(limit).unwrap();
        let (many, mut sent) = (GET.repeat(1000), 0);
        while let Ok(size) = deaf.write(many.as_bytes()) {
            sent += size;
            assert!(sent < 64 << 20, "all of it was taken");
        }
        drop(deaf);

        // Clients that only wait cannot keep others out.
        let mut idle: Vec<_> = (0..40).map(|at| client(["", "GET /"][at % 2])).collect();
        for at in 0..40 {
            assert!(answered(GET), "{at}");
        }
        assert!(lock(&front.lines).open.len() <= 16);
        let ended = idle[0].read(&mut [0; 9]).is_ok_and(|size| size == 0);
        assert!(ended, "the first one made room");
    }

    /// Nothing that a caller without an account here sends gets it further than the refusal.
    fn strangers() {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        let front = Arc::new(front()); // it looks for its callers at another address, where nobody holds one
        let (server, taken) = (front.clone(), listener.clone());
        std::thread::spawn(move || server.accept(&taken));
        let forged =
            "X-Forwarded-For: 127.0.0.1\r\nForwarded: for=127.0.0.1\r\nX-Forwarded-User: root\r\n\
            X-MiOS-User: user\r\nAuthorization: Bearer x\r\nCookie: mios_portal=x\r\n\
            Tailscale-User-Login: owner@example.com\r\n";
        let session = "Mcp-Session-Id: s1\r\nAccept: text/event-stream\r\n";
        for path in ["/mcp", "/health", "/a2a", "/input/click", AGENTS] {
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"] {
                for headers in ["", forged, session] {
                    let mut caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
                    let head = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}");
                    let text = format!("{head}Content-Length: 2\r\n\r\n{{}}");
                    caller.write_all(text.as_bytes()).unwrap();
                    let mut start = [0; 13];
                    caller.read_exact(&mut start).unwrap();
                    assert_eq!(&start, b"HTTP/1.1 401 ", "{head}");
                }
            }
        }
    }

    /// Over a real connection, a session id opens only for the account it was given to.
    #[test]
    fn a_session_stays_with_the_account_that_opened_it() {
        // Whether this account may call is read from the settings once per process, so a second one gets the shipped ones.
        const CHILD: &str = "MIOS_TEST_SESSION_OWNER";
        if std::env::var_os(CHILD).is_none() {
            let shipped = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../usr/share/mios/mios.toml"
            );
            let name = "front::http::tests::a_session_stays_with_the_account_that_opened_it";
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "--nocapture", name]).env(CHILD, "1");
            child.env("MIOS_VENDOR_TOML", shipped);
            for none in ["MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML", "MIOS_HOST_TOML_D"] {
                child.env(none, "/nonexistent");
            }
            let done = child.output().unwrap();
            let told = String::from_utf8_lossy(&[done.stdout, done.stderr].concat()).into_owned();
            assert!(done.status.success() && told.contains("1 passed"), "{told}");
            return;
        }
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        let mut front = front();
        front.here = listener.local_addr().unwrap();
        let front = Arc::new(front);
        let (server, taken) = (front.clone(), listener.clone());
        std::thread::spawn(move || server.accept(&taken));
        // The status and the session id of the answer.
        let ask = |method: &str, id: &str, body: &str| {
            let mut client = TcpStream::connect(front.here).unwrap();
            let limit = Some(Duration::from_secs(10));
            client.set_read_timeout(limit).unwrap();
            let (here, size) = (front.here, body.len());
            let text = format!(
                "{method} /mcp HTTP/1.1\r\nHost: {here}\r\nAccept: application/json, text/event-stream\r\n\
                 Content-Type: application/json\r\n{id}Content-Length: {size}\r\n\r\n{body}"
            );
            client.write_all(text.as_bytes()).unwrap();
            let (mut head, mut byte) = (Vec::new(), [0]);
            while !head.ends_with(b"\r\n\r\n") {
                client.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let head = String::from_utf8(head).unwrap();
            let given = head.lines().filter_map(|line| line.split_once(": "));
            let mut given = given.filter(|row| row.0.eq_ignore_ascii_case(SESSION));
            let status: u16 = head[9..12].parse().unwrap();
            (status, given.next().map(|row| row.1.to_owned()))
        };
        let start = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
        let (status, sealed) = ask("POST", "", start);
        assert_eq!(status, 200);
        let sealed = sealed.unwrap();
        let (own, _) = sealed.rsplit_once('.').unwrap();
        assert!(lock(&front.sessions).contains_key(own), "{own}");
        // SAFETY: geteuid has no failure mode.
        let other = unsafe { libc::geteuid() } + 1;
        let others = [
            "s1".to_owned(),
            own.to_owned(),
            format!("{own}.{}", "0".repeat(64)),
            front.seal.close(own, &[&other.to_string()]),
            format!("{sealed}\r\nMcp-Session-Id: {own}"),
        ];
        for method in ["POST", "GET", "DELETE"] {
            for (id, status) in others.iter().map(|id| (id, 404)).chain([(&sealed, 200)]) {
                let id = format!("Mcp-Session-Id: {id}\r\n");
                assert_eq!(ask(method, &id, PINGED).0, status, "{method} {id}");
            }
        }
    }

    /// Only the portal says who controls the agents.
    fn sign_in() {
        let portal = Server::http("127.0.0.1:0").unwrap();
        let settings = tempfile::NamedTempFile::new().unwrap();
        let mut front = front();
        front.settings = settings.path().display().to_string();
        let refusal = |given: &str| {
            let reply = front.signed_in(&call(&Method::POST, given).headers);
            let reply = reply.unwrap_err();
            let bearer = ("www-authenticate", "Bearer".into());
            assert_eq!(reply.headers.contains(&bearer), reply.status == 401);
            reply.status
        };
        let token = "authorization=bearer t";
        let twice = format!("{token}|{token}");
        for given in ["", "authorization=Basic t", &twice] {
            assert_eq!(refusal(given), 401, "{given}");
        }
        assert_eq!(refusal(token), 503, "no settings");
        let write = |hosted: bool| {
            let at = portal.server_addr();
            let text = format!(r#"{{"hosted":{hosted},"host":"ai.test","portal":"http://{at}"}}"#);
            std::fs::write(settings.path(), text).unwrap();
        };
        write(false);
        assert_eq!(refusal(token), 503, "not hosted here");
        write(true);
        let answers = [
            (401, "{}", 401),
            (401, "no", 503),
            (500, "{}", 503),
            (200, r#"{"signed_in":true,"user":""}"#, 503),
            (200, r#"{"signed_in":false,"user":"ann"}"#, 503),
            (200, r#"{"signed_in":true,"user":5,"admin":true}"#, 403),
            (200, r#"{"signed_in":true,"user":"ann","admin":false}"#, 403),
        ];
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (status, body, _) in answers {
                    let asked = portal.recv().unwrap();
                    assert_eq!(asked.url(), "/portal/session?host=ai.test/mcp/agents");
                    let mut headers = asked.headers().iter();
                    let token = headers.find(|h| h.field.equiv("authorization"));
                    assert_eq!(token.unwrap().value.as_str(), "bearer t");
                    let answer = Response::from_string(body).with_status_code(status);
                    asked.respond(answer).unwrap();
                }
            });
            for (_, body, status) in answers {
                assert_eq!(refusal(token), status, "{body}");
            }
        });
    }
}
