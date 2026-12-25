// AI-hint: Wakes a sleeping LAN or mesh machine with a SecureON magic packet, from the command line or for peers over a token-checked HTTP daemon.
// AI-related: usr/lib/systemd/system/mios-wol-proxy.service, usr/share/mios/mios.toml, src/mios-rs/mios-runtime/src/lib.rs
use crate::support::{quiet_pipe, Json, Outcome};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs, UdpSocket},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixListener,
    },
    path::Path,
    sync::Arc,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-wol-proxy", main)];

const NAME: &str = "mios-wol-proxy";
const TOKEN_FILE: &str = "/etc/mios/wol.token";
const TOKEN_ENV: &str = "MIOS_WOL_AUTH_TOKEN";
const DEFAULT_TOKEN: &str = "mios-mesh-token";
const BROADCAST: &str = "255.255.255.255";
const WOL_PORT: i64 = 9;
const DAEMON_PORT: i64 = 9098;
const HEAD_MAX: u64 = 64 << 10;
const BODY_MAX: u64 = 64 << 10;
const DRAIN_MAX: u64 = 1 << 20;
const PEER_IDLE: Option<Duration> = Some(Duration::from_secs(30));
const ALLOWED_IFACES: &str =
    "lo eth en wl br lan virbr mesh wg podman veth cni tailscale dummy bond";
const DENIED_IFACES: &str = "wan public untrusted internet external ppp";

// Each help text starts with its usage, up to the blank line: an argument error repeats it, and
// Options::parse reads from it which options exist, take a value (NAME VALUE) or are optional ([...]).
const HELP: &str = "usage: mios-wol-proxy [-h] {wake,daemon,verify-packet} ...

MiOS Signed Proxy WoL with SecureON payload and peer wake daemon

positional arguments:
  {wake,daemon,verify-packet}
    wake                Construct and send WoL packet with SecureON payload
    daemon              Run authenticated HTTP/RPC peer wake daemon
    verify-packet       Test and validate packet construction without sending

options:
  -h, --help            show this help message and exit
";
const WAKE_HELP: &str =
    "usage: mios-wol-proxy wake [-h] --target-mac TARGET_MAC --secureon SECUREON
                           [--broadcast-ip BROADCAST_IP] [--port PORT]
                           [--interface INTERFACE] [--auth-token AUTH_TOKEN]
                           [--dry-run] [--json]

options:
  -h, --help            show this help message and exit
  --target-mac TARGET_MAC
                        Target MAC address (e.g. AA:BB:CC:DD:EE:FF)
  --secureon SECUREON   SecureON 6-byte password (12 hex digits or 6 ASCII
                        chars)
  --broadcast-ip BROADCAST_IP
                        Broadcast IP destination (default: 255.255.255.255)
  --port PORT           UDP destination port (default: 9)
  --interface INTERFACE
                        Network interface to route through (e.g. eth0, br0,
                        wg0)
  --auth-token AUTH_TOKEN
                        Authentication token for signed wake
  --dry-run             Validate and build packet without transmitting
  --json                Output results in JSON format
";
const DAEMON_HELP: &str = "usage: mios-wol-proxy daemon [-h] [--host HOST] [--port PORT]
                             [--unix-socket UNIX_SOCKET]
                             [--auth-token AUTH_TOKEN]

options:
  -h, --help            show this help message and exit
  --host HOST           Bind IP address (default: 127.0.0.1)
  --port PORT           Listening port (default: 9098)
  --unix-socket UNIX_SOCKET
                        Bind to UNIX domain socket instead of TCP
  --auth-token AUTH_TOKEN
                        Required Bearer auth token for wake requests
";
const VERIFY_HELP: &str = "usage: mios-wol-proxy verify-packet [-h] --target-mac TARGET_MAC
                                    --secureon SECUREON [--json]

options:
  -h, --help            show this help message and exit
  --target-mac TARGET_MAC
                        Target MAC address
  --secureon SECUREON   SecureON 6-byte password
  --json                Output results in JSON format
";

/// The HTTP status a failure maps to, and its text.
type Refusal = (u16, String);

fn bad(text: impl Into<String>) -> Refusal {
    (400, text.into())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn object<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn hex(bytes: &[u8], separator: &str) -> String {
    let pairs: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    pairs.join(separator)
}

/// The hex digits in `value`, whatever separates them, and the six bytes they spell when there are twelve.
fn six_bytes(value: &str) -> (usize, Option<[u8; 6]>) {
    let digits = value.chars().filter_map(|c| c.to_digit(16));
    let (count, number) = digits.fold((0, 0u64), |(count, number), digit| {
        (count + 1, number << 4 | u64::from(digit))
    });
    let [_, _, bytes @ ..] = number.to_be_bytes();
    (count, (count == 12).then_some(bytes))
}

/// 6 x 0xFF, 16 x the MAC, then the SecureON password: 108 bytes.
fn magic_packet(mac: &str, secureon: &str) -> Result<Vec<u8>, Refusal> {
    let mac = six_bytes(mac).1.ok_or_else(|| {
        bad(format!(
            "Invalid MAC address format: '{mac}' (must resolve to 6 hex bytes / 12 hex digits)"
        ))
    })?;
    let trimmed = secureon.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"));
    let (count, password) = six_bytes(digits.unwrap_or(trimmed));
    let password = password
        .or_else(|| secureon.as_bytes().try_into().ok())
        .ok_or_else(|| {
            bad(format!(
                "SecureON password must be exactly 6 bytes (got {} bytes / hex-length {count}). \
                 Provide 12 hex digits (e.g. '01:02:03:04:05:06' or '010203040506') or a 6-character ASCII string.",
                secureon.len()
            ))
        })?;
    Ok([&[0xff; 6][..], &mac.repeat(16), &password].concat())
}

fn describe(packet: &[u8]) -> Json {
    let (mac, password) = (&packet[6..12], &packet[102..]);
    object([
        ("status", text("valid")),
        ("packet_length", Json::Int(packet.len() as i64)),
        ("target_mac", text(&hex(mac, ":"))),
        ("mac_hex", text(&hex(mac, ""))),
        ("secureon_hex", text(&hex(password, ""))),
        ("packet_hex", text(&hex(packet, ""))),
    ])
}

fn check_interface(name: &str) -> Result<(), Refusal> {
    let lower = name.to_lowercase();
    let listed = |prefixes: &str| prefixes.split(' ').any(|prefix| lower.starts_with(prefix));
    if listed(DENIED_IFACES) {
        return Err((403, format!("Security invariant violation: prohibited emission across untrusted/public interface '{name}'")));
    }
    if !name.is_empty() && !listed(ALLOWED_IFACES) {
        return Err((403, format!("Security invariant violation: interface '{name}' is not in allowed private/mesh/LAN set")));
    }
    Ok(())
}

/// Only addresses the IANA registry marks as not globally reachable are destinations.
fn check_destination(address: &str) -> Result<Ipv4Addr, Refusal> {
    let ip: Ipv4Addr = address.parse().map_err(|_| {
        bad(format!(
            "Invalid IP address '{address}': '{address}' does not appear to be an IPv4 address"
        ))
    })?;
    match ip.octets() {
        [0 | 10 | 127 | 240.., ..]
        | [100, 64..=127, ..]
        | [169, 254, ..]
        | [172, 16..=31, ..]
        | [192, 0, 0, 0..=8 | 11..]
        | [192, 0, 2, _]
        | [192, 168, ..]
        | [198, 18 | 19, ..]
        | [198, 51, 100, _]
        | [203, 0, 113, _] => Ok(ip),
        _ => Err((403, format!("Security invariant violation: prohibited emission to public/untrusted IP '{address}' (only private LAN, mesh, loopback, or broadcast allowed)"))),
    }
}

fn send(packet: &[u8], ip: Ipv4Addr, port: i64, interface: &str) -> Outcome<()> {
    let port = u16::try_from(port).map_err(|_| "port must be 0-65535")?;
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    if !interface.is_empty() {
        // An unprivileged caller may not bind to a device; the packet then takes the normal route.
        // SAFETY: the pointer and length describe `interface`, which outlives the call.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_BINDTODEVICE,
                interface.as_ptr().cast(),
                interface.len() as libc::socklen_t,
            );
        }
    }
    socket.send_to(packet, (ip, port))?;
    Ok(())
}

struct Wake<'a> {
    mac: &'a str,
    secureon: &'a str,
    address: &'a str,
    port: i64,
    interface: Option<&'a str>,
    dry_run: bool,
}

fn wake(request: &Wake) -> Result<Json, Refusal> {
    let interface = request.interface.unwrap_or_default();
    let ip = check_destination(request.address)?;
    check_interface(interface)?;
    let packet = magic_packet(request.mac, request.secureon)?;
    if !request.dry_run {
        send(&packet, ip, request.port, interface)
            .map_err(|error| (500, format!("Internal server error: {error}")))?;
    }
    let status = if request.dry_run { "dry-run" } else { "sent" };
    Ok(object([
        ("status", text(status)),
        ("broadcast_ip", text(request.address)),
        ("port", Json::Int(request.port)),
        ("interface", request.interface.map_or(Json::Null, text)),
        ("packet_length", Json::Int(packet.len() as i64)),
        ("sent", Json::Bool(!request.dry_run)),
        ("target_mac", text(request.mac)),
        ("packet_hex", text(&hex(&packet, ""))),
    ]))
}

/// The token this host expects: the environment's, else the token file's.
fn configured_token() -> Option<String> {
    // Lossy, so a token that is not text still counts as configured rather than letting anyone in.
    let named = std::env::var_os(TOKEN_ENV).map(|token| token.to_string_lossy().into_owned());
    named.filter(|token| !token.is_empty()).or_else(|| {
        let held = std::fs::read_to_string(TOKEN_FILE).ok()?;
        Some(held.trim().to_owned()).filter(|t| !t.is_empty())
    })
}

/// Compares in constant time. With nothing configured, any token that is not blank is accepted.
fn accepts(token: &str, expected: Option<&str>) -> bool {
    if token.trim().is_empty() {
        return false;
    }
    expected.is_none_or(|expected| {
        let pairs = token.bytes().zip(expected.bytes());
        let differ = pairs.fold(0, |acc, (a, b)| std::hint::black_box(acc | (a ^ b)));
        token.len() == expected.len() && differ == 0
    })
}

struct Request {
    line: String,
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

/// None when the peer sent nothing. The body is read even when it will not be used: closing a
/// connection with bytes unread can reset it before the peer sees the reply.
fn read_request(from: &mut impl BufRead) -> io::Result<Option<Request>> {
    let malformed = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what);
    let mut head = Vec::new();
    let mut limited = from.take(HEAD_MAX);
    loop {
        let start = head.len();
        limited.read_until(b'\n', &mut head)?;
        match &head[start..] {
            [] if start == 0 => return Ok(None),
            b"\r\n" | b"\n" => break,
            [.., b'\n'] => {}
            _ => return Err(malformed("the request head is cut short or too long")),
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let line = lines.next().unwrap_or_default();
    let [method, path, _] = line.split(' ').collect::<Vec<_>>()[..] else {
        return Err(malformed("bad request line"));
    };
    let header = |name: &str| {
        let mut rows = lines.clone().filter_map(|line| line.split_once(':'));
        let row = rows.find(|row| row.0.eq_ignore_ascii_case(name));
        row.map(|row| row.1.trim())
    };
    let length = header("Content-Length").map_or(Ok(0), str::parse);
    let length = length.map_err(|_| malformed("bad Content-Length"))?;
    if length > BODY_MAX {
        return Err(malformed("the body is too long"));
    }
    let mut body = Vec::new();
    from.take(length).read_to_end(&mut body)?;
    Ok(Some(Request {
        line: line.into(),
        method: method.into(),
        path: path.into(),
        authorization: header("Authorization").map(str::to_owned),
        body,
    }))
}

fn parse_body(body: &[u8]) -> Outcome<Json> {
    if body.is_empty() {
        return Ok(Json::Dict(Vec::new()));
    }
    match Json::parse(std::str::from_utf8(body)?)? {
        data @ Json::Dict(_) => Ok(data),
        _ => Err("not an object".into()),
    }
}

fn wake_from(data: &Json, mac: &str, secureon: &str) -> Result<Json, Refusal> {
    wake(&Wake {
        mac,
        secureon,
        address: match data.get("broadcast_ip") {
            None => BROADCAST,
            Some(value) => value
                .as_str()
                .ok_or_else(|| bad("broadcast_ip must be a string"))?,
        },
        port: match data.get("port") {
            None => Some(WOL_PORT),
            Some(Json::Int(port)) => Some(*port),
            Some(Json::Float(port)) => Some(*port as i64),
            Some(Json::Str(port)) => port.trim().parse().ok(),
            Some(_) => None,
        }
        .ok_or_else(|| bad("port must be a number"))?,
        interface: match data.get("interface") {
            None | Some(Json::Null) => None,
            Some(Json::Str(name)) => Some(name),
            Some(_) => return Err(bad("interface must be a string")),
        },
        // An empty value means "really send", as it always has: a peer must not be told a wake was only simulated.
        dry_run: match data.get("dry_run") {
            None | Some(Json::Null) => false,
            Some(Json::Bool(on)) => *on,
            Some(Json::Int(number)) => *number != 0,
            Some(Json::Float(number)) => *number != 0.0,
            Some(Json::Str(text)) => !text.is_empty(),
            Some(Json::List(rows)) => !rows.is_empty(),
            Some(Json::Dict(rows)) => !rows.is_empty(),
        },
    })
}

fn failure(code: u16, status: &str, error: &str) -> (u16, Json) {
    let body = object([("error", text(error)), ("status", text(status))]);
    (code, body)
}

fn answer(request: &Request, token: &str) -> (u16, Json) {
    let waking = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/health" | "/status") => {
            let body = object([
                ("status", text("healthy")),
                ("service", text(NAME)),
                ("version", text("1.0.0")),
            ]);
            return (200, body);
        }
        ("POST", "/wake" | "/api/v1/wake" | "/") => true,
        ("POST", "/verify-packet" | "/api/v1/verify-packet") => false,
        ("GET" | "POST", path) => {
            let body = object([
                ("error", text("Not found")),
                ("path", text(path)),
                ("status", text("not_found")),
            ]);
            return (404, body);
        }
        _ => return failure(501, "error", "Unsupported method"),
    };
    if waking {
        let given = request.authorization.as_deref();
        let given = given.and_then(|value| value.strip_prefix("Bearer "));
        if !given.is_some_and(|given| accepts(given.trim(), Some(token))) {
            let error = "Unauthorized: valid Bearer token required in Authorization header";
            return failure(401, "unauthorized", error);
        }
    }
    let data = match parse_body(&request.body) {
        Ok(data) => data,
        Err(error) => {
            return failure(
                400,
                "bad_request",
                &format!("Invalid JSON payload: {error}"),
            )
        }
    };
    let field = |key| data.get(key).and_then(Json::as_str).unwrap_or_default();
    let (mac, secureon) = (field("target_mac"), field("secureon"));
    let result = if mac.is_empty() || secureon.is_empty() {
        Err(bad("Missing required fields: target_mac and secureon"))
    } else if waking {
        wake_from(&data, mac, secureon)
    } else {
        magic_packet(mac, secureon).map(|packet| describe(&packet))
    };
    match result {
        Ok(body) => (200, body),
        Err((code, error)) if !waking => (code, object([("error", text(&error))])),
        Err((code @ 400, error)) => failure(code, "bad_request", &error),
        Err((code @ 403, error)) => failure(code, "forbidden", &error),
        Err((code, error)) => failure(code, "error", &error),
    }
}

fn handle(stream: TcpStream, peer: &str, token: &str) {
    let mut stream = BufReader::new(stream);
    let request = read_request(&mut stream);
    let refused = request.is_err();
    let (line, (code, body)) = match request {
        Ok(None) => return,
        Ok(Some(request)) => (
            request.line.escape_default().to_string(),
            answer(&request, token),
        ),
        Err(error) => (
            String::new(),
            failure(400, "bad_request", &error.to_string()),
        ),
    };
    let _ = writeln!(io::stderr(), "[{NAME}] {peer} - \"{line}\" {code} -");
    let reason = if code == 200 { "OK" } else { "Error" };
    let body = body.pretty(2, false, true);
    let length = body.len();
    let reply = format!("HTTP/1.0 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}");
    let _ = stream.get_mut().write_all(reply.as_bytes());
    if refused {
        // Closing with bytes unread resets the connection, and the peer would lose the reply.
        let _ = stream.get_ref().shutdown(Shutdown::Write);
        let _ = io::copy(&mut stream.take(DRAIN_MAX), &mut io::sink());
    }
}

/// One thread per connection, so a slow peer holds up only itself; a silent one is dropped after PEER_IDLE.
fn serve(accept: impl Fn() -> io::Result<(TcpStream, String)>, token: &str) {
    let token: Arc<str> = token.into();
    loop {
        let Ok((stream, peer)) = accept() else {
            // Out of descriptors, most likely: let open connections finish instead of spinning.
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let _ = stream.set_read_timeout(PEER_IDLE);
        let _ = stream.set_write_timeout(PEER_IDLE);
        let token = Arc::clone(&token);
        let _ = std::thread::Builder::new().spawn(move || handle(stream, &peer, &token));
    }
}

fn serve_tcp(listener: TcpListener, token: &str) {
    serve(
        || {
            listener
                .accept()
                .map(|(stream, peer)| (stream, peer.ip().to_string()))
        },
        token,
    );
}

/// A connected socket answers to the same calls whatever its family, so TcpStream carries it.
fn serve_unix(listener: UnixListener, token: &str) {
    serve(
        || {
            listener
                .accept()
                .map(|(stream, _)| (OwnedFd::from(stream).into(), "unix".into()))
        },
        token,
    );
}

fn daemon(options: &Options) -> Outcome<()> {
    let given = options.get("--auth-token").filter(|t| !t.is_empty());
    let token = given.map(str::to_owned).or_else(configured_token);
    let token = token.unwrap_or_else(|| DEFAULT_TOKEN.into());
    // SAFETY: `interrupt` is initialised by sigemptyset before use. Blocking the signal before any
    // thread starts leaves it to sigwait below.
    let interrupt = unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    let socket = options.get("--unix-socket").filter(|path| !path.is_empty());
    let place = if let Some(path) = socket {
        if Path::new(path).exists() {
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        std::thread::Builder::new().spawn(move || serve_unix(listener, &token))?;
        format!("UNIX socket {path}")
    } else {
        let host = options.get("--host").unwrap_or("127.0.0.1");
        let port = options.port(DAEMON_PORT);
        let wanted = u16::try_from(port).map_err(|_| "port must be 0-65535")?;
        let bind = if host.is_empty() { "0.0.0.0" } else { host };
        let mut found = (bind, wanted).to_socket_addrs()?;
        let address = found.find(|address| address.is_ipv4());
        let listener = TcpListener::bind(address.ok_or("the host has no IPv4 address")?)?;
        std::thread::Builder::new().spawn(move || serve_tcp(listener, &token))?;
        format!("http://{host}:{port}")
    };
    let mut out = io::stdout();
    let _ = writeln!(out, "[{NAME}] Daemon running on {place} (auth required)");
    let mut signal = 0;
    // SAFETY: both pointers are to live locals.
    unsafe { libc::sigwait(&interrupt, &mut signal) };
    let _ = writeln!(out, "\n[{NAME}] Shutting down daemon.");
    if let Some(path) = socket {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// The options given, by full name; a switch has an empty value.
struct Options(Vec<(&'static str, String)>);

impl Options {
    fn get(&self, name: &str) -> Option<&str> {
        let mut given = self.0.iter().rev();
        given.find(|row| row.0 == name).map(|row| row.1.as_str())
    }
    fn port(&self, default: i64) -> i64 {
        let given = self.get("--port").and_then(|port| port.trim().parse().ok());
        given.unwrap_or(default)
    }

    /// Err holds the message, and whether the verb's own usage goes with it.
    fn parse(help: &'static str, args: &[String]) -> Result<Options, (bool, String)> {
        let words = usage(help).split_whitespace();
        let known = words.map(|word| (word.trim_matches(['[', ']']), word));
        let known: Vec<_> = known
            .chain([("--help", "[--help]")])
            .filter(|row| row.0.starts_with("--"))
            .collect();
        let mut options = Options(Vec::new());
        let mut extra = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let exact = known.iter().filter(|row| row.0 == name);
            let near = known
                .iter()
                .filter(|row| name.len() > 2 && row.0.starts_with(name));
            let mut found: Vec<_> = exact.collect();
            if found.is_empty() {
                found.extend(near);
            }
            let (name, switch) = match found[..] {
                [] if arg == "-h" => ("--help", true),
                [] => {
                    extra.push(arg.as_str());
                    continue;
                }
                [(name, word)] => (*name, word.ends_with(']')),
                _ => return Err((true, format!("ambiguous option: {arg}"))),
            };
            if name == "--help" {
                options.0.push((name, String::new()));
                return Ok(options);
            }
            let value = match inline {
                Some(_) if switch => Err("takes no value"),
                Some(value) => Ok(value),
                None if switch => Ok(String::new()),
                None => args
                    .next()
                    .filter(|v| !v.starts_with('-') || v.contains(' ') || v.parse::<f64>().is_ok())
                    .cloned()
                    .ok_or("expected one argument"),
            };
            let value = value.map_err(|error| (true, format!("argument {name}: {error}")))?;
            if name == "--port" && value.trim().parse::<i64>().is_err() {
                let error = format!("argument --port: invalid int value: '{value}'");
                return Err((true, error));
            }
            options.0.push((name, value));
        }
        let required = known.iter().filter(|row| !row.1.starts_with('['));
        let missing: Vec<_> = required
            .map(|row| row.0)
            .filter(|name| options.get(name).is_none())
            .collect();
        if !missing.is_empty() {
            let names = missing.join(", ");
            let error = format!("the following arguments are required: {names}");
            return Err((true, error));
        }
        if !extra.is_empty() {
            let error = format!("unrecognized arguments: {}", extra.join(" "));
            return Err((false, error));
        }
        Ok(options)
    }
}

fn usage(help: &str) -> &str {
    help.split("\n\n").next().unwrap_or_default()
}

fn usage_error(program: &str, help: &str, error: &str) -> i32 {
    eprintln!("{}\n{program}: error: {error}", usage(help));
    2
}

fn cli_wake(options: &Options) -> Result<(Json, String), Refusal> {
    let field = |name| options.get(name).unwrap_or_default();
    let expected = configured_token();
    let given = options.get("--auth-token").filter(|t| !t.is_empty());
    let token = given.or(expected.as_deref()).unwrap_or_default();
    if !accepts(token, expected.as_deref()) {
        return Err((401, format!("Security invariant violation: unauthenticated wake call rejected. Specify valid --auth-token or set {TOKEN_ENV}.")));
    }
    let request = Wake {
        mac: field("--target-mac"),
        secureon: field("--secureon"),
        address: options.get("--broadcast-ip").unwrap_or(BROADCAST),
        port: options.port(WOL_PORT),
        interface: options.get("--interface"),
        dry_run: options.get("--dry-run").is_some(),
    };
    let result = wake(&request)?;
    let action = if request.dry_run {
        "Simulated sending"
    } else {
        "Sent"
    };
    let line = format!(
        "[{NAME}] {action} 108-byte WoL packet with SecureON to {} via {}:{}",
        request.mac, request.address, request.port
    );
    Ok((result, line))
}

fn cli_verify(options: &Options) -> Result<(Json, String), Refusal> {
    let field = |name| options.get(name).unwrap_or_default();
    let packet = magic_packet(field("--target-mac"), field("--secureon"))?;
    let (mac, password) = (&packet[6..12], &packet[102..]);
    let lines = [
        format!("[{NAME}] Packet verification: SUCCESS"),
        format!("  Target MAC:      {} ({})", hex(mac, ":"), hex(mac, "")),
        format!("  SecureON Hex:    {}", hex(password, "")),
        format!("  Packet Length:   {} bytes", packet.len()),
        format!("  Magic Payload:   {}", hex(&packet, "")),
    ];
    Ok((describe(&packet), lines.join("\n")))
}

fn main(args: &[String]) -> i32 {
    let verb = args.first().map_or("", String::as_str);
    let help = match verb {
        "wake" => WAKE_HELP,
        "daemon" => DAEMON_HELP,
        "verify-packet" => VERIFY_HELP,
        "-h" | "--help" => {
            print!("{HELP}");
            return 0;
        }
        _ => {
            let error = if verb.is_empty() || verb.starts_with('-') {
                "the following arguments are required: verb".into()
            } else {
                format!("argument verb: invalid choice: '{verb}' (choose from 'wake', 'daemon', 'verify-packet')")
            };
            return usage_error(NAME, HELP, &error);
        }
    };
    let options = match Options::parse(help, &args[1..]) {
        Ok(options) => options,
        Err((true, error)) => return usage_error(&format!("{NAME} {verb}"), help, &error),
        Err((false, error)) => return usage_error(NAME, HELP, &error),
    };
    if options.get("--help").is_some() {
        print!("{help}");
        return 0;
    }
    if verb == "daemon" {
        // Not quiet_pipe(): a peer that hangs up mid-reply must not end the daemon.
        return match daemon(&options) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Error: {error}");
                1
            }
        };
    }
    quiet_pipe();
    let json = options.get("--json").is_some();
    let result = match verb {
        "wake" => cli_wake(&options),
        _ => cli_verify(&options),
    };
    match result {
        Ok((body, _)) if json => println!("{}", body.pretty(2, false, true)),
        Ok((_, line)) => println!("{line}"),
        Err((_, error)) => {
            if json {
                let body = object([("status", text("error")), ("error", text(&error))]);
                println!("{}", body.pretty(2, false, true));
            } else {
                eprintln!("Error: {error}");
            }
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: &str = "ffffffffffffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeffaabbccddeeff736563726574";

    #[test]
    fn packets_targets_tokens_options_and_requests_are_checked() {
        for (mac, secureon, password) in [
            ("AA:BB:CC:DD:EE:FF", "secret", "736563726574"),
            ("aabb.ccdd.eeff", "secret", "736563726574"),
            ("aabbccddeeff", " 0X01-02-03-04-05-06 ", "010203040506"),
            ("aabbccddeeff", "123456", "313233343536"),
            ("aabbccddeeff", "112233445566", "112233445566"),
        ] {
            let packet = magic_packet(mac, secureon).map(|packet| hex(&packet, ""));
            let expected = format!("{}{password}", &PACKET[..204]);
            assert_eq!(packet, Ok(expected), "{mac} {secureon}");
        }
        let (_, error) = magic_packet("aabbccddeeff", " 0102030405061 ").unwrap_err();
        assert!(error.contains("(got 15 bytes / hex-length 13)"), "{error}");
        for secureon in ["bad", "short", "toolong!", "11:22:33:44:55"] {
            let (code, error) = magic_packet("aabbccddeeff", secureon).unwrap_err();
            let said = error.contains("SecureON password must be exactly 6 bytes");
            assert!(code == 400 && said, "{secureon}: {error}");
        }
        assert_eq!(magic_packet("zz", "secret").unwrap_err().0, 400);

        for (address, code) in [
            (BROADCAST, None),
            ("0.0.0.0", None),
            ("100.64.0.1", None),
            ("192.168.1.255", None),
            ("10.0.0.255", None),
            ("127.0.0.1", None),
            ("172.16.0.255", None),
            ("203.0.113.5", None),
            ("8.8.8.8", Some(403)),
            ("1.1.1.1", Some(403)),
            ("142.250.190.46", Some(403)),
            ("100.128.0.1", Some(403)),
            ("172.32.0.1", Some(403)),
            ("192.0.0.9", Some(403)),
            ("224.0.0.1", Some(403)),
            ("", Some(400)),
            ("010.0.0.1", Some(400)),
            ("1.2.3", Some(400)),
            ("::1", Some(400)),
        ] {
            let refusal = check_destination(address).err();
            assert_eq!(refusal.map(|refusal| refusal.0), code, "{address:?}");
        }
        for name in " Eth9 eth0 enp3s0 lo mesh0 wg0 br0 lan0".split(' ') {
            assert!(check_interface(name).is_ok(), "{name:?}");
        }
        for name in "wan0 PUBLIC public untrusted-eth internet ppp0 foo0".split(' ') {
            let refused = check_interface(name).unwrap_err();
            let said = refused.1.starts_with("Security invariant violation");
            assert!(refused.0 == 403 && said, "{name}: {}", refused.1);
        }
        for (token, expected, accepted) in [
            ("any", None, true),
            ("tok", Some("tok"), true),
            (" ", None, false),
            ("", Some(""), false),
            ("to", Some("tok"), false),
            ("tokk", Some("tok"), false),
        ] {
            assert_eq!(accepts(token, expected), accepted, "{token:?} {expected:?}");
        }

        let parse = |line: &str| {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            Options::parse(WAKE_HELP, &args)
        };
        let given = parse("--target-mac=m --sec s --port -1 --js").ok().unwrap();
        assert_eq!(
            (given.get("--secureon"), given.port(WOL_PORT)),
            (Some("s"), -1)
        );
        assert!(given.get("--json").is_some() && given.get("--dry-run").is_none());
        for (line, error) in [
            (
                "--target-mac x",
                "the following arguments are required: --secureon",
            ),
            ("--port abc", "argument --port: invalid int value: 'abc'"),
            (
                "--target-mac m --secureon s extra",
                "unrecognized arguments: extra",
            ),
        ] {
            assert_eq!(parse(line).err().unwrap().1, error, "{line}");
        }

        let post =
            |length: u64| format!("POST /wake HTTP/1.1\r\ncontent-length: {length}\r\n\r\n{{}}");
        let long = "a".repeat(HEAD_MAX as usize);
        for (label, sent, body) in [
            ("whole request", post(2), Some(Some(b"{}".to_vec()))),
            ("silent peer", String::new(), Some(None)),
            ("long body", post(BODY_MAX + 1), None),
            ("cut head", "GET /health HTTP/1.1\r\nX: ".into(), None),
            ("long head", format!("GET /{long} HTTP/1.1\r\n\r\n"), None),
        ] {
            let request = read_request(&mut sent.as_bytes()).ok();
            assert_eq!(request.map(|r| r.map(|r| r.body)), body, "{label}");
        }
    }

    #[test]
    fn the_daemon_checks_the_token_and_sends_the_packet() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || serve_tcp(listener, "tok"));
        let target = UdpSocket::bind("127.0.0.1:0").unwrap();
        target.set_read_timeout(PEER_IDLE).unwrap();
        let port = target.local_addr().unwrap().port();
        let call = |path: &str, bearer: &str, body: &str| {
            let headers = [("Authorization", bearer)];
            let body = Some(body.as_bytes());
            let url = format!("{url}{path}");
            let reply = crate::support::http("POST", &url, &headers, body, Duration::from_secs(9));
            let reply = reply.unwrap();
            (reply.status, String::from_utf8(reply.body).unwrap())
        };
        let machine = r#""target_mac":"AA:BB:CC:DD:EE:FF","secureon":"secret""#;
        let body = format!(r#"{{{machine},"broadcast_ip":"127.0.0.1","port":{port}}}"#);
        let refused = format!(r#"{{{machine},"interface":"wan0"}}"#);
        for (path, bearer, body, code) in [
            ("/wake", "Bearer bad", &*body, 401),
            ("/wake", "Bearer tok", &*refused, 403),
            ("/wake", "Bearer tok", "{bad", 400),
            ("/verify-packet", "", "{}", 400),
            ("/other", "", "{}", 404),
        ] {
            assert_eq!(call(path, bearer, body).0, code, "{path} {bearer} {body}");
        }
        assert_eq!(
            call("/wake", "Bearer tok", &body),
            (200, format!("{{\n  \"status\": \"sent\",\n  \"broadcast_ip\": \"127.0.0.1\",\n  \"port\": {port},\n  \"interface\": null,\n  \"packet_length\": 108,\n  \"sent\": true,\n  \"target_mac\": \"AA:BB:CC:DD:EE:FF\",\n  \"packet_hex\": \"{PACKET}\"\n}}"))
        );
        let mut got = [0; 200];
        let size = target.recv(&mut got).unwrap();
        assert_eq!(hex(&got[..size], ""), PACKET);
        // Read to the end: without the drain in handle() this ends in a reset, not the reply.
        let mut peer = TcpStream::connect(&url["http://".len()..]).unwrap();
        let head = "POST /wake HTTP/1.1\r\nContent-Length: 300000\r\n\r\n";
        peer.write_all((head.to_owned() + &"a".repeat(300_000)).as_bytes())
            .unwrap();
        let mut reply = String::new();
        peer.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.0 400 "), "{reply}");
        for (value, status) in [
            ("\"\"", "sent"),
            ("[]", "sent"),
            ("0.0", "sent"),
            ("0", "sent"),
            ("\"no\"", "dry-run"),
            ("[0]", "dry-run"),
            ("true", "dry-run"),
        ] {
            let body = format!(
                r#"{{{machine},"broadcast_ip":"127.0.0.1","port":{port},"dry_run":{value}}}"#
            );
            let reply = call("/wake", "Bearer tok", &body).1;
            assert!(
                reply.contains(&format!("\"status\": \"{status}\"")),
                "{value}: {reply}"
            );
        }
    }
}
