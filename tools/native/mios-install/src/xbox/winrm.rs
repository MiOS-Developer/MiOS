// AI-hint: PowerShell over WinRM with NTLMv2 sign-in and message encryption on plain HTTP, for the Xbox image worker, probe and owner-password tools.
// AI-related: usr/libexec/mios/win/xbox/worker.py, usr/libexec/mios/win/xbox/probe.py, usr/libexec/mios/win/xbox/owner_password.py
use crate::{dict, xbox::value::Value};
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use md4::Md4;
use md5::{Digest, Md5};
use quick_xml::{escape::escape, events::Event};
use rc4::{consts::U16, KeyInit, Rc4, StreamCipher};
use std::{
    fmt,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::{Duration, SystemTime},
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The arguments were refused before anything was sent.
    Config,
    InvalidCredentials,
    /// An HTTP error whose body is no WSMan fault.
    HttpStatus,
    WsmanFault,
    /// The server had nothing to report within the operation timeout; waiting for output retries this itself.
    OperationTimeout,
    Connection,
    ConnectTimeout,
    ReadTimeout,
    /// The answer is malformed or fails its integrity check.
    Protocol,
}

#[derive(Clone, Debug)]
pub struct Error {
    pub kind: Kind,
    pub wsman_fault_code: Option<u32>,
    message: String,
}

impl Error {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            wsman_fault_code: None,
            message: message.into(),
        }
    }
    /// The connection failed: nothing is known about whether the command ran.
    pub fn is_transport(&self) -> bool {
        self.kind == Kind::Connection || self.is_timeout()
    }
    pub fn is_timeout(&self) -> bool {
        matches!(self.kind, Kind::ConnectTimeout | Kind::ReadTimeout)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn protocol(message: impl Into<String>) -> Error {
    Error::new(Kind::Protocol, message)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub status_code: i64,
    pub std_out: Vec<u8>,
    pub std_err: Vec<u8>,
}

/// Where a script can run; tests implement it to answer without a guest.
pub trait PowerShell {
    fn run_ps(&self, script: &str) -> Result<Reply>;
    /// Run a script with `data` as its one line of stdin, which no command line or script-block log shows.
    fn run_ps_input(&self, script: &str, data: &str) -> Result<Reply>;
}

/// The account and address of one guest. Every run signs in on a connection of its own and closes it.
pub struct Session {
    host: String,
    port: u16,
    path: String,
    domain: String,
    user: String,
    ntlm_hash: [u8; 16],
    workstation: String,
    operation_timeout_s: u64,
    read_timeout_s: u64,
}

impl Session {
    pub fn new(
        endpoint: &str,
        user: &str,
        password: &str,
        transport: &str,
        operation_timeout_s: u64,
        read_timeout_s: u64,
    ) -> Result<Self> {
        let config = |message: String| Error::new(Kind::Config, message);
        if transport != "ntlm" {
            return Err(config(format!(
                "unsupported auth method: {transport} (only ntlm)"
            )));
        }
        if operation_timeout_s < 1 || operation_timeout_s >= read_timeout_s {
            return Err(config(
                "read_timeout_sec must exceed operation_timeout_sec, and both must be non-zero"
                    .into(),
            ));
        }
        if user.is_empty() {
            return Err(Error::new(
                Kind::InvalidCredentials,
                "auth method ntlm requires a username",
            ));
        }
        let invalid = || config(format!("Invalid target URL: {endpoint}"));
        let url =
            regex::Regex::new(r"(?i)^(?:(https?)://)?([0-9a-z\-_.]+)(?::([0-9]+))?(/?(?:wsman)?)")
                .map_err(|e| config(e.to_string()))?
                .captures(endpoint)
                .ok_or_else(invalid)?;
        if url.get(1).is_some_and(|s| s.as_str().len() == 5) {
            return Err(config(format!(
                "only http endpoints are supported, not {endpoint}"
            )));
        }
        let port = url
            .get(3)
            .map_or(Ok(5985), |p| p.as_str().parse())
            .map_err(|_| invalid())?;
        let path = match &url[4] {
            "" => "wsman",
            path => path.trim_start_matches('/'),
        };
        let (domain, user) = user.split_once('\\').unwrap_or(("", user));
        let nt_hash: [u8; 16] = Md4::digest(utf16(password)).into();
        Ok(Self {
            host: url[2].to_owned(),
            port,
            path: format!("/{path}"),
            domain: domain.to_owned(),
            user: user.to_owned(),
            ntlm_hash: hmac(&nt_hash, &[&utf16(&(user.to_uppercase() + domain))]),
            workstation: std::fs::read_to_string("/proc/sys/kernel/hostname")
                .unwrap_or_default()
                .trim()
                .to_uppercase(),
            operation_timeout_s,
            read_timeout_s,
        })
    }

    fn run(&self, command: &str, arguments: &str, input: Option<&[u8]>) -> Result<Reply> {
        let mut channel = Channel::open(self)?;
        let shell = channel.open_shell()?;
        let reply = channel.command(&shell, command, arguments, input);
        let closed = channel.related("Delete", Some(&shell), "", "<env:Body></env:Body>");
        let reply = reply?;
        closed.map(|()| reply)
    }
}

impl PowerShell for Session {
    fn run_ps(&self, script: &str) -> Result<Reply> {
        let encoded = STANDARD.encode(utf16(script));
        let mut reply = self.run(&format!("powershell -encodedcommand {encoded}"), "", None)?;
        if let Some(text) = clixml_text(&reply.std_err) {
            reply.std_err = text.into_bytes();
        }
        Ok(reply)
    }
    fn run_ps_input(&self, script: &str, data: &str) -> Result<Reply> {
        let encoded = STANDARD.encode(utf16(script));
        let arguments = format!("-NoProfile -NonInteractive -EncodedCommand {encoded}");
        let line = format!("{data}\r\n");
        self.run("powershell.exe", &arguments, Some(line.as_bytes()))
    }
}

/// The error text inside PowerShell's CLIXML stderr; None when it is something else.
fn clixml_text(message: &[u8]) -> Option<String> {
    let body = message.strip_prefix(b"#< CLIXML\r\n")?;
    let text: String = parse_xml(std::str::from_utf8(body).ok()?)
        .ok()?
        .iter()
        .filter(|node| node.path.ends_with("/S") && node.path.matches('/').count() == 1)
        .map(|node| node.text.replace("_x000D__x000A_", "\n"))
        .collect();
    (!text.is_empty()).then(|| text.trim().to_owned())
}

// ---- NTLMv2 (MS-NLMP) ----

const UNICODE: u32 = 0x1;
const SIGN: u32 = 0x10;
const SEAL: u32 = 0x20;
const EXTENDED_SECURITY: u32 = 0x8_0000;
const TARGET_INFO: u32 = 0x80_0000;
const TARGET_TYPES: u32 = 0x7_0000;
const KEY_128: u32 = 0x2000_0000;
const KEY_EXCHANGE: u32 = 0x4000_0000;
/// Also unicode or OEM text, target name, NTLM, always sign, version and 56-bit keys.
const OFFERED: u32 = 0xe208_8237;
const REQUIRED: u32 = UNICODE | SIGN | SEAL | EXTENDED_SECURITY | KEY_128 | KEY_EXCHANGE;
const VERSION: [u8; 8] = [0, 13, 0, 0, 0, 0, 0, 15];

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn hmac_state(key: &[u8; 16], parts: &[&[u8]]) -> Hmac<Md5> {
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(key);
    let mut mac = <Hmac<Md5> as Mac>::new(&block.into());
    parts.iter().for_each(|part| mac.update(part));
    mac
}

fn hmac(key: &[u8; 16], parts: &[&[u8]]) -> [u8; 16] {
    hmac_state(key, parts).finalize().into_bytes().into()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|e| Error::new(Kind::Config, format!("/dev/urandom: {e}")))?;
    Ok(bytes)
}

/// One direction of an encrypted connection.
struct Direction {
    cipher: Rc4<U16>,
    sign_key: [u8; 16],
    sequence: u32,
}

impl Direction {
    fn new(session_key: &[u8; 16], name: &str) -> Self {
        let derive = |usage: &str| -> [u8; 16] {
            Md5::new()
                .chain_update(session_key)
                .chain_update(format!(
                    "session key to {name} {usage} key magic constant\0"
                ))
                .finalize()
                .into()
        };
        Self {
            cipher: Rc4::new(&derive("sealing").into()),
            sign_key: derive("signing"),
            sequence: 0,
        }
    }
    fn mac(&mut self, message: &[u8]) -> ([u8; 4], Hmac<Md5>) {
        let sequence = self.sequence.to_le_bytes();
        self.sequence = self.sequence.wrapping_add(1);
        (sequence, hmac_state(&self.sign_key, &[&sequence, message]))
    }
    /// The 16-byte signature, then the encrypted message.
    fn seal(&mut self, message: &[u8]) -> Vec<u8> {
        let mut sealed = message.to_vec();
        self.cipher.apply_keystream(&mut sealed);
        let (sequence, mac) = self.mac(message);
        let mut checksum = mac.finalize().into_bytes();
        self.cipher.apply_keystream(&mut checksum[..8]);
        [&[1, 0, 0, 0], &checksum[..8], &sequence, &sealed].concat()
    }
    fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>> {
        let forged = || protocol("Invalid Message integrity Check (MIC) detected");
        let (signature, message) = sealed.split_at_checked(16).ok_or_else(forged)?;
        let mut message = message.to_vec();
        self.cipher.apply_keystream(&mut message);
        let (sequence, mac) = self.mac(&message);
        let mut checksum = signature[4..12].to_vec();
        self.cipher.apply_keystream(&mut checksum);
        if signature[..4] != [1, 0, 0, 0] || signature[12..] != sequence {
            return Err(forged());
        }
        mac.verify_truncated_left(&checksum).map_err(|_| forged())?;
        Ok(message)
    }
}

fn negotiate() -> Vec<u8> {
    let no_text = [0, 0, 0, 0, 40, 0, 0, 0];
    let flags = OFFERED.to_le_bytes();
    [
        b"NTLMSSP\0\x01\0\0\0".as_slice(),
        &flags,
        &no_text,
        &no_text,
        &VERSION,
    ]
    .concat()
}

fn u16_at(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// A challenge's flags, server nonce and target information pairs.
type Challenge = (u32, Vec<u8>, Vec<(usize, Vec<u8>)>);

fn parse_challenge(data: &[u8]) -> Option<Challenge> {
    if !data.starts_with(b"NTLMSSP\0\x02\0\0\0") {
        return None;
    }
    let mut pairs = Vec::new();
    let length = u16_at(data, 40)?;
    if length > 0 {
        let start = u32_at(data, 44)? as usize;
        let info = data.get(start..start.checked_add(length)?)?;
        let mut at = 0;
        while at < info.len() {
            let (id, size) = (u16_at(info, at)?, u16_at(info, at + 2)?);
            if id == 0 {
                break;
            }
            pairs.push((id, info.get(at + 4..at + 4 + size)?.to_vec()));
            at += 4 + size;
        }
    }
    Some((u32_at(data, 20)?, data.get(24..32)?.to_vec(), pairs))
}

/// The message that proves the password, which itself never leaves this program.
fn authenticate(
    session: &Session,
    challenge: &[u8],
    nonce: [u8; 8],
    session_key: [u8; 16],
) -> Result<Vec<u8>> {
    const FLAGS: usize = 6;
    const TIMESTAMP: usize = 7;
    const TARGET_NAME: usize = 9;
    let (offered, server_nonce, mut pairs) =
        parse_challenge(challenge).ok_or_else(|| protocol("malformed NTLM challenge"))?;
    let flags = offered & (OFFERED | TARGET_INFO | TARGET_TYPES);
    if flags & REQUIRED != REQUIRED {
        return Err(protocol(
            "the server did not negotiate NTLM signing and sealing with 128-bit keys",
        ));
    }
    let find = |pairs: &[(usize, Vec<u8>)], id| pairs.iter().position(|pair| pair.0 == id);
    let mut set = |id, value| match find(&pairs, id) {
        Some(at) => pairs[at].1 = value,
        None => pairs.push((id, value)),
    };
    set(
        TARGET_NAME,
        utf16(&format!("http/{}", session.host.to_lowercase())),
    );
    let timestamp = find(&pairs, TIMESTAMP).map(|at| pairs[at].1.clone());
    // A server that sends its clock also checks the message integrity code.
    let with_mic = timestamp.is_some();
    if with_mic {
        let at = find(&pairs, FLAGS);
        let old = at.and_then(|at| u32_at(&pairs[at].1, 0)).unwrap_or(0);
        let value = (old | 2).to_le_bytes().to_vec();
        match at {
            Some(at) => pairs[at].1 = value,
            None => pairs.push((FLAGS, value)),
        }
    }
    let timestamp = timestamp.unwrap_or_else(|| {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let ticks = now.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
        ticks.to_le_bytes().to_vec()
    });
    let mut proof = [&[1, 1, 0, 0, 0, 0, 0, 0], &timestamp[..], &nonce, &[0; 4]].concat();
    for (id, value) in &pairs {
        proof.extend((*id as u16).to_le_bytes());
        proof.extend((value.len() as u16).to_le_bytes());
        proof.extend(value);
    }
    proof.extend([0; 8]);
    let nt_proof = hmac(&session.ntlm_hash, &[&server_nonce, &proof]);
    let exchange_key = hmac(&session.ntlm_hash, &[&nt_proof]);
    let mut lm = [0u8; 24];
    if !with_mic {
        lm[..16].copy_from_slice(&hmac(&session.ntlm_hash, &[&server_nonce, &nonce]));
        lm[16..].copy_from_slice(&nonce);
    }
    let mut encrypted_key = session_key;
    Rc4::<U16>::new(&exchange_key.into()).apply_keystream(&mut encrypted_key);

    let mut message = b"NTLMSSP\0\x03\0\0\0".to_vec();
    let mut payload: Vec<u8> = Vec::new();
    for field in [
        &lm[..],
        &[&nt_proof[..], &proof].concat(),
        &utf16(&session.domain),
        &utf16(&session.user),
        &utf16(&session.workstation),
        &encrypted_key,
    ] {
        let length = (field.len() as u16).to_le_bytes();
        message.extend([length, length].concat());
        message.extend((88 + payload.len() as u32).to_le_bytes());
        payload.extend(field);
    }
    message.extend((flags | 0x200_0000).to_le_bytes());
    message.extend(VERSION);
    message.extend([0; 16]);
    message.extend(payload);
    if with_mic {
        let mic = hmac(&session_key, &[&negotiate(), challenge, &message]);
        message[72..88].copy_from_slice(&mic);
    }
    Ok(message)
}

// ---- HTTP and message encryption (MS-WSMV 2.2.9.1) ----

const BOUNDARY: &[u8] = b"--Encrypted Boundary";
const SOAP: &str = "application/soap+xml;charset=UTF-8";
const ENCRYPTED: &str = "protocol=\"application/HTTP-SPNEGO-session-encrypted\"";
/// Far above the 150 KiB envelope the requests allow.
const MAX_ANSWER: usize = 16 << 20;
const MAX_DEPTH: usize = 256;

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> String {
        let values = self.headers.iter().filter(|row| row.0 == name);
        values.map(|row| &*row.1).collect::<Vec<_>>().join(", ")
    }
}

/// One signed-in connection. NTLM binds the sign-in to it, so a lost connection ends the channel.
struct Channel<'a> {
    session: &'a Session,
    stream: Option<BufReader<TcpStream>>,
    keys: Option<(Direction, Direction)>,
}

impl<'a> Channel<'a> {
    fn open(session: &'a Session) -> Result<Self> {
        let mut channel = Self {
            session,
            stream: None,
            keys: None,
        };
        let first = channel.post(SOAP, None, b"")?;
        if first.status != 401 {
            return Err(match first.status {
                200..=299 => protocol("the server did not ask for a sign-in"),
                status => http_error(status, &first.body),
            });
        }
        let offered = first.header("www-authenticate").to_lowercase();
        let scheme = ["NTLM", "Negotiate"]
            .into_iter()
            .find(|scheme| offered.contains(&scheme.to_lowercase()))
            .ok_or_else(rejected)?;
        let token = format!("{scheme} {}", STANDARD.encode(negotiate()));
        let second = channel.post(SOAP, Some(&token), b"")?;
        let offered = second.header("www-authenticate");
        let challenge = offered
            .split(',')
            .find_map(|part| part.trim().strip_prefix(scheme)?.strip_prefix(' '))
            .ok_or_else(|| {
                Error::new(
                    Kind::InvalidCredentials,
                    "Access denied: Server did not respond with NTLM challenge token",
                )
            })?;
        let challenge = STANDARD
            .decode(challenge.trim())
            .map_err(|_| protocol("malformed NTLM challenge"))?;
        let session_key = random()?;
        let proof = authenticate(session, &challenge, random()?, session_key)?;
        let token = format!("{scheme} {}", STANDARD.encode(proof));
        channel.keys = Some((
            Direction::new(&session_key, "client-to-server"),
            Direction::new(&session_key, "server-to-client"),
        ));
        let third = channel.post(SOAP, Some(&token), b"")?;
        channel.checked(third)?;
        Ok(channel)
    }

    fn failed(&self, error: io::Error) -> Error {
        let Session { host, port, .. } = self.session;
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Error::new(
                Kind::ReadTimeout,
                format!(
                    "{host}:{port}: Read timed out. (read timeout={})",
                    self.session.read_timeout_s
                ),
            ),
            _ => Error::new(Kind::Connection, format!("{host}:{port}: {error}")),
        }
    }

    fn connect(&self) -> Result<BufReader<TcpStream>> {
        let Session { host, port, .. } = self.session;
        let limit = Duration::from_secs(self.session.read_timeout_s);
        let mut last = io::Error::other("the name has no address");
        for address in (host.as_str(), *port)
            .to_socket_addrs()
            .map_err(|e| self.failed(e))?
        {
            let made = TcpStream::connect_timeout(&address, limit).and_then(|stream| {
                stream.set_read_timeout(Some(limit))?;
                stream.set_write_timeout(Some(limit))?;
                stream.set_nodelay(true)?;
                Ok(BufReader::new(stream))
            });
            match made {
                Ok(stream) => return Ok(stream),
                Err(e) => last = e,
            }
        }
        let kind = match last.kind() {
            io::ErrorKind::TimedOut => Kind::ConnectTimeout,
            _ => Kind::Connection,
        };
        Err(Error::new(
            kind,
            format!("{host}:{port}: cannot connect: {last}"),
        ))
    }

    fn post(&mut self, content_type: &str, sign_in: Option<&str>, body: &[u8]) -> Result<Answer> {
        let Session {
            host, port, path, ..
        } = self.session;
        let mut stream = match self.stream.take() {
            Some(stream) => stream,
            None if self.keys.is_none() => self.connect()?,
            None => {
                return Err(self.failed(io::Error::other("the server closed the connection")));
            }
        };
        let sign_in = sign_in.map_or(String::new(), |t| format!("Authorization: {t}\r\n"));
        let mut request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: MiOS WinRM client\r\n\
             Accept: */*\r\nConnection: Keep-Alive\r\nContent-Type: {content_type}\r\n\
             {sign_in}Content-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend(body);
        let (answer, keep) = stream
            .get_mut()
            .write_all(&request)
            .and_then(|()| read_answer(&mut stream))
            .map_err(|e| self.failed(e))?;
        if keep {
            self.stream = Some(stream);
        }
        Ok(answer)
    }

    /// The answer's message, decrypted, when the request succeeded.
    fn checked(&mut self, answer: Answer) -> Result<String> {
        if answer.status == 401 {
            return Err(rejected());
        }
        let encrypted = answer.header("content-type").contains(ENCRYPTED);
        let body = match &mut self.keys {
            Some((_, incoming)) if encrypted => decrypt(incoming, &answer.body)?,
            _ => answer.body,
        };
        if !(200..300).contains(&answer.status) {
            return Err(http_error(answer.status, &body));
        }
        String::from_utf8(body).map_err(|_| protocol("the answer is not UTF-8"))
    }

    fn send(&mut self, message: &str) -> Result<Vec<Node>> {
        let Some((outgoing, _)) = &mut self.keys else {
            return Err(protocol("not signed in"));
        };
        let sealed = outgoing.seal(message.as_bytes());
        let mut body = BOUNDARY.to_vec();
        body.extend(
            format!(
                "\r\n\tContent-Type: application/HTTP-SPNEGO-session-encrypted\r\n\
                 \tOriginalContent: type={SOAP};Length={}\r\n",
                message.len()
            )
            .bytes(),
        );
        body.extend(BOUNDARY);
        body.extend(b"\r\n\tContent-Type: application/octet-stream\r\n");
        body.extend(16u32.to_le_bytes());
        body.extend(sealed);
        body.extend(BOUNDARY);
        body.extend(b"--\r\n");
        let kind = format!("multipart/encrypted;{ENCRYPTED};boundary=\"Encrypted Boundary\"");
        let answer = self.post(&kind, None, &body)?;
        parse_xml(&self.checked(answer)?).map_err(|e| protocol(format!("malformed answer: {e}")))
    }
}

fn rejected() -> Error {
    Error::new(
        Kind::InvalidCredentials,
        "the specified credentials were rejected by the server",
    )
}

fn read_answer(stream: &mut BufReader<TcpStream>) -> io::Result<(Answer, bool)> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    fn line(stream: &mut BufReader<TcpStream>) -> io::Result<String> {
        let mut raw = Vec::new();
        stream.take(1 << 16).read_until(b'\n', &mut raw)?;
        if raw.pop() != Some(b'\n') {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(String::from_utf8_lossy(&raw)
            .trim_end_matches('\r')
            .to_owned())
    }
    let first = line(stream)?;
    let status = first
        .strip_prefix("HTTP/1.")
        .and_then(|rest| rest.split(' ').nth(1)?.parse().ok())
        .ok_or_else(|| bad("not an HTTP answer"))?;
    let mut answer = Answer {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    };
    loop {
        let row = line(stream)?;
        if row.is_empty() {
            break;
        }
        if answer.headers.len() == 100 {
            return Err(bad("too many HTTP headers"));
        }
        if let Some((name, value)) = row.split_once(':') {
            let row = (name.trim().to_lowercase(), value.trim().to_owned());
            answer.headers.push(row);
        }
    }
    let read = |stream: &mut BufReader<TcpStream>, body: &mut Vec<u8>, size: usize| {
        if size > MAX_ANSWER - body.len() {
            return Err(bad("the answer is too large"));
        }
        let start = body.len();
        body.resize(start + size, 0);
        stream.read_exact(&mut body[start..])
    };
    let mut keep = !answer.header("connection").to_lowercase().contains("close")
        && !first.starts_with("HTTP/1.0");
    let length = answer.header("content-length");
    if answer.header("transfer-encoding").to_lowercase() == "chunked" {
        loop {
            let size = line(stream)?;
            let size = size.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size, 16).map_err(|_| bad("bad chunk size"))?;
            if size == 0 {
                while !line(stream)?.is_empty() {}
                break;
            }
            read(stream, &mut answer.body, size)?;
            line(stream)?;
        }
    } else if !length.is_empty() {
        let size = length.parse().map_err(|_| bad("bad content length"))?;
        read(stream, &mut answer.body, size)?;
    } else if status != 204 {
        keep = false;
        stream
            .take(MAX_ANSWER as u64)
            .read_to_end(&mut answer.body)?;
    }
    Ok((answer, keep))
}

fn decrypt(incoming: &mut Direction, body: &[u8]) -> Result<Vec<u8>> {
    let bad = || protocol("malformed encrypted answer");
    let find = |data: &[u8], what: &[u8]| data.windows(what.len()).position(|part| part == what);
    let boundary = [BOUNDARY, b"\r\n"].concat();
    let mut message = Vec::new();
    let mut rest = body.strip_prefix(&boundary[..]).ok_or_else(bad)?;
    loop {
        let at = find(rest, &boundary).ok_or_else(bad)?;
        let header = String::from_utf8_lossy(&rest[..at]);
        let length: usize = header
            .split_once("Length=")
            .and_then(|(_, length)| length.trim().parse().ok())
            .ok_or_else(bad)?;
        let part = rest[at + boundary.len()..]
            .strip_prefix(b"\tContent-Type: application/octet-stream\r\n")
            .ok_or_else(bad)?;
        // The stated sizes, not a search for the boundary: encrypted bytes can contain anything.
        let size = u32_at(part, 0).filter(|size| *size == 16).ok_or_else(bad)? as usize;
        let end = length
            .checked_add(4 + size)
            .filter(|end| part[4..].len() + 4 >= *end)
            .ok_or_else(bad)?;
        message.extend(incoming.open(&part[4..end])?);
        rest = part[end..].strip_prefix(BOUNDARY).ok_or_else(|| {
            protocol(
                "Encrypted length from server does not match the expected size, message has been tampered with",
            )
        })?;
        if rest.starts_with(b"--") {
            return Ok(message);
        }
        rest = rest.strip_prefix(b"\r\n").ok_or_else(bad)?;
    }
}

// ---- WS-Management ----

struct Node {
    /// Local element names from the root, joined with '/'.
    path: String,
    attributes: Vec<(String, String)>,
    /// The text before the first child element.
    text: String,
}

impl Node {
    fn attribute(&self, name: &str) -> Option<&str> {
        let row = self.attributes.iter().find(|row| row.0 == name)?;
        Some(&row.1)
    }
    fn is(&self, name: &str) -> bool {
        self.path.rsplit('/').next() == Some(name)
    }
}

fn parse_xml(text: &str) -> std::result::Result<Vec<Node>, quick_xml::Error> {
    let malformed = || quick_xml::Error::from(io::Error::other("not one well-formed element"));
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut reader = quick_xml::Reader::from_str(&text);
    reader.config_mut().expand_empty_elements = true;
    let mut nodes: Vec<Node> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    loop {
        let text = match reader.read_event()? {
            // Every node keeps its whole path, so unlimited nesting would use unlimited memory.
            Event::Start(_) if open.len() == MAX_DEPTH => return Err(malformed()),
            Event::Start(tag) => {
                let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
                let path = match open.last() {
                    Some(parent) => format!("{}/{name}", nodes[*parent].path),
                    None if nodes.is_empty() => name,
                    None => return Err(malformed()),
                };
                let mut attributes = Vec::new();
                for row in tag.attributes() {
                    let row = row?;
                    let key = String::from_utf8_lossy(row.key.as_ref()).into_owned();
                    attributes.push((key, row.unescape_value()?.into_owned()));
                }
                open.push(nodes.len());
                nodes.push(Node {
                    path,
                    attributes,
                    text: String::new(),
                });
                continue;
            }
            Event::End(_) => {
                open.pop();
                continue;
            }
            Event::Text(text) => text.unescape()?.into_owned(),
            Event::CData(text) => String::from_utf8_lossy(&text).into_owned(),
            Event::Eof if open.is_empty() && !nodes.is_empty() => return Ok(nodes),
            Event::Eof => return Err(malformed()),
            _ => continue,
        };
        match open.last() {
            Some(at) if *at + 1 == nodes.len() => nodes[*at].text.push_str(&text),
            None if !text.trim().is_empty() => return Err(malformed()),
            _ => {}
        }
    }
}

/// What an HTTP error means: the WSMan fault in its body, or just the status.
fn http_error(status: u16, body: &[u8]) -> Error {
    let message = format!("Bad HTTP response returned from server. Code {status}");
    let nodes = std::str::from_utf8(body)
        .ok()
        .and_then(|text| parse_xml(text).ok())
        .unwrap_or_default();
    let fault = |path: &str| {
        let path = format!("Envelope/Body/Fault{path}");
        nodes.iter().find(move |node| node.path == path)
    };
    if fault("").is_none() {
        return Error::new(Kind::HttpStatus, message);
    }
    let code = fault("/Detail/WSManFault").and_then(|node| node.attribute("Code")?.parse().ok());
    if code == Some(2_150_858_793) {
        return Error {
            wsman_fault_code: code,
            ..Error::new(Kind::OperationTimeout, "the WinRM operation timed out")
        };
    }
    let text = |path| {
        fault(path)
            .map(|n| n.text.as_str())
            .filter(|t| !t.is_empty())
    };
    let mut data = dict! {"transport_message" => message, "http_status_code" => i64::from(status)};
    if let Value::Dict(data) = &mut data {
        if let Some(code) = code {
            data.insert("wsmanfault_code", code);
        }
        for (key, path) in [
            ("fault_code", "/Code/Value"),
            ("fault_subcode", "/Code/Subcode/Value"),
        ] {
            if let Some(value) = text(path) {
                data.insert(key, value);
            }
        }
    }
    let reason = text("/Reason/Text").unwrap_or("(no error message in fault)");
    Error {
        wsman_fault_code: code,
        ..Error::new(
            Kind::WsmanFault,
            format!("{reason} (extended fault data: {})", data.repr()),
        )
    }
}

const SHELL: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell";
const TRANSFER: &str = "http://schemas.xmlsoap.org/ws/2004/09/transfer";

fn options(rows: [(&str, &str); 2]) -> String {
    let rows = rows.map(|(name, value)| format!("<w:Option Name=\"{name}\">{value}</w:Option>"));
    format!("<w:OptionSet>{}</w:OptionSet>", rows.concat())
}

impl Channel<'_> {
    /// Send one operation on the shell; returns the message id with the answer.
    fn operation(
        &mut self,
        action: &str,
        shell: Option<&str>,
        header: &str,
        body: &str,
    ) -> Result<(String, Vec<Node>)> {
        let mut id = u128::from_be_bytes(random()?);
        id = id & !(0xf << 76 | 0xc << 60) | 4 << 76 | 8 << 60;
        let id = format!("{id:032x}");
        let id = [&id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..]].join("-");
        let family = if matches!(action, "Create" | "Delete") {
            TRANSFER
        } else {
            SHELL
        };
        let selector = shell.map_or(String::new(), |shell| {
            format!(
                "<w:SelectorSet><w:Selector Name=\"ShellId\">{}</w:Selector></w:SelectorSet>",
                escape(shell)
            )
        });
        let message = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <env:Envelope xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" \
             xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\" \
             xmlns:a=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
             xmlns:b=\"http://schemas.dmtf.org/wbem/wsman/1/cimbinding.xsd\" \
             xmlns:n=\"http://schemas.xmlsoap.org/ws/2004/09/enumeration\" \
             xmlns:x=\"{TRANSFER}\" \
             xmlns:w=\"http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd\" \
             xmlns:p=\"http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd\" \
             xmlns:rsp=\"{SHELL}\" \
             xmlns:cfg=\"http://schemas.microsoft.com/wbem/wsman/1/config\">\
             <env:Header><a:To>http://windows-host:5985/wsman</a:To>\
             <a:ReplyTo><a:Address mustUnderstand=\"true\">\
             http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address></a:ReplyTo>\
             <w:MaxEnvelopeSize mustUnderstand=\"true\">153600</w:MaxEnvelopeSize>\
             <a:MessageID>uuid:{id}</a:MessageID>\
             <w:Locale mustUnderstand=\"false\" xml:lang=\"en-US\"></w:Locale>\
             <p:DataLocale mustUnderstand=\"false\" xml:lang=\"en-US\"></p:DataLocale>\
             <w:OperationTimeout>PT{}S</w:OperationTimeout>\
             <w:ResourceURI mustUnderstand=\"true\">{SHELL}/cmd</w:ResourceURI>\
             <a:Action mustUnderstand=\"true\">{family}/{action}</a:Action>\
             {selector}{header}</env:Header>{body}</env:Envelope>",
            self.session.operation_timeout_s
        );
        Ok((id, self.send(&message)?))
    }

    /// An operation whose answer must name the request it belongs to.
    fn related(
        &mut self,
        action: &str,
        shell: Option<&str>,
        header: &str,
        body: &str,
    ) -> Result<()> {
        let (id, nodes) = self.operation(action, shell, header, body)?;
        let related = nodes.iter().find(|node| node.is("RelatesTo"));
        match related {
            Some(node)
                if node
                    .text
                    .trim()
                    .replace("uuid:", "")
                    .eq_ignore_ascii_case(&id) =>
            {
                Ok(())
            }
            _ => Err(protocol(format!(
                "the answer to {action} is for another request"
            ))),
        }
    }

    fn open_shell(&mut self) -> Result<String> {
        let header = options([("WINRS_NOPROFILE", "FALSE"), ("WINRS_CODEPAGE", "437")]);
        let body = "<env:Body><rsp:Shell><rsp:InputStreams>stdin</rsp:InputStreams>\
                    <rsp:OutputStreams>stdout stderr</rsp:OutputStreams></rsp:Shell></env:Body>";
        let (_, nodes) = self.operation("Create", None, &header, body)?;
        nodes
            .into_iter()
            .find(|node| node.attribute("Name") == Some("ShellId"))
            .map(|node| node.text)
            .ok_or_else(|| protocol("the answer to Create names no shell"))
    }

    fn command(
        &mut self,
        shell: &str,
        command: &str,
        arguments: &str,
        input: Option<&[u8]>,
    ) -> Result<Reply> {
        let header = options([
            ("WINRS_CONSOLEMODE_STDIN", "TRUE"),
            ("WINRS_SKIP_CMD_SHELL", "FALSE"),
        ]);
        let mut line = format!("<rsp:Command>{}</rsp:Command>", escape(command));
        if !arguments.is_empty() {
            line += &format!("<rsp:Arguments>{}</rsp:Arguments>", escape(arguments));
        }
        let body = format!("<env:Body><rsp:CommandLine>{line}</rsp:CommandLine></env:Body>");
        let (_, nodes) = self.operation("Command", Some(shell), &header, &body)?;
        let id = nodes
            .iter()
            .find(|node| node.is("CommandId"))
            .map(|node| escape(node.text.as_str()).into_owned())
            .ok_or_else(|| protocol("the answer to Command names no command"))?;
        let reply = self.finish(shell, &id, input);
        let signal = format!(
            "<env:Body><rsp:Signal CommandId=\"{id}\">\
             <rsp:Code>{SHELL}/signal/terminate</rsp:Code></rsp:Signal></env:Body>"
        );
        let ended = self.related("Signal", Some(shell), "", &signal);
        let reply = reply?;
        ended.map(|()| reply)
    }

    /// Give the command its input and wait for its end.
    fn finish(&mut self, shell: &str, id: &str, input: Option<&[u8]>) -> Result<Reply> {
        if let Some(input) = input {
            let body = format!(
                "<env:Body><rsp:Send><rsp:Stream CommandId=\"{id}\" Name=\"stdin\" End=\"true\">\
                 {}</rsp:Stream></rsp:Send></env:Body>",
                STANDARD.encode(input)
            );
            self.operation("Send", Some(shell), "", &body)?;
        }
        let body = format!(
            "<env:Body><rsp:Receive><rsp:DesiredStream CommandId=\"{id}\">stdout stderr\
             </rsp:DesiredStream></rsp:Receive></env:Body>"
        );
        let mut reply = Reply::default();
        loop {
            let nodes = match self.operation("Receive", Some(shell), "", &body) {
                Ok((_, nodes)) => nodes,
                Err(e) if e.kind == Kind::OperationTimeout => continue,
                Err(e) => return Err(e),
            };
            for node in nodes.iter().filter(|node| node.is("Stream")) {
                let into = match node.attribute("Name") {
                    Some("stdout") => &mut reply.std_out,
                    Some("stderr") => &mut reply.std_err,
                    _ => continue,
                };
                let packed: String = node.text.split_whitespace().collect();
                STANDARD
                    .decode_vec(packed, into)
                    .map_err(|_| protocol("a command stream is not base64"))?;
            }
            let done = |node: &Node| {
                node.attribute("State")
                    .is_some_and(|state| state.ends_with("CommandState/Done"))
            };
            if nodes.iter().any(done) {
                reply.status_code = nodes
                    .iter()
                    .find(|node| node.is("ExitCode"))
                    .and_then(|node| match node.text.trim() {
                        "" => Some(-1),
                        code => code.parse().ok(),
                    })
                    .ok_or_else(|| protocol("the command ended without an exit code"))?;
                return Ok(reply);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    fn session(port: u16) -> Session {
        let url = format!("http://127.0.0.1:{port}/wsman");
        let mut made = Session::new(&url, "BOX\\Admin", "S3cret-pä", "ntlm", 1, 2).unwrap();
        made.workstation = "BUILDER".into();
        made
    }
    fn hex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }
    // Captured from pyspnego with these nonces and this session key.
    const CHALLENGE: &str = "4e544c4d5353500002000000080008003800000035828ae2a1a2a3a4a5a6a7a800000000000000001c001c00400000000a0001000000000f580042004f00580001000800580042004f00580007000800403322110000da0100000000";
    const PROOF: &str = "4e544c4d53535000030000001800180058000000740074007000000006000600e40000000a000a00ea0000000e000e00f4000000100010000201000035828ae2000d00000000000f1c408464eb556c0baa7f669b85baf45e0000000000000000000000000000000000000000000000003f850a12273cf3622d72f7d64cad6cdc0101000000000000403322110000da0100010203040506070000000001000800580042004f00580007000800403322110000da0109001c0068007400740070002f003100320037002e0030002e0030002e0031000600040002000000000000000000000042004f005800410064006d0069006e004200550049004c00440045005200282424f02f99875d3b2ff3a6aca45c4a";

    #[test]
    fn sign_in_and_sealing_match_the_reference_bytes() {
        let key: [u8; 16] = std::array::from_fn(|i| 0x40 + i as u8);
        let nonce = std::array::from_fn(|i| i as u8);
        let mut challenge = hex(CHALLENGE);
        assert_eq!(
            authenticate(&session(1), &challenge, nonce, key).unwrap(),
            hex(PROOF)
        );
        let mut out = Direction::new(&key, "client-to-server");
        assert_eq!(
            out.seal(b"hello"),
            hex("0100000036839cba5604fdc2000000001af6e4f18f")
        );
        assert_eq!(
            out.seal(b"again"),
            hex("01000000697e59ba277052b301000000e6d7b4cb87")
        );
        let mut incoming = Direction::new(&key, "server-to-client");
        let first = hex("0100000041e525e2fed2787900000000e0974e3b06");
        assert_eq!(incoming.open(&first).unwrap(), b"reply");
        let mut forged = hex("01000000c553bc216696cca001000000968642");
        *forged.last_mut().unwrap() ^= 1;
        assert_eq!(incoming.open(&forged).unwrap_err().kind, Kind::Protocol);

        challenge[23] &= !0x20; // no 128-bit keys
        assert!(authenticate(&session(1), &challenge, nonce, key).is_err());
        assert!(authenticate(&session(1), &challenge[..50], nonce, key).is_err());
    }

    #[test]
    fn clixml_errors_become_plain_text() {
        let ns = "xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"";
        let raw = format!("#< CLIXML\r\n<Objs Version=\"1.1.0.1\" {ns}><Obj S=\"progress\"><S>no</S></Obj><S S=\"Error\">bad &lt;thing&gt;_x000D__x000A_</S><S S=\"Error\"> at 1_x000D__x000A_</S></Objs>");
        assert_eq!(clixml_text(raw.as_bytes()).unwrap(), "bad <thing>\n at 1");
        let lines = b"#< CLIXML\r\n<Objs><S>a\r\nb\rc&#13;&#10;d</S></Objs>";
        assert_eq!(clixml_text(lines).unwrap(), "a\nb\nc\r\nd");
        assert_eq!(clixml_text(b"plain"), None);
        assert_eq!(clixml_text(b"#< CLIXML\r\n<Objs><S>cut"), None);
    }

    #[test]
    fn nesting_is_limited() {
        let nested = |depth| "<a>".repeat(depth) + &"</a>".repeat(depth);
        assert!(parse_xml(&nested(MAX_DEPTH)).is_ok());
        assert!(parse_xml(&nested(MAX_DEPTH + 1)).is_err());
    }

    #[test]
    fn faults_read_like_the_reference() {
        let fault = |code: &str| {
            format!("<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>w:InternalError</s:Value></s:Subcode></s:Code><s:Reason><s:Text xml:lang=\"\">Illegal operation</s:Text></s:Reason><s:Detail><f:WSManFault xmlns:f=\"x\" Code=\"{code}\"/></s:Detail></s:Fault></s:Body></s:Envelope>")
        };
        let e = http_error(500, fault("2147943418").as_bytes());
        assert_eq!(
            (e.kind, e.wsman_fault_code),
            (Kind::WsmanFault, Some(0x8007_03fa))
        );
        assert_eq!(e.to_string(), "Illegal operation (extended fault data: {'transport_message': 'Bad HTTP response returned from server. Code 500', 'http_status_code': 500, 'wsmanfault_code': 2147943418, 'fault_code': 's:Receiver', 'fault_subcode': 'w:InternalError'})");
        let e = http_error(500, fault("2150858793").as_bytes());
        assert_eq!(e.kind, Kind::OperationTimeout);
        let e = http_error(503, b"busy");
        assert_eq!(
            (e.kind, e.to_string().as_str()),
            (
                Kind::HttpStatus,
                "Bad HTTP response returned from server. Code 503"
            )
        );
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let kind = |url, transport, op| {
            Session::new(url, "u", "p", transport, op, 30)
                .err()
                .unwrap()
                .kind
        };
        assert_eq!(kind("http://h:5985/wsman", "kerberos", 20), Kind::Config);
        assert_eq!(kind("https://h:5986/wsman", "ntlm", 20), Kind::Config);
        assert_eq!(kind("http://h/wsman", "ntlm", 30), Kind::Config);
        let bare = Session::new("h", "u", "p", "ntlm", 20, 30).unwrap();
        assert_eq!((bare.port, bare.path.as_str()), (5985, "/wsman"));
    }

    fn request(stream: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if stream.read_line(&mut head).ok()? == 0 {
                return None;
            }
        }
        let size = head.split("Content-Length: ").nth(1)?.lines().next()?;
        let mut body = vec![0; size.parse().ok()?];
        stream.read_exact(&mut body).ok()?;
        Some((head, body))
    }
    fn respond(stream: &mut BufReader<TcpStream>, status: u16, header: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status} X\r\n{header}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let whole = [head.as_bytes(), body].concat();
        stream.get_mut().write_all(&whole).unwrap();
    }

    /// Serve one run: `answers` are (status, body) per message; returns the decrypted requests.
    fn serve(listener: TcpListener, answers: Vec<(u16, String)>) -> Vec<String> {
        let mut stream = BufReader::new(listener.accept().unwrap().0);
        request(&mut stream).unwrap();
        respond(&mut stream, 401, "WWW-Authenticate: Negotiate", b"");
        request(&mut stream).unwrap();
        let token = STANDARD.encode(hex(CHALLENGE));
        respond(
            &mut stream,
            401,
            &format!("WWW-Authenticate: Negotiate {token}"),
            b"",
        );
        let (head, _) = request(&mut stream).unwrap();
        let proof = head.split("Authorization: Negotiate ").nth(1).unwrap();
        let proof = STANDARD.decode(proof.lines().next().unwrap()).unwrap();
        let field = |at| {
            let start = u32_at(&proof, at + 4).unwrap() as usize;
            &proof[start..start + u16_at(&proof, at).unwrap()]
        };
        let mut key: [u8; 16] = field(52).try_into().unwrap();
        let exchange = hmac(&session(1).ntlm_hash, &[&field(20)[..16]]);
        Rc4::<U16>::new(&exchange.into()).apply_keystream(&mut key);
        respond(&mut stream, 200, "X: y", b"");
        let mut incoming = Direction::new(&key, "client-to-server");
        let mut outgoing = Direction::new(&key, "server-to-client");
        let mut seen = Vec::new();
        for (status, answer) in answers {
            let Some((_, body)) = request(&mut stream) else {
                break;
            };
            let message = String::from_utf8(decrypt(&mut incoming, &body).unwrap()).unwrap();
            let id = message.split("<a:MessageID>").nth(1).unwrap();
            let answer = answer.replace("ID", id.split('<').next().unwrap());
            seen.push(message);
            let mut body = format!("--Encrypted Boundary\r\n\tContent-Type: x\r\n\tOriginalContent: type=x;Length={}\r\n--Encrypted Boundary\r\n\tContent-Type: application/octet-stream\r\n", answer.len()).into_bytes();
            body.extend([16, 0, 0, 0]);
            body.extend(outgoing.seal(answer.as_bytes()));
            body.extend(b"--Encrypted Boundary--\r\n");
            let kind = format!("Content-Type: multipart/encrypted;{ENCRYPTED}");
            respond(&mut stream, status, &kind, &body);
        }
        seen
    }

    fn ok(body: &str) -> (u16, String) {
        (
            200,
            format!("<s:E xmlns:s=\"s\"><a:RelatesTo>ID</a:RelatesTo>{body}</s:E>"),
        )
    }

    #[test]
    fn input_travels_only_in_the_encrypted_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let timeout = "<s:Envelope xmlns:s=\"s\"><s:Body><s:Fault><s:Detail><f:WSManFault Code=\"2150858793\"/></s:Detail></s:Fault></s:Body></s:Envelope>";
        let answers = vec![
            ok("<w:Selector Name=\"ShellId\">SH</w:Selector>"),
            ok("<r:CommandId>C1</r:CommandId>"),
            ok(""),
            (500, timeout.into()),
            ok("<r:Stream Name=\"stdout\">b25l\r\n</r:Stream><r:CommandState State=\"x/CommandState/Running\"/>"),
            ok("<r:Stream Name=\"stdout\">IHR3bw==</r:Stream><r:Stream Name=\"stderr\">ZXJy</r:Stream><r:CommandState State=\"x/CommandState/Done\"><r:ExitCode>3</r:ExitCode></r:CommandState>"),
            ok(""),
            ok(""),
        ];
        let server = thread::spawn(move || serve(listener, answers));
        let reply = session(port).run_ps_input("$x", "hunter2").unwrap();
        assert_eq!(
            reply,
            Reply {
                status_code: 3,
                std_out: b"one two".to_vec(),
                std_err: b"err".to_vec()
            }
        );
        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 8);
        let sent = STANDARD.encode("hunter2\r\n");
        for (at, message) in seen.iter().enumerate() {
            assert_eq!(message.contains(&sent), at == 2);
            assert!(!message.contains("hunter2"));
        }
        // The command carries the script and nothing else.
        let script = STANDARD.encode(utf16("$x"));
        assert!(seen[1].contains(&format!("-EncodedCommand {script}<")));
        assert!(seen[6].contains("signal/terminate") && seen[7].contains("transfer/Delete"));
    }

    #[test]
    fn failures_are_told_apart() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            for _ in 0..3 {
                request(&mut stream).unwrap();
                let token = STANDARD.encode(hex(CHALLENGE));
                respond(
                    &mut stream,
                    401,
                    &format!("WWW-Authenticate: NTLM {token}"),
                    b"",
                );
            }
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            for _ in 0..2 {
                request(&mut stream).unwrap();
                respond(&mut stream, 401, "WWW-Authenticate: Negotiate", b"");
            }
            let mut stream = listener.accept().unwrap().0;
            stream.write_all(b"SSH-2.0-other\r\n").unwrap();
            let silent = listener.accept().unwrap();
            thread::sleep(Duration::from_millis(2500));
            drop((silent, listener));
        });
        let run = || session(port).run_ps("$x").unwrap_err();
        assert_eq!(run().kind, Kind::InvalidCredentials);
        assert_eq!(run().kind, Kind::InvalidCredentials);
        assert_eq!(run().kind, Kind::Connection);
        let silent = run();
        assert!(silent.is_timeout() && silent.is_transport());
        server.join().unwrap();
        assert_eq!(run().kind, Kind::Connection);
    }
}
