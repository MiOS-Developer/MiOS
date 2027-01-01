// AI-hint: Open WebUI's front door for people and for its shared tailnet name: relays everything to Open WebUI on loopback and signs in, through its secret trusted header, only the person the Portal's session or the kernel names.
// AI-related: usr/lib/systemd/system/mios-owui-signin.service, src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs, src/mios-rs/mios-runtime/src/shared/mios_callers.rs, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml
use crate::{
    shared::{
        mios_callers,
        mios_owui_accounts::{self as accounts, Settings},
    },
    support::{at, Outcome},
};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    io::{self, BufRead, BufReader, Cursor, Error, ErrorKind, Read, Write},
    net::{IpAddr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    os::{
        fd::AsRawFd,
        unix::fs::{DirEntryExt, MetadataExt},
    },
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc,
    },
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-signin", main)];

const NAME: &str = "mios-owui-signin";
/// Hop-by-hop headers and the ones the relay writes itself.
const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "host",
];
/// Every header a client sends under this beginning is removed.
const PREFIX: &str = "x-mios-signin-";
/// Which person this browser's Open WebUI login belongs to.
const MARK: &str = "mios_owui_person";
/// systemd puts every login of uid N under user-N.slice/.
const CGROUPS: &str = "/sys/fs/cgroup/user.slice";
/// The Portal's answer, a kept connection's next request, and open requests after a stop signal.
const ANSWER: Duration = Duration::from_secs(5);
/// Reaching Open WebUI, and its answer to a websocket.
const CONNECT: Duration = Duration::from_secs(10);
/// A peer that is gone without a word is noticed after twice this long.
const ALIVE_S: libc::c_int = 20;
const HEAD_MAX: u64 = 64 << 10;

/// Requests being answered. An open websocket does not hold up a stop.
static BUSY: AtomicUsize = AtomicUsize::new(0);

type Conn = BufReader<TcpStream>;
/// Lower-case names. Each char is one byte on the wire, so every value passes unchanged.
type Headers = Vec<(String, String)>;

fn latin(bytes: &[u8]) -> String {
    bytes.iter().map(|b| *b as char).collect()
}

fn wire(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

fn invalid() -> Error {
    ErrorKind::InvalidData.into()
}

fn line(from: &mut impl BufRead) -> io::Result<String> {
    let mut text = Vec::new();
    from.take(HEAD_MAX).read_until(b'\n', &mut text)?;
    match text.pop() {
        Some(b'\n') => {
            text.pop_if(|last| *last == b'\r');
            Ok(latin(&text))
        }
        Some(_) if text.len() as u64 + 1 == HEAD_MAX => Err(invalid()),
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
    size.ok_or_else(invalid)
}

/// What is left of a message body.
#[derive(PartialEq)]
enum Left {
    Length(u64),
    Chunks,
    ToClose,
}

/// The head of an HTTP/1 message.
struct Message {
    start: String,
    headers: Headers,
    left: Left,
}

/// `left` is the framing when the head names none.
fn receive(from: &mut Conn, mut left: Left) -> io::Result<Message> {
    let mut start = line(from)?;
    if start.is_empty() {
        start = line(from)?;
    }
    let (mut headers, mut size) = (Headers::new(), start.len());
    loop {
        let row = line(from)?;
        if row.is_empty() {
            break;
        }
        size += row.len();
        let (name, value) = row.split_once(':').ok_or_else(invalid)?;
        let bad = |c: char| c.is_ascii_control() && c != '\t';
        if !token(name) || value.contains(bad) || size as u64 > HEAD_MAX {
            return Err(invalid());
        }
        let value = value.trim_matches([' ', '\t']);
        headers.push((name.to_ascii_lowercase(), value.to_owned()));
    }
    let mut length = None;
    for (name, value) in &headers {
        match name.as_str() {
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => left = Left::Chunks,
            "transfer-encoding" => return Err(invalid()),
            "content-length" => {
                let size = size_of(value, 10)?;
                if length.replace(size).is_some_and(|other| other != size) {
                    return Err(invalid());
                }
            }
            _ => {}
        }
    }
    if left == Left::Chunks {
        // Two framings in one head: only the one that counts goes on.
        headers.retain(|row| row.0 != "content-length");
    } else if let Some(size) = length {
        left = Left::Length(size);
    }
    Ok(Message {
        start,
        headers,
        left,
    })
}

impl Message {
    fn get(&self, name: &str) -> Option<&str> {
        let row = self.headers.iter().find(|row| row.0 == name);
        row.map(|row| row.1.as_str())
    }

    fn lists(&self, name: &str, word: &str) -> bool {
        let words = self.get(name).unwrap_or_default().split(',');
        words
            .into_iter()
            .any(|w| w.trim().eq_ignore_ascii_case(word))
    }
}

/// Passes a body on piece by piece as it comes. False when `to` takes no more, an error when `from` ends too soon or
/// `reader`, for whom it is, hangs up.
fn copy(
    from: &mut Conn,
    left: &mut Left,
    mut to: impl Write,
    chunked: bool,
    reader: Option<&TcpStream>,
) -> io::Result<bool> {
    let mut more = match left {
        Left::Length(size) => *size,
        Left::Chunks => 0,
        Left::ToClose => u64::MAX,
    };
    let mut piece = Vec::new();
    while more > 0 || *left == Left::Chunks {
        if let Some(reader) = reader.filter(|_| from.buffer().is_empty()) {
            let mut fds = [
                pollfd(from.get_ref(), libc::POLLIN),
                pollfd(reader, libc::POLLRDHUP),
            ];
            poll(&mut fds)?;
            if fds[1].revents != 0 {
                return Err(ErrorKind::ConnectionAborted.into());
            }
        }
        if more == 0 {
            let size = line(from)?;
            more = size_of(size.split(';').next().unwrap_or_default().trim(), 16)?;
            if more == 0 {
                while !line(from)?.is_empty() {}
                break;
            }
        }
        let data = from.fill_buf()?;
        let count = data.len().min(usize::try_from(more).unwrap_or(usize::MAX));
        if count == 0 {
            if *left == Left::ToClose {
                break;
            }
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let sent = if chunked {
            piece.clear();
            write!(piece, "{count:x}\r\n")?;
            piece.extend_from_slice(&data[..count]);
            piece.extend_from_slice(b"\r\n");
            to.write_all(&piece)
        } else {
            to.write_all(&data[..count])
        };
        if sent.is_err() {
            return Ok(false);
        }
        from.consume(count);
        more -= count as u64;
        // At once, so that nothing of this piece is left when the next wait begins.
        if more == 0 && *left == Left::Chunks && !line(from)?.is_empty() {
            return Err(invalid());
        }
    }
    *left = Left::Length(0);
    Ok(!chunked || to.write_all(b"0\r\n\r\n").is_ok())
}

fn pollfd(socket: &impl AsRawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        // Without events poll would still report a hang-up, again and again; it skips -1.
        fd: if events == 0 { -1 } else { socket.as_raw_fd() },
        events,
        revents: 0,
    }
}

fn poll(fds: &mut [libc::pollfd]) -> io::Result<()> {
    // SAFETY: the pointer and length describe one live slice.
    while unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
        let error = Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

/// Passes bytes both ways until one side ends.
fn tunnel(ends: [&Conn; 2]) -> io::Result<()> {
    // What came from each end and has not gone to the other one yet.
    let mut held = ends.map(|end| end.buffer().to_vec());
    let ends = ends.map(BufReader::get_ref);
    for end in ends {
        end.set_nonblocking(true)?;
    }
    let mut buffer = [0; 16 << 10];
    loop {
        let events = [0, 1].map(|i| {
            let read = if held[i].is_empty() { libc::POLLIN } else { 0 };
            read | if held[1 - i].is_empty() {
                0
            } else {
                libc::POLLOUT
            }
        });
        let mut fds = [0, 1].map(|i| pollfd(ends[i], events[i]));
        poll(&mut fds)?;
        for (i, mut end) in ends.into_iter().enumerate() {
            if fds[i].revents == 0 {
                continue;
            }
            if !held[1 - i].is_empty() {
                match end.write(&held[1 - i]) {
                    Ok(count) => drop(held[1 - i].drain(..count)),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
            if held[i].is_empty() {
                match end.read(&mut buffer) {
                    Ok(0) => return Ok(()),
                    Ok(count) => held[i].extend_from_slice(&buffer[..count]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

/// Connects and sends the head of a request. `patience` is also the time for each piece of the answer.
fn open(
    address: &str,
    start: &str,
    headers: &[(String, String)],
    connect: Duration,
    patience: Option<Duration>,
) -> io::Result<Conn> {
    let mut last = Error::from(ErrorKind::AddrNotAvailable);
    for target in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&target, connect) {
            Ok(socket) => {
                socket.set_nodelay(true)?;
                socket.set_read_timeout(patience)?;
                (&socket).write_all(&head(start, headers))?;
                return Ok(BufReader::new(socket));
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn head(start: &str, headers: &[(String, String)]) -> Vec<u8> {
    let mut text = format!("{start}\r\n");
    for (name, value) in headers {
        let _ = write!(text, "{name}: {value}\r\n");
    }
    wire(&(text + "\r\n"))
}

/// The head of the answer to a request with this method.
fn response(from: &mut Conn, method: &str) -> io::Result<(u16, Message)> {
    loop {
        let mut message = receive(from, Left::ToClose)?;
        let status = message.start.split(' ').nth(1).unwrap_or_default();
        let status = size_of(status, 10)? as u16;
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        if method == "HEAD" || matches!(status, 204 | 304) {
            message.left = Left::Length(0);
        }
        return Ok((status, message));
    }
}

/// The status line and headers of an answer, and whether the connection stays open after it.
fn answer_head(status: u16, headers: &mut Headers, keep: bool) -> Vec<u8> {
    let code = ureq::http::StatusCode::from_u16(status).ok();
    let reason = code.and_then(|code| code.canonical_reason());
    if !keep {
        headers.push(("connection".into(), "close".into()));
    }
    let start = format!("HTTP/1.1 {status} {}", reason.unwrap_or_default());
    head(&start, headers)
}

fn unquote(path: &str) -> String {
    let (mut out, mut rest) = (Vec::new(), path.as_bytes());
    while let Some((&first, after)) = rest.split_first() {
        let hex = |at: usize| after.get(at).and_then(|b| (*b as char).to_digit(16));
        match (first, hex(0), hex(1)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                rest = &after[2..];
            }
            _ => {
                out.push(first);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The target as the client wrote it; only bytes a URL may not hold are quoted.
fn quoted(target: &str) -> String {
    target.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"/%:@!$&'()*+,;=-._~?".contains(&byte) {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

/// The lower-case name and the port in a Host or an Origin.
fn authority(text: &str) -> Option<(String, Option<u16>)> {
    if text.contains(['/', '?', '#', '@', '\\']) {
        return None;
    }
    let (name, rest) = match text.strip_prefix('[') {
        Some(inner) => {
            let (name, rest) = inner.split_once(']')?;
            name.split('%').next()?.parse::<Ipv6Addr>().ok()?;
            (name, rest)
        }
        None => text.split_at(text.find(':').unwrap_or(text.len())),
    };
    let port = match rest.strip_prefix(':') {
        Some("") => None,
        Some(port) => Some(size_of(port, 10).ok()?.try_into().ok()?),
        None if rest.is_empty() => None,
        None => return None,
    };
    (!name.is_empty()).then(|| (name.to_lowercase(), port))
}

/// Whether a browser that sent this Host asked this machine by one of its own names. Any website can point its own name
/// at 127.0.0.1, and its page is then same-origin with what answers there; it can never choose an IP address or one of
/// these names as its Host.
fn local_name(host: &str, names: &[String]) -> bool {
    let Some((name, _)) = authority(host) else {
        return false;
    };
    let name = name.trim_end_matches('.');
    let own = || fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    !name.is_empty()
        && (host.starts_with('[')
            || name.parse::<IpAddr>().is_ok()
            || names.iter().any(|known| known == name)
            || own().trim().to_lowercase() == name)
}

/// Whether the control group the kernel named for a socket lies in uid's own logins (user-<uid>.slice): the person's
/// desktop, terminals and own services. A system service that runs as that account (User=) serves others.
fn in_own_login(root: &str, uid: u32, group: u64) -> bool {
    let own = Path::new(root).join(format!("user-{uid}.slice"));
    match fs::metadata(&own) {
        Ok(found) if group != 0 => {
            if found.ino() == group {
                return true;
            }
        }
        _ => return false,
    }
    let mut pending = vec![own];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if entry.ino() == group {
                    return true;
                }
                pending.push(entry.path());
            }
        }
    }
    false
}

/// Whether Open WebUI's own page sent this, not another site in the same browser. A page cannot choose its Origin.
/// Without one: a browser says where it comes from in Sec-Fetch-Site; a program that is no browser is no other site.
fn own_page(request: &Message) -> bool {
    let Some(origin) = request.get("origin") else {
        let site = request.get("sec-fetch-site");
        return matches!(site, None | Some("none" | "same-origin"));
    };
    let Some((scheme, origin)) = origin.split_once("://") else {
        return false;
    };
    let default = match scheme.to_ascii_lowercase().as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    let place = |text| authority(text).map(|(name, port)| (name, port.or(default)));
    let origin = place(origin);
    origin.is_some() && origin == place(request.get("host").unwrap_or_default())
}

struct Door {
    cfg: Settings,
    /// The name of the trusted header, "" when this machine has none.
    header: String,
    owui: String,
    portal: String,
    /// Set on the tailnet's listener: the Portal's tailnet listener, which signs people in under this name.
    tailnet_portal: Option<String>,
    /// Which account and control group hold the caller's end of a connection.
    owner: fn(SocketAddr, SocketAddr) -> Option<mios_callers::Caller>,
    /// Where the control groups of people's logins are.
    logins: String,
}

/// A request whose start line is in order.
struct Request {
    message: Message,
    method: String,
    target: String,
    old: bool,
    keep: bool,
}

impl Request {
    fn read(caller: &mut Conn) -> io::Result<Request> {
        let message = receive(caller, Left::Length(0))?;
        let words: Vec<_> = message.start.split(' ').collect();
        let [method, target, version @ ("HTTP/1.0" | "HTTP/1.1")] = words[..] else {
            return Err(invalid());
        };
        let old = version == "HTTP/1.0";
        let hosts = message.headers.iter().filter(|row| row.0 == "host").count();
        let plain = target.starts_with('/') && target.chars().all(|c| c.is_ascii_graphic());
        if !token(method) || !plain || hosts > 1 || (hosts == 0 && !old) {
            return Err(invalid());
        }
        Ok(Request {
            method: method.into(),
            target: target.into(),
            old,
            keep: !old && !message.lists("connection", "close"),
            message,
        })
    }

    fn websocket(&self) -> bool {
        self.message.lists("connection", "upgrade") && self.message.lists("upgrade", "websocket")
    }

    fn start(&self) -> String {
        format!("{} {} HTTP/1.1", self.method, quoted(&self.target))
    }

    /// An answer of this service itself. A body nobody reads ends the connection.
    fn refuse(
        &self,
        caller: &Conn,
        status: u16,
        mut headers: Headers,
        body: &str,
    ) -> io::Result<bool> {
        let keep = self.keep && self.message.left == Left::Length(0);
        headers.push(("content-length".into(), body.len().to_string()));
        let mut answer = answer_head(status, &mut headers, keep);
        if self.method != "HEAD" {
            answer.extend_from_slice(body.as_bytes());
        }
        send(caller, &answer)?;
        Ok(keep)
    }

    fn detail(&self, caller: &Conn, status: u16, detail: &str) -> io::Result<bool> {
        let mut headers = vec![("content-type".into(), "application/json".into())];
        if status == 401 {
            headers.push(("cache-control".into(), "no-store".into()));
        }
        self.refuse(
            caller,
            status,
            headers,
            &json!({ "detail": detail }).to_string(),
        )
    }
}

impl Door {
    /// The cookies in `value` that are the Portal's (`portal`), or the others.
    fn cookies(&self, value: &str, portal: bool) -> String {
        let cookies = value.split(';').map(str::trim).filter(|cookie| {
            let name = cookie.split('=').next().unwrap_or_default().trim();
            let name = name.strip_prefix("__Host-").unwrap_or(name);
            !cookie.is_empty() && self.cfg.portal_cookies.iter().any(|own| own == name) == portal
        });
        cookies.collect::<Vec<_>>().join("; ")
    }

    /// The client's headers without the secret one (whatever it calls it), hop-by-hop ones and the Portal's cookies.
    fn strip(&self, headers: &Headers) -> Headers {
        let secret = self.header.to_lowercase();
        let kept = headers.iter().filter_map(|(name, value)| {
            if HOP.contains(&name.as_str()) || *name == secret || name.starts_with(PREFIX) {
                return None;
            }
            let value = match name.as_str() {
                "cookie" => Some(self.cookies(value, false)).filter(|value| !value.is_empty())?,
                _ => value.clone(),
            };
            Some((name.clone(), value))
        });
        kept.collect()
    }

    /// Whom the Portal's session behind these cookies belongs to.
    fn portal_person(&self, cookies: String) -> io::Result<Option<String>> {
        let headers = [
            ("host".into(), self.portal.clone()),
            ("connection".into(), "close".into()),
            ("cookie".into(), cookies),
        ];
        let ask = "GET /portal/session HTTP/1.1";
        let mut portal = open(&self.portal, ask, &headers, ANSWER, Some(ANSWER))?;
        let (status, mut answer) = response(&mut portal, "GET")?;
        let mut body = Cursor::new(vec![0; 64 << 10].into_boxed_slice());
        if !copy(&mut portal, &mut answer.left, &mut body, false, None)? {
            return Err(invalid());
        }
        let size = body.position() as usize;
        let body: Value = serde_json::from_slice(&body.get_ref()[..size])?;
        let user = body["user"].as_str().filter(|user| !user.is_empty());
        let user = user.filter(|_| status == 200 && body["signed_in"] == true);
        Ok(user.map(|user| accounts::email_for(user, &self.cfg)))
    }

    /// The address of the person MiOS knows behind this request.
    fn person(&self, caller: &Conn, request: &Message) -> Option<String> {
        // Only the Portal's own cookies go to the Portal: Open WebUI's login stays here.
        let cookies = self.cookies(request.get("cookie").unwrap_or_default(), true);
        let known = Some(cookies).filter(|cookies| !cookies.is_empty());
        let known = known.and_then(|cookies| self.portal_person(cookies).ok()?);
        let email = known.or_else(|| self.kernel_person(caller.get_ref(), request))?;
        (!email.contains(char::is_control)).then_some(email)
    }

    fn kernel_person(&self, caller: &TcpStream, request: &Message) -> Option<String> {
        // On the tailnet's listener the caller is tailscaled, for somebody on another device.
        let host = request.get("host").unwrap_or_default();
        if self.tailnet_portal.is_some() || !local_name(host, &self.cfg.local_hosts) {
            return None;
        }
        let (peer, here) = (caller.peer_addr().ok()?, caller.local_addr().ok()?);
        let (uid, group) = (self.owner)(peer, here)?;
        let email = accounts::read_people_map(&self.cfg.people_map).remove(&i64::from(uid))?;
        (!email.is_empty() && in_own_login(&self.logins, uid, group)).then_some(email)
    }

    fn mark(&self, email: &str) -> String {
        let key = Sha256::digest(format!("{NAME}|{}", self.header));
        let mut block = [0; 64]; // HMAC fills a shorter key up with zeros
        block[..key.len()].copy_from_slice(&key);
        let mark = <Hmac<Sha256> as Mac>::new(&block.into()).chain_update(email);
        let mark = mark.finalize().into_bytes();
        mark[..16].iter().map(|b| format!("{b:02x}")).collect()
    }

    fn answer(&self, caller: &mut Conn, request: &mut Request) -> io::Result<bool> {
        let path = unquote(request.target.split('?').next().unwrap_or_default());
        let message = &request.message;
        let navigation = request.method == "GET"
            && message
                .get("accept")
                .is_some_and(|accept| accept.contains("text/html"));
        let tailnet = self.tailnet_portal.as_ref();
        if let Some(portal) = tailnet.filter(|_| self.cfg.tailnet_portal_paths.contains(&path)) {
            // The Portal's sign-in under this name: everything as the client sent it, its cookies and the addresses
            // tailscale serve wrote (the Portal checks the device by them); its answer as it is.
            let mut headers = message.headers.clone();
            headers.retain(|row| row.0 == "host" || !HOP.contains(&row.0.as_str()));
            return relay(
                caller,
                request,
                portal,
                headers,
                Headers::new(),
                "The Portal",
            );
        }
        // Without the secret header Open WebUI does not take the MiOS sign-in: everything passes on as it is.
        let takes = !self.header.is_empty();
        let signin = takes && request.method == "POST" && self.cfg.signin_paths.contains(&path);
        let asked = tailnet.is_some() || signin || (takes && navigation);
        let email = asked.then(|| self.person(caller, message)).flatten();
        if tailnet.is_some() && email.is_none() {
            if navigation {
                let headers = [("cache-control", "no-store"), ("location", "/login")];
                let headers = headers.map(|(name, value)| (name.into(), value.into()));
                return request.refuse(caller, 303, headers.into(), "");
            }
            return request.detail(caller, 401, "Sign in to the MiOS Portal first.");
        }
        let (mut headers, mut extra) = (self.strip(&message.headers), Headers::new());
        if signin {
            let Some(email) = &email else {
                let detail = "Sign in to the MiOS Portal first, then open Open WebUI again.";
                return request.detail(caller, 401, detail);
            };
            if !own_page(message) {
                let detail = "Only Open WebUI's own page may sign in.";
                return request.detail(caller, 403, detail);
            }
            headers.push((self.header.clone(), latin(email.as_bytes())));
        }
        if let Some(email) = email.filter(|_| takes && navigation) {
            let cookies = message.get("cookie").unwrap_or_default().split(';');
            let had = cookies
                .rev()
                .find_map(|cookie| cookie.trim().strip_prefix(MARK)?.strip_prefix('='));
            let mark = self.mark(&email);
            // Digests, so that the time this takes says nothing about the mark.
            if had.map(Sha256::digest) != Some(Sha256::digest(&mark)) {
                // Another person used this browser's Open WebUI: its login is theirs. Open WebUI signs in again.
                let cookie = "set-cookie";
                extra = vec![
                    ("clear-site-data".into(), r#""storage""#.into()),
                    (
                        cookie.into(),
                        "token=; Max-Age=0; Path=/; SameSite=Lax".into(),
                    ),
                    (
                        cookie.into(),
                        format!("{MARK}={mark}; Path=/; HttpOnly; SameSite=Lax"),
                    ),
                ];
            }
        }
        let host = message.get("host").unwrap_or_default();
        headers.push(("host".into(), host.into()));
        relay(caller, request, &self.owui, headers, extra, "Open WebUI")
    }

    /// Open WebUI and the client agree on the websocket themselves; this passes their bytes on.
    fn websocket(&self, caller: &mut Conn, request: &mut Request) -> io::Result<()> {
        request.keep = false;
        let refuse = |caller: &Conn| {
            request.refuse(caller, 403, Headers::new(), "")?;
            finish(caller.get_ref())
        };
        if self.tailnet_portal.is_some() && self.person(caller, &request.message).is_none() {
            return refuse(caller);
        }
        let mut headers = self.strip(&request.message.headers);
        headers.retain(|row| row.0 != "content-length");
        let upgrade = [
            ("connection".to_owned(), "Upgrade".to_owned()),
            ("upgrade".into(), "websocket".into()),
        ];
        headers.extend(upgrade.clone());
        headers.push(("host".into(), self.owui.clone()));
        let asked = open(
            &self.owui,
            &request.start(),
            &headers,
            CONNECT,
            Some(CONNECT),
        )
        .and_then(|mut owui| Ok((response(&mut owui, "GET")?, owui)));
        let Ok(((101, answer), owui)) = asked else {
            return refuse(caller);
        };
        let mut headers = Headers::from(upgrade);
        let agreed = answer.headers.into_iter();
        headers.extend(agreed.filter(|row| row.0.starts_with("sec-websocket-")));
        send(caller, &answer_head(101, &mut headers, true))?;
        tunnel([caller, &owui])
    }

    fn serve(&self, socket: TcpStream) -> io::Result<()> {
        socket.set_nodelay(true)?;
        keep_alive(&socket)?;
        let mut caller = BufReader::new(socket);
        loop {
            caller.get_ref().set_read_timeout(Some(ANSWER))?;
            let mut request = match Request::read(&mut caller) {
                Err(error) if error.kind() == ErrorKind::InvalidData => {
                    let mut headers =
                        vec![("content-type".into(), "text/plain; charset=utf-8".into())];
                    let mut answer = answer_head(400, &mut headers, false);
                    answer.extend_from_slice(b"Invalid HTTP request received.");
                    send(&caller, &answer)?;
                    return finish(caller.get_ref());
                }
                request => request?,
            };
            caller.get_ref().set_read_timeout(None)?;
            if request.websocket() {
                return self.websocket(&mut caller, &mut request);
            }
            BUSY.fetch_add(1, SeqCst);
            let done = self.answer(&mut caller, &mut request);
            BUSY.fetch_sub(1, SeqCst);
            if !done? {
                return finish(caller.get_ref());
            }
        }
    }
}

/// The request to `address` with these headers, and its answer, streamed, with extra headers added. Whether the caller's
/// connection may take another request.
fn relay(
    caller: &mut Conn,
    request: &mut Request,
    address: &str,
    mut headers: Headers,
    extra: Headers,
    name: &str,
) -> io::Result<bool> {
    let chunked = request.message.left == Left::Chunks;
    if chunked {
        headers.push(("transfer-encoding".into(), "chunked".into()));
    } else if request.message.get("content-length").is_none()
        && !["GET", "HEAD", "OPTIONS"].contains(&request.method.as_str())
    {
        headers.push(("content-length".into(), "0".into()));
    }
    headers.push(("connection".into(), "close".into()));
    let down = format!("{name} is not running on this machine.");
    let Ok(mut upstream) = open(address, &request.start(), &headers, CONNECT, None) else {
        return request.detail(caller, 502, &down);
    };
    let waits = !request.old && request.message.lists("expect", "100-continue");
    if waits && request.message.left != Left::Length(0) {
        send(caller, b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    // One that stops reading may have answered already, so its answer counts either way.
    let left = &mut request.message.left;
    let whole = copy(caller, left, upstream.get_ref(), chunked, None)?;
    let (status, mut answer) = match response(&mut upstream, &request.method) {
        Ok(answer) if answer.0 != 101 => answer,
        _ => return request.detail(caller, 502, &down),
    };
    let sized = answer.get("content-length").is_some() || answer.left == Left::Length(0);
    let chunked = !sized && !request.old;
    let keep = request.keep && whole && (sized || chunked);
    let mut headers = answer.headers;
    headers.retain(|row| !HOP.contains(&row.0.as_str()));
    headers.extend(extra);
    if chunked {
        headers.push(("transfer-encoding".into(), "chunked".into()));
    }
    let socket = caller.get_ref();
    send(caller, &answer_head(status, &mut headers, keep))?;
    let done = copy(
        &mut upstream,
        &mut answer.left,
        socket,
        chunked,
        Some(socket),
    )?;
    Ok(done && keep)
}

fn send(caller: &Conn, bytes: &[u8]) -> io::Result<()> {
    caller.get_ref().write_all(bytes)
}

/// Ends a connection. Closing with unread input would reset it, and the caller could lose the answer.
fn finish(mut caller: &TcpStream) -> io::Result<()> {
    caller.shutdown(Shutdown::Write)?;
    caller.set_read_timeout(Some(Duration::from_secs(1)))?;
    let (end, mut sink) = (Instant::now() + ANSWER, [0; 4 << 10]);
    while Instant::now() < end && caller.read(&mut sink)? > 0 {}
    Ok(())
}

fn keep_alive(socket: &TcpStream) -> io::Result<()> {
    for (level, option, value) in [
        (libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1),
        (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, ALIVE_S),
        (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, ALIVE_S),
        (libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 1),
    ] {
        let size = std::mem::size_of_val(&value) as libc::socklen_t;
        // SAFETY: the pointer and size describe `value`, which outlives the call.
        let set = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                level,
                option,
                (&raw const value).cast(),
                size,
            )
        };
        if set != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

fn log(text: &str) {
    let _ = writeln!(io::stderr(), "{NAME}: {text}");
}

/// Where people and programs reach Open WebUI, and its shared name on the tailnet.
fn doors(data: &toml::Value, credentials: &str) -> Outcome<[(TcpListener, Arc<Door>); 2]> {
    let cfg = accounts::settings(data)?;
    let header = match credentials {
        "" => String::new(),
        folder => accounts::read_header_name(&format!("{folder}/open-webui-signin")),
    };
    if header.is_empty() {
        log("no sign-in header (credential open-webui-signin): nobody is signed in through MiOS");
    }
    let port = |key: &str| -> Outcome<u16> {
        let port = at(data, &format!("ports.{key}")).and_then(toml::Value::as_integer);
        let port = port.and_then(|port| port.try_into().ok());
        Ok(port.ok_or_else(|| format!("[ports].{key} is not a port"))?)
    };
    let loopback = at(data, "network.loopback").and_then(toml::Value::as_str);
    let loopback = loopback.ok_or("mios.toml has no network.loopback")?;
    let door = |tailnet_portal| -> Outcome<_> {
        Ok(Arc::new(Door {
            header: header.clone(),
            owui: format!("{loopback}:{}", port("open_webui_app")?),
            portal: format!("{loopback}:{}", port("agent_pipe")?),
            tailnet_portal,
            owner: mios_callers::owner,
            logins: CGROUPS.into(),
            cfg: cfg.clone(),
        }))
    };
    let tailnet_portal = format!("{loopback}:{}", port("portal_tailnet")?);

    let listen = |host: &str, port: u16| -> Outcome<TcpListener> {
        let bound = TcpListener::bind((host, port)).and_then(|listener| {
            listener.set_nonblocking(true)?;
            Ok(listener)
        });
        Ok(bound.map_err(|error| format!("cannot listen on {host}:{port}: {error}"))?)
    };
    Ok([
        (listen(&cfg.listen, port("open_webui")?)?, door(None)?),
        (
            listen(loopback, port("open_webui_tailnet")?)?,
            door(Some(tailnet_portal))?,
        ),
    ])
}

fn run() -> Outcome<()> {
    let credentials = std::env::var("CREDENTIALS_DIRECTORY").unwrap_or_default();
    let doors = doors(&accounts::host_config(), &credentials)?;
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
        return Err(format!("no signalfd: {}", Error::last_os_error()).into());
    }
    loop {
        let mut fds = [
            pollfd(&doors[0].0, libc::POLLIN),
            pollfd(&doors[1].0, libc::POLLIN),
            pollfd(&stop, libc::POLLIN),
        ];
        poll(&mut fds)?;
        if fds[2].revents != 0 {
            break;
        }
        for (listener, door) in &doors {
            match listener.accept() {
                Ok((socket, _)) => {
                    let door = door.clone();
                    let thread = std::thread::Builder::new().stack_size(512 << 10);
                    let _ = thread.spawn(move || door.serve(socket));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => {
                    log(&format!("accept failed: {error}"));
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
    }
    drop(doors);
    let end = Instant::now() + ANSWER;
    while BUSY.load(SeqCst) > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn main(_args: &[String]) -> i32 {
    match run() {
        Ok(()) => 0,
        Err(error) => {
            log(&error.to_string());
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, Sender};

    const SECRET: &str = "X-MiOS-Signin-cdcd";
    const SIGNIN: &str = "POST /api/v1/auths/signin HTTP/1.1";

    /// Open WebUI and the Portal on one address; every head but the session's questions is kept.
    struct Bench {
        door: Door,
        seen: Receiver<(Message, String)>,
        folder: tempfile::TempDir,
    }

    /// Answers one connection. A plain request is kept before its answer, so the next one cannot overtake it.
    fn stand_in(socket: TcpStream, keep: &Sender<(Message, String)>) -> Option<(Message, String)> {
        let mut from = BufReader::new(socket);
        let mut request = receive(&mut from, Left::Length(0)).ok()?;
        let say = |text: &str| send(&from, text.as_bytes());
        let cookie = request.get("cookie").unwrap_or_default().to_owned();
        if request.start.contains("/portal/session") {
            assert!(!cookie.contains("token="), "{cookie}");
            let known = r#"{"signed_in": true, "user": "Ana"}"#;
            let answer = match cookie.contains("mios_portal=good") {
                true => format!("200 OK\r\nContent-Length: {}\r\n\r\n{known}", known.len()),
                false => "401 No\r\nContent-Length: 2\r\n\r\n{}".into(),
            };
            say(&format!("HTTP/1.1 {answer}")).unwrap();
            return None;
        }
        if request.start.contains("/ws/") {
            say("HTTP/1.1 101 x\r\nSec-WebSocket-Accept: k\r\nServer: s\r\n\r\nhello").unwrap();
            let mut bytes = [0; 4];
            from.read_exact(&mut bytes).unwrap();
            return Some((request, latin(&bytes)));
        }
        let mut body = Vec::new();
        copy(&mut from, &mut request.left, &mut body, false, None).ok()?;
        let start =
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nServer: s\r\nKeep-Alive: 1\r\n";
        send(&from, start.as_bytes()).unwrap();
        if request.start.contains("/sse") {
            send(&from, b"Transfer-Encoding: chunked\r\n\r\n").unwrap();
            while send(&from, b"6\r\ndata\n\n\r\n").is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        } else {
            let _ = keep.send((request, latin(&body)));
            send(&from, b"Set-Cookie: token=t\r\nSet-Cookie: b=2\r\n\r\nok").unwrap();
            return None;
        }
        Some((request, latin(&body)))
    }

    fn bench() -> Bench {
        let folder = tempfile::tempdir().unwrap();
        // SAFETY: getuid only returns a number.
        let uid = unsafe { libc::getuid() };
        let map = folder.path().join("people.json");
        fs::write(&map, format!(r#"{{"{uid}": "user@localhost"}}"#)).unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap().to_string();
        let (keep, seen) = channel();
        std::thread::spawn(move || {
            for socket in server.incoming() {
                let keep = keep.clone();
                std::thread::spawn(move || {
                    stand_in(socket.unwrap(), &keep).map(|one| keep.send(one))
                });
            }
        });
        let cfg = json!({
            "email_domain": "localhost", "role": "user", "others_role": "pending", "default_role": "pending",
            "signin_paths": ["/api/v1/auths/signin"], "signin_secret": "", "listen": "", "url": "",
            "portal_cookies": ["mios_portal", "mios_device"], "tailnet_portal_paths": ["/login", "/portal/device"],
            "people_map": map, "database": "", "backup_dir": "", "backups": 1, "owner": "user",
            "legacy_owner_email": "", "local_hosts": ["localhost"],
        });
        let door = Door {
            cfg: serde_json::from_value(cfg).unwrap(),
            header: SECRET.into(),
            owui: address.clone(),
            portal: address,
            tailnet_portal: None,
            owner: mios_callers::owner,
            logins: folder.path().join("logins").to_str().unwrap().into(),
        };
        Bench { door, seen, folder }
    }

    impl Bench {
        /// What a client gets that sends `request` and then waits for the end.
        fn raw(&self, request: &str) -> String {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            let mut answer = Vec::new();
            let door = &self.door;
            std::thread::scope(|scope| {
                scope.spawn(|| door.serve(server.accept().unwrap().0));
                client.write_all(request.as_bytes()).unwrap();
                client.read_to_end(&mut answer).unwrap();
                drop(client);
            });
            latin(&answer)
        }

        /// The answer to a request that passes, and the head and body the other side got.
        fn passes(&self, request: &str) -> (String, Message, String) {
            let answer = self.raw(request);
            assert_eq!(status(&answer), "200", "{request}");
            let (sent, body) = self.seen.recv_timeout(ANSWER).unwrap();
            (answer, sent, body)
        }

        /// Each request gets this status and this end of the answer, and goes no further.
        fn refuses(&self, rows: &[(String, &str, &str)]) {
            for (request, code, end) in rows {
                let answer = self.raw(request);
                assert_eq!(status(&answer), *code, "{request}");
                assert!(answer.ends_with(*end), "{request}{answer}");
                assert!(self.seen.try_recv().is_err(), "{request}");
            }
        }
    }

    fn status(answer: &str) -> &str {
        answer.get(9..12).unwrap_or(answer)
    }

    /// A request that ends its connection.
    fn last(start: &str, headers: &str) -> String {
        let body = if start.starts_with("POST") {
            "Content-Length: 2\r\n\r\n{}"
        } else {
            "\r\n"
        };
        format!("{start}\r\nConnection: close\r\n{headers}{body}")
    }

    /// This program's uid and the folder of the control group the kernel names for its sockets.
    fn own_group() -> Option<(u32, String)> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let (peer, here) = (client.local_addr().unwrap(), client.peer_addr().unwrap());
        let (uid, group) = mios_callers::owner(peer, here).filter(|owner| owner.1 > 0)?;
        let own = fs::read_to_string("/proc/self/cgroup").unwrap();
        let own = own.lines().find_map(|line| line.strip_prefix("0::"));
        let mut places = ["", "/unified"]
            .map(|at| format!("/sys/fs/cgroup{at}{}", own.unwrap()))
            .into_iter();
        let held = |place: &String| fs::metadata(place).is_ok_and(|found| found.ino() == group);
        Some((uid, places.find(held)?))
    }

    #[test]
    fn names_origins_and_logins() {
        let names = ["localhost".to_owned()];
        for (host, local) in [
            ("localhost:8200", true),
            ("LOCALHOST.", true),
            ("127.0.0.1", true),
            ("[::1]:8200", true),
            ("[fe80::1%eth0]", true),
            ("", false),
            (".", false),
            ("evil.example:8200", false),
            ("localhost@evil", false),
            ("evil#localhost", false),
            ("[x]", false),
            ("127.1", false),
            ("::1", false),
        ] {
            assert_eq!(local_name(host, &names), local, "{host}");
        }

        let root = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = root.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            fs::metadata(folder).unwrap().ino()
        };
        let scope = folder("user-1000.slice/user@1000.service/app.slice/x.scope");
        for (label, uid, group, own) in [
            ("a program of the login", 1000, scope, true),
            ("the login itself", 1000, folder("user-1000.slice"), true),
            (
                "a service",
                1000,
                folder("system.slice/forge.service"),
                false,
            ),
            ("another person", 1001, scope, false),
            ("no group", 1000, 0, false),
        ] {
            let root = root.path().to_str().unwrap();
            assert_eq!(in_own_login(root, uid, group), own, "{label}");
        }

        // As the Python sent it on.
        assert_eq!(
            quoted("/a%2Fb%23c?n=x%26y&q='[]{}|"),
            "/a%2Fb%23c?n=x%26y&q='%5B%5D%7B%7D%7C"
        );
    }

    #[test]
    fn relays_and_signs_in_only_whom_mios_names() {
        let mut bench = bench();
        let signin = |headers: &str| {
            let own = "Host: localhost:8200\r\nOrigin: http://localhost:8200\r\n";
            last(SIGNIN, &format!("{own}{headers}"))
        };
        let from = |header: &str| {
            let good = "Host: a\r\nCookie: mios_portal=good\r\n";
            last(SIGNIN, &format!("{good}{header}\r\n"))
        };
        let post = "POST /x HTTP/1.1\r\nHost: a\r\n";
        let forged = format!("{SECRET}: root\r\nX-MiOS-Signin-guess: root\r\n");
        let nobody =
            r#"{"detail":"Sign in to the MiOS Portal first, then open Open WebUI again."}"#;
        let foreign = r#"{"detail":"Only Open WebUI's own page may sign in."}"#;
        let unclear = "\r\n\r\nInvalid HTTP request received.";
        bench.refuses(&[
            // The kernel names this program's uid, but no login of the person's holds the program.
            (signin(""), "401", nobody),
            (signin(&forged), "401", nobody),
            (from("Origin: https://evil"), "403", foreign),
            (from("Origin: null"), "403", foreign),
            (from("Origin: http://a:8200"), "403", foreign),
            (from("Sec-Fetch-Site: cross-site"), "403", foreign),
            ("hello\r\n\r\n".into(), "400", unclear),
            ("GET /x HTTP/1.1\r\n\r\n".into(), "400", unclear),
            (
                "GET http://a/x HTTP/1.1\r\nHost: a\r\n\r\n".into(),
                "400",
                unclear,
            ),
            (format!("{post}Host: b\r\n\r\n"), "400", unclear),
            (format!("{post}Content-Length: +2\r\n\r\n"), "400", unclear),
            (
                format!("{post}Transfer-Encoding: gzip\r\n\r\n"),
                "400",
                unclear,
            ),
            (format!("{post}{SECRET} : root\r\n\r\n"), "400", unclear),
        ]);

        // Only the sign-in carries the secret header, with the name MiOS knows.
        let secret = SECRET.to_lowercase();
        let headers = format!("{forged}Cookie: __Host-mios_portal=good; ; token=old\r\n");
        let api = last("GET /api HTTP/1.1", &format!("Host: a\r\n{headers}"));
        let ana = (secret.clone(), "ana@localhost".to_owned());
        for (request, named) in [(signin(&headers), vec![ana]), (api, vec![])] {
            let (_, mut sent, _) = bench.passes(&request);
            assert_eq!(sent.get("cookie"), Some("token=old"), "{request}");
            sent.headers.retain(|row| row.0.starts_with(PREFIX));
            assert_eq!(sent.headers, named, "{request}");
        }

        // A browser another person used signs in again. The mark is what the Python made, so one stays signed in over
        // the change.
        let page = |mark: &str| {
            let cookie =
                format!("Cookie: a={{\"b\"}}; mios_owui_person={mark}; mios_portal=good\r\n");
            let headers = format!("Host: a\r\nAccept: text/html\r\n{cookie}");
            bench.passes(&last("GET / HTTP/1.1", &headers)).0
        };
        let mark = "4ce0b46f225d25790d3583beead6bd82";
        let cleared = format!(
            "HTTP/1.1 200 OK\r\nserver: s\r\nset-cookie: token=t\r\nset-cookie: b=2\r\nclear-site-data: \"storage\"\r\n\
             set-cookie: token=; Max-Age=0; Path=/; SameSite=Lax\r\n\
             set-cookie: mios_owui_person={mark}; Path=/; HttpOnly; SameSite=Lax\r\n\
             transfer-encoding: chunked\r\nconnection: close\r\n\r\n2\r\nok\r\n0\r\n\r\n"
        );
        assert_eq!(page("4ce0"), cleared);
        assert!(!page(mark).contains("clear-site-data"));

        // A kept connection serves again.
        let both = "Content-Length: 9\r\nTransfer-Encoding: chunked\r\n\r\n2;x\r\nab\r\n1\r\nc\r\n0\r\nT: 1\r\n\r\n";
        let second = "GET /y HTTP/1.0\r\nX: \u{e9}\r\n\r\n";
        let (answers, sent, body) = bench.passes(&format!("{post}{both}{second}"));
        assert_eq!(answers.matches("HTTP/1.1 200 OK").count(), 2, "{answers}");
        assert!(answers.ends_with("connection: close\r\n\r\nok"));
        assert_eq!((sent.get("content-length"), body.as_str()), (None, "abc"));
        let (sent, _) = bench.seen.recv_timeout(ANSWER).unwrap();
        let bytes = Some("\u{c3}\u{a9}");
        assert_eq!(sent.get("x"), bytes, "the bytes the client sent");

        // A stream ends with its reader, and a websocket passes both ways.
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        std::thread::scope(|scope| {
            let door = &bench.door;
            let open = |request: &str| {
                let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
                let socket = server.accept().unwrap().0;
                scope.spawn(|| door.serve(socket));
                client.write_all(request.as_bytes()).unwrap();
                BufReader::new(client)
            };
            let mut client = open("GET /sse HTTP/1.1\r\nHost: a\r\n\r\n");
            while line(&mut client).unwrap() != "data" {}
            drop(client);
            let (sent, _) = bench.seen.recv_timeout(ANSWER).unwrap();
            assert!(sent.start.contains("/sse"), "Open WebUI saw the end");

            let mut client = open(&format!(
                "GET /ws/ HTTP/1.1\r\nHost: a\r\nConnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\n{SECRET}: root\r\n\r\nab"
            ));
            let answer = receive(&mut client, Left::ToClose).unwrap();
            assert_eq!(answer.start, "HTTP/1.1 101 Switching Protocols");
            assert_eq!(
                (answer.get("sec-websocket-accept"), answer.get("server")),
                (Some("k"), None)
            );
            client.get_ref().write_all(b"cd").unwrap();
            let mut rest = String::new();
            client.read_to_string(&mut rest).unwrap();
            assert_eq!(rest, "hello");
            let (sent, bytes) = bench.seen.recv_timeout(ANSWER).unwrap();
            assert_eq!(bytes, "abcd");
            assert!(sent.get(&secret).is_none());
        });

        let running = std::mem::replace(&mut bench.door.owui, "127.0.0.1:1".into());
        bench.refuses(&[(
            last("GET /x HTTP/1.1", "Host: a\r\n"),
            "502",
            r#"{"detail":"Open WebUI is not running on this machine."}"#,
        )]);
        bench.door.owui = running;

        // On the tailnet nothing passes without the Portal.
        bench.door.header.clear();
        bench.door.tailnet_portal = Some(bench.door.portal.clone());
        let unknown = r#"{"detail":"Sign in to the MiOS Portal first."}"#;
        let local = "Host: localhost\r\n";
        bench.refuses(&[
            (
                last("GET / HTTP/1.1", &format!("{local}Accept: text/html\r\n")),
                "303",
                "HTTP/1.1 303 See Other\r\ncache-control: no-store\r\nlocation: /login\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            ),
            (last("GET /api HTTP/1.1", local), "401", unknown),
            (last("GET /login/../api HTTP/1.1", local), "401", unknown),
            (
                format!("GET /ws/ HTTP/1.1\r\n{local}Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n"),
                "403",
                "\r\n\r\n",
            ),
        ]);
        let device = "Host: ow.ts\r\nCookie: __Host-mios_device=d; token=t\r\nX-Forwarded-For: 100.64.0.9\r\n";
        let (_, sent, _) = bench.passes(&last("POST /portal/device HTTP/1.1", device));
        for (name, value) in [
            ("host", "ow.ts"),
            ("cookie", "__Host-mios_device=d; token=t"),
            ("x-forwarded-for", "100.64.0.9"),
        ] {
            assert_eq!(sent.get(name), Some(value), "{name}");
        }
        let known = "Host: ow.ts\r\nCookie: mios_portal=good\r\n";
        bench.passes(&last("GET /api HTTP/1.1", known));
        bench.door.header = SECRET.into();
        bench.door.tailnet_portal = None;

        // Last, because it needs a kernel that names control groups. This test's own one stands for the person's login.
        let Some((uid, own)) = own_group() else {
            eprintln!("skipped: the kernel names no control group here");
            return;
        };
        let logins = bench.folder.path().join("logins");
        fs::create_dir(&logins).unwrap();
        std::os::unix::fs::symlink(own, logins.join(format!("user-{uid}.slice"))).unwrap();
        let (_, sent, _) = bench.passes(&signin(""));
        assert_eq!(sent.get(&secret), Some("user@localhost"));
        let rebound = "Host: evil.example\r\nOrigin: http://evil.example\r\n";
        bench.refuses(&[(last(SIGNIN, rebound), "401", nobody)]);
        // On the tailnet the kernel names nobody.
        bench.door.tailnet_portal = Some("127.0.0.1:1".into());
        bench.refuses(&[(signin(""), "401", unknown)]);
    }

    /// The bench with this secret header, and with the Portal's tailnet listener if asked.
    fn bench_with(header: &str, tailnet: bool) -> Bench {
        let mut bench = bench();
        bench.door.header = header.into();
        bench.door.tailnet_portal = tailnet.then(|| bench.door.portal.clone());
        bench
    }

    impl Bench {
        fn ask(&self, start: &str, headers: &str) -> String {
            self.raw(&last(start, headers))
        }

        fn signin(&self, headers: &str) -> String {
            let page = "Host: localhost:8200\r\nOrigin: http://localhost:8200\r\n";
            self.ask(SIGNIN, &format!("{page}{headers}"))
        }

        fn sent(&self) -> Message {
            self.seen.recv_timeout(ANSWER).unwrap().0
        }
    }

    #[test]
    fn whom_the_kernel_names_signs_in_only_as_a_known_person() {
        let mut bench = bench_with(SECRET, false);
        let own = bench.folder.path().join("user-1000.slice");
        // The kernel's answer is given: the socket is in the group whose number the login's folder has.
        std::os::unix::fs::symlink("/", &own).unwrap();
        bench.door.logins = bench.folder.path().to_str().unwrap().into();
        bench.door.owner = |_, _| Some((1000, fs::metadata("/").unwrap().ino()));
        let people = |bench: &Bench, uid: &str| {
            let row = json!({ uid: "user@localhost" });
            fs::write(&bench.door.cfg.people_map, row.to_string()).unwrap();
        };
        people(&bench, "1000");
        let address = "Host: 127.0.0.1:8200\r\nOrigin: http://127.0.0.1:8200\r\n";
        for answer in [bench.signin(""), bench.ask(SIGNIN, address)] {
            assert_eq!(status(&answer), "200");
            let sent = bench.sent();
            assert_eq!(sent.get(&SECRET.to_lowercase()), Some("user@localhost"));
        }
        let page = |headers: &str| {
            let host = "Host: localhost\r\nAccept: text/html\r\n";
            let answer = bench.ask("GET / HTTP/1.1", &format!("{host}{headers}"));
            bench.sent();
            answer
        };
        let first = page("Cookie: mios_portal=good\r\n");
        let mark = first.split(&format!("{MARK}=")).nth(1).unwrap();
        let mark = mark.split(';').next().unwrap();
        let other = page(&format!("Cookie: {MARK}={mark}\r\n"));
        assert!(
            other.contains("clear-site-data: \"storage\"\r\n"),
            "{other}"
        );
        let rebound = "Host: evil.example:8200\r\nOrigin: http://evil.example:8200\r\n";
        assert_eq!(status(&bench.ask(SIGNIN, rebound)), "401");
        people(&bench, "1005");
        assert_eq!(status(&bench.signin("")), "401", "no person's account");
        people(&bench, "1000");
        bench.door.tailnet_portal = Some("127.0.0.1:1".into());
        assert_eq!(status(&bench.signin("")), "401", "somebody else's device");
        bench.door.tailnet_portal = None;
        // Now the login's folder is another group than the socket's.
        fs::remove_file(&own).unwrap();
        fs::create_dir(&own).unwrap();
        assert_eq!(
            status(&bench.signin("")),
            "401",
            "a service that serves others"
        );
        assert!(bench.seen.try_recv().is_err());
    }

    #[test]
    fn from_test_owui_signin() {
        let named = |sent: &Message| sent.headers.iter().any(|row| row.0.starts_with(PREFIX));
        let known =
            "Host: ow.ts\r\nOrigin: http://ow.ts\r\nCookie: __Host-mios_portal=good; token=t\r\n";

        // An ordinary request passes on as the client wrote it, and nobody asks the Portal.
        let mut local = bench_with(SECRET, false);
        let portal = TcpListener::bind("127.0.0.1:0").unwrap();
        portal.set_nonblocking(true).unwrap();
        local.door.portal = portal.local_addr().unwrap().to_string();
        let start = "POST /api/v1/files/a%2Fb%23c/content?name=x%26y HTTP/1.1";
        assert_eq!(status(&local.ask(start, known)), "200");
        let sent = local.sent();
        assert_eq!((sent.start.as_str(), named(&sent)), (start, false));
        assert_eq!(sent.get("cookie"), Some("token=t"));
        assert!(portal.accept().is_err());

        // Without the secret header a password sign-in still reaches Open WebUI.
        let plain = bench_with("", false);
        let answer = plain.signin("X-MiOS-Signin-guess: root\r\n");
        assert_eq!((status(&answer), named(&plain.sent())), ("200", false));

        // On the tailnet a Portal session signs its person in, at the sign-in only.
        let mut tailnet = bench_with(SECRET, true);
        assert_eq!(status(&tailnet.ask(SIGNIN, known)), "200");
        let sent = tailnet.sent();
        assert_eq!(sent.get(&SECRET.to_lowercase()), Some("ana@localhost"));
        assert_eq!(sent.get("cookie"), Some("token=t"));
        assert_eq!(status(&tailnet.ask("GET /api HTTP/1.1", known)), "200");
        assert!(!named(&tailnet.sent()));

        // The Portal's own pages answer there without Open WebUI, and may set their cookie.
        tailnet.door.owui = "127.0.0.1:1".into();
        for start in ["GET /login HTTP/1.1", "POST /portal/device HTTP/1.1"] {
            let answer = tailnet.ask(start, "Host: ow.ts\r\nAccept: text/html\r\n");
            assert!(answer.contains("set-cookie: token=t\r\n"), "{answer}");
            assert_eq!(tailnet.sent().start, start);
        }

        // Each listener and address is the configured one, and the header comes from the unit's credential.
        let held = [(); 5].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let ports = held.each_ref().map(|one| one.local_addr().unwrap());
        drop(held);
        let [web, shared, app, pipe, portal] = ports.map(|address| address.port());
        let data = format!(
            r#"network.loopback = "127.0.0.1"
            ports = {{ open_webui = {web}, open_webui_tailnet = {shared}, open_webui_app = {app}, agent_pipe = {pipe}, portal_tailnet = {portal} }}
            [owui.accounts]
            listen = "127.0.0.1"
            email_domain = "localhost"
            role = "user"
            others_role = "pending"
            default_role = "pending"
            signin_paths = []
            signin_secret = ""
            tailnet_portal_paths = []
            people_map = ""
            database = ""
            backup_dir = ""
            backups = 1"#
        );
        let folder = tailnet.folder.path();
        let line = format!("WEBUI_AUTH_TRUSTED_EMAIL_HEADER={SECRET}\n");
        fs::write(folder.join("open-webui-signin"), line).unwrap();
        let data = toml::from_str(&data).unwrap();
        let made = doors(&data, folder.to_str().unwrap()).unwrap();
        for ((listener, door), (port, tailnet)) in
            made.iter().zip([(web, None), (shared, Some(ports[4]))])
        {
            assert_eq!(listener.local_addr().unwrap().port(), port);
            assert_eq!(door.header, SECRET);
            assert_eq!(door.owui, ports[2].to_string());
            assert_eq!(door.portal, ports[3].to_string());
            assert_eq!(door.tailnet_portal, tailnet.map(|one| one.to_string()));
        }
    }
}
